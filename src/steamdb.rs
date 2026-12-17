use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::process::CommandExt;
use std::path::{Component, Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::{cdp, http, paths, steamctl};

const REPOSITORY: &str = "SteamDatabase/BrowserExtension";
const COMMIT: &str = "715d1fec6bce79dd9ace0fdd3b95dce42a1a0875";
const VERSION: &str = "4.39";
const ARCHIVE_SHA256: &str = "4a27be6fd38787c68726407a97f975c0278ffaf4897d626f7d325c49b9501f19";
const ARCHIVE_URL: &str = "https://codeload.github.com/SteamDatabase/BrowserExtension/tar.gz/715d1fec6bce79dd9ace0fdd3b95dce42a1a0875";
const LOCAL_API_ORIGIN: &str = "http://127.0.0.1:47865";
const API_ORIGIN: &str = "chrome-extension://kdbmhfkmnlmbkgbabkdealhhbfhlmmon";
const API_USER_AGENT: &str = "https://github.com/SteamDatabase/BrowserExtension";

#[derive(Debug, Deserialize, Serialize)]
struct SourceMeta {
    commit: String,
    archive_sha256: String,
}

pub fn extension_dir() -> PathBuf {
    paths::data_home().join("exxatools/extensions/steamdb")
}

fn cache_dir() -> PathBuf {
    paths::cache_home().join("exxatools/extensions")
}

fn manifest(dir: &Path) -> Result<Value, String> {
    let text = std::fs::read_to_string(dir.join("manifest.json"))
        .map_err(|error| format!("cannot read SteamDB manifest: {error}"))?;
    serde_json::from_str(&text).map_err(|error| format!("invalid SteamDB manifest: {error}"))
}

fn source_matches(dir: &Path) -> bool {
    let Ok(meta) = std::fs::read_to_string(dir.join(".exxa-source.json")) else {
        return false;
    };
    let Ok(meta) = serde_json::from_str::<SourceMeta>(&meta) else {
        return false;
    };
    if meta.commit != COMMIT || meta.archive_sha256 != ARCHIVE_SHA256 {
        return false;
    }
    manifest(dir).is_ok_and(|value| {
        value.get("name").and_then(Value::as_str) == Some("SteamDB")
            && value.get("version").and_then(Value::as_str) == Some(VERSION)
            && value
                .pointer("/background/service_worker")
                .and_then(Value::as_str)
                == Some("scripts/background.js")
            && value
                .get("host_permissions")
                .and_then(Value::as_array)
                .is_some_and(|items| items.iter().any(|item| item == "http://127.0.0.1:47865/*"))
    }) && dir.join("LICENSE").is_file()
        && std::fs::read_to_string(dir.join("scripts/background.js")).is_ok_and(|text| {
            text.contains("/api/steamdb/app?")
                && text.contains("/api/steamdb/price?")
                && text.contains("/api/steamdb/achievements?")
        })
}

fn source_status(dir: &Path) -> Value {
    let manifest = manifest(dir).ok();
    json!({
        "path": dir.display().to_string(),
        "present": dir.is_dir(),
        "ready": source_matches(dir),
        "version": manifest.as_ref().and_then(|value| value.get("version")).cloned().unwrap_or(Value::Null),
        "commit": COMMIT,
        "repository": REPOSITORY,
        "archive_sha256": ARCHIVE_SHA256,
    })
}

fn chromium_manifest(text: &str) -> Result<String, String> {
    let mut value: Value = serde_json::from_str(text).map_err(|error| error.to_string())?;
    if value.get("manifest_version").and_then(Value::as_u64) != Some(3)
        || value.get("name").and_then(Value::as_str) != Some("SteamDB")
        || value.get("version").and_then(Value::as_str) != Some(VERSION)
    {
        return Err("the downloaded archive is not the pinned SteamDB MV3 release".into());
    }
    let object = value
        .as_object_mut()
        .ok_or("SteamDB manifest is not an object")?;
    object.remove("$schema");
    object.remove("browser_specific_settings");
    let background = object
        .get_mut("background")
        .and_then(Value::as_object_mut)
        .ok_or("SteamDB manifest has no background section")?;
    background.remove("scripts");
    if background.get("service_worker").and_then(Value::as_str) != Some("scripts/background.js") {
        return Err("SteamDB manifest has no Chromium service worker".into());
    }
    let hosts = object
        .get_mut("host_permissions")
        .and_then(Value::as_array_mut)
        .ok_or("SteamDB manifest has no host permissions")?;
    if !hosts.iter().any(|item| item == "http://127.0.0.1:47865/*") {
        hosts.push(json!("http://127.0.0.1:47865/*"));
    }
    serde_json::to_string_pretty(&value).map_err(|error| error.to_string())
}

fn background_source(text: &str) -> Result<String, String> {
    let replacements = [
        ("ExtensionApp", "app"),
        ("ExtensionAppPrice", "price"),
        ("ExtensionGetAchievements", "achievements"),
    ];
    let mut updated = text.to_string();
    for (remote, local) in replacements {
        let remote = format!("https://extension.steamdb.info/api/{remote}/?${{params.toString()}}");
        if updated.matches(&remote).count() != 1 {
            return Err(format!(
                "SteamDB background endpoint {remote} was not found exactly once"
            ));
        }
        updated = updated.replace(
            &remote,
            &format!("{LOCAL_API_ORIGIN}/api/steamdb/{local}?${{params.toString()}}"),
        );
    }
    Ok(updated)
}

#[derive(Clone, Copy)]
enum ApiKind {
    App,
    Price,
    Achievements,
}

fn api_url(kind: ApiKind, appid: u64, currency: &str) -> Result<String, String> {
    if appid == 0 {
        return Err("appid must be a positive integer".into());
    }
    let (endpoint, query) = match kind {
        ApiKind::App => ("ExtensionApp", format!("appid={appid}")),
        ApiKind::Price => {
            if currency.len() != 3 || !currency.bytes().all(|byte| byte.is_ascii_alphabetic()) {
                return Err("currency must be a three-letter code".into());
            }
            (
                "ExtensionAppPrice",
                format!("appid={appid}&currency={}", currency.to_ascii_uppercase()),
            )
        }
        ApiKind::Achievements => ("ExtensionGetAchievements", format!("appid={appid}")),
    };
    Ok(format!(
        "https://extension.steamdb.info/api/{endpoint}/?{query}"
    ))
}

fn fetch_api(kind: ApiKind, appid: u64, currency: &str) -> Result<Value, String> {
    let url = api_url(kind, appid, currency)?;
    let body = http::get_with_headers(
        &url,
        &[
            ("Accept", "application/json"),
            ("X-Requested-With", "SteamDB"),
            ("User-Agent", API_USER_AGENT),
            ("Origin", API_ORIGIN),
            ("Sec-Fetch-Dest", "empty"),
            ("Sec-Fetch-Mode", "cors"),
            ("Sec-Fetch-Site", "cross-site"),
        ],
    )
    .map_err(|error| format!("SteamDB API request failed: {error}"))?;
    let value: Value = serde_json::from_slice(&body)
        .map_err(|error| format!("SteamDB API returned invalid JSON: {error}"))?;
    if value.get("success").and_then(Value::as_bool) != Some(true)
        || value.get("data").is_none_or(Value::is_null)
    {
        return Err(format!("SteamDB API rejected the request: {value}"));
    }
    Ok(value)
}

pub fn app_stats(appid: u64) -> Result<Value, String> {
    fetch_api(ApiKind::App, appid, "usd")
}

pub fn app_price(appid: u64, currency: &str) -> Result<Value, String> {
    fetch_api(ApiKind::Price, appid, currency)
}

pub fn achievement_groups(appid: u64) -> Result<Value, String> {
    fetch_api(ApiKind::Achievements, appid, "usd")
}

fn archive() -> Result<PathBuf, String> {
    let path = cache_dir().join(format!("steamdb-{COMMIT}.tar.gz"));
    if http::sha256_file(&path).is_ok_and(|hash| hash.eq_ignore_ascii_case(ARCHIVE_SHA256)) {
        return Ok(path);
    }
    if std::env::var("EXXATOOLS_OFFLINE").is_ok_and(|value| !value.trim().is_empty()) {
        return Err(format!(
            "offline mode: no verified SteamDB archive at {}",
            path.display()
        ));
    }
    let (hash, _) = http::download(ARCHIVE_URL, &path)
        .map_err(|error| format!("SteamDB download failed: {error}"))?;
    if !hash.eq_ignore_ascii_case(ARCHIVE_SHA256) {
        return Err(format!(
            "SteamDB archive SHA-256 mismatch: expected {ARCHIVE_SHA256}, got {hash}"
        ));
    }
    Ok(path)
}

fn safe_archive_path(path: &Path, directory: bool) -> bool {
    !path.is_absolute()
        && (path.components().count() >= 2 || directory)
        && path
            .components()
            .all(|part| matches!(part, Component::Normal(_)))
}

fn unpack_archive(archive: &Path) -> Result<PathBuf, String> {
    let staging = cache_dir().join(format!("steamdb-staging-{}", std::process::id()));
    if staging.exists() {
        std::fs::remove_dir_all(&staging).map_err(|error| error.to_string())?;
    }
    std::fs::create_dir_all(&staging).map_err(|error| error.to_string())?;
    let result = (|| {
        let file = File::open(archive).map_err(|error| error.to_string())?;
        let decoder = flate2::read::GzDecoder::new(file);
        let mut tar = tar::Archive::new(decoder);
        tar.set_preserve_permissions(false);
        for entry in tar.entries().map_err(|error| error.to_string())? {
            let mut entry = entry.map_err(|error| error.to_string())?;
            let kind = entry.header().entry_type();
            if kind.is_pax_global_extensions()
                || kind.is_pax_local_extensions()
                || kind.is_gnu_longname()
                || kind.is_gnu_longlink()
            {
                continue;
            }
            let path = entry
                .path()
                .map_err(|error| error.to_string())?
                .to_path_buf();
            if !kind.is_file() && !kind.is_dir() {
                return Err(format!(
                    "SteamDB archive contains a non-regular entry {kind:?}: {}",
                    path.display()
                ));
            }
            if !safe_archive_path(&path, kind.is_dir()) {
                return Err(format!("unsafe SteamDB archive member: {}", path.display()));
            }
            entry
                .unpack_in(&staging)
                .map_err(|error| error.to_string())?;
        }
        let mut roots: Vec<PathBuf> = std::fs::read_dir(&staging)
            .map_err(|error| error.to_string())?
            .filter_map(|entry| entry.ok())
            .map(|entry| entry.path())
            .filter(|path| path.is_dir())
            .collect();
        if roots.len() != 1 {
            return Err("SteamDB archive must have one root directory".into());
        }
        let source = roots.remove(0);
        let normalized = chromium_manifest(
            &std::fs::read_to_string(source.join("manifest.json"))
                .map_err(|error| error.to_string())?,
        )?;
        std::fs::write(source.join("manifest.json"), normalized)
            .map_err(|error| error.to_string())?;
        let background = background_source(
            &std::fs::read_to_string(source.join("scripts/background.js"))
                .map_err(|error| error.to_string())?,
        )?;
        std::fs::write(source.join("scripts/background.js"), background)
            .map_err(|error| error.to_string())?;
        let meta = SourceMeta {
            commit: COMMIT.into(),
            archive_sha256: ARCHIVE_SHA256.into(),
        };
        let bytes = serde_json::to_vec_pretty(&meta).map_err(|error| error.to_string())?;
        std::fs::write(source.join(".exxa-source.json"), bytes)
            .map_err(|error| error.to_string())?;
        if !source_matches(&source) {
            return Err("extracted SteamDB source failed validation".into());
        }
        Ok(source)
    })();
    match result {
        Ok(source) => {
            let target = extension_dir();
            let parent = target.parent().ok_or("SteamDB target has no parent")?;
            std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
            let backup = if target.exists() {
                let stamp = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|value| value.as_secs())
                    .unwrap_or(0);
                let backup = parent.join(format!("steamdb-backup-{stamp}"));
                std::fs::rename(&target, &backup).map_err(|error| error.to_string())?;
                Some(backup)
            } else {
                None
            };
            if let Err(error) = std::fs::rename(&source, &target) {
                if let Some(backup) = backup {
                    let _ = std::fs::rename(backup, &target);
                }
                return Err(format!("cannot install SteamDB source: {error}"));
            }
            let _ = std::fs::remove_dir_all(&staging);
            Ok(target)
        }
        Err(error) => {
            let _ = std::fs::remove_dir_all(&staging);
            Err(error)
        }
    }
}

