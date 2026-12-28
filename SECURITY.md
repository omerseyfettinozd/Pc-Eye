# Security policy

## Reporting a vulnerability

Report privately through [GitHub security advisories](https://github.com/omerseyfettinozd/Pc-Eye/security/advisories/new).
Please do not open a public issue for a vulnerability.

## Threat model

Pc-Eye gives an AI agent the ability to read and operate a Linux desktop. The agent may be mistaken or may
follow instructions planted in a page or file it reads. The guards below limit that; they are **not a sandbox**.
Pc-Eye runs with your user's permissions.

| Guard | What it does | Source |
| --- | --- | --- |
| Launch allow-list | The MCP `launch` tool opens installed desktop applications only; shells, interpreters and wrappers are refused. Your own programs must be listed in `~/.config/pc-eye/launch-allow`. | `src/director/launch_policy.rs` |
| Protected windows | Input to password managers (1Password, Bitwarden, KeePassXC), Antigravity and pc-eye windows is refused. An agent cannot lift this over MCP by itself. | `src/director/guard.rs` |
| Auth guard | Input is refused while a polkit, pinentry, keyring or screen-lock prompt is present. A target that cannot be resolved is refused. | `src/director/guard.rs`, `src/eyes/compositor.rs` |
| Denied sites | The browser bridge refuses banking, payment, password-manager and identity-provider sites (`~/.config/pc-eye/browser.json` extends or exempts hosts). Secret fields are reported without values. | `src/browser.rs`, `extension/` |
| Isolated session | With `PC_EYE_SESSION` set, input, screenshots and launched apps stay in a separate headless compositor. Files, processes and the network are shared with your user. | `src/session.rs`, `wm/` |

The user who starts the server can switch guards off with `PC_EYE_MCP_ALLOW_PROTECTED=1` or
`PC_EYE_MCP_ALLOW_SHELL=1`.

## Known limits

- A terminal can be opened (without arguments) or already be open, and the agent can type into it.
- Guards match window classes, titles and host names; something that does not match is not caught.
- Screen text, logs and clipboard contents that the agent reads go to whichever model you connected.
- The web panel (`pc-eye serve`) listens on loopback only and checks Host and Origin; it does not
  authenticate other local processes.

## Supported versions

Only the latest release and `master` receive fixes.
