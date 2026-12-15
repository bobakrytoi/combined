![Combined — Claude Code and Codex in one Linux workspace](docs/images/banner.png)

<p align="center">
  <a href="#quick-start">Quick start</a> ·
  <a href="docs/SETUP.md">Setup guide</a> ·
  <a href="#first-task">First task</a> ·
  <a href="docs/SETUP.md#dictation">Voice input</a>
</p>

Combined is a Linux desktop app that puts Claude Code and OpenAI Codex in the same project and conversation. Give the team a task, follow both replies, and steer the work with a message to either agent.

> [!NOTE]
> **Combined is in beta.** Development will continue if the project gets even a little community activity. If you find Combined useful, a star, a bug report, or a feature request helps show your interest.

[![Combined in action: a 38-second live demo (click for the full video with sound)](docs/images/demo.gif)](docs/demo.mp4)

*Live demo with sample data. Click it to open the full video with sound.*

You can also [dictate prompts with Whisper](docs/SETUP.md#dictation). Speech recognition runs locally.

![A demo of Claude offering two album covers while Codex reports on audio playback](docs/images/workspace.png)

*Night Tide is a fictional music player. The screenshot shows the Combined interface with sample messages.*

### Usage at a glance

Hover over either agent’s icon to see its usage limits, reset times and token counts. This preview shows both tooltips side by side with sample data.

![Claude Code and Codex usage rings with five-hour and weekly limits, reset times and token counts](docs/images/usage.png)

## Quick start

> [!WARNING]
> Combined launches Claude Code with `--dangerously-skip-permissions` and Codex with `--dangerously-bypass-approvals-and-sandbox`. Both agents can run commands and change files with your user permissions, including outside the selected folder. Use a disposable environment without sensitive files and work only with trusted projects.

Install [Rust](https://rustup.rs/), the [Tauri 2 Linux prerequisites](https://v2.tauri.app/start/prerequisites/), [Claude Code](https://code.claude.com/docs/en/setup) and [Codex CLI](https://developers.openai.com/codex/cli/). Sign in to both CLIs, then run these commands from the repository root.

```bash
cd app
cargo build --release --locked
./target/release/combined
```

For installation checks, custom CLI paths, local storage and troubleshooting, see the [setup guide](docs/SETUP.md).

## First task

1. Open **New chat** and click the folder icon by the message box. Choose a test project.
2. Select **Task** and give each agent a clear responsibility. For example, try this in a copy of a small web app.

   > Claude, list the screens that need a dark theme. Codex, find the shared color definitions. Report your findings before editing files.

3. Follow up with `@codex` or `@claude` to address one agent. Open **Console** to inspect activity.

To have both agents start together, enable **Settings → Parallel team** for that chat. When asking for edits, assign separate files to each agent so their changes stay independent.

## How it works

The Rust backend starts the two CLIs on your machine. Tauri displays the shared conversation, attachments and terminal. The frontend is bundled from [app/ui](app/ui) during the Cargo build.

Chat history is stored locally. The CLIs can send prompts, code and other context to their providers under your own accounts. Provider usage limits and charges may apply. Keep chat history, credentials and recordings out of version control.

## License and disclaimer

Combined is released under the [MIT License](LICENSE).

Combined is an unofficial, independent project. It is not affiliated with, endorsed by, or sponsored by Anthropic or OpenAI. "Claude", "Claude Code", "OpenAI" and "Codex" are trademarks of their respective owners and are used only to describe the tools Combined works with. Combined runs the official `claude` and `codex` command-line tools under your own accounts; you are responsible for following the terms of service of each provider.