pub fn prepare() -> Result<PathBuf, String> {
    let target = extension_dir();
    if source_matches(&target) {
        return Ok(target);
    }
    unpack_archive(&archive()?)
}

pub fn prepare_report() -> Result<Value, String> {
    prepare().map(|path| source_status(&path))
}

fn profile_entry(htmlcache: &Path, source: &Path) -> Option<Value> {
    let text = std::fs::read_to_string(htmlcache.join("Default/Preferences")).ok()?;
    let preferences: Value = serde_json::from_str(&text).ok()?;
    preferences
        .pointer("/extensions/settings")?
        .as_object()?
        .iter()
        .find(|(_, entry)| {
            entry.get("path").and_then(Value::as_str).map(Path::new) == Some(source)
                && entry.get("location").and_then(Value::as_u64) == Some(4)
                && entry.get("state").and_then(Value::as_u64) == Some(1)
        })
        .map(|(id, entry)| {
            let mut value = entry.clone();
            value["id"] = json!(id);
            value
        })
}

fn htmlcache() -> Result<PathBuf, String> {
    let root = steamctl::root().ok_or("Steam directory not found")?;
    let path = root.join("config/htmlcache");
    if !path.is_dir() {
        return Err(format!("Steam CEF profile not found at {}", path.display()));
    }
    Ok(path)
}

