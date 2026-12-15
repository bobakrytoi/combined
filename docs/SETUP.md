[← Combined](../README.md)

# Set up Combined on Linux

Use a regular user account in a Linux desktop session. For an isolated first run, use a disposable Linux VM with a test project and no sensitive files. Combined disables the agents’ normal permission prompts and the Codex sandbox. The working folder sets the starting directory and does not limit file access.

## 1. Prepare the desktop

Install the native packages for your distribution from the [Tauri 2 Linux prerequisites](https://v2.tauri.app/start/prerequisites/), including the WebKitGTK 4.1 development files. Install stable Rust and Cargo via [rustup](https://rustup.rs/). Open a fresh terminal and check the build tools.

```bash
rustc --version
cargo --version
pkg-config --modversion webkit2gtk-4.1
```

| Desktop feature | Required command |
| --- | --- |
| Open files in their default apps | `xdg-open` |
| Native folder picker | `zenity` or `kdialog` |
| Notification sounds | `pw-play` or `paplay` |
| Optional microphone input | `parecord` |

If the folder picker is unavailable, enter the absolute project path in **Working folder** and choose **Apply**.

## 2. Connect your agents

Install [Claude Code](https://code.claude.com/docs/en/setup) and [Codex CLI](https://developers.openai.com/codex/cli/) under the account that will run Combined. Run each CLI in a terminal, complete sign-in and exit before starting the next. Check that the shell can locate both.

```bash
command -v claude
command -v codex
claude --version
codex --version
```

If a desktop launcher uses a different search path, run these exports in the terminal where both commands work, then start Combined from that same terminal.

```bash
export COMBINED_CLAUDE="$(command -v claude)"
export COMBINED_CODEX="$(command -v codex)"
```

## 3. Build and launch

Download and extract the repository or clone it with Git. Open a terminal in the folder containing `app/`, `skill/` and `voice/`. Keep [skill/SKILL.md](../skill/SKILL.md) in place because the build embeds the team instructions.

```bash
cd app
cargo build --release --locked
./target/release/combined
```

The first build downloads Rust dependencies. No separate frontend build is required. If you set `CARGO_TARGET_DIR`, look for `release/combined` under that directory instead.

On launch, open **New chat**, select a disposable project and check that its folder name appears by the composer. Try the [first task](../README.md#first-task). If an agent fails to respond, inspect **Console**, then check that the corresponding CLI works in the same shell.

To run the tests from `app/` after closing the window, use `cargo test --release --locked`.

## Dictation

**Voice dictation is optional.** Combined uses Whisper for local speech recognition through the `faster-whisper` package. You can skip this section if you type your prompts.

Install Python 3 with venv support and make sure `parecord` can access your microphone. From the repository root, run the following in one shell.

```bash
bash voice/setup.sh
export COMBINED_VOICE_DIR="$PWD/voice"
export COMBINED_WHISPER_LANG=en
./app/target/release/combined
```

The [setup script](../voice/setup.sh) installs dependencies in `voice/.venv`. For NVIDIA acceleration use `bash voice/setup.sh --gpu` instead. The first time you dictate, `faster-whisper` automatically downloads the model. You’ll need an internet connection for that download.

Click the microphone or press **Ctrl+Space** to start recording. Speak your prompt, then click the microphone again to stop. Press **Esc** during recording to cancel. Review and edit the transcript before sending it to the selected agents.

- `COMBINED_WHISPER_LANG` defaults to `ru`. Set it to `en` for English or an empty string for automatic detection.
- `COMBINED_WHISPER_MODEL` defaults to `large-v3`. Try `small` for a lighter CPU workload.
- If the microphone reports a missing environment, check that `$COMBINED_VOICE_DIR/.venv/bin/python` exists and that the app inherited the exports. Shell exports last only for that session.

## Data and privacy

The app chooses the first applicable data location in this order.

1. An explicit `COMBINED_HOME` directory.
2. An existing legacy installation at `~/Projects/combined-work` containing a `chats/` directory.
3. `$XDG_DATA_HOME/combined`, falling back to `~/.local/share/combined`.

For a fresh chat history, launch from the repository root with a dedicated data directory.

```bash
COMBINED_HOME="$HOME/.local/share/combined-demo" ./app/target/release/combined
```

This changes where Combined stores its data. It leaves CLI credentials and operating system permissions unchanged. Keep this directory outside shared repositories. Review screenshots and logs for personal information before posting an issue.
