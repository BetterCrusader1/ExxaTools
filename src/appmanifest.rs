//! Steam appmanifest handling: read what Steam thinks, and stop the loops.
//!
//! Two failures ruin a manifest install on Linux and both live in
//! `steamapps/appmanifest_<appid>.acf`:
//!
//! * "update required" forever, because `StateFlags` is not 4 or
//!   `BytesDownloaded` lags `BytesToDownload`;
//! * a silent re-download after restart, because the client is allowed to
//!   schedule its own updates.
//!
//! Vapor Forge makes the licence and the manifests valid; this module makes
//! Steam believe the install is finished and keeps it that way. Steam rewrites
//! the file while it runs, so every write refuses unless Steam is closed.

use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use crate::steamctl;
use crate::vdf;

pub const FLAG_BITS: &[(u64, &str)] = &[
    (1, "uninstalled"),
    (2, "update required"),
    (4, "fully installed"),
    (8, "encrypted"),
    (16, "locked"),
    (32, "files missing"),
    (64, "app running"),
    (128, "files corrupt"),
    (256, "update running"),
    (512, "update paused"),
    (1024, "update started"),
    (2048, "uninstalling"),
    (4096, "backup running"),
    (8192, "reconfiguring"),
    (16384, "validating"),
    (32768, "adding files"),
    (65536, "preallocating"),
    (131072, "downloading"),
    (262144, "staging"),
    (524288, "committing"),
    (1048576, "update stopping"),
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Mode {
    Fix,
    Block,
    Unblock,
}

impl Mode {
    pub fn parse(value: &str) -> Result<Self, String> {
        match value {
            "fix" => Ok(Self::Fix),
            "block" => Ok(Self::Block),
            "unblock" => Ok(Self::Unblock),
            other => Err(format!("unknown mode {other:?}; use fix, block or unblock")),
        }
    }

    fn settings(&self) -> Vec<(&'static str, &'static str)> {
        match self {
            Self::Fix => vec![
                ("StateFlags", "4"),
                ("AutoUpdateBehavior", "1"),
                ("AllowOtherDownloadsWhileRunning", "2"),
                ("ScheduledAutoUpdate", "0"),
            ],
            Self::Block => vec![("AutoUpdateBehavior", "1"), ("ScheduledAutoUpdate", "0")],
            Self::Unblock => vec![("AutoUpdateBehavior", "0"), ("ScheduledAutoUpdate", "1")],
        }
    }

    fn matches_bytes(&self) -> bool {
        matches!(self, Self::Fix)
    }

    fn as_str(&self) -> &'static str {
        match self {
            Self::Fix => "fix",
            Self::Block => "block",
            Self::Unblock => "unblock",
        }
    }
}

#[derive(Debug, Clone)]
pub struct Depot {
    pub depot_id: String,
    pub manifest: Option<String>,
}

#[derive(Debug, Clone)]
pub struct Manifest {
    pub path: PathBuf,
    pub library: PathBuf,
    pub appid: u64,
    pub name: Option<String>,
    pub state_flags: u64,
    pub state: Vec<String>,
    pub bytes_to_download: Option<i64>,
    pub bytes_downloaded: Option<i64>,
    pub size_on_disk: Option<i64>,
    pub last_updated: Option<i64>,
    pub buildid: Option<String>,
    pub auto_update: Option<String>,
    pub scheduled_auto_update: Option<String>,
    pub allow_other_downloads: Option<String>,
    pub depots: Vec<Depot>,
    pub mtime: u64,
}

pub fn libraries() -> Vec<PathBuf> {
    let mut found: Vec<PathBuf> = Vec::new();
    if let Some(root) = steamctl::root() {
        let direct = root.join("steamapps");
        if direct.is_dir() {
            found.push(direct.clone());
        }
        for name in ["libraryfolders.vdf", "libraryfolders.acf"] {
            let path = direct.join(name);
            let Ok(text) = std::fs::read_to_string(&path) else {
                continue;
            };
            let Ok(tree) = vdf::parse(&text) else {
                continue;
            };
            let mut paths = Vec::new();
            vdf::collect_paths(&tree, &mut paths);
            for base in paths {
                let candidate = PathBuf::from(base).join("steamapps");
                if candidate.is_dir() {
                    found.push(candidate);
                }
            }
        }
    }
    let mut unique: Vec<PathBuf> = Vec::new();
    for path in found {
        let resolved = path.canonicalize().unwrap_or(path);
        if !unique.contains(&resolved) {
            unique.push(resolved);
        }
    }
    unique
}