fn live_extensions_at(ws: &str, source: &Path) -> Result<Vec<Value>, String> {
    let created = cdp::command(
        ws,
        "Target.createTarget",
        json!({ "url": "chrome://extensions", "background": true }),
        None,
        Duration::from_secs(5),
    )?;
    let target_id = created
        .get("targetId")
        .and_then(Value::as_str)
        .ok_or("CDP did not return an extensions target")?
        .to_string();
    let result = (|| {
        let attached = cdp::command(
            ws,
            "Target.attachToTarget",
            json!({ "targetId": target_id, "flatten": true }),
            None,
            Duration::from_secs(5),
        )?;
        let session = attached
            .get("sessionId")
            .and_then(Value::as_str)
            .ok_or("CDP did not return an extensions session")?;
        let source_text = serde_json::to_string(&source.display().to_string())
            .map_err(|error| error.to_string())?;
        let expression = format!(
            r#"(async () => {{
              if (!globalThis.chrome?.developerPrivate?.getExtensionsInfo) return null;
              const managedPath = {source_text};
              return (await chrome.developerPrivate.getExtensionsInfo())
                .filter(item => item.name === "SteamDB" || item.path === managedPath)
                .map(({{id, name, version, location, state, path}}) => ({{id, name, version, location, state, path}}));
            }})()"#
        );
        let mut last_error = "Steam extension API is not ready".to_string();
        for _ in 0..15 {
            match cdp::command(
                ws,
                "Runtime.evaluate",
                json!({ "expression": expression, "awaitPromise": true, "returnByValue": true }),
                Some(session),
                Duration::from_secs(5),
            ) {
                Ok(result) => {
                    if let Some(details) = result.get("exceptionDetails") {
                        last_error = details.to_string();
                    } else {
                        let value = result
                            .pointer("/result/value")
                            .cloned()
                            .unwrap_or(Value::Null);
                        if let Some(items) = value.as_array() {
                            return Ok(items.clone());
                        }
                        last_error = "Steam extension API is still loading".into();
                    }
                }
                Err(error) => last_error = error,
            }
            std::thread::sleep(Duration::from_millis(200));
        }
        Err(last_error)
    })();
    let _ = cdp::command(
        ws,
        "Target.closeTarget",
        json!({ "targetId": target_id }),
        None,
        Duration::from_secs(3),
    );
    result
}

