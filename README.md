<p align="center">
  <img src="web/banner.jpg" width="100%" alt="ExxaTools — Steam companion for Linux">
</p>

<p align="center">
  Manage your Steam library from a native GTK4 dashboard or the command line.
</p>

![ExxaTools Library in Pearl Black](web/dashboard.png)

ExxaTools is a Linux companion for the Steam client: it builds per-app
depot plans, finds depot decryption keys, pins manifests, keeps the install
claim in `appmanifest_*.acf` honest, and wires all of it into Steam through
Vapor Forge. It also injects its own actions into the Steam store pages, so a
game can be added where you are looking at it.

## Features

- Library dashboard (GTK4/libadwaita) plus a full CLI and a local HTTP API.
- Depot pipeline per app: plan → keys → ACF pin → Lua script → verify.
- Key sources: Steam catalog, Manilua, SteamTools, ManifestHub mirrors,
  Hubcap, Ryuu and any custom `{appid}` URL you configure.
- Manifest pinning: the Lua plan carries `setmanifestid`, so Steam downloads
  the build you pinned instead of whatever it feels like.
- DLC and workshop depots are part of the plan whenever the base app lists
  them and a key exists.
- Steam store-page actions: Add (licenses first, then asks Steam to install),
  Manage DLC, Sync, Fix update, Restart.
- Vapor Forge engine management: install, verify, patch and report the
  injected engine that makes Steam accept the licence and decrypt depots.
- Doctor, diagnose, selftest, storage and diagnostics commands for when
  something is off.

## Requirements

Linux Steam client · GTK 4.8+ · libadwaita 1.4+ · Rust 1.92+ (to build)

## Install

```sh
curl -fsSL https://raw.githubusercontent.com/BetterCrusader1/ExxaTools/main/install.sh | bash
```

The installer clones into `${XDG_DATA_HOME:-~/.local/share}/exxatools/source`,
builds the release binary, installs dependencies when needed and sets up
`~/.local/bin/exxa`. Exit Steam, open a new terminal, and run `exxa steam`.

Update later with `exxa update`.

## Quick start

```sh
exxa steam          # start Steam with ExxaTools' engine and the injected UI
exxa search portal  # find an app
exxa depots 620     # plan + keys + pins + script + verify for one app
exxa doctor         # what is installed, mapped and healthy
```

## CLI

```text
exxa status
exxa engine status|install [tag]|uninstall|releases
exxa search <term>
exxa app <appid>
exxa plan <appid> [--branch public] [--write]
exxa fix <appid> [--mode fix|block|unblock]
exxa depots <appid> [--no-install] [--no-sync-acf] [--no-refresh]
exxa check <appid>
exxa key <depot> <64-hex-key>
exxa code <app> <depot> <gid>
exxa log [lines]
exxa discover [limit]
exxa provider [--write]
exxa serve [--port 47865] [--window]
exxa steam [steam args...]
exxa steamdb status|install
exxa steamui status|inject|remove|install|uninstall|enable
exxa shortcut [install|remove]
exxa pins <appid> [--branch]
exxa setup [install|path|remove-path]
exxa autostart [install|remove]
exxa export <appid> > plan.json
exxa import-plan plan.json
exxa pin <appid> <depot> [gid|clear]
exxa doctor
exxa engine ensure [--if-installed]
exxa engine install [stock-tag]
exxa diagnose
exxa selftest
exxa diagnostics
exxa storage
exxa plugins [list|enable <id>|disable <id>|remove <id>]
exxa window
exxa update
exxa version
exxa verify <appid>
exxa launchoptions <appid> [options]
exxa sources
exxa watch [--once] [--apply]
```

With no arguments `exxa` opens the dashboard.

## The depot pipeline

`exxa depots <appid>` (and the dashboard's Depot pipeline button) runs the
whole chain:

1. **Plan** - every configured source is asked for the app's depots, manifest
   gids and depot keys; results merge into `state.apps[appid]` and
   `state.depot_keys`.
2. **Keys** - keyed depots are merged into Steam's `config/config.vdf`
   (`InstallConfigStore/.../depots/<depot>/DecryptionKey`), which Steam itself
   persists and syncs with the account.
3. **Pin** - `appmanifest_<appid>.acf` gets `InstalledDepots` pinned to the
   planned gids and its update flags cleared, so Steam stops re-queueing.
4. **Script** - `~/.config/vapor-forge/scripts/exxatools-<appid>.lua` is
   rewritten (`addappid`, keys, `setmanifestid`, DLC app ids). Vapor Forge
   hot-reloads it; no Steam restart is needed for the licence part.
5. **Verify** - every depot is checked against what the plan wanted and what
   Steam now has.

Writes to Steam's own files refuse while Steam is running: close it first (the
Add flow does this for you and restarts Steam afterwards).

