# RustSwarm

RustSwarm is a native desktop dashboard for authorized Minecraft test environments. The interface is built with `eframe` + `egui`; the Azalea swarm runs on a separate Tokio thread, so network activity does not block window rendering. The dashboard includes bot health/position monitoring, visible-player selection, combat test controls, and a filtered chat/event stream.

## Build and run

Requires the nightly Rust toolchain (Azalea's toolchain requirement) and the native GUI development libraries for your platform:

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

The connection panel's server, Minecraft version, bot count, and join delay are saved to `config.json` when **Connect Swarm** is pressed and restored on the next launch. Combat mode and CPS are saved alongside those settings.

Only use this tool against servers you own or are explicitly authorized to test. Protect the allowlist as an operator-controlled configuration file.

## Dashboard

- Connect to an allowed `host:port` using one of the Minecraft version presets or enter a custom version.
- Monitor each client's connection status, health, and coordinates in the swarm panel.
- Select a visible player to set the PvP/follow target. **Stop** clears the target without disconnecting the swarm.
- Choose cooldown-based 1.9+ combat or configure 6–16 CPS for the 1.8 click test mode.
- Bots refresh stale routes to moving targets, retry when stuck, and look for a position within melee reach with a clear line of sight without breaking blocks.
- Drop gear close enough for normal Minecraft pickup. Bots equip upgrades from their player inventory automatically, even with no target: armor is ranked by protection stats and melee gear by damage (1.8) or estimated cooldown-adjusted damage (1.9+). Replaced gear stays in the inventory.
- Use the quick actions to jump or toggle crouching for all bots, or open `allowed_targets.txt` in the system editor.
- Filter the event stream, then send chat from a selected bot or from all connected bots.

The CI workflow checks Windows and Ubuntu builds and stages release binaries for Windows, Linux, and macOS. The executable remains named `rustswarm` (or `rustswarm.exe` on Windows).
