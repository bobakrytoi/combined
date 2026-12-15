#!/usr/bin/env bash
# Sets up the optional local dictation server (faster-whisper) in voice/.venv.
# Usage: ./setup.sh          CPU only
#        ./setup.sh --gpu    NVIDIA GPU (CUDA 12 libraries from pip)
set -euo pipefail
cd "$(dirname "$0")"
command -v python3 >/dev/null || { echo "python3 is required"; exit 1; }
python3 -m venv .venv
.venv/bin/pip install --upgrade pip
.venv/bin/pip install -r requirements.txt
if [ "${1:-}" = "--gpu" ]; then
  .venv/bin/pip install nvidia-cublas-cu12 nvidia-cudnn-cu12
fi
echo "Done. Dictation also needs 'parecord' (pulseaudio-utils / pipewire-pulse)."
echo "Language: COMBINED_WHISPER_LANG (default ru, empty = auto). Model: COMBINED_WHISPER_MODEL (default large-v3)."
