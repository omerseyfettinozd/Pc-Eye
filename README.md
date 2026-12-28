# Pc-Eye

[Türkçe](README.tr.md)

Pc-Eye is a Rust tool and MCP server that lets AI agents see and operate a Linux desktop through
accessibility trees, with OCR and screenshots as fallbacks. It can work on your own Hyprland desktop or in an
isolated headless session with its own compositor (`pc-eye-wm`), so your cursor and focus stay where they are.

## What is different

- **More than the screen.** The agent can also read listening ports, crashed processes, the system journal,
  file and service events and audio state ([SKILL.md](SKILL.md)).
- **Measured.** On 2026-12-29, 3 runs per task with `claude-haiku-5-5` on one CachyOS + Hyprland machine. On cua's own
  13 basic tasks Pc-Eye passed 39/39, cua-driver 38/39, hypruse 38/39 and computer-use-linux 34/39 (its coordinate
  clicks were unavailable in our sandbox). On our 24 web tasks Playwright MCP passed 72/72, Pc-Eye 71/72 and
  agent-browser 67/72. On our 20 desktop tasks Pc-Eye passed 57/60, then 60/60 after we fixed a bug
  those tasks exposed; hypruse passed 56/60, computer-use-linux 42/60 and cua-driver 39/60. Details and lost tasks: [leaderboard](evals/LEADERBOARD.md), in Turkish.
- **Your logged-in Firefox.** A bundled extension gives the agent a numbered view of the page DOM.

A survey of comparable tools is in [docs/YOL_HARITASI_2026-12-28.md](docs/YOL_HARITASI_2026-12-28.md) (Turkish).

## Install

A release tarball with prebuilt x86_64 binaries will be available once v0.4 is out. For now, build from source
with a stable Rust toolchain. `pc-eye-wm` also needs `libxkbcommon`, `libdrm`, `mesa` and `libglvnd`.

```bash
git clone https://github.com/omerseyfettinozd/Pc-Eye && cd Pc-Eye
cargo build --release
(cd wm && cargo build --release)
install -Dm755 target/release/pc-eye ~/.local/bin/pc-eye
install -Dm755 wm/target/release/pc-eye-wm ~/.local/bin/pc-eye-wm
pc-eye init --dry-run    # show what would change
pc-eye init              # skill, agents and MCP servers for Claude Code
pc-eye doctor            # check the system; also turns the accessibility bus on
```

`pc-eye init --client codex` registers the MCP servers with Codex; `--client print` only prints the manual
steps. Running it again is safe: changed files are backed up first and existing, different MCP entries are
left alone. It lists missing optional tools (`grim`, `tesseract`, `wl-clipboard`, `dbus`) by Arch package name.

Claude Code plugin, as an alternative to `init` (use one of the two; the binaries must be on `PATH`):

```text
/plugin marketplace add omerseyfettinozd/Pc-Eye
/plugin install pc-eye@pc-eye
```

An AUR-style `PKGBUILD` is in [packaging/aur](packaging/aur/PKGBUILD); it is not published.

## Quick start

`pc-eye init` registers two MCP servers: `pc-eye` (your own desktop) and `pc-eye-agent` (isolated session).
Ask your agent, for example, "use pc-eye to open the calculator in an isolated session and compute 12 × 34".

The same from the command line:

```bash
pc-eye session start agent
PC_EYE_SESSION=agent pc-eye launch -- kate
PC_EYE_SESSION=agent pc-eye snapshot      # windows and the elements of the active one
pc-eye session stop agent
```

Run a program and find out why it died, in one call (exit code or signal, stack trace, last output):

```bash
pc-eye diagnose -- ./my-app
```

Watch your agents live, pause one, or take over its session in your own browser:

```bash
pc-eye serve
```

All commands: `pc-eye --help`. CLI messages are currently in Turkish.

## Safety model

Pc-Eye runs with your user's permissions. The guards reduce accidents and prompt-injection damage; they are
not a sandbox. Details and known limits: [SECURITY.md](SECURITY.md).

- The MCP `launch` tool opens installed desktop applications only. To let the agent run a program you are
  developing, add its absolute path, or its folder, on its own line in `~/.config/pc-eye/launch-allow`.
- Input to password managers is refused, as is input while a polkit, pinentry or lock prompt is present.
- The browser bridge refuses banking, payment and identity-provider sites and hides secret field values.
- The isolated session separates screen, input and apps, but shares your files, processes and network.
- `pc-eye stop` halts all agent input at once (bind it to a key), `pc-eye resume` lifts it. `pc-eye actions`
  lists what was done; typed text is masked.
- `pc-eye mcp --read-only`, `--scope <window or app>` and `--confirm` narrow what a connected agent may do.
- Browser recipes replay only on the site they were recorded on. Read an imported one with
  `pc-eye recipe show` before running it.
- What the agent reads (screen text, logs, clipboard) goes to the model you connected.

## Limits

- Controlling your own desktop requires **Hyprland**.
- The isolated session does not need Hyprland: the tool suite passes 31/31 under KDE's compositor (KWin, run
  headless on the same machine), and the session also opens with no desktop at all. A full KDE or GNOME
  installation has not been tested.
- Tested on CachyOS; other distributions are unverified, and only x86_64 is targeted.
- Electron and Chromium apps expose their interface only when pc-eye starts them (it adds
  `--force-renderer-accessibility`). Ones already running, games and custom canvases are read with OCR, which
  is slower and less exact.
- The browser bridge supports Firefox and, with `pc-eye browser launch --browser chromium`, Google Chrome in a
  separate agent profile. Chromium and Brave use the same path but have not been tested.

## Links

- [Agent instructions and full tool guide](SKILL.md)
- [Evaluation suite](evals/README.md) and [leaderboard](evals/LEADERBOARD.md) (Turkish)
- [Roadmap](docs/YOL_HARITASI_2026-12-28.md) (Turkish)
- Optional neural OCR (PP-OCRv5) setup: see [README.tr.md](README.tr.md)
- [Security policy](SECURITY.md) · [MIT license](LICENSE)
