"""Combined voice server: local speech-to-text with faster-whisper.

Protocol (JSON lines):
  stdout <- {"event": "ready", "load_ms": ...}            once the model is on the GPU
  stdin  -> {"cmd": "transcribe", "path": "/x.wav"}
  stdout <- {"ok": true, "text": "...", "raw": "...", "ms": ..., "audio_s": ...}
  stdin  -> {"cmd": "quit"}
Anything human-readable goes to stderr.
"""

import ctypes
import glob
import json
import os
import re
import sys
import time
import wave

HERE = os.path.dirname(os.path.abspath(__file__))
VOCAB = os.path.join(HERE, "vocabulary.txt")
MODEL = os.environ.get("COMBINED_WHISPER_MODEL", "large-v3")
LANG = os.environ.get("COMBINED_WHISPER_LANG", "ru") or None  # None = auto-detect


def log(*a):
    print(*a, file=sys.stderr, flush=True)


def emit(obj):
    sys.stdout.write(json.dumps(obj, ensure_ascii=False) + "\n")
    sys.stdout.flush()


# CUDA runtime libs come from pip wheels (nvidia-cublas-cu12, nvidia-cudnn-cu12).
# Preload them globally so ctranslate2 finds them without LD_LIBRARY_PATH.
def preload_cuda():
    site = glob.glob(os.path.join(sys.prefix, "lib", "python3*", "site-packages", "nvidia"))
    for root in site:
        for sub in ("cuda_runtime", "cublas", "cudnn", "cuda_nvrtc"):
            for so in sorted(glob.glob(os.path.join(root, sub, "lib", "lib*.so*"))):
                try:
                    ctypes.CDLL(so, mode=ctypes.RTLD_GLOBAL)
                except OSError:
                    pass


# ───────────────────────── vocabulary ─────────────────────────

RU_END = r"[а-яё]{0,3}"


def variant_regex(v):
    v = v.strip()
    tail = v.endswith("~")
    if tail:
        v = v[:-1].strip()
    words = [re.escape(w) for w in v.split()]
    body = r"[\s\-]+".join(words)
    if tail:
        body += RU_END
    return body


class Vocab:
    def __init__(self):
        self.mtime = None
        self.prompt = ""
        self.rules = []  # (compiled, replacement)
        self.drop = []

    def load(self):
        try:
            m = os.path.getmtime(VOCAB)
        except OSError:
            return
        if m == self.mtime:
            return
        self.mtime = m
        section, prompt, rules, drop = None, [], [], []
        with open(VOCAB, encoding="utf-8") as f:
            for raw in f:
                line = raw.strip()
                if not line or line.startswith("#"):
                    continue
                if line.startswith("[") and line.endswith("]"):
                    section = line[1:-1].lower()
                    continue
                if section == "prompt":
                    prompt.append(line)
                elif section == "replace" and "=>" in line:
                    left, right = line.rsplit("=>", 1)
                    for v in left.split("|"):
                        if v.strip():
                            rules.append((v.strip(), right.strip()))
                elif section == "drop":
                    drop.append(line)
        # longest variants first, so "клод код" wins over "клод"
        rules.sort(key=lambda r: len(r[0].rstrip("~")), reverse=True)
        self.rules = [
            (re.compile(r"(?<![\w])" + variant_regex(v) + r"(?![\w])", re.IGNORECASE), rep)
            for v, rep in rules
        ]
        self.prompt = " ".join(prompt)
        self.drop = drop
        log(f"vocabulary: {len(self.rules)} variants, prompt {len(self.prompt)} chars")

    def apply(self, text):
        for d in self.drop:
            text = re.sub(re.escape(d), "", text, flags=re.IGNORECASE)
        # Each replacement is parked behind a placeholder so a later, shorter rule
        # can never rewrite it again (e.g. "json" inside "package.json").
        parked = []

        def park(rep):
            def f(_m):
                parked.append(rep)
                return f"{len(parked) - 1}"
            return f

        for rx, rep in self.rules:
            text = rx.sub(park(rep), text)
        text = re.sub(r"(\d+)", lambda m: parked[int(m.group(1))], text)
        text = re.sub(r"[ \t]{2,}", " ", text)
        text = re.sub(r"\s+([,.!?:;])", r"\1", text)
        return text.strip()


