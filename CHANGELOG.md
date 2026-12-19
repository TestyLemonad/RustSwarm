# Changelog

Notable changes to RustSwarm are recorded here. Release notes follow the
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/) format.

## [Unreleased]

### Added

- Repository guidance in `AGENTS.md` for keeping documentation current, validating changes, and submitting work through a pull request.

## [0.4.1] - 2026-12-18

### Changed

- Staggered bot inventory synchronization, equipment updates, and path
  requests; throttled player scans and dashboard telemetry; and reused shared
  equipment snapshots to keep larger swarms responsive.
- Cache short-lived line-of-sight and trade scans, reduce unnecessary approach
  raycasts, and spread attacking bots around different sides of a target.
- Rank gear by its improvement to the squad's weakest equipped slot, skipping
  loot that cannot improve the team.

### Fixed

- Bound the squad equipment planner's candidate set to items that can still be
  assigned, avoiding oversized flow graphs when bots carry many spare items.
- Avoid rebuilding the visible-player list and repainting the dashboard when
  the observed player set has not changed.
- Preserve interaction state for claimed loot across ticks so item-frame and
  container retries do not restart on every game tick.
- Fix release-workflow YAML indentation so pull-request CI jobs can be loaded.

## [0.4.0] - 2026-12-18

### Added

- Native desktop dashboard for monitoring a Minecraft test swarm, including bot
  connection status, health, coordinates, visible-player selection, and a
  filtered chat and event stream.
- Equipment-search mode with shared loot claims, equipment upgrades, inter-bot
  transfers, and min-cost-flow assignment of gear to bots.
- Combat test controls for cooldown-based 1.9+ combat and configurable 1.8 click
  testing, plus follow/attack targeting, jump, crouch, and chat actions.
- Saved connection and combat settings, restored when the application starts.
- Release builds for Windows x86_64, Linux x86_64, macOS Intel, and Apple
  silicon.

### Changed

- Bot navigation refreshes stale routes to moving targets, retries when stuck,
  and seeks melee positions with a clear line of sight without breaking blocks.
- Bots automatically equip better armor and melee gear from their inventory,
  even when no target is selected.
