//! Desktop integration for the native GTK dashboard and companion.

use std::process::{Command, Stdio};

use serde_json::{json, Value};

use crate::paths;

pub fn install_desktop_entry() -> Result<Value, String> {
    let legacy = paths::data_home().join("applications/vapordepot.desktop");
    if legacy.exists() {
        let _ = std::fs::remove_file(legacy);
    }
    let target = paths::data_home().join("applications/exxatools.desktop");
    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
    }
    let launcher = paths::project_dir().join("exxa");
    let exe = if launcher.is_file() {
        launcher
    } else {
        paths::executable()?
    };
    let icon = paths::web_dir().join("logo.png");
    let content = format!(
        "[Desktop Entry]\nType=Application\nName=ExxaTools\nComment=Steam depots and manifests on Vapor Forge\nExec={} window\nIcon={}\nStartupWMClass=exxa\nTerminal=false\nCategories=Game;Utility;\n",
        exe.display(),
        icon.display()
    );
    std::fs::write(&target, content)
        .map_err(|error| format!("cannot write {}: {error}", target.display()))?;
    Ok(json!({ "path": target.display().to_string(), "exec": format!("{} window", exe.display()) }))
}

pub fn uninstall_desktop_entry() -> Value {
    let target = paths::data_home().join("applications/exxatools.desktop");
    let removed = target.exists() && std::fs::remove_file(&target).is_ok();
    json!({ "removed": removed, "path": target.display().to_string() })
}

pub fn autostart_path() -> std::path::PathBuf {
    paths::config_home().join("autostart/exxatools.desktop")
}

pub fn install_autostart() -> Result<Value, String> {
    let target = autostart_path();
    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
    }
    // The installed companion, not the source-tree script: login must not wait
    // on (or fail at) a cargo build.
    let exe = crate::steamctl::install_companion()?;
    let content = format!(
        "[Desktop Entry]\nType=Application\nName=ExxaTools\nComment=Steam depots and manifests on Vapor Forge\nExec={} serve --port {}\nIcon={}\nTerminal=false\nX-GNOME-Autostart-enabled=true\n",
        exe.display(),
        crate::server::DEFAULT_PORT,
        paths::web_dir().join("logo.png").display()
    );
    std::fs::write(&target, content)
        .map_err(|error| format!("cannot write {}: {error}", target.display()))?;
    Ok(json!({ "path": target.display().to_string(), "enabled": true }))
}

pub fn remove_autostart() -> Value {
    let target = autostart_path();
    let removed = target.exists() && std::fs::remove_file(&target).is_ok();
    json!({ "path": target.display().to_string(), "removed": removed })
}

/// `~/.local/bin/exxa`: the per-user PATH entry most distributions use.
pub fn path_link() -> std::path::PathBuf {
    paths::home().join(".local/bin/exxa")
}

fn bin_dir_on_path(dir: &std::path::Path) -> bool {
    std::env::var_os("PATH")
        .map(|value| std::env::split_paths(&value).any(|entry| entry == dir))
        .unwrap_or(false)
}

fn path_is_free(path: &std::path::Path) -> Result<bool, String> {
    match path.symlink_metadata() {
        Ok(_) => Ok(false),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(true),
        Err(error) => Err(format!("cannot inspect {}: {error}", path.display())),
    }
}

fn path_backup(link: &std::path::Path) -> Result<std::path::PathBuf, String> {
    let mut candidates = Vec::new();
    for index in 0..100 {
        let name = if index == 0 {
            "exxa.backup-before-exxatools".to_string()
        } else {
            format!("exxa.backup-before-exxatools.{index}")
        };
        candidates.push(link.with_file_name(name));
    }
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|value| value.as_nanos())
        .unwrap_or(0);
    candidates.push(link.with_file_name(format!("exxa.backup-before-exxatools.{stamp}")));
    for candidate in candidates {
        if path_is_free(&candidate)? {
            return Ok(candidate);
        }
    }
    Err(format!(
        "cannot choose an unused backup name near {}",
        link.display()
    ))
}

