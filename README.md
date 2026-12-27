<div align="center">

<img src="assets/logo.svg" alt="Arbiter logo" width="110" />

# Arbiter: the terminal for Claude Code

**Run many Claude Code sessions side by side, see what each one is doing,<br />and pick up exactly where you left off.**

Native, GPU accelerated, for Windows and macOS.

[![Latest release](https://img.shields.io/github/v/release/tre87/arbiter-app?label=release&color=3399ff)](https://github.com/tre87/arbiter-app/releases/latest)
[![Windows and macOS](https://img.shields.io/badge/platform-Windows%20%7C%20macOS-3399ff)](#download)
[![MIT license](https://img.shields.io/badge/license-MIT-3399ff)](LICENSE)

[**Download**](#download) · [Features](#features) · [Shortcuts](#keyboard-shortcuts) · [Build from source](#build-from-source) · [FAQ](#faq) · [Changelog](CHANGELOG.md)

</div>

<p align="center">
  <picture>
    <source media="(prefers-reduced-motion: reduce)" srcset=".github/screenshots/screenshot.png" />
    <img src=".github/screenshots/live.webp" alt="Recording of Arbiter: Claude Code takes a prompt and starts three sub-agents while its activity log fills below, with a Vite frontend, a .NET backend and a shell in split panes on the right" width="100%" />
  </picture>
  <br />
  <em>A real run, sped up: Claude Code on Opus gives the work to three Fable sub-agents, with its activity log<br />underneath and the frontend, the backend and a shell beside it.</em>
</p>

## What is Arbiter?

Arbiter is a terminal built for working with AI coding agents. It runs any number of [Claude Code](https://claude.com/claude-code) sessions in parallel, in tabs and split panes, right next to your ordinary shells, dev servers and SSH sessions.

It knows what every Claude is doing and shows it at a glance: working, waiting for you, or done. And it remembers. Quit it, reboot, come back tomorrow, and every tab, pane, folder, conversation and SSH connection is there again. Nothing to reopen, nothing to `cd` to, nothing to `--resume` by hand.

The name comes from that: one authority keeping an eye on the agents below. You are the arbiter.

## Highlights

- **Parallel Claude Code sessions** in workspaces and split panes, each one a real terminal.
- **Live agent status** in the pane, on the tab, in an overview window and as notifications.
- **An activity log** of every file read, edit, command and sub-agent, as it happens.
- **Full session restore**: layout, folders, Claude conversations and SSH connections.
- **Claude usage in the title bar**: your 5 hour, 7 day and Fable limits.
- **A file explorer and editor** beside the terminals, with git status.
- **Light on the machine**: native Rust, no Electron, and no frames drawn while nothing moves.

## Features

### See what every agent is doing

<img align="right" src=".github/screenshots/overview.png" alt="The Arbiter overview window listing six workspaces, with one Claude Code session waiting for an answer" width="290" />

Every pane shows its agent's state, and the state rolls up to the workspace tab:

- **Working**: Claude is on it, sub-agents included.
- **Needs you**, in amber: a permission or a question is waiting.
- **Ready**: the turn is done and it is your move.
- **A green dot**: an ordinary command, such as a dev server, is running.

**The overview window** (`Ctrl+Shift+O`) lists every workspace and terminal with its state and git status. It can stay on top of other windows, so you see who is waiting while you work somewhere else. Click a row to jump to that pane.

**Notifications** tell you when Claude finishes or needs an answer, without ever taking the keyboard. They are off until you switch them on in Settings.

<img src=".github/screenshots/notification.png" alt="Arbiter notification card: Claude needs your input" width="320" />

<br clear="right" />

### Follow the work in the activity log

Open a log beside any Claude session (`Ctrl+Shift+G`) and read its work line by line: files read and edited, commands run, searches, questions and thinking, each with its time and its place on the turn's timeline. Sub-agents get a thread of their own. When a turn ends, one line sums it up: how long it took, how many calls and files, how many lines changed.

Click a file name to open the file. A new prompt starts the log over, and the turn before it folds to a single line.

<p align="center">
  <img src=".github/screenshots/activity-log.png" alt="The Arbiter activity log listing Claude Code tool calls and sub-agent threads with durations and timelines" width="100%" />
</p>

### Pixel art for the wait

Switch on the agent banner and a small robot goes to work at the top of the terminal while Claude does. Every sub-agent is a helper robot that flies in when it starts and leaves when it is done. Days pass, the weather changes, and nothing is animated while the agent rests.

<p align="center">
  <img src=".github/screenshots/banner.gif" alt="Animated pixel art banner: robots building, gardening and lighting campfires from day to night while Claude Code works" width="100%" />
</p>

### Your Claude usage, always in view

The title bar shows how much of your 5 hour and 7 day limits is used and when they reset, with Fable's weekly limit beside them if you want it. Sign in to claude.ai once in Arbiter and it stays up to date on its own.

<p align="center">
  <img src=".github/screenshots/usage.png" alt="Claude usage bars in the Arbiter title bar: Fable, 5 hour and 7 day limits with time to reset" width="520" />
</p>

### Browse and edit without leaving

A file explorer (`Ctrl+Shift+F`) sits beside the terminals, colours files by git status and opens them in a built-in editor with syntax highlighting, line numbers, undo and redo. Select some code and **Send to Agent** puts it in front of the Claude you pick. The explorer is off until you switch it on in Settings.

<p align="center">
  <img src=".github/screenshots/explorer.png" alt="The Arbiter file explorer with git status colours beside the built-in code editor" width="100%" />
</p>

### Workspaces and split panes

Each workspace is a tab with a tiling grid of terminals. Split right or down, drag the dividers, swap panes or move them from one side to another. Shells are PowerShell or Git Bash on Windows, zsh or bash on macOS, each with its own command history, find, truecolor and Nerd Font icons with nothing to install.

<p align="center">
  <img src=".github/screenshots/panes.png" alt="An Arbiter workspace split into three terminal panes showing a git diff, passing tests and the answer from a local API" width="100%" />
</p>

### Everything comes back

Arbiter saves as you go. On the next launch it restores the window, every workspace and its splits, the folder each terminal was in, and the exact Claude Code conversation each pane was running. An unexpected quit does not cost you your layout.

### SSH as a first-class citizen

Type `ssh host` in a pane and Arbiter treats it as remote from then on.

- **It reconnects** on the next launch, in the same remote folder, with Claude running again if it was.
- **One sign-in for all connections.** Passwords and passphrases are kept in memory only, never on disk.
- **Drops heal.** A lost connection is retried once, then one click brings it back with its scrollback.
- **Attach files to a remote Claude.** Drop a file or a screenshot on the pane and Arbiter copies it over first.
- **Nothing to install** on the far host.

### Open a terminal in your browser

Share a pane to a browser on the same network, for typing or read-only, over HTTPS and behind a password. Handy for checking on Claude from the sofa. Off by default, and the port is open only while something is shared.

### And the small things

- **Attach a screenshot** with `Ctrl+Shift+S`, files with `Ctrl+Shift+A`, or just drop them on the pane.
- **`Shift+Enter`** adds a new line in a Claude prompt, locally and over SSH.
- **Wake on LAN** wakes a sleeping machine from the title bar.
- **`arbiter`** typed in any pane shows the version, the build and your setup next to a spinning logo.
- **Copilot and Codex**: GitHub Copilot CLI and OpenAI Codex CLI can be followed too. This is experimental, not yet tried against the real CLIs, and off until you switch it on in Settings.

## Download

Get the latest version from the [**Releases page**](https://github.com/tre87/arbiter-app/releases/latest):

| System | File |
| --- | --- |
| Windows, x64 or ARM | `Arbiter-Setup-<version>-win-x64.exe` or `-win-arm64.exe` |
| macOS 11 or later, Apple silicon | `Arbiter-<version>-mac-arm64.dmg` |
| macOS 11 or later, Intel | `Arbiter-<version>-mac-x64.dmg` |

The builds are not code signed yet, so Windows SmartScreen or macOS Gatekeeper asks you to confirm the first start.

To use Claude in it, install [Claude Code](https://claude.com/claude-code) and type `claude` in any pane. There is nothing to configure.

## Keyboard shortcuts

| Shortcut | Action |
| --- | --- |
| `Ctrl+Shift+T` | New workspace |
| `Ctrl+Tab`, `Ctrl+1` to `Ctrl+9` | Next workspace, go to a workspace |
| `Ctrl+Shift+R`, `Ctrl+Shift+D` | Split right, split down |
| `Ctrl+Shift+Arrow` | Move between panes |
| `Ctrl+Shift+O` | Overview window |
| `Ctrl+Shift+G` | Claude's activity log |
| `Ctrl+Shift+F` | File explorer |
| `Ctrl+Shift+S` | Attach a screenshot |

<details>
<summary><b>All shortcuts</b></summary>

| Shortcut | Action |
| --- | --- |
| `Ctrl+Shift+Tab` | Previous workspace |
| `Alt+Shift+Arrow` | Resize panes |
| `Ctrl+Shift+E` | Make all panes the same size |
| `Ctrl+Shift+W` | Close the pane |
| `Ctrl+C`, `Ctrl+V` | Copy the selection, paste (`Cmd` on macOS) |
| `Ctrl+F` | Find in terminal (`Cmd` on macOS) |
| `Ctrl+Shift+A` | Attach files |
| `Ctrl+Shift+M` | Wake a machine (Wake on LAN) |
| `Ctrl+Shift+P` | Show a test notification |
| `Ctrl+Shift+H` | Bring all windows back to the main display |
| `Shift+Enter` | New line in a Claude prompt |
| `Shift+Right-click` | Arbiter's menu in a terminal running Claude |

</details>

The button with the four arrows in the title bar lists all of them, with the mouse actions and the editor's keys.

## Build from source

You need a [Rust](https://rustup.rs) toolchain.

```bash
git clone https://github.com/tre87/arbiter-app.git
cd arbiter-app
cargo run --release --bin arbiter
```

Set `ARBITER_DATA_DIR` to a scratch folder to try things without touching your saved layout. Installers are made with [cargo-packager](https://crates.io/crates/cargo-packager): `cargo packager --release`.

## FAQ

**Can I run several Claude Code sessions at the same time?**
Yes, that is what Arbiter is for. Open as many panes and workspaces as you like and run `claude` in each. They work independently, and the overview shows them all in one list.

**Does it change my Claude Code setup?**
No. Arbiter runs the `claude` you already have, with your own login, settings and status line. It passes its hooks along when a session starts and leaves your configuration files alone.

**Is it an alternative to tmux for Claude Code?**
For tabs, splits and sessions that come back, yes. The difference is that Arbiter understands the agents in the panes. It restores by starting shells again and resuming conversations, so other programs that were running are not kept alive the way tmux keeps them.

**Can I use it as an ordinary terminal?**
Yes. Every pane is a full terminal, with or without an agent in it.

**Is there a Linux version?**
No. Builds are made for Windows and macOS only.

## Built with

- [Rust](https://www.rust-lang.org) and [iced](https://iced.rs), drawing every pane on the GPU with [wgpu](https://wgpu.rs)
- [alacritty_terminal](https://crates.io/crates/alacritty_terminal) for VT parsing and [portable-pty](https://crates.io/crates/portable-pty) for real PTYs (ConPTY on Windows)
- DirectWrite on Windows and CoreText on macOS, so text looks like each system's own terminal

**Co-developed with [Claude Code](https://claude.com/claude-code), running Opus and Fable**, inside Arbiter itself.

## License

MIT. See [LICENSE](LICENSE).

The bundled fonts keep their own licences, each next to the font in `assets/`: Cascadia Mono, DM Sans, Inter and Noto Sans Symbols 2 under the SIL Open Font License, Symbols Nerd Font Mono under MIT.

The notification sound is [Warning Notification](https://pixabay.com/sound-effects/film-special-effects-warning-notification-199277/) by Universfield, under the [Pixabay Content License](https://pixabay.com/service/license-summary/) (`assets/notification-SOURCE.txt`). Like the fonts, it is bundled as part of the app and is not covered by the MIT grant above.

Arbiter is an independent project. Claude and Claude Code are trademarks of Anthropic.
