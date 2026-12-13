<p align="center">
  <img src="assets/banner.jpg" width="100%" alt="ExxaTools — Steam companion for Linux">
</p>

<p align="center">
  <strong>Browse your Steam library, inspect game builds, and troubleshoot updates.</strong><br>
  One Rust binary includes a native GTK4 dashboard and the <code>exxa</code> CLI.
</p>

<p align="center">
  <a href="#install"><strong>Install</strong></a> &nbsp; · &nbsp;
  <a href="#dashboard">Dashboard</a> &nbsp; · &nbsp;
  <a href="#cli">CLI</a> &nbsp; · &nbsp;
  <a href="#update">Update</a> &nbsp; · &nbsp;
  <a href="#troubleshooting">Troubleshooting</a>
</p>

![ExxaTools Library in Pearl Black, with a selected game, launch and repair controls, and a shelf of games showing their installation status](assets/dashboard.png)

## Install

Start with the **Linux Steam client** and `curl`. On Ubuntu, Debian, Fedora, or Arch Linux,
the [installer](install.sh) can install build dependencies from your distribution.
Your repositories need to provide GTK **4.8+** and libadwaita **1.4+**.

```sh
curl -fsSL https://raw.githubusercontent.com/BetterCrusader1/ExxaTools/main/install.sh | bash
```

The script builds ExxaTools from `main`, installs the patched [Vapor Forge](https://github.com/Hintay/vapor-forge)
engine, and runs `exxa setup` to configure your PATH, autostart, and Steam launcher.

**First launch** · Exit Steam, open a new terminal, and run the following command.

```sh
exxa steam
```

The dashboard opens with Steam. To bring it back from Steam, click the ExxaTools icon
next to **Help** or press <kbd>Ctrl</kbd> + <kbd>Shift</kbd> + <kbd>E</kbd>.
From a terminal, run `exxa window`.

<details>
<summary><strong>Installer details and custom checkout</strong></summary>

The installer uses Git, curl, a C toolchain, pkg-config, the GTK4 and libadwaita
development files, and Rust **1.92+**. It uses rustup to install or update Rust
when needed. Your package manager may ask for administrator privileges.

The default source directory is `${XDG_DATA_HOME:-$HOME/.local/share}/exxatools/source`.
To choose another directory, export `EXXATOOLS_SOURCE=/path/to/checkout` before
running the installer. An existing checkout needs a clean working tree, an
`origin` pointing to BetterCrusader1/ExxaTools, and a `main` branch that can
fast-forward to `origin/main`.

If the engine release is unavailable, installation continues with a warning.
See [Troubleshooting](#troubleshooting) for the recovery steps.

</details>

<details>
<summary><strong>Build from source</strong></summary>

With the build dependencies above installed, run these commands from a checkout.
`EXXA_NO_SETUP=1` skips automatic desktop setup during the build.

```sh
EXXA_NO_SETUP=1 cargo build --release --locked
./exxa version
```

To enable Steam integration, run `./exxa engine install` followed by `./exxa setup`,
then restart Steam.

With **Settings → Steam → Live updates from source** enabled, the server watches
`src/`, `assets/`, `web/`, and `Cargo.toml`. After a successful rebuild it restarts
itself and the open dashboard. Build failures appear in the dashboard and in
`~/.cache/exxatools/live-build.log`.

</details>

## Dashboard

| Page | What you can do |
| :--- | :--- |
| **Library** | Pick a poster to launch a game, check for updates, or repair a stuck update. Expand **Depots and manifests** to copy IDs. |
| **Discover** | Browse featured games or search Steam by title or app ID. |
| **System** | See which checks failed, review suggested fixes, and use **Copy report** to collect diagnostics. |
| **Settings** | Choose your store region and sources. Under **Steam**, choose whether the window opens and closes with Steam. |

Use the title bar to switch between **Pearl Black** and the light theme.
In Library, the selected game's artwork colors the background.

<details>
<summary><strong>Keyboard shortcuts</strong></summary>

| Action | Shortcut |
| :--- | :--- |
| Focus search | <kbd>Ctrl</kbd> + <kbd>K</kbd> or <kbd>Ctrl</kbd> + <kbd>F</kbd> |
| Switch pages in sidebar order | <kbd>Ctrl</kbd> + <kbd>1</kbd> through <kbd>4</kbd> |
| Refresh | <kbd>Ctrl</kbd> + <kbd>R</kbd> or <kbd>F5</kbd> |

</details>

<details>
<summary><strong>Depots, manifests, and saved plans</strong></summary>

A **depot** is a group of game files, such as one platform's build or a language pack.
A **manifest** identifies a particular version of those files. A **plan** records
the depots and manifest selections for a game. In Library, expand **Plan details**
to see the source, branch, and last refresh.

Use the import button in the title bar for a `.lua` plan or a ZIP containing one.
A standalone `.manifest` lacks the game plan. ExxaTools saves plans in
`~/.config/vapor-forge/scripts/<appid>.lua` and keeps backups. Restart Steam
after importing a plan.

**Automatic plan updates** is on by default. The server checks saved plans
when Steam starts ExxaTools and every 30 minutes afterward.

In **Settings**, choose a default plan source, configure Hubcap or Ryuu,
or add a custom source with an `{appid}` placeholder. The request-code mirrors
have their own priority list. Vapor Forge reloads that list when you save it.

</details>

## CLI

Find a game by name, then use its app ID to inspect the available branches,
depots, and DLC. For example, Portal 2 has app ID `620`.

```sh
exxa search "Portal 2"
exxa app 620
```

| Command | Purpose |
| :--- | :--- |
| `exxa status` | Show the version, Steam location, running state, and engine status. |
| `exxa storage` | Check free space across Steam libraries. |
| `exxa doctor` | Run the setup checks shown on the System page. |
| `exxa diagnose` | Look for known failures in Steam logs. |
| `exxa serve` | Start the local API at `127.0.0.1:47865`. |

Run `exxa` without arguments to print the command list as JSON.

## Update

```sh
exxa update
```

The updater fast-forwards the source checkout to `origin/main`, rebuilds ExxaTools,
and replaces the installed binary. A running server reloads automatically.

If Vapor Forge is installed, the updater also checks for a verified engine update.
Restart Steam after an engine change. If that step fails, the ExxaTools update
still takes effect.

## Troubleshooting

| Symptom | What to try |
| :--- | :--- |
| `exxa: command not found` | Open a new terminal. If the command is still missing, run `./exxa setup path` from the source checkout. |
| Installer reported an engine warning | Run `exxa engine install`, then `exxa setup`. Restart Steam and check `exxa doctor`. |
| Steam integration stopped after a client update | Run `exxa setup` to restore the launcher and container wrapper, then restart Steam. |
| A game stays on “Update required” | Select the game in **Library** and choose **Repair**. |
| **Repair** is unavailable | Start the installation in Steam first. Repair needs the local app manifest Steam creates during installation. |
| The updater reports local changes | Stash your edits or save local commits on a separate branch. Retry with a clean `main` that can fast-forward. |

[Report an issue](https://github.com/BetterCrusader1/ExxaTools/issues/new) with your
distribution, the output of `exxa version`, and the steps that reproduce the problem.

---

[![CI on main](https://github.com/BetterCrusader1/ExxaTools/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/BetterCrusader1/ExxaTools/actions/workflows/ci.yml)
&ensp; [MIT license](LICENSE) &ensp; · &ensp; [Vapor Forge patches](patches/vapor-forge/) &ensp; · &ensp; [Arch packaging](packaging/PKGBUILD)
