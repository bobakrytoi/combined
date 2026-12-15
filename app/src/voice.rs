//! Voice dictation: microphone capture (PipeWire/Pulse via `parecord`) and a
//! local faster-whisper server that is loaded only while the user dictates.
//!
//! Lifecycle: the mic button starts recording AND loads the model in parallel,
//! so the load hides behind the user's speech. The model is unloaded when the
//! message is sent (`voice_release`), after 2 idle minutes, or when the app exits.

use serde::Serialize;
use serde_json::Value;
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::PathBuf;
use std::os::unix::process::CommandExt;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter, State};

const RATE: u32 = 16_000;
const IDLE_UNLOAD: Duration = Duration::from_secs(120);

/// Children die with us, even if Combined crashes or is killed.
fn die_with_parent(cmd: &mut Command) -> &mut Command {
    unsafe {
        cmd.pre_exec(|| {
            libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL);
            Ok(())
        })
    }
}

fn voice_dir() -> PathBuf {
    // COMBINED_VOICE_DIR, else <data>/voice, else a `voice/` next to the app (repo checkout)
    if let Ok(d) = std::env::var("COMBINED_VOICE_DIR") {
        return PathBuf::from(d);
    }
    let mut cands = vec![crate::base_dir().join("voice")];
    if let Ok(exe) = std::env::current_exe() {
        for up in exe.ancestors().skip(1).take(5) {
            cands.push(up.join("voice"));
        }
    }
    cands.into_iter().find(|c| c.join("server.py").is_file()).unwrap_or_else(|| crate::base_dir().join("voice"))
}

struct Server {
    child: Child,
    stdin: ChildStdin,
    rx: Receiver<Value>,
    ready: Arc<AtomicBool>,
}

struct Recording {
    child: Child,
    samples: Arc<Mutex<Vec<i16>>>,
    reader: Option<thread::JoinHandle<()>>,
    started: Instant,
}

pub struct Voice {
    server: Mutex<Option<Server>>,
    rec: Mutex<Option<Recording>>,
    /// bumps on every use; an unload timer only fires if nothing happened since
    epoch: AtomicU64,
    busy: AtomicBool,
}

pub type SharedVoice = Arc<Voice>;

pub fn new() -> SharedVoice {
    Arc::new(Voice {
        server: Mutex::new(None),
        rec: Mutex::new(None),
        epoch: AtomicU64::new(0),
        busy: AtomicBool::new(false),
    })
}

#[derive(Serialize, Clone)]
struct VoiceStatus {
    model: &'static str, // off | loading | ready | error
    recording: bool,
    transcribing: bool,
    note: String,
}

fn emit(app: &AppHandle, v: &Voice, note: &str) {
    let model = match v.server.lock().unwrap().as_ref() {
        None => "off",
        Some(s) if s.ready.load(Ordering::SeqCst) => "ready",
        Some(_) => "loading",
    };
    let _ = app.emit(
        "voice",
        VoiceStatus {
            model,
            recording: v.rec.lock().unwrap().is_some(),
            transcribing: v.busy.load(Ordering::SeqCst),
            note: note.to_string(),
        },
    );
}

// ───────────────────────── model server ─────────────────────────

fn ensure_server(app: &AppHandle, v: &Arc<Voice>) -> Result<(), String> {
    let mut guard = v.server.lock().unwrap();
    if let Some(s) = guard.as_mut() {
        if matches!(s.child.try_wait(), Ok(None)) {
            return Ok(());
        }
        *guard = None; // it died; start a new one
    }
    let dir = voice_dir();
    let py = dir.join(".venv/bin/python");
    if !py.is_file() {
        return Err("voice environment is missing: run voice/setup.sh (see README)".into());
    }
    let log = File::create(dir.join("server.log")).map_err(|e| e.to_string())?;
    let mut child = die_with_parent(&mut Command::new(py))
        .arg(dir.join("server.py"))
        .current_dir(&dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::from(log))
        .spawn()
        .map_err(|e| format!("cannot start voice server: {e}"))?;
    let stdin = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();
    let (tx, rx) = channel::<Value>();
    let ready = Arc::new(AtomicBool::new(false));
    let (r2, app2, v2) = (ready.clone(), app.clone(), v.clone());
    thread::spawn(move || {
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            let Ok(val) = serde_json::from_str::<Value>(&line) else { continue };
            if val.get("event").and_then(|e| e.as_str()) == Some("ready") {
                r2.store(true, Ordering::SeqCst);
                let ms = val.get("load_ms").and_then(|m| m.as_u64()).unwrap_or(0);
                emit(&app2, &v2, &format!("model loaded in {:.1}s", ms as f64 / 1000.0));
            }
            if tx.send(val).is_err() {
                break;
            }
        }
    });
    *guard = Some(Server { child, stdin, rx, ready });
    Ok(())
}

