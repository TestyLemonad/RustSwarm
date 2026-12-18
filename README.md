# RustSwarm

RustSwarm is a native desktop dashboard for authorized Minecraft test environments. The interface is built with `eframe` + `egui`; the Azalea swarm runs on a separate Tokio thread, so network activity does not block window rendering. The dashboard includes bot health/position monitoring, visible-player selection, combat test controls, and a filtered chat/event stream.

## Build and run

Requires the nightly Rust toolchain (Azalea's toolchain requirement) and the native GUI development libraries for your platform:

```sh
cargo check
cargo run
```

The connection panel's server, Minecraft version, bot count, and join delay are saved to `config.json` when **Connect Swarm** is pressed and restored on the next launch. Combat mode and CPS are saved alongside those settings.

Only use this tool against servers you own or are explicitly authorized to test.

## Dashboard

- Connect to any valid `host:port` (IPv4, hostname, or bracketed IPv6) using one of the Minecraft version presets or enter a custom version.
- Monitor each client's connection status, health, and coordinates in the swarm panel.
- Select a visible player to set the PvP/follow target. **Stop** clears the target without disconnecting the swarm.
- Choose one of three swarm modes: **атака** targets a selected player, **ожидание** stops movement and combat actions, and **поиск снаряжения** searches for equipment while the bots explore loaded chunks.
- In equipment-search mode, bots loot equipment from dropped items, item and glow item frames, armor stands, and nearby containers. They share claims, collect useful upgrades, and transfer equipment between bots to improve the whole squad. A min-cost-flow assignment chooses the best owner for each weapon and armor slot. During a trade, bots attack nearby human players threatening the dropped item, while ignoring other swarm bots.
- Choose cooldown-based 1.9+ combat or configure 6–16 CPS for the 1.8 click test mode.
- Bots refresh stale routes to moving targets, retry when stuck, and look for a position within melee reach with a clear line of sight without breaking blocks.
- Drop gear close enough for normal Minecraft pickup. Bots equip upgrades from their player inventory automatically, even with no target: armor is ranked by protection stats and melee gear by damage (1.8) or estimated cooldown-adjusted damage (1.9+). Replaced gear stays in the inventory.
- Use the quick actions to jump or toggle crouching for all bots.
- Filter the event stream, then send chat from a selected bot or from all connected bots.

The CI workflow checks and tests Windows and Ubuntu builds and stages release binaries for Windows, Linux, and macOS. The executable remains named `rustswarm` (or `rustswarm.exe` on Windows).

## Releases

See [CHANGELOG.md](CHANGELOG.md) for release history. Add upcoming changes under **Unreleased** using the Added, Changed, Fixed, or Removed headings. To publish a release, move those notes under a new `## [x.y.z]` heading, update `version.json` to the same version, and merge the change to `main`. CI builds the platform binaries and publishes a GitHub release with those changelog notes, download links, and a `SHA256SUMS` file.

## Contributing

Repository-specific development and agent instructions are in [AGENTS.md](AGENTS.md). Keep this README and the [changelog](CHANGELOG.md) current with every change, and submit work through a pull request.
