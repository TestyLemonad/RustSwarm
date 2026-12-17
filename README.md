# RustSwarm

RustSwarm is a Rust terminal dashboard for **authorized Minecraft test environments**. It provides a responsive Ratatui interface, command parsing, event log, and an isolated async worker boundary.

> **Safety note:** This build intentionally does not make network connections, send chat, or automate combat against players. `/connect` is parsed for interface/testing purposes, then safely reported as disabled; `/attack` is rejected. Do not use automation to disrupt public servers or target players.

## Build

Requires the nightly Rust toolchain (Azalea's toolchain requirement):

```sh
cargo check
cargo run
```

## Dashboard commands

- `/connect <ip:port> <version> <count>` — validates a request (1–100 clients); networking is disabled in this safe dashboard build.
- `/attack <nickname>` — intentionally disabled.
- `/stop` — clear local dashboard actions.
- `/mode <1.8 | 1.9>` — update the displayed mode.
- `/chat <message>` — intentionally does not send a message.
- `/quit` — exit cleanly. `Esc` and `Ctrl+C` also exit.

Use the mouse wheel or arrow keys to navigate the event stream and command history.