/// Puts `exxa` on PATH as a symlink to the installed companion, so the command
/// works from any terminal and follows every companion upgrade. A real file in
/// the way is moved aside, never deleted: it is usually the binary left by an
/// older install, but even when it is not, the user can restore the backup.
pub fn install_path_link() -> Result<Value, String> {
    let companion = crate::steamctl::install_companion()?;
    let link = path_link();
    let dir = link
        .parent()
        .map(std::path::Path::to_path_buf)
        .ok_or_else(|| "PATH link has no parent".to_string())?;
    std::fs::create_dir_all(&dir)
        .map_err(|error| format!("cannot create {}: {error}", dir.display()))?;
    let mut backup = None;
    let replace = match std::fs::read_link(&link) {
        Ok(current) if current == companion => false,
        Ok(current) => {
            let ours = current.to_string_lossy().contains("exxatools")
                || current.to_string_lossy().contains("ExxaTools");
            if !ours && dir.join(&current).exists() {
                return Err(format!(
                    "{} already points at {}; leaving it alone",
                    link.display(),
                    current.display()
                ));
            }
            true
        }
        Err(_) if link.is_dir() => {
            return Err(format!(
                "{} is a directory; move it aside yourself before installing",
                link.display()
            ));
        }
        Err(_) if link.exists() => {
            let target = path_backup(&link)?;
            std::fs::rename(&link, &target).map_err(|error| {
                format!(
                    "cannot move {} aside to {}: {error}",
                    link.display(),
                    target.display()
                )
            })?;
            backup = Some(target);
            true
        }
        Err(_) => true,
    };
    if replace {
        let _ = std::fs::remove_file(&link);
        std::os::unix::fs::symlink(&companion, &link)
            .map_err(|error| format!("cannot link {}: {error}", link.display()))?;
    }
    let on_path = bin_dir_on_path(&dir);
    let profiles = add_bin_dir_to_profiles();
    Ok(json!({
        "path": link.display().to_string(),
        "target": companion.display().to_string(),
        "backup": backup.map(|path| path.display().to_string()),
        "on_path": on_path,
        "profiles": profiles,
    }))
}

const PROFILE_MARK: &str = "# exxatools: ~/.local/bin on PATH";

const SH_PROFILE: &str = "# exxatools: ~/.local/bin on PATH\ncase \":$PATH:\" in *\":$HOME/.local/bin:\"*) ;; *) export PATH=\"$HOME/.local/bin:$PATH\" ;; esac\n";

const FISH_PROFILE: &str = "# exxatools: ~/.local/bin on PATH\ncontains $HOME/.local/bin $PATH; or set -gx PATH $HOME/.local/bin $PATH\n";

/// Appends `block` to `path` unless it already carries the marker. Returns
/// whether the file changed.
fn append_once(path: &std::path::Path, block: &str) -> bool {
    let current = std::fs::read_to_string(path).unwrap_or_default();
    if current.contains(PROFILE_MARK) {
        return false;
    }
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let separator = if current.is_empty() || current.ends_with('\n') {
        ""
    } else {
        "\n"
    };
    std::fs::write(path, format!("{current}{separator}\n{block}")).is_ok()
}

/// Puts `~/.local/bin` on PATH for every place a command is looked up: the
/// graphical session (systemd environment.d), bash, zsh and fish. Each file
/// gets one marked, idempotent block; shells that already have the directory
/// skip it at runtime. New terminals pick it up at once, the desktop session
/// after the next login.
fn add_bin_dir_to_profiles() -> Vec<String> {
    let home = paths::home();
    let shell = std::env::var("SHELL").unwrap_or_default();
    let mut touched = Vec::new();
    let session = paths::config_home().join("environment.d/50-exxatools.conf");
    if !session.is_file()
        && std::fs::create_dir_all(paths::config_home().join("environment.d")).is_ok()
        && std::fs::write(&session, "PATH=${HOME}/.local/bin:${PATH}\n").is_ok()
    {
        touched.push(session.display().to_string());
    }
    for (file, name) in [(".bashrc", "bash"), (".zshrc", "zsh")] {
        let path = home.join(file);
        if (path.is_file() || shell.ends_with(name)) && append_once(&path, SH_PROFILE) {
            touched.push(path.display().to_string());
        }
    }
    let fish = paths::config_home().join("fish");
    if fish.is_dir() || shell.ends_with("fish") {
        let path = fish.join("conf.d/exxatools.fish");
        if append_once(&path, FISH_PROFILE) {
            touched.push(path.display().to_string());
        }
    }
    touched
}

pub fn remove_path_link() -> Value {
    let link = path_link();
    let ours = std::fs::read_link(&link)
        .map(|target| target == paths::companion_bin())
        .unwrap_or(false);
    let removed = ours && std::fs::remove_file(&link).is_ok();
    json!({ "path": link.display().to_string(), "removed": removed })
}

fn setup_marker() -> std::path::PathBuf {
    paths::data_home().join("exxatools/.setup-done")
}

