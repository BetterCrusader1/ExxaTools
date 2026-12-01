//! Desktop integration: the dashboard opens in the GTK window defined in
//! `window.rs`, and the launcher entry points at this binary so the same window
//! starts from the menu.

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

/// Puts `exxa` on PATH as a symlink to the installed companion, so the command
/// works from any terminal and follows every companion upgrade. A real file or
/// a link that points somewhere else is never overwritten.
pub fn install_path_link() -> Result<Value, String> {
    let companion = crate::steamctl::install_companion()?;
    let link = path_link();
    let dir = link
        .parent()
        .map(std::path::Path::to_path_buf)
        .ok_or_else(|| "PATH link has no parent".to_string())?;
    std::fs::create_dir_all(&dir)
        .map_err(|error| format!("cannot create {}: {error}", dir.display()))?;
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
        Err(_) if link.exists() => {
            return Err(format!(
                "{} exists and is not a link; leaving it alone",
                link.display()
            ));
        }
        Err(_) => true,
    };
    if replace {
        let _ = std::fs::remove_file(&link);
        std::os::unix::fs::symlink(&companion, &link)
            .map_err(|error| format!("cannot link {}: {error}", link.display()))?;
    }
    let on_path = bin_dir_on_path(&dir);
    Ok(json!({
        "path": link.display().to_string(),
        "target": companion.display().to_string(),
        "on_path": on_path,
        "hint": if on_path {
            String::new()
        } else {
            format!("add {} to PATH, e.g. export PATH=\"$HOME/.local/bin:$PATH\" in ~/.bashrc", dir.display())
        },
    }))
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