pub fn manifest_path(appid: u64) -> Option<PathBuf> {
    manifest_in(&libraries(), appid)
}

pub(crate) fn manifest_in(libraries: &[PathBuf], appid: u64) -> Option<PathBuf> {
    let name = format!("appmanifest_{appid}.acf");
    libraries
        .iter()
        .map(|library| library.join(&name))
        .find(|path| path.is_file())
}

pub fn read(appid: u64) -> Result<Option<Manifest>, String> {
    let Some(path) = manifest_path(appid) else {
        return Ok(None);
    };
    let text = std::fs::read_to_string(&path)
        .map_err(|error| format!("cannot read {}: {error}", path.display()))?;
    let tree =
        vdf::parse(&text).map_err(|error| format!("cannot parse {}: {error}", path.display()))?;
    // keyvalues-parser hands back the root object's contents, so AppState is
    // already unwrapped; older callers may still pass a wrapped tree.
    let state = match vdf::child(&tree, "AppState") {
        Some(node) => node.clone(),
        None => tree,
    };
    let scalar = |key: &str| vdf::scalar(&state, key);
    let flags: u64 = scalar("StateFlags")
        .and_then(|value| value.trim().parse().ok())
        .unwrap_or(0);
    let mut labels = Vec::new();
    for (bit, label) in FLAG_BITS {
        if flags & bit != 0 {
            labels.push((*label).to_string());
        }
    }
    let depots = vdf::child(&state, "InstalledDepots")
        .and_then(|node| node.as_object().cloned())
        .map(|map| {
            let mut list: Vec<Depot> = map
                .into_iter()
                .map(|(key, value)| Depot {
                    depot_id: key,
                    manifest: vdf::scalar(&value, "manifest"),
                })
                .collect();
            list.sort_by(|a, b| a.depot_id.cmp(&b.depot_id));
            list
        })
        .unwrap_or_default();
    let numeric = |key: &str| vdf::scalar_i64(&state, key);
    let mtime = std::fs::metadata(&path)
        .and_then(|meta| meta.modified())
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|delta| delta.as_secs())
        .unwrap_or(0);
    Ok(Some(Manifest {
        library: path.parent().map(Path::to_path_buf).unwrap_or_default(),
        path,
        appid: scalar("appid")
            .and_then(|value| value.trim().parse().ok())
            .unwrap_or(appid),
        name: scalar("name"),
        state_flags: flags,
        state: labels,
        bytes_to_download: numeric("BytesToDownload"),
        bytes_downloaded: numeric("BytesDownloaded"),
        size_on_disk: numeric("SizeOnDisk"),
        last_updated: numeric("LastUpdated"),
        buildid: scalar("buildid"),
        auto_update: scalar("AutoUpdateBehavior"),
        scheduled_auto_update: scalar("ScheduledAutoUpdate"),
        allow_other_downloads: scalar("AllowOtherDownloadsWhileRunning"),
        depots,
        mtime,
    }))
}

pub fn running_apps() -> Vec<Value> {
    let mut out = Vec::new();
    for library in libraries() {
        let Ok(entries) = std::fs::read_dir(&library) else {
            continue;
        };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            let Some(rest) = name.strip_prefix("appmanifest_") else {
                continue;
            };
            let Some(appid) = rest
                .strip_suffix(".acf")
                .and_then(|text| text.parse::<u64>().ok())
            else {
                continue;
            };
            let Ok(Some(data)) = read(appid) else {
                continue;
            };
            if data.state_flags & 64 == 0 {
                continue;
            }
            out.push(json!({ "appid": data.appid, "name": data.name }));
        }
    }
    out
}