/// Wires ExxaTools into the session in one go: `exxa` on PATH, the server at
/// login, the Steam icon through `exxa steam`, the app-menu entry and the
/// container wrapper that raises the server whenever Steam starts. Each step
/// reports its own error; one failure does not stop the rest.
pub fn setup() -> Value {
    fn report(result: Result<Value, String>) -> Value {
        result.unwrap_or_else(|error| json!({ "error": error }))
    }
    let path = report(install_path_link());
    let autostart = report(install_autostart());
    let launcher = report(crate::steamui::install_launcher());
    let shortcut = report(install_desktop_entry());
    let steamdb = report(crate::steamdb::prepare_report());
    let wrapper = crate::steamctl::ensure_wrapper();
    let marker = setup_marker();
    if let Some(parent) = marker.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = std::fs::write(&marker, env!("CARGO_PKG_VERSION"));
    json!({
        "path": path,
        "autostart": autostart,
        "steam_launcher": launcher,
        "shortcut": shortcut,
        "steamdb": steamdb,
        "container_wrapper": wrapper,
    })
}

/// The first `serve` or `window` on a machine runs `setup` once. Afterwards the
/// marker keeps a deliberate `exxa autostart remove` (or similar) removed.
pub fn ensure_setup() {
    if setup_marker().is_file() {
        return;
    }
    eprintln!("exxa: first start, wiring PATH, autostart and the Steam launcher");
    eprintln!("exxa: setup {}", setup());
}

/// Opens the dashboard as a real window. The server keeps running on its own, so
/// closing the window leaves the Steam integration alive.
/// Spawns a child and reaps it on a background thread, so a closed window or a
/// short-lived helper never lingers as a zombie under the long-running server.
pub fn spawn_reaped(command: &mut Command) -> std::io::Result<()> {
    let mut child = command.spawn()?;
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

fn open_steam(uri: String) -> Result<(), String> {
    let steam = crate::steamctl::steam_binary().ok_or("Steam executable not found")?;
    let mut command = Command::new(steam);
    crate::steamctl::apply_session_env(&mut command);
    let mut child = command
        .arg(uri)
        .spawn()
        .map_err(|error| format!("Could not open Steam: {error}"))?;
    // A running Steam usually forwards the URI and exits. A cold start can
    // keep the launcher alive for the entire session.
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(child.wait());
    });
    match rx.recv_timeout(std::time::Duration::from_millis(300)) {
        Ok(Ok(status)) if !status.success() => Err(format!("Steam launcher failed ({status})")),
        Ok(Err(error)) => Err(format!("Could not check the Steam launcher: {error}")),
        _ => Ok(()),
    }
}

pub fn manage_dlc(appid: u64) -> Result<(), String> {
    open_steam(format!("steam://gameproperties/{appid}/dlc"))
}

pub fn launch_game(appid: u64) -> Result<(), String> {
    open_steam(format!("steam://rungameid/{appid}"))
}

/// Ask Steam to install the game. Launching the URI confirms dispatch only.
pub fn add_game(appid: u64, name: &str) -> Result<(), String> {
    if appid == 0 || appid > u32::MAX as u64 {
        return Err("Invalid Steam app ID".into());
    }
    open_steam(format!("steam://install/{appid}"))?;
    record_added(appid, name)
}

/// Remember the app in the library once the install request is on its way,
/// for callers that hand the URI to Steam themselves (a planned restart).
pub fn record_added(appid: u64, name: &str) -> Result<(), String> {
    crate::state::update(|state| {
        let id = appid.to_string();
        if !state.apps.contains_key(&id) {
            state.steam_games.insert(id, name.to_owned());
        }
        Ok(())
    })
    .map_err(|error| format!("Install requested, but the library could not be saved. {error}"))
}

pub fn open_window(url: &str) -> Result<(), String> {
    let exe = paths::executable()?;
    let mut command = Command::new(exe);
    crate::steamctl::apply_session_env(&mut command);
    command
        .args(["window", "--url", url])
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    spawn_reaped(&mut command).map_err(|error| format!("cannot open a window: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_dir(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("exxa-desktop-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn backup_names_do_not_reuse_dangling_symlinks() {
        let dir = test_dir("dangling-backup");
        let link = dir.join("exxa");
        let backup = dir.join("exxa.backup-before-exxatools");
        std::os::unix::fs::symlink(dir.join("missing"), &backup).unwrap();
        let chosen = path_backup(&link).unwrap();
        assert_ne!(chosen, backup);
        assert!(chosen
            .file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with("exxa.backup-before-exxatools."));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