fn live_extensions(source: &Path) -> Result<Vec<Value>, String> {
    let ws = cdp::browser_websocket(crate::steamui::DEBUG_PORT)
        .ok_or("Steam CDP browser endpoint is unavailable")?;
    live_extensions_at(&ws, source)
}

fn live_installed(source: &Path) -> bool {
    live_extensions(source).is_ok_and(|items| {
        items.iter().any(|item| {
            item.get("name").and_then(Value::as_str) == Some("SteamDB")
                && item.get("path").and_then(Value::as_str).map(Path::new) == Some(source)
                && item.get("state").and_then(Value::as_str) == Some("ENABLED")
        })
    })
}

pub fn status() -> Value {
    let source = extension_dir();
    let cache = htmlcache().ok();
    let profile = cache.as_ref().and_then(|path| profile_entry(path, &source));
    let live = if steamctl::is_running() && crate::steamui::debug_ready() {
        Some(live_extensions(&source).map_err(|error| error.to_string()))
    } else {
        None
    };
    json!({
        "source": source_status(&source),
        "htmlcache": cache.as_ref().map(|path| path.display().to_string()),
        "profile_installed": profile.is_some(),
        "profile": profile,
        "live": live,
        "steam_running": steamctl::is_running(),
    })
}

fn helper_binary() -> Result<PathBuf, String> {
    let root = steamctl::root().ok_or("Steam directory not found")?;
    [
        root.join("steamrt64/steamwebhelper"),
        root.join("ubuntu12_64/steamwebhelper"),
        root.join("steamwebhelper"),
    ]
    .into_iter()
    .find(|path| path.is_file())
    .ok_or_else(|| "steamwebhelper was not found in the Steam installation".into())
}

