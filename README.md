# ExxaTools

Steam depot and manifest manager for Linux, on
[Vapor Forge](https://github.com/Hintay/vapor-forge).

Pick a game, pin its depots and manifests, store depot keys — Steam downloads
it through the real CDN like any owned game.

![Dashboard](assets/dashboard.png)

Rust, one binary, native GTK4/libadwaita. The engine patch that keeps Vapor
Forge working on current Steam builds lives in
[`patches/vapor-forge/`](patches/vapor-forge/).

## Install

Build requirements: Rust (Cargo and rustc) 1.92+, GTK4 4.8+ and libadwaita
1.4+ development files, Git, curl, a C toolchain and pkg-config. Steam
integration also requires the Linux Steam client and the Vapor Forge engine.

Quick install on Ubuntu/Debian, Fedora or Arch releases that provide those
library versions:

```sh
curl -fsSL https://raw.githubusercontent.com/BetterCrusader1/ExxaTools/main/install.sh | bash
```

The script installs missing build dependencies and updates an older Rust
toolchain when needed. It downloads ExxaTools into
`${XDG_DATA_HOME:-$HOME/.local/share}/exxatools/source`, builds the release
binary, installs the family-lock-fixed Vapor Forge, and runs `exxa setup`
to add ExxaTools to PATH and wire up the session.
Open a new terminal to use `exxa`. To choose a different source checkout,
export `EXXATOOLS_SOURCE=/path/to/checkout` before running the installer.
An existing checkout must point its `origin` at BetterCrusader1/ExxaTools
and have no uncommitted changes or `main` commits missing from `origin/main`.

If the engine release is unavailable, binary installation continues with a warning.
Retry with `exxa engine install`, then run `exxa setup` again if the Steam container
wrapper was not installed. Use `exxa doctor` to check the installed engine.
The default engine install verifies the patched release and does not fall back
to stock Vapor Forge. Restart Steam after an engine install or update.

For a manual build, run `EXXA_NO_SETUP=1 cargo build --release --locked` in
the checkout to skip automatic session setup. Use `./exxa` from that checkout
to run the local build. Run `./exxa engine install` before `./exxa setup`
to provision the engine and install ExxaTools on PATH.

## Update

```sh
exxa update
```

This fetches `origin/main`, fast-forwards the source checkout, and rebuilds
and replaces the installed ExxaTools binary. A running server reloads the
new binary automatically. The updater refuses to use a dirty checkout or a
local `main` with commits not on `origin/main`; stash uncommitted changes,
save local commits on a separate branch, or use a clean checkout. The updater
also verifies and upgrades Vapor Forge if its libraries are already present.
It does not rerun session setup or reinstall an intentionally removed engine.
An engine update failure is reported separately and does not undo the ExxaTools update.

## Starts with Steam

Once set up, `exxa steam` starts ExxaTools and launches Steam. The Steam
container wrapper can also start the API server on `127.0.0.1:47865` and load
the installed shim into the client.

```sh
exxa steam    # start Steam with ExxaTools
exxa window   # open the dashboard
```

The dashboard follows Steam: it opens when Steam's window is up and closes
when Steam exits (both switchable in Settings → Steam). A server built from
this checkout also watches `src/`, `assets/`, `web/` and `Cargo.toml`: a
change is rebuilt with `cargo build --release`, installed as the companion,
and the server and the open dashboard restart into it on their own. Build
failures show up as a toast; the full log is in
`~/.cache/exxatools/live-build.log`.

Inside Steam: an ExxaTools panel next to **Help**, a card on every store page,
and the dashboard as a native window (not a browser tab). The panel has quick
actions for Discover, manifest sync, plan repair, the provider and Steam
restart; each library game has Install, Sync, Launch and Fix update buttons.

## The dashboard

- **Library** — shelf, per-game inspector, depot table, plan details
- **Discover** — featured banner and poster grid, games only
- **System** — the Doctor's checks, each with its fix
- **Settings** — sources, keys, request-code mirrors

Use the import button in the header if you already have a game’s `.lua`
plan or a manifest ZIP containing one. ExxaTools adds the game to its
Library and writes the plan for Vapor Forge. Restart Steam to see it there.
A standalone `.manifest` file does not contain a game plan.

Pearl Black (pure black with a pearl-violet accent) and a light theme,
switched live from the title bar. The selected game's blurred art tints the
Library; Discover leads
with a featured banner and Steam's portrait posters.

The window folds down to 420 px: the rail turns to icons below 1000 px and
the library shelf slides over the game below 760 px. Keys: `Ctrl+K`/`Ctrl+F`
search, `Ctrl+1`…`Ctrl+4` pages, `Ctrl+R`/`F5` refresh, `F9` the folded shelf.

## Daily commands

```sh
exxa setup                  # rerun PATH, autostart and Steam integration setup
exxa engine install         # install or repair the verified patched Vapor Forge
exxa steam                  # start Steam with everything wired
exxa window                 # open the dashboard
exxa serve                  # just the API server
exxa search "portal"        # find a game
exxa plan fetch 620         # fetch keys + plan from a source
exxa plan 730 --write       # write the Lua plan
exxa pin 730 731 <gid>      # pin an older manifest
exxa fix 620                # stop the update-required loop
exxa doctor                 # twelve checks with fixes
exxa update                 # download the latest main, rebuild and install it
exxa diagnose               # name the failure in the Steam log
exxa                        # usage JSON
```

## Where keys and codes come from

Steam will not hand out depot keys or request codes for apps you do not own:

- **Depot keys and plan files** — keyless ManiLuaHub, SteamTools.games and
  their direct GitHub mirrors are enabled by default. Hubcap (`smm_` key) and
  Ryuu (`X-Auth-Key`) can be enabled in Settings by pasting their API keys —
  no Discord bot or manual per-depot key entry is required.
- **Custom plan sources** — Settings → Custom plan sources adds or removes any
  Lua URL containing `{appid}`. Leave the auth header empty for a keyless
  source, or use `Header-Name: value` for a keyful source; a key can also be
  embedded in the URL itself.
- **Request codes** — public mirrors plus your own, edited as one ordered
  list in Settings; saving rewrites the provider script and Vapor Forge
  hot-reloads it.
- **Manifests** — Hubcap's archive also carries depot manifest blobs, stored
  into Steam's `depotcache` so a pinned build mounts without a request code.

Plans land in `~/.config/vapor-forge/scripts/<appid>.lua` with keys and
pinned manifest ids; every state save keeps a backup of what was there. When
`Automatic plan updates` is on (the default), the running server rebuilds
saved plans when Steam starts ExxaTools and then every 30 minutes: Steam's
current catalog decides the newest manifest, while the enabled keyless and
keyful sources fill missing depot keys.

```lua
addappid(730)
addappid(731, 1, "…64 hex…")              -- depot key
setmanifestid(731, "7643209663222864337")  -- pinned manifest
```

## Troubleshooting

| Symptom | Fix |
| --- | --- |
| No server on 47865 after a Steam update | `exxa setup` once — it reinstalls the container wrapper, autostart and the Steam launcher |
| `exxa: command not found` | open a new terminal; if it persists, run `./exxa setup path` from the source checkout |
| Game sticks in "update required" | `exxa fix <appid>` |
| Download stalls on content servers | mirrors are rate limited — wait or add your own in Settings |
| Shim missing from the client | `exxa doctor` names the broken link in the chain |

## Build

```sh
cargo build --release
```

## Layout

```
src/         Rust: server, plans, providers, Steam control, GTK dashboard
patches/      the Steam-build patch for Vapor Forge
assets/       panel script, dashboard screenshot
web/          panel assets
packaging/    PKGBUILD
install.sh    one-line installer/updater
```

## License

MIT