# ───────────────────────── audio ─────────────────────────

def read_wav(path):
    import numpy as np

    with wave.open(path, "rb") as w:
        sr, ch, n = w.getframerate(), w.getnchannels(), w.getnframes()
        data = w.readframes(n)
    a = np.frombuffer(data, dtype=np.int16).astype(np.float32) / 32768.0
    if ch > 1:
        a = a.reshape(-1, ch).mean(axis=1)
    if sr != 16000:
        # simple linear resample; recordings are 16 kHz already
        x = np.linspace(0, len(a), int(len(a) * 16000 / sr), endpoint=False)
        a = np.interp(x, np.arange(len(a)), a).astype(np.float32)
    return a


def clean_audio(a):
    import numpy as np

    if a.size == 0:
        return a
    a = a - a.mean()  # remove DC offset
    # gentle high-pass (~80 Hz) against desk rumble / hum: subtract a 12 ms moving average
    n = 200
    if a.size > n:
        y = a - np.convolve(a, np.ones(n, dtype=np.float32) / n, mode="same")
    else:
        y = a.copy()
    peak = float(np.max(np.abs(y))) or 1.0
    if peak < 0.5:  # quiet take: bring it up, but never clip
        y *= min(0.9 / peak, 8.0)
    return y.astype(np.float32)


# ───────────────────────── main ─────────────────────────

def main():
    t0 = time.time()
    preload_cuda()
    from faster_whisper import WhisperModel
    import numpy as np

    try:
        model = WhisperModel(MODEL, device="cuda", compute_type="float16")
        device = "cuda"
    except Exception as e:  # no GPU: still work, just slower
        log(f"GPU unavailable ({e}); falling back to CPU int8")
        model = WhisperModel(MODEL, device="cpu", compute_type="int8")
        device = "cpu"

    # warm-up pass so the first real request does not pay for kernel compilation
    list(model.transcribe(np.zeros(16000, dtype=np.float32), language=LANG, beam_size=1, vad_filter=False)[0])

    vocab = Vocab()
    vocab.load()
    emit({"event": "ready", "load_ms": int((time.time() - t0) * 1000), "device": device, "model": MODEL})

    for line in sys.stdin:
        line = line.strip()
        if not line:
            continue
        try:
            req = json.loads(line)
        except ValueError:
            continue
        if req.get("cmd") == "quit":
            break
        if req.get("cmd") != "transcribe":
            continue
        try:
            t = time.time()
            vocab.load()
            audio = clean_audio(read_wav(req["path"]))
            segments, info = model.transcribe(
                audio,
                language=LANG,
                task="transcribe",
                beam_size=5,
                best_of=5,
                patience=1.0,
                temperature=[0.0, 0.2, 0.4, 0.6],
                compression_ratio_threshold=2.4,
                log_prob_threshold=-1.0,
                no_speech_threshold=0.6,
                condition_on_previous_text=False,  # main cause of loops/repeats
                initial_prompt=vocab.prompt or None,
                suppress_blank=True,
                without_timestamps=True,
                vad_filter=True,
                vad_parameters={
                    "threshold": 0.45,
                    "min_speech_duration_ms": 200,
                    "min_silence_duration_ms": 700,
                    "speech_pad_ms": 300,
                },
            )
            parts = []
            for s in segments:
                # skip segments the model itself thinks are silence
                if s.no_speech_prob > 0.75 and s.avg_logprob < -0.8:
                    continue
                parts.append(s.text.strip())
            raw = " ".join(p for p in parts if p)
            text = vocab.apply(raw)
            emit({
                "ok": True,
                "text": text,
                "raw": raw,
                "ms": int((time.time() - t) * 1000),
                "audio_s": round(audio.size / 16000, 2),
            })
        except Exception as e:
            emit({"ok": False, "error": str(e)})


if __name__ == "__main__":
    main()
