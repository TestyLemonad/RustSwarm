# RustSwarm

RustSwarm is a Rust terminal dashboard for Minecraft test environments. It provides an async Ratatui interface, Azalea-based test clients, event logging, and local combat-mechanics test controls.

## Build

Requires the nightly Rust toolchain (Azalea's toolchain requirement):

```sh
cargo check
cargo run
```

On first launch, RustSwarm creates `allowed_targets.txt` in the working directory if it is missing. The file accepts one exact `host:port` destination per line; blank lines and lines beginning with `#` are ignored. `localhost`, loopback IPs, and RFC1918 IPv4 addresses (`10/8`, `172.16/12`, `192.168/16`) are accepted without an entry. Other IP addresses and domains must be explicitly listed, for example:

```text
localhost:25565
mc-test.example.net:25565
203.0.113.10:25565
```

Only use this tool against servers you own or are explicitly authorized to test. Protect the allowlist as an operator-controlled configuration file.

## Dashboard commands

- `/connect <host:port> <version> <count>` — connect 1–100 offline test clients through ViaVersion to an allowed target.
- `/attack <nickname>` — set the test target for the clients.
- `/stop` — clear the target and stop pathfinding.
- `/mode <1.8 | 1.9>` — select the displayed/test attack mode.
- `/chat <message>` — send chat from connected clients.
- `/quit` — exit cleanly. `Esc` and `Ctrl+C` also exit.

Use the mouse wheel or arrow keys to navigate the event stream and command history.