fn collect_libraries(root: &Path, depth: usize, out: &mut Vec<PathBuf>) {
    if depth == 0 {
        return;
    }
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if kind.is_symlink() {
            continue;
        }
        let path = entry.path();
        if kind.is_dir() {
            if entry.file_name() == "var" {
                continue;
            }
            collect_libraries(&path, depth - 1, out);
        } else if kind.is_file()
            && entry
                .file_name()
                .to_str()
                .is_some_and(|name| name.starts_with("libibus-1.0.so.5."))
        {
            out.push(path);
        }
    }
}

fn runtime_shim(helper: &Path) -> Result<Option<PathBuf>, String> {
    let Some(parent) = helper.parent() else {
        return Ok(None);
    };
    let runtime = parent.join("pv-runtime/steam-runtime-steamrt");
    let mut libraries = Vec::new();
    collect_libraries(&runtime, 8, &mut libraries);
    let Some(library) = libraries.into_iter().max() else {
        return Ok(None);
    };
    let dir = cache_dir().join("steamdb-runtime");
    std::fs::create_dir_all(&dir).map_err(|error| error.to_string())?;
    let link = dir.join("libibus-1.0.so.5");
    if std::fs::symlink_metadata(&link).is_ok() {
        std::fs::remove_file(&link).map_err(|error| error.to_string())?;
    }
    std::os::unix::fs::symlink(library, &link).map_err(|error| error.to_string())?;
    Ok(Some(dir))
}

fn pipe() -> Result<(OwnedFd, OwnedFd), String> {
    let mut fds = [-1; 2];
    if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) } != 0 {
        return Err(format!(
            "cannot create CDP pipe: {}",
            std::io::Error::last_os_error()
        ));
    }
    Ok(unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) })
}

fn high_fd(fd: OwnedFd) -> Result<OwnedFd, String> {
    let duplicated = unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 5) };
    if duplicated < 0 {
        return Err(format!(
            "cannot duplicate CDP descriptor: {}",
            std::io::Error::last_os_error()
        ));
    }
    Ok(unsafe { OwnedFd::from_raw_fd(duplicated) })
}

struct PipeCdp {
    reader: File,
    writer: File,
    buffer: Vec<u8>,
    next_id: i64,
}

impl PipeCdp {
    fn new(reader: OwnedFd, writer: OwnedFd) -> Result<Self, String> {
        let flags = unsafe { libc::fcntl(reader.as_raw_fd(), libc::F_GETFL) };
        if flags < 0
            || unsafe { libc::fcntl(reader.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK) }
                < 0
        {
            return Err(format!(
                "cannot configure CDP pipe: {}",
                std::io::Error::last_os_error()
            ));
        }
        Ok(Self {
            reader: File::from(reader),
            writer: File::from(writer),
            buffer: Vec::new(),
            next_id: 0,
        })
    }