pub fn report(appid: u64, plan: Option<&Value>) -> Value {
    let running = steamctl::is_running();
    let libs: Vec<String> = libraries()
        .iter()
        .map(|path| path.display().to_string())
        .collect();
    let Ok(Some(data)) = read(appid) else {
        return json!({
            "appid": appid,
            "installed": false,
            "steam_running": running,
            "libraries": libs,
            "problems": ["no appmanifest yet: let Steam download the app once, then fix it here"],
            "depots": [],
            "planned_depots": [],
        });
    };

    let mut problems: Vec<String> = Vec::new();
    if data.state_flags != 0 && data.state_flags & 4 == 0 {
        problems.push(format!(
            "StateFlags {} is not fully installed ({})",
            data.state_flags,
            data.state.join(", ")
        ));
    }
    if let (Some(total), Some(done)) = (data.bytes_to_download, data.bytes_downloaded) {
        if done < total {
            problems.push(format!("{} bytes still marked pending", total - done));
        }
    }
    if plan.is_some()
        && !crate::vfsys::disabled_path(appid).exists()
        && crate::state::load().is_ok_and(|state| !state.settings.follow_steam_updates)
    {
        match data.auto_update.as_deref() {
            None | Some("") | Some("0") => problems.push(
                "automatic updates enabled: Steam may re-download on its own schedule".into(),
            ),
            _ => {}
        }
        if let Some(value) = data.scheduled_auto_update.as_deref() {
            if value != "0" && !value.is_empty() {
                problems.push("scheduled auto update enabled".into());
            }
        }
    }

    let mut planned = Vec::new();
    if let Some(plan) = plan {
        if let Some(depots) = plan.get("depots").and_then(Value::as_array) {
            for depot in depots {
                let depot_id = depot.get("depot_id").cloned().unwrap_or(Value::Null);
                let key = depot_id
                    .as_u64()
                    .map(|id| id.to_string())
                    .or_else(|| depot_id.as_str().map(str::to_string));
                let current = key
                    .as_ref()
                    .and_then(|key| data.depots.iter().find(|item| &item.depot_id == key));
                let planned_gid = depot.get("gid").cloned().unwrap_or(Value::Null);
                let steam_gid = current.and_then(|item| item.manifest.clone());
                let pinned =
                    matches!((&steam_gid, planned_gid.as_str()), (Some(a), Some(b)) if a == b);
                planned.push(json!({
                    "depot_id": depot_id,
                    "planned_gid": planned_gid,
                    "steam_gid": steam_gid,
                    "in_appmanifest": current.is_some(),
                    "pinned": pinned,
                }));
            }
        }
    }

    json!({
        "appid": data.appid,
        "installed": true,
        "name": data.name,
        "path": data.path.display().to_string(),
        "library": data.library.display().to_string(),
        "steam_running": running,
        "state_flags": data.state_flags,
        "state": data.state,
        "bytes_to_download": data.bytes_to_download,
        "bytes_downloaded": data.bytes_downloaded,
        "size_on_disk": data.size_on_disk,
        "last_updated": data.last_updated,
        "auto_update": data.auto_update,
        "scheduled_auto_update": data.scheduled_auto_update,
        "allow_other_downloads": data.allow_other_downloads,
        "buildid": data.buildid,
        "mtime": data.mtime,
        "depots": data.depots.iter().map(|depot| json!({
            "depot_id": depot.depot_id,
            "manifest": depot.manifest,
        })).collect::<Vec<_>>(),
        "planned_depots": planned,
        "problems": problems,
        "libraries": libs,
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PinnedDepot {
    pub depot_id: u64,
    pub manifest: String,
    pub size: Option<u64>,
}

/// Rewrite the `InstalledDepots` block so Steam sees exactly the planned
/// depots at the planned gids. Pure text in, text out; callers validate.
fn replace_installed_depots(text: &str, pins: &[PinnedDepot]) -> Result<String, String> {
    let key = text
        .find("\"InstalledDepots\"")
        .ok_or("appmanifest has no InstalledDepots block")?;
    let open = text[key..]
        .find('{')
        .map(|index| index + key)
        .ok_or("InstalledDepots has no block")?;
    let end = crate::depots::block_end(text, open).ok_or("InstalledDepots block is not closed")?;
    let mut block = String::from("{\n");
    for pin in pins {
        block.push_str(&format!(
            "\t\t\"{}\"\n\t\t{{\n\t\t\t\"manifest\"\t\t\"{}\"\n",
            pin.depot_id, pin.manifest
        ));
        if let Some(size) = pin.size {
            block.push_str(&format!("\t\t\t\"size\"\t\t\"{size}\"\n"));
        }
        block.push_str("\t\t}\n");
    }
    block.push_str("\t}");
    let mut out = String::with_capacity(text.len() + block.len());
    out.push_str(&text[..open]);
    out.push_str(&block);
    out.push_str(&text[end + 1..]);
    Ok(out)
}

/// Pin `InstalledDepots` to the planned depots and clear the update flags.
///
/// This is the second half of a manifest install: Vapor Forge supplies the
/// keys and the licence, and this keeps Steam from deciding the install is
/// incomplete and re-downloading it.
pub fn sync_depots(appid: u64, pins: &[PinnedDepot]) -> Result<Value, String> {
    crate::plans::require_plan_updates(appid)?;
    let Some(path) = manifest_path(appid) else {
        return Err(format!(
            "No Steam appmanifest for {appid}. {REPAIR_NEEDS_MANIFEST}"
        ));
    };
    if pins.is_empty() {
        return Err("nothing to pin: no depot has both a decryption key and a manifest".into());
    }
    let running = steamctl::is_running();
    if running && std::env::var("EXXATOOLS_STEAM_ROOT").is_err() {
        return Err(
            "Steam is running and will overwrite the file: close Steam, sync, then start it".into(),
        );
    }
    let before = read(appid)?.ok_or_else(|| format!("cannot parse {}", path.display()))?;
    if before.size_on_disk.unwrap_or(0) <= 0 && before.depots.is_empty() {
        return Err(
            "nothing is downloaded yet: start the install in Steam once, then run this".into(),
        );
    }
    let original = std::fs::read_to_string(&path)
        .map_err(|error| format!("cannot read {}: {error}", path.display()))?;
    let mut text = replace_installed_depots(&original, pins)?;
    let mut changes = Vec::new();
    for (key, value) in Mode::Fix.settings() {
        let (updated, replaced) = set_key(&text, key, value);
        text = updated;
        changes.push(json!({ "key": key, "value": value, "updated": replaced }));
    }
    // A previous failed download leaves its error code here; Steam keeps
    // showing the failure until it is cleared.
    let (updated, replaced) = set_key(&text, "UpdateResult", "0");
    text = updated;
    changes.push(json!({ "key": "UpdateResult", "value": "0", "updated": replaced }));
    if let Some(total) = before.bytes_to_download {
        let (updated, _) = set_key(&text, "BytesDownloaded", &total.to_string());
        text = updated;
    }

    let backup = path.with_extension("acf.exxatools.bak");
    if !backup.exists() {
        std::fs::copy(&path, &backup)
            .map_err(|error| format!("cannot back up {}: {error}", path.display()))?;
    }
    let temp = path.with_extension("acf.tmp");
    {
        use std::io::Write;
        let mut file = std::fs::File::create(&temp)
            .map_err(|error| format!("cannot create {}: {error}", temp.display()))?;
        file.write_all(text.as_bytes())
            .map_err(|error| format!("cannot write {}: {error}", temp.display()))?;
        file.sync_all()
            .map_err(|error| format!("cannot flush {}: {error}", temp.display()))?;
    }
    std::fs::rename(&temp, &path)
        .map_err(|error| format!("cannot replace {}: {error}", path.display()))?;
    if crate::vdf::parse(&text)
        .map(|tree| crate::vdf::child(&tree, "appid").is_none())
        .unwrap_or(true)
    {
        let _ = std::fs::copy(&backup, &path);
        return Err("patched appmanifest failed validation, restored the backup".into());
    }

    Ok(json!({
        "appid": appid,
        "path": path.display().to_string(),
        "backup": backup.display().to_string(),
        "pinned": pins.iter().map(|pin| json!({
            "depot_id": pin.depot_id,
            "manifest": pin.manifest,
            "size": pin.size,
        })).collect::<Vec<_>>(),
        "changes": changes,
        "steam_running": running,
    }))
}

/// Replace `"key" "value"` in place, or append it before the closing brace.
fn set_key(text: &str, key: &str, value: &str) -> (String, bool) {
    let needle = format!("\"{key}\"");
    if let Some(found) = text.find(&needle) {
        let after = found + needle.len();
        let rest = &text[after..];
        let mut chars = rest.char_indices().peekable();
        while let Some((_, ch)) = chars.peek() {
            if ch.is_whitespace() {
                chars.next();
            } else {
                break;
            }
        }
        if let Some((start, '"')) = chars.next() {
            if let Some(end_rel) = rest[start + 1..].find('"') {
                let value_start = after + start + 1;
                let value_end = value_start + end_rel;
                let mut out = String::with_capacity(text.len() + value.len());
                out.push_str(&text[..value_start]);
                out.push_str(value);
                out.push_str(&text[value_end..]);
                return (out, true);
            }
        }
    }
    let Some(close) = text.rfind('}') else {
        return (text.to_string(), false);
    };
    let line_start = text[..close]
        .rfind('\n')
        .map(|index| index + 1)
        .unwrap_or(0);
    let indent: String = text[line_start..close]
        .chars()
        .take_while(|ch| *ch == '\t' || *ch == ' ')
        .collect();
    let indent = if indent.is_empty() {
        "\t".to_string()
    } else {
        indent
    };
    let mut out = String::with_capacity(text.len() + key.len() + value.len() + 16);
    out.push_str(&text[..line_start]);
    out.push_str(&format!("{indent}\"{key}\"\t\t\"{value}\"\n"));
    out.push_str(&text[line_start..]);
    (out, false)
}

pub(crate) const REPAIR_NEEDS_MANIFEST: &str =
    "Repair only fixes Steam update flags after an install has started in Steam. It does not fetch depot keys.";

fn missing_manifest_error(mode: &Mode) -> String {
    if matches!(mode, Mode::Fix) {
        format!("No Steam appmanifest found. {REPAIR_NEEDS_MANIFEST}")
    } else {
        "no appmanifest for that app yet".into()
    }
}

pub fn patch_with_restart(appid: u64, mode: &Mode) -> Result<Value, String> {
    check_update_mode(appid, mode)?;
    if manifest_path(appid).is_none() {
        return Err(missing_manifest_error(mode));
    }
    with_steam_closed(|| patch(appid, mode, false))
}

/// Retire the override before Steam reloads the game. Keep the saved plan
/// and installed content intact, including any partially downloaded update.
pub fn use_steam_updates(appid: u64) -> Result<Value, String> {
    if manifest_path(appid).is_none() {
        return Err("Install the game in Steam before switching updates.".into());
    }
    with_steam_closed(|| {
        crate::state::with_current(|state| {
            if !state.apps.contains_key(&appid.to_string()) {
                return Err("Game is no longer in the library.".into());
            }
            let active = crate::vfsys::script_path(appid);
            let disabled = crate::vfsys::disabled_path(appid);
            disable_for_steam(&active, &disabled, || patch(appid, &Mode::Unblock, true))
        })
    })
}

fn disable_for_steam(
    active: &Path,
    disabled: &Path,
    unblock: impl FnOnce() -> Result<Value, String>,
) -> Result<Value, String> {
    if !active.is_file() || disabled.exists() {
        return Err("Expected one active ExxaTools override. Refresh the library.".into());
    }
    std::fs::rename(active, disabled)
        .map_err(|error| format!("Could not disable the override: {error}"))?;
    unblock().map_err(|error| match std::fs::rename(disabled, active) {
        Ok(()) => error,
        Err(restore) => format!("{error}. Could not restore the override: {restore}"),
    })
}

fn with_steam_closed(change: impl FnOnce() -> Result<Value, String>) -> Result<Value, String> {
    if steamctl::is_running() {
        let busy = running_apps();
        if !busy.is_empty() {
            let names: Vec<String> = busy
                .iter()
                .map(|app| {
                    app.get("name")
                        .and_then(Value::as_str)
                        .unwrap_or("?")
                        .to_string()
                })
                .collect();
            return Err(format!(
                "a game is running ({}): close it before restarting Steam",
                names.join(", ")
            ));
        }
        steamctl::shutdown(std::time::Duration::from_secs(45))?;
        match change() {
            Ok(mut result) => {
                steamctl::start(&[])?;
                result["restarted"] = json!(true);
                Ok(result)
            }
            Err(error) => {
                // A failed patch must not leave the person with no client.
                let _ = steamctl::start(&[]);
                Err(error)
            }
        }
    } else {
        change()
    }
}

fn check_update_mode(appid: u64, mode: &Mode) -> Result<(), String> {
    if !matches!(mode, Mode::Unblock) && crate::vfsys::disabled_path(appid).exists() {
        return Err("This game uses Steam updates. Check Downloads in Steam.".into());
    }
    Ok(())
}

pub fn patch(appid: u64, mode: &Mode, steam_check: bool) -> Result<Value, String> {
    check_update_mode(appid, mode)?;
    let Some(path) = manifest_path(appid) else {
        return Err(missing_manifest_error(mode));
    };
    let running = steamctl::is_running();
    if steam_check && running {
        return Err(
            "Steam is running and will overwrite the file: close Steam, patch, then start it"
                .into(),
        );
    }
    let original = std::fs::read_to_string(&path)
        .map_err(|error| format!("cannot read {}: {error}", path.display()))?;
    let before = read(appid)?;
    // An install that never wrote a byte is not a broken finished install:
    // marking it StateFlags=4 would hide the download forever. Drop the
    // manifest (keeping a backup) so Steam offers a fresh install instead.
    let empty_install = before
        .as_ref()
        .is_some_and(|data| data.size_on_disk.unwrap_or(0) <= 0 && data.depots.is_empty());
    if matches!(mode, Mode::Fix) && empty_install {
        let backup = path.with_extension("acf.exxatools.bak");
        if !backup.exists() {
            std::fs::copy(&path, &backup)
                .map_err(|error| format!("cannot back up {}: {error}", path.display()))?;
        }
        std::fs::remove_file(&path)
            .map_err(|error| format!("cannot remove {}: {error}", path.display()))?;
        return Ok(json!({
            "path": path.display().to_string(),
            "backup": backup.display().to_string(),
            "mode": mode.as_str(),
            "action": "removed-empty-manifest",
            "detail": "nothing was installed yet; Steam now offers a fresh download",
        }));
    }
    let mut text = original.clone();
    let mut changes = Vec::new();
    for (key, value) in mode.settings() {
        let (updated, replaced) = set_key(&text, key, value);
        text = updated;
        changes.push(json!({ "key": key, "value": value, "updated": replaced }));
    }
    if matches!(mode, Mode::Fix) {
        // A stuck scheduler entry survives a restart: UpdateResult keeps the
        // failure visible and ScheduledAutoUpdate keeps re-queueing it, so
        // Steam loops on "content still encrypted" forever. Repair clears
        // both; without this the Fix above would look applied and stall.
        let (updated, _) = set_key(&text, "UpdateResult", "0");
        text = updated;
        let (updated, _) = set_key(&text, "ScheduledAutoUpdate", "0");
        text = updated;
        changes.push(json!({ "key": "UpdateResult", "value": "0", "updated": true }));
    }
    if mode.matches_bytes() {
        if let Some(total) = before.as_ref().and_then(|data| data.bytes_to_download) {
            let (updated, replaced) = set_key(&text, "BytesDownloaded", &total.to_string());
            text = updated;
            changes.push(json!({ "key": "BytesDownloaded", "value": total.to_string(), "updated": replaced }));
        }
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|delta| delta.as_secs())
            .unwrap_or(0);
        let (updated, _) = set_key(&text, "LastUpdated", &now.to_string());
        text = updated;
    }

    let backup = path.with_extension("acf.exxatools.bak");
    if !backup.exists() {
        std::fs::copy(&path, &backup)
            .map_err(|error| format!("cannot back up {}: {error}", path.display()))?;
    }
    let temp = path.with_extension("acf.tmp");
    {
        use std::io::Write;
        let mut file = std::fs::File::create(&temp)
            .map_err(|error| format!("cannot create {}: {error}", temp.display()))?;
        file.write_all(text.as_bytes())
            .map_err(|error| format!("cannot write {}: {error}", temp.display()))?;
        // Rename is atomic, but only after the bytes reach the disk; otherwise a
        // power loss can leave an empty appmanifest where Steam expects a game.
        file.sync_all()
            .map_err(|error| format!("cannot flush {}: {error}", temp.display()))?;
    }
    std::fs::rename(&temp, &path)
        .map_err(|error| format!("cannot replace {}: {error}", path.display()))?;

    match vdf::parse(&text) {
        Ok(tree) if vdf::child(&tree, "appid").is_some() => {}
        Ok(_) => {
            let _ = std::fs::copy(&backup, &path);
            return Err("patched file lost its appid, restored the backup".into());
        }
        Err(error) => {
            let _ = std::fs::copy(&backup, &path);
            return Err(format!(
                "patched file failed validation, restored the backup: {error}"
            ));
        }
    }

    Ok(json!({
        "appid": appid,
        "path": path.display().to_string(),
        "mode": mode.as_str(),
        "backup": backup.display().to_string(),
        "changes": changes,
        "before": {
            "state_flags": before.as_ref().map(|data| data.state_flags),
            "auto_update": before.as_ref().and_then(|data| data.auto_update.clone()),
            "scheduled_auto_update": before.as_ref().and_then(|data| data.scheduled_auto_update.clone()),
        },
        "after": report(appid, None),
        "steam_running": running,
        "warning": if running { Value::Null } else { Value::String("start Steam again so the patched appmanifest is the one it loads".into()) },
    }))
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_a_partial_install_in_a_secondary_library() {
        let root = std::env::temp_dir().join(format!("exxa-libraries-{}", std::process::id()));
        let libraries = [root.join("first"), root.join("second")];
        std::fs::create_dir_all(&libraries[1]).unwrap();
        let path = libraries[1].join("appmanifest_620.acf");
        std::fs::write(&path, ACF).unwrap();
        assert_eq!(manifest_in(&libraries, 620).as_ref(), Some(&path));
        assert_eq!(manifest_in(&libraries, 621), None);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), ACF);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn steam_handoff_restores_the_override_on_failure() {
        let dir = std::env::temp_dir().join(format!("exxa-handoff-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let active = dir.join("active");
        let disabled = dir.join("disabled");
        std::fs::write(&active, "saved plan").unwrap();
        let error = disable_for_steam(&active, &disabled, || Err("write failed".into()));
        assert_eq!(error.unwrap_err(), "write failed");
        assert_eq!(std::fs::read_to_string(&active).unwrap(), "saved plan");
        assert!(!disabled.exists());
        disable_for_steam(&active, &disabled, || Ok(Value::Null)).unwrap();
        assert!(!active.exists());
        assert_eq!(std::fs::read_to_string(&disabled).unwrap(), "saved plan");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn repair_without_a_manifest_explains_its_prerequisite_and_scope() {
        let appid = u64::MAX;
        for result in [
            patch(appid, &Mode::Fix, true),
            patch_with_restart(appid, &Mode::Fix),
        ] {
            let error = result.unwrap_err();
            assert!(error.contains("after an install has started in Steam"));
            assert!(error.contains("does not fetch depot keys"));
        }
    }

    const ACF: &str = "\"AppState\"\n{\n\t\"appid\"\t\t\"620\"\n\t\"name\"\t\t\"Portal 2\"\n\t\"StateFlags\"\t\t\"1026\"\n\t\"BytesToDownload\"\t\t\"100\"\n\t\"BytesDownloaded\"\t\t\"40\"\n\t\"AutoUpdateBehavior\"\t\t\"0\"\n\t\"InstalledDepots\"\n\t{\n\t\t\"621\"\n\t\t{\n\t\t\t\"manifest\"\t\t\"111\"\n\t\t}\n\t}\n}\n";

    #[test]
    fn replaces_existing_values() {
        let (text, replaced) = set_key(ACF, "StateFlags", "4");
        assert!(replaced);
        assert!(text.contains("\"StateFlags\"\t\t\"4\""));
        assert!(!text.contains("\"1026\""));
    }

    #[test]
    fn inserts_missing_keys() {
        let (text, replaced) = set_key(ACF, "ScheduledAutoUpdate", "0");
        assert!(!replaced);
        assert!(text.contains("\"ScheduledAutoUpdate\"\t\t\"0\""));
        assert!(crate::vdf::parse(&text).is_ok());
    }

    #[test]
    fn reads_flags_and_depots() {
        let tree = crate::vdf::parse(ACF).unwrap();
        let state = &tree;
        let flags: u64 = crate::vdf::scalar(state, "StateFlags")
            .unwrap()
            .parse()
            .unwrap();
        assert_eq!(flags & 2, 2);
        assert_eq!(flags & 1024, 1024);
        let depots = crate::vdf::child(state, "InstalledDepots").unwrap();
        assert!(crate::vdf::child(depots, "621").is_some());
    }
}