fn kill_server(v: &Voice) {
    if let Some(mut s) = v.server.lock().unwrap().take() {
        let _ = writeln!(s.stdin, "{{\"cmd\":\"quit\"}}");
        let _ = s.stdin.flush();
        thread::sleep(Duration::from_millis(150));
        let _ = s.child.kill();
        let _ = s.child.wait();
    }
}

fn schedule_unload(app: &AppHandle, v: &Arc<Voice>) {
    let e = v.epoch.fetch_add(1, Ordering::SeqCst) + 1;
    let (app, v) = (app.clone(), v.clone());
    thread::spawn(move || {
        thread::sleep(IDLE_UNLOAD);
        if v.epoch.load(Ordering::SeqCst) == e && v.rec.lock().unwrap().is_none() && !v.busy.load(Ordering::SeqCst) {
            kill_server(&v);
            emit(&app, &v, "model unloaded (idle)");
        }
    });
}

fn transcribe(v: &Voice, wav: &PathBuf) -> Result<String, String> {
    let deadline = Instant::now() + Duration::from_secs(180);
    let mut guard = v.server.lock().unwrap();
    let s = guard.as_mut().ok_or("voice server is not running")?;
    let req = serde_json::json!({ "cmd": "transcribe", "path": wav });
    writeln!(s.stdin, "{req}").map_err(|e| e.to_string())?;
    s.stdin.flush().map_err(|e| e.to_string())?;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        match s.rx.recv_timeout(left) {
            Ok(val) => {
                if val.get("event").is_some() {
                    continue; // the "ready" event, possibly still queued
                }
                if val.get("ok").and_then(|o| o.as_bool()) == Some(true) {
                    return Ok(val.get("text").and_then(|t| t.as_str()).unwrap_or("").to_string());
                }
                return Err(val.get("error").and_then(|e| e.as_str()).unwrap_or("transcription failed").to_string());
            }
            Err(RecvTimeoutError::Timeout) => return Err("transcription timed out".into()),
            Err(RecvTimeoutError::Disconnected) => {
                let log = fs::read_to_string(voice_dir().join("server.log")).unwrap_or_default();
                let tail: Vec<&str> = log.lines().rev().take(3).collect();
                return Err(format!("voice server stopped: {}", tail.into_iter().rev().collect::<Vec<_>>().join(" | ")));
            }
        }
    }
}

// ───────────────────────── recording ─────────────────────────

fn write_wav(path: &PathBuf, samples: &[i16]) -> std::io::Result<()> {
    let mut f = File::create(path)?;
    let data_len = (samples.len() * 2) as u32;
    f.write_all(b"RIFF")?;
    f.write_all(&(36 + data_len).to_le_bytes())?;
    f.write_all(b"WAVEfmt ")?;
    f.write_all(&16u32.to_le_bytes())?;
    f.write_all(&1u16.to_le_bytes())?; // PCM
    f.write_all(&1u16.to_le_bytes())?; // mono
    f.write_all(&RATE.to_le_bytes())?;
    f.write_all(&(RATE * 2).to_le_bytes())?;
    f.write_all(&2u16.to_le_bytes())?;
    f.write_all(&16u16.to_le_bytes())?;
    f.write_all(b"data")?;
    f.write_all(&data_len.to_le_bytes())?;
    let mut bytes = Vec::with_capacity(samples.len() * 2);
    for s in samples {
        bytes.extend_from_slice(&s.to_le_bytes());
    }
    f.write_all(&bytes)
}