    fn call(&mut self, method: &str, params: Value, timeout: Duration) -> Result<Value, String> {
        self.next_id += 1;
        let id = self.next_id;
        let request = json!({ "id": id, "method": method, "params": params });
        self.writer
            .write_all(request.to_string().as_bytes())
            .and_then(|_| self.writer.write_all(b"\0"))
            .map_err(|error| format!("cannot write to Steam CDP pipe: {error}"))?;
        let deadline = Instant::now() + timeout;
        loop {
            if Instant::now() >= deadline {
                return Err(format!("timed out waiting for {method}"));
            }
            let mut chunk = [0u8; 65536];
            match self.reader.read(&mut chunk) {
                Ok(0) => return Err(format!("Steam CDP pipe closed while waiting for {method}")),
                Ok(size) => {
                    self.buffer.extend_from_slice(&chunk[..size]);
                    if self.buffer.len() > 16 * 1024 * 1024 {
                        return Err("Steam CDP response exceeds 16 MiB".into());
                    }
                    while let Some(end) = self.buffer.iter().position(|byte| *byte == 0) {
                        let raw: Vec<u8> = self.buffer.drain(..=end).collect();
                        let message: Value = serde_json::from_slice(&raw[..raw.len() - 1])
                            .map_err(|error| format!("invalid Steam CDP response: {error}"))?;
                        if message.get("id").and_then(Value::as_i64) != Some(id) {
                            continue;
                        }
                        if let Some(error) = message.get("error") {
                            return Err(format!("{method}: {error}"));
                        }
                        return Ok(message.get("result").cloned().unwrap_or_else(|| json!({})));
                    }
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(20));
                }
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
                Err(error) => return Err(format!("cannot read Steam CDP pipe: {error}")),
            }
        }
    }
}

struct ChildGuard(Child);