## Key sources

Configured per profile in `state.json` (`sources` / `plan_sources`):

| Source | What it gives |
| --- | --- |
| Steam catalog (`api.steamcmd.net`) | depots, gids, sizes, DLC list (no keys) |
| Manilua / SteamTools | keyless Lua registries |
| ManifestHub mirrors | nine GitHub repos that still serve `{appid}/{appid}.lua` |
| Hubcap | depot keys (API key required) |
| Ryuu | depot keys (auth key required) |
| Custom URL | any endpoint containing `{appid}`, optional header |

A depot key is AES-256 random bytes. Nothing derives it from a manifest, a
file hash or the app id - if no source has it, the content cannot be
decrypted, and ExxaTools says so instead of pretending.

## Vapor Forge engine

The engine is the LD_AUDIT shim that hooks the Steam client
(`CheckAppOwnership`, `GetSubscribedApps`, `LoadDepotDecryptionKey`, manifest
requests and the SteamUI). ExxaTools installs and verifies the patched build
under `~/.local/share/vapor-forge` and keeps its configuration in
`~/.config/vapor-forge`. Its Lua scripts decide which apps are controlled; a
script is what makes Steam accept an install for an app the account does not
own.

## Files

| Path | What lives there |
| --- | --- |
| `~/.config/exxatools/state.json` | plans, depot keys, settings, library names |
| `~/.local/share/exxatools/bin/exxa` | installed companion binary |
| `~/.local/share/exxatools/source` | checkout (default install root) |
| `~/.config/vapor-forge/config.toml` | engine configuration |
| `~/.config/vapor-forge/scripts/` | generated Lua plans |
| `~/.local/share/vapor-forge/` | engine libraries and metadata |
| `~/.cache/exxatools/engine/` | downloaded engine releases |
| `~/.local/share/Steam/config/config.vdf` | Steam's persisted depot keys |

## HTTP API

`exxa serve` exposes the local API on `127.0.0.1:47865` (see
`exxa serve --port`). `GET /api/session` returns the per-process token that
every write must send; the dashboard gets it from there. Read routes include
`/api/status`, `/api/library`, `/api/app`, `/api/plan`, `/api/depots`,
`/api/sources`, `/api/engine`, `/api/doctor`, `/api/diagnose`, `/api/steamui`
and `/api/steam`; write routes include `/api/plan/fetch`, `/api/depots/apply`,
`/api/install`, `/api/key`, `/api/pin`, `/api/repel`, `/api/steam/restart`
and `/api/engine/install`.

## Development

```sh
git clone https://github.com/BetterCrusader1/ExxaTools.git
cd ExxaTools
cargo build --release          # or ./exxa, which rebuilds when sources are newer
cargo test --release
```

`./exxa` is a launcher script that rebuilds the release binary when the
sources changed and then executes it. The installer and the build script
install the freshly built companion into `~/.local/share/exxatools/bin/exxa`,
and a running server re-executes itself when that binary changes.

Live rebuild: set `live_rebuild` in the settings and a running server rebuilds
from the checkout and restarts itself in place (`EXXA_REEXEC=1` marks a
re-exec).

## Troubleshooting

- **"No licenses" when installing from Steam** - Steam only accepts apps that
  Vapor Forge controls. Press Add in ExxaTools (or in the injected store-page
  bar) once; it writes the Lua script, which hot-reloads, and then asks Steam
  to install.
- **The engine is not mapped** - `exxa doctor`: the shim must be mapped in the
  process that owns `steamclient.so`. Start Steam with `exxa steam`.
- **Missing depot keys** - the download will not decrypt. Check
  `exxa plan <appid>` output for `missing_keys`; add a source or a key
  (`exxa key <depot> <hex>`).
- **Steam overwrites the manifest** - close Steam before syncing depots;
  `exxa depots` refuses the write while it runs.

## License

MIT - see [LICENSE](LICENSE).
