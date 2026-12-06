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

One command on Ubuntu/Debian, Fedora or Arch:

```sh
curl -fsSL https://raw.githubusercontent.com/BetterCrusader1/ExxaTools/main/install.sh | bash
```

The script installs the build dependencies and a current Rust toolchain when
needed, downloads ExxaTools into `~/.local/share/exxatools/source`, builds the
release binary and wires in `exxa` on PATH, the server at login, the Steam
icon through `exxa steam`, an app-menu entry and the Steam container wrapper.
Open a new terminal for `exxa`; Steam picks everything up on its next start.
Set `EXXATOOLS_SOURCE=/path/to/checkout` before running the script to use a
different source location, or `EXXA_NO_SETUP=1` when building manually without
touching your session; `exxa setup` re-runs the wiring by hand.

## Update

```sh
exxa update
```

This fast-forwards the source checkout to the latest `main`, rebuilds the
release binary, installs it as the companion and lets the running server
restart into it. Local uncommitted changes in the checkout are never
overwritten; the command stops and asks you to commit or stash them first.

## Starts with Steam

Starting Steam starts ExxaTools — no scripts, no autostart, no background
loop. A wrapper around Steam's container launcher raises the API server on
`127.0.0.1:47865` and loads the shim into the client.

```sh
steam          # the server comes up by itself
./exxa window  # the dashboard
```

The dashboard follows Steam: it opens when Steam's window is up and closes
when Steam exits (both switchable in Settings → Steam). A server built from
this checkout also watches `src/`, `assets/`, `web/` and `Cargo.toml`: a
change is rebuilt with `cargo build --release`, installed as the companion,
and the server and the open dashboard restart into it on their own. Build
failures show up as a toast; the full log is in
`~/.cache/exxatools/live-build.log`.

Inside Steam: an ExxaTools panel next to **Help**, a card on every store page,
and the dashboard as a native window (not a browser tab). Store pages also get
the SteamDB browser extension's native additions: current players, peaks,
followers, lowest recorded price, last update, rating, package links, and
SteamDB/PCGamingWiki buttons. The panel has quick actions for Discover,
manifest sync, plan repair, the provider and Steam restart; each library game
has Install, Sync, Launch and Fix update buttons.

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
./exxa setup                  # once: exxa on PATH, autostart, Steam icon via exxa steam
./exxa steam                  # start Steam with everything wired
./exxa window                 # open the dashboard
./exxa serve                  # just the API server
./exxa search "portal"        # find a game
./exxa plan fetch 620         # fetch keys + plan from a source
./exxa plan 730 --write       # write the Lua plan
./exxa pin 730 731 <gid>      # pin an older manifest
./exxa fix 620                # stop the update-required loop
./exxa doctor                 # twelve checks with fixes
exxa update                   # download the latest main, rebuild and install it
./exxa diagnose               # name the failure in the Steam log
./exxa                        # usage JSON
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
| `exxa: command not found` | open a new terminal; if it persists, `exxa setup path` from the checkout (`./exxa setup path`) |
| Game sticks in "update required" | `./exxa fix <appid>` |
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

MIT. `assets/steamdb/` contains adapted code from the
[SteamDB browser extension](https://github.com/SteamDatabase/BrowserExtension),
which is BSD-3-Clause licensed; see `assets/steamdb/LICENSE`.