impl ChildGuard {
    fn stop(&mut self) {
        if self.0.try_wait().ok().flatten().is_some() {
            return;
        }
        unsafe {
            libc::kill(self.0.id() as i32, libc::SIGTERM);
        }
        for _ in 0..50 {
            if self.0.try_wait().ok().flatten().is_some() {
                return;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        self.stop();
    }
}

fn bootstrap(source: &Path, htmlcache: &Path) -> Result<Value, String> {
    if !steamctl::wait_for_steam_stop(Duration::from_secs(5)) {
        return Err("close Steam and its webhelpers before installing SteamDB".into());
    }
    let source = source
        .canonicalize()
        .map_err(|error| format!("cannot resolve SteamDB source: {error}"))?;
    let helper = helper_binary()?;
    let helper_dir = helper
        .parent()
        .ok_or("steamwebhelper has no parent directory")?;
    let host = ChildGuard(
        Command::new("sleep")
            .arg("120")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|error| format!("cannot start temporary SteamDB host: {error}"))?,
    );
    let (browser_read, parent_write) = pipe()?;
    let (parent_read, browser_write) = pipe()?;
    let browser_read = high_fd(browser_read)?;
    let parent_write = high_fd(parent_write)?;
    let parent_read = high_fd(parent_read)?;
    let browser_write = high_fd(browser_write)?;
    let read_fd = browser_read.as_raw_fd();
    let write_fd = browser_write.as_raw_fd();
    let mut cdp = PipeCdp::new(parent_read, parent_write)?;
    let log_path = cache_dir().join("steamdb-bootstrap.log");
    if let Some(parent) = log_path.parent() {
        std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
    }
    let log = OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .open(&log_path)
        .map_err(|error| format!("cannot open SteamDB bootstrap log: {error}"))?;
    let mut command = Command::new(&helper);
    command
        .current_dir(helper_dir)
        .arg("-nocrashdialog")
        .arg(format!("-cachedir={}", htmlcache.display()))
        .arg(format!("-steampid={}", host.0.id()))
        .arg("--enable-chrome-runtime")
        .arg("--enable-unsafe-extension-debugging")
        .arg("--remote-debugging-pipe")
        .arg("--no-first-run")
        .arg("--disable-session-crashed-bubble")
        .stdin(Stdio::null())
        .stdout(log.try_clone().map_err(|error| error.to_string())?)
        .stderr(log)
        .env_remove("LD_AUDIT")
        .env_remove("LD_PRELOAD")
        .env_remove("VAPOR_FORGE_TRUST_PATTERNS");
    let mut library_paths = Vec::new();
    if let Some(shim) = runtime_shim(&helper)? {
        library_paths.push(shim);
    }
    library_paths.push(helper_dir.to_path_buf());
    if let Some(existing) = std::env::var_os("LD_LIBRARY_PATH") {
        library_paths.extend(std::env::split_paths(&existing));
    }
    let joined = std::env::join_paths(library_paths).map_err(|error| error.to_string())?;
    command.env("LD_LIBRARY_PATH", joined);
    steamctl::apply_session_env(&mut command);
    unsafe {
        command.pre_exec(move || {
            if libc::dup2(read_fd, 3) < 0 {
                return Err(std::io::Error::last_os_error());
            }
            if libc::dup2(write_fd, 4) < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut helper_child = ChildGuard(command.spawn().map_err(|error| {
        format!(
            "cannot start temporary steamwebhelper: {error}; see {}",
            log_path.display()
        )
    })?);
    drop(browser_read);
    drop(browser_write);
    let result = (|| {
        cdp.call("Browser.getVersion", json!({}), Duration::from_secs(30))?;
        let loaded = cdp.call(
            "Extensions.loadUnpacked",
            json!({ "path": source.display().to_string() }),
            Duration::from_secs(45),
        )?;
        let id = loaded.get("id").and_then(Value::as_str).unwrap_or("");
        if id.len() != 32 || !id.bytes().all(|byte| (b'a'..=b'p').contains(&byte)) {
            return Err(format!(
                "Steam returned an invalid SteamDB extension id: {id:?}"
            ));
        }
        let _ = cdp.call("Browser.close", json!({}), Duration::from_secs(1));
        Ok(json!({
            "id": id,
            "version": VERSION,
            "path": source.display().to_string(),
            "log": log_path.display().to_string(),
        }))
    })();
    helper_child.stop();
    let mut installed = result?;
    let deadline = Instant::now() + Duration::from_secs(5);
    while profile_entry(htmlcache, &source).is_none() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(100));
    }
    if profile_entry(htmlcache, &source).is_none() {
        return Err(
            "SteamDB loaded but its persistent UNPACKED profile entry was not saved".into(),
        );
    }
    installed["profile_installed"] = json!(true);
    Ok(installed)
}

pub fn install() -> Result<Value, String> {
    let source = prepare()?;
    let htmlcache = htmlcache()?;
    let was_running = steamctl::is_running();
    if was_running && live_installed(&source) {
        return Ok(json!({
            "installed": true,
            "already_loaded": true,
            "restarted": false,
            "source": source_status(&source),
            "live": live_extensions(&source).unwrap_or_default(),
        }));
    }
    if !was_running && profile_entry(&htmlcache, &source).is_some() {
        return Ok(json!({
            "installed": true,
            "already_installed": true,
            "restarted": false,
            "source": source_status(&source),
        }));
    }
    if was_running && steamctl::game_running() {
        return Err("close the running Steam game before installing SteamDB".into());
    }
    if was_running && !steamctl::shutdown(Duration::from_secs(45))? {
        return Err("Steam did not shut down in time; SteamDB was not changed".into());
    }
    let installed = bootstrap(&source, &htmlcache);
    let restarted = if was_running {
        Some(steamctl::start(&[])?)
    } else {
        None
    };
    let installed = installed?;
    Ok(json!({
        "installed": true,
        "already_loaded": false,
        "restarted": was_running,
        "restart": restarted,
        "extension": installed,
    }))
}

#[cfg(test)]
mod tests {
    use super::{
        api_url, background_source, chromium_manifest, profile_entry, safe_archive_path, ApiKind,
    };
    use serde_json::json;
    use std::path::Path;

    #[test]
    fn archive_paths_allow_the_root_directory_but_not_a_root_file_or_traversal() {
        assert!(safe_archive_path(
            Path::new("BrowserExtension-commit"),
            true
        ));
        assert!(!safe_archive_path(
            Path::new("BrowserExtension-commit"),
            false
        ));
        assert!(safe_archive_path(
            Path::new("BrowserExtension-commit/manifest.json"),
            false
        ));
        assert!(!safe_archive_path(Path::new("/etc/passwd"), false));
        assert!(!safe_archive_path(
            Path::new("BrowserExtension-commit/../escape"),
            false
        ));
    }

    #[test]
    fn chromium_manifest_keeps_only_the_chromium_background() {
        let raw = r#"{
            "$schema": "schema",
            "manifest_version": 3,
            "name": "SteamDB",
            "version": "4.39",
            "background": {"scripts": ["scripts/background.js"], "service_worker": "scripts/background.js"},
            "browser_specific_settings": {"gecko": {"id": "firefox-extension@steamdb.info"}},
            "permissions": ["storage"],
            "host_permissions": ["https://steamdb.info/*"]
        }"#;
        let value: serde_json::Value =
            serde_json::from_str(&chromium_manifest(raw).unwrap()).unwrap();
        assert_eq!(
            value["background"]["service_worker"],
            "scripts/background.js"
        );
        assert!(value["background"].get("scripts").is_none());
        assert!(value.get("browser_specific_settings").is_none());
        assert!(value.get("$schema").is_none());
        assert!(value["host_permissions"]
            .as_array()
            .unwrap()
            .contains(&json!("http://127.0.0.1:47865/*")));
    }

    #[test]
    fn background_endpoints_move_to_the_loopback_backend() {
        let input = r#"
            https://extension.steamdb.info/api/ExtensionApp/?${params.toString()}
            https://extension.steamdb.info/api/ExtensionAppPrice/?${params.toString()}
            https://extension.steamdb.info/api/ExtensionGetAchievements/?${params.toString()}
        "#;
        let updated = background_source(input).unwrap();
        assert!(updated.contains("http://127.0.0.1:47865/api/steamdb/app?${params.toString()}"));
        assert!(updated.contains("http://127.0.0.1:47865/api/steamdb/price?${params.toString()}"));
        assert!(updated
            .contains("http://127.0.0.1:47865/api/steamdb/achievements?${params.toString()}"));
        assert!(!updated.contains("https://extension.steamdb.info/api/"));
        assert!(background_source("https://extension.steamdb.info/api/ExtensionApp/").is_err());
    }

    #[test]
    fn api_urls_validate_ids_and_currency() {
        assert_eq!(
            api_url(ApiKind::App, 3450310, "usd").unwrap(),
            "https://extension.steamdb.info/api/ExtensionApp/?appid=3450310"
        );
        assert_eq!(
            api_url(ApiKind::Price, 730, "usd").unwrap(),
            "https://extension.steamdb.info/api/ExtensionAppPrice/?appid=730&currency=USD"
        );
        assert!(api_url(ApiKind::App, 0, "usd").is_err());
        assert!(api_url(ApiKind::Price, 730, "us").is_err());
        assert!(api_url(ApiKind::Price, 730, "u$d").is_err());
    }

    #[test]
    fn chromium_manifest_rejects_another_release() {
        let raw = r#"{"manifest_version":3,"name":"SteamDB","version":"0.0","background":{"service_worker":"scripts/background.js"}}"#;
        assert!(chromium_manifest(raw).is_err());
    }

    #[test]
    fn profile_entry_requires_enabled_unpacked_source_at_the_managed_path() {
        let root =
            std::env::temp_dir().join(format!("exxa-steamdb-profile-{}", std::process::id()));
        let source = root.join("source");
        let default = root.join("Default");
        std::fs::create_dir_all(&default).unwrap();
        let settings = json!({
            "right": {"path": source.display().to_string(), "location": 4, "state": 1},
            "disabled": {"path": source.display().to_string(), "location": 4, "state": 0},
            "command_line": {"path": source.display().to_string(), "location": 8, "state": 1},
            "other": {"path": "/tmp/other", "location": 4, "state": 1}
        });
        std::fs::write(
            default.join("Preferences"),
            json!({"extensions": {"settings": settings}}).to_string(),
        )
        .unwrap();
        let entry = profile_entry(&root, &source).unwrap();
        assert_eq!(entry["id"], "right");
        assert!(profile_entry(&root, Path::new("/tmp/missing")).is_none());
        let _ = std::fs::remove_dir_all(root);
    }
}