fn start_recording(app: &AppHandle) -> Result<Recording, String> {
    let mut child = die_with_parent(&mut Command::new("parecord"))
        .args(["--raw", "--format=s16le", "--rate=16000", "--channels=1", "--latency-msec=20"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("cannot open microphone (parecord): {e}"))?;
    let mut out = child.stdout.take().unwrap();
    let samples = Arc::new(Mutex::new(Vec::<i16>::with_capacity(RATE as usize * 30)));
    let (s2, app2) = (samples.clone(), app.clone());
    let reader = thread::spawn(move || {
        let mut buf = [0u8; 1024]; // 512 samples = 32 ms
        let mut carry: Option<u8> = None;
        loop {
            let n = match out.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => n,
            };
            let mut bytes: Vec<u8> = Vec::with_capacity(n + 1);
            if let Some(c) = carry.take() {
                bytes.push(c);
            }
            bytes.extend_from_slice(&buf[..n]);
            if bytes.len() % 2 == 1 {
                carry = bytes.pop();
            }
            let chunk: Vec<i16> = bytes.chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]])).collect();
            if chunk.is_empty() {
                continue;
            }
            let rms = (chunk.iter().map(|&x| (x as f64).powi(2)).sum::<f64>() / chunk.len() as f64).sqrt() / 32768.0;
            // perceptual-ish curve so normal speech fills the meter
            let level = ((rms * 9.0).sqrt()).min(1.0);
            let _ = app2.emit("mic-level", level);
            s2.lock().unwrap().extend_from_slice(&chunk);
        }
    });
    Ok(Recording { child, samples, reader: Some(reader), started: Instant::now() })
}

fn stop_recording(mut r: Recording) -> (Vec<i16>, Duration) {
    let _ = r.child.kill();
    let _ = r.child.wait();
    if let Some(h) = r.reader.take() {
        let _ = h.join();
    }
    let s = std::mem::take(&mut *r.samples.lock().unwrap());
    (s, r.started.elapsed())
}

// ───────────────────────── commands ─────────────────────────

#[tauri::command]
pub fn voice_start(app: AppHandle, v: State<SharedVoice>) -> Result<(), String> {
    let v = v.inner().clone();
    v.epoch.fetch_add(1, Ordering::SeqCst);
    if v.rec.lock().unwrap().is_some() {
        return Ok(());
    }
    let rec = start_recording(&app)?;
    *v.rec.lock().unwrap() = Some(rec);
    // load the model while the user is talking
    if let Err(e) = ensure_server(&app, &v) {
        emit(&app, &v, &e);
    }
    emit(&app, &v, "");
    Ok(())
}

#[tauri::command(async)]
pub fn voice_stop(app: AppHandle, v: State<SharedVoice>) -> Result<String, String> {
    let v = v.inner().clone();
    let Some(rec) = v.rec.lock().unwrap().take() else { return Ok(String::new()) };
    let (samples, _) = stop_recording(rec);
    v.busy.store(true, Ordering::SeqCst);
    emit(&app, &v, "");
    let result = (|| {
        if samples.len() < (RATE as usize) * 3 / 10 {
            return Ok(String::new()); // under 0.3 s: nothing said
        }
        let wav = voice_dir().join("last.wav");
        write_wav(&wav, &samples).map_err(|e| e.to_string())?;
        ensure_server(&app, &v)?;
        // wait for the model if the phrase was shorter than the load time
        let t = Instant::now();
        loop {
            let ready = v.server.lock().unwrap().as_ref().map(|s| s.ready.load(Ordering::SeqCst));
            match ready {
                Some(true) => break,
                None => return Err("voice server is not running".into()),
                Some(false) if t.elapsed() > Duration::from_secs(90) => return Err("model took too long to load".into()),
                Some(false) => thread::sleep(Duration::from_millis(50)),
            }
        }
        transcribe(&v, &wav)
    })();
    v.busy.store(false, Ordering::SeqCst);
    if result.is_err() {
        kill_server(&v);
    } else {
        schedule_unload(&app, &v);
    }
    emit(&app, &v, result.as_ref().err().map(|s| s.as_str()).unwrap_or(""));
    result
}

#[tauri::command]
pub fn voice_cancel(app: AppHandle, v: State<SharedVoice>) {
    let v = v.inner().clone();
    if let Some(rec) = v.rec.lock().unwrap().take() {
        let _ = stop_recording(rec);
    }
    schedule_unload(&app, &v);
    emit(&app, &v, "");
}

/// Called when the dictated message is sent: free the GPU right away.
#[tauri::command]
pub fn voice_release(app: AppHandle, v: State<SharedVoice>) {
    let v = v.inner().clone();
    if v.rec.lock().unwrap().is_some() || v.busy.load(Ordering::SeqCst) {
        return;
    }
    v.epoch.fetch_add(1, Ordering::SeqCst);
    kill_server(&v);
    emit(&app, &v, "");
}

pub fn shutdown(v: &Voice) {
    if let Some(rec) = v.rec.lock().unwrap().take() {
        let _ = stop_recording(rec);
    }
    kill_server(v);
}
