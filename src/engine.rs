//! Vapor Forge engine lifecycle: detect, install, update, uninstall, validate.
//!
//! Vapor Forge is the piece that actually hooks the Steam client: it makes
//! Steam accept a licence it does not own, serve pinned manifests, and decrypt
//! depots. Without it a plan is a file nobody reads, so this module owns the
//! whole "does the engine run" question.

use std::collections::BTreeMap;
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::http;
use crate::paths;
use crate::steamctl;

pub const REPO: &str = "Hintay/vapor-forge";
pub const ARCHES: &[&str] = &["i686", "x86_64"];
pub const LIBS: &[&str] = &["libvapor_forge.so", "libvapor_forge_proton_inject.so"];
pub const LOG_TAG: &str = "[vapor-forge]";
pub const NOISE_TAG: &str = "feat: sharing unlocked app_id=";
const UPSTREAM_TAG: &str = "v0.3.0-beta.1-main-fb33a748";
const UPSTREAM_COMMIT: &str = "fb33a748f4695e44f24697a3ca0cc3b3233e2108";
const MANAGED_REPO: &str = "BetterCrusader1/ExxaTools";
const MANAGED_ASSET: &str = "vapor-forge-v0.3.0-beta.1-main-fb33a748-exxa-linux.tar.gz";
const META_VERSION: u32 = 2;

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
enum Variant {
    Patched,
    Stock,
}

#[derive(Debug, Default, Deserialize, Serialize)]
#[serde(default)]
struct EngineMeta {
    schema_version: u32,
    variant: Option<Variant>,
    tag: Option<String>,
    upstream_tag: Option<String>,
    upstream_commit: Option<String>,
    patch_set_sha256: Option<String>,
    library_sha256: BTreeMap<String, String>,
    url: Option<String>,
    asset: Option<String>,
    #[serde(alias = "sha256")]
    archive_sha256: Option<String>,
    size: Option<u64>,
    installed_at: Option<String>,
    release_dir: Option<PathBuf>,
}

pub fn patch_set_sha256() -> String {
    format!(
        "{:x}",
        Sha256::digest(include_bytes!(
            "assets/v0.3.0-beta.1-family-lock-logout.patch"
        ))
    )
}

fn library_paths() -> impl Iterator<Item = String> {
    ARCHES
        .iter()
        .flat_map(|arch| LIBS.iter().map(move |name| format!("{arch}/{name}")))
}

fn library_hashes(data: &Path) -> Result<BTreeMap<String, String>, String> {
    library_paths()
        .map(|name| {
            let path = data.join(&name);
            if !path.is_file() {
                return Err(format!("missing engine library {}", path.display()));
            }
            let hash = http::sha256_file(&path)
                .map_err(|error| format!("cannot hash {}: {error}", path.display()))?;
            Ok((name, hash))
        })
        .collect()
}

impl EngineMeta {
    fn patched(&self, data: &Path, required_patch: &str) -> bool {
        self.schema_version == META_VERSION
            && self.variant == Some(Variant::Patched)
            && self.upstream_tag.as_deref() == Some(UPSTREAM_TAG)
            && self.upstream_commit.as_deref() == Some(UPSTREAM_COMMIT)
            && self.patch_set_sha256.as_deref() == Some(required_patch)
            && library_hashes(data).is_ok_and(|hashes| hashes == self.library_sha256)
    }
}

fn linux_asset(release: &Value) -> Option<Value> {
    let assets = release.get("assets")?.as_array()?;
    let mut best: Option<Value> = None;
    for asset in assets {
        let name = asset.get("name").and_then(Value::as_str).unwrap_or("");
        if !name.ends_with(".tar.gz") || !name.contains("linux") {
            continue;
        }
        if name.contains("x86_64") || name.contains("amd64") {
            return Some(asset.clone());
        }
        if best.is_none() {
            best = Some(asset.clone());
        }
    }
    best
}

pub fn releases(limit: usize) -> Result<Vec<Value>, String> {
    let url = format!(
        "https://api.github.com/repos/{REPO}/releases?per_page={}",
        limit.clamp(1, 20)
    );
    let payload = http::get_json(&url)
        .map_err(|error| format!("cannot reach the GitHub release API: {error}"))?;
    let mut out = Vec::new();
    for release in payload.as_array().cloned().unwrap_or_default() {
        let Some(asset) = linux_asset(&release) else {
            continue;
        };
        out.push(json!({
            "tag": release.get("tag_name").cloned().unwrap_or(Value::Null),
            "name": release.get("name").cloned().unwrap_or(Value::Null),
            "published": release.get("published_at").cloned().unwrap_or(Value::Null),
            "notes_url": release.get("html_url").cloned().unwrap_or(Value::Null),
            "asset": asset.get("name").cloned().unwrap_or(Value::Null),
            "size": asset.get("size").cloned().unwrap_or(Value::Null),
            "url": asset.get("browser_download_url").cloned().unwrap_or(Value::Null),
        }));
    }
    Ok(out)
}

fn meta() -> EngineMeta {
    let path = paths::engine_meta();
    if !path.is_file() {
        let legacy = path.with_file_name("vapordepot-engine.json");
        if legacy.is_file() {
            let _ = std::fs::rename(&legacy, &path);
        }
    }
    std::fs::read_to_string(&path)
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

pub fn libs() -> Value {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let mut out = serde_json::Map::new();
    for arch in ARCHES {
        let mut entries = Vec::new();
        for name in LIBS {
            let path = paths::vf_data().join(arch).join(name);
            let Ok(stat) = std::fs::metadata(&path) else {
                continue;
            };
            let mtime = stat
                .modified()
                .ok()
                .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|delta| delta.as_secs())
                .unwrap_or(0);
            entries.push(json!({
                "name": name,
                "path": path.display().to_string(),
                "size": stat.len(),
                "mtime": mtime,
                "current": now.saturating_sub(mtime) < 900,
            }));
        }
        out.insert((*arch).to_string(), Value::Array(entries));
    }
    Value::Object(out)
}

pub fn luac() -> Option<String> {
    for name in ["luac", "luac5.4", "luac5.3"] {
        if let Ok(output) = Command::new("which").arg(name).output() {
            if output.status.success() {
                let text = String::from_utf8_lossy(&output.stdout).trim().to_string();
                if !text.is_empty() {
                    return Some(text);
                }
            }
        }
    }
    None
}

pub fn detect() -> Value {
    let libs_value = libs();
    let running = steamctl::is_running();
    let audit = if running {
        steamctl::audit_loaded()
    } else {
        json!({ "loaded": false, "pid": null, "ld_audit": "" })
    };
    let info = meta();
    let has = |arch: &str| {
        libs_value
            .get(arch)
            .and_then(Value::as_array)
            .map(|list| !list.is_empty())
            .unwrap_or(false)
    };
    let data = paths::vf_data();
    let missing: Vec<_> = library_paths()
        .filter(|path| !data.join(path).is_file())
        .collect();
    // `loaded` means the shim is mapped inside the process that owns
    // steamclient.so, not merely present in LD_AUDIT: a container runtime
    // keeps the variable but never loads the library.
    let loaded = audit
        .get("loaded")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    json!({
        // A directory with one stray file is not an installation: every library
        // for both architectures has to be present.
        "installed": missing.is_empty(),
        "partial": has("x86_64") != has("i686"),
        "missing": missing,
        "version": info.tag,
        "sha256": info.archive_sha256,
        "patched": info.patched(&data, &patch_set_sha256()),
        "patch_set_sha256": info.patch_set_sha256,
        "installed_at": info.installed_at,
        "source": info.url,
        "libs": libs_value,
        "ld_audit": steamctl::audit_libs(),
        "config_exists": paths::vf_config().is_file(),
        "config_path": paths::vf_config().display().to_string(),
        "scripts_dir": paths::vf_scripts().display().to_string(),
        "data_dir": paths::vf_data().display().to_string(),
        "steam_running": running,
        "steam_pid": audit.get("pid").cloned().unwrap_or(Value::Null),
        "steam_engine_loaded": loaded,
        "steam_engine_mapped": audit.get("mapped").and_then(Value::as_bool).unwrap_or(false),
        "steam_engine_active": audit.get("active").and_then(Value::as_bool).unwrap_or(false),
        "steam_ld_audit": audit.get("ld_audit").cloned().unwrap_or_else(|| json!("")),
        "needs_restart": running && has("x86_64") && !loaded,
        "lua": { "luac": luac(), "syntax_check": luac().is_some() },
    })
}

fn extract(archive: &Path, tag: &str, reuse: bool) -> Result<PathBuf, String> {
    let target = paths::engine_cache().join("releases").join(tag);
    if reuse && target.join("install.sh").is_file() {
        return Ok(target);
    }
    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
    }
    let staging = paths::engine_cache().join(format!("staging-{}", std::process::id()));
    if staging.exists() {
        let _ = std::fs::remove_dir_all(&staging);
    }
    std::fs::create_dir_all(&staging).map_err(|error| error.to_string())?;
    let file = std::fs::File::open(archive)
        .map_err(|error| format!("cannot open {}: {error}", archive.display()))?;
    let decoder = flate2::read::GzDecoder::new(file);
    let mut tar = tar::Archive::new(decoder);
    tar.set_preserve_permissions(false);
    tar.set_overwrite(true);
    let entries = tar
        .entries()
        .map_err(|error| format!("cannot read archive: {error}"))?;
    for entry in entries {
        let mut entry = entry.map_err(|error| format!("cannot read archive: {error}"))?;
        let path = entry
            .path()
            .map_err(|error| error.to_string())?
            .to_path_buf();
        if path.is_absolute()
            || path
                .components()
                .any(|part| matches!(part, std::path::Component::ParentDir))
        {
            return Err(format!(
                "refusing unsafe archive member: {}",
                path.display()
            ));
        }
        entry
            .unpack_in(&staging)
            .map_err(|error| format!("cannot extract: {error}"))?;
    }
    let mut roots: Vec<PathBuf> = std::fs::read_dir(&staging)
        .map_err(|error| error.to_string())?
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.is_dir())
        .collect();
    let source = if roots.len() == 1 {
        roots.remove(0)
    } else {
        staging.clone()
    };
    if target.exists() {
        std::fs::remove_dir_all(&target).ok();
    }
    std::fs::rename(&source, &target)
        .map_err(|error| format!("cannot move release into place: {error}"))?;
    let _ = std::fs::remove_dir_all(&staging);
    Ok(target)
}

fn run_installer(directory: &Path, action: &str) -> Result<Vec<String>, String> {
    let script = directory.join("install.sh");
    if !script.is_file() {
        return Err(format!(
            "{} is missing from the release archive",
            script.display()
        ));
    }
    let output = Command::new("bash")
        .arg(&script)
        .arg(action)
        .current_dir(directory)
        .env("XDG_DATA_HOME", paths::data_home())
        .output()
        .map_err(|error| format!("cannot run installer: {error}"))?;
    let mut lines: Vec<String> = String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(str::to_string)
        .collect();
    lines.extend(
        String::from_utf8_lossy(&output.stderr)
            .lines()
            .map(str::to_string),
    );
    if !output.status.success() {
        return Err(format!(
            "installer exited {}\n{}",
            output.status.code().unwrap_or(-1),
            lines.join("\n")
        ));
    }
    Ok(lines)
}

fn install_lock(data: &Path) -> Result<File, String> {
    let lock = data.join(".exxatools-engine.lock");
    std::fs::create_dir_all(data).map_err(|error| error.to_string())?;
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(&lock)
        .map_err(|error| format!("cannot open {}: {error}", lock.display()))?;
    file.lock()
        .map_err(|error| format!("cannot lock {}: {error}", lock.display()))?;
    Ok(file)
}

fn write_meta(path: &Path, info: &EngineMeta) -> Result<(), String> {
    let tmp = path.with_extension(format!("json.{}.tmp", std::process::id()));
    let mut file = File::create_new(&tmp)
        .map_err(|error| format!("cannot create {}: {error}", tmp.display()))?;
    let result = (|| -> std::io::Result<()> {
        serde_json::to_writer_pretty(&mut file, info)?;
        file.write_all(b"\n")?;
        file.sync_all()?;
        std::fs::rename(&tmp, path)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(tmp);
    }
    result.map_err(|error| format!("cannot write {}: {error}", path.display()))
}

fn asset_checksum(sums: &str) -> Result<&str, String> {
    let mut matches = sums.lines().filter_map(|line| {
        let (digest, name) = line.split_once(char::is_whitespace)?;
        (name.trim_start().trim_start_matches('*') == MANAGED_ASSET).then_some(digest)
    });
    match (matches.next(), matches.next()) {
        (Some(digest), None)
            if digest.len() == 64 && digest.bytes().all(|b| b.is_ascii_hexdigit()) =>
        {
            Ok(digest)
        }
        _ => Err(format!(
            "SHA256SUMS.txt has no unique valid checksum for {MANAGED_ASSET}"
        )),
    }
}

fn managed_update_digest<'a>(
    data: &Path,
    recorded: &EngineMeta,
    patch: &str,
    remote_digest: Option<&'a str>,
) -> Result<Option<&'a str>, &'static str> {
    let local_matches = recorded.patched(data, patch);
    match remote_digest {
        Some(remote)
            if local_matches
                && recorded
                    .archive_sha256
                    .as_deref()
                    .is_some_and(|local| local.eq_ignore_ascii_case(remote)) =>
        {
            Ok(None)
        }
        Some(remote) => Ok(Some(remote)),
        None if local_matches => Ok(None),
        None => Err("no verified local build of the required patched engine"),
    }
}

fn install_managed(data: &Path, recorded: &EngineMeta) -> Result<Value, String> {
    let patch = patch_set_sha256();
    let tag = format!("vapor-forge-{UPSTREAM_TAG}-exxa-{}", &patch[..12]);
    let base = format!("https://github.com/{MANAGED_REPO}/releases/download/{tag}");
    let (remote_digest, release_check_skipped) =
        if std::env::var("EXXATOOLS_OFFLINE").is_ok_and(|value| !value.trim().is_empty()) {
            (None, Some("offline mode (EXXATOOLS_OFFLINE)".into()))
        } else {
            match http::get_text_with(&format!("{base}/SHA256SUMS.txt"), None, None) {
                Ok(sums) => (Some(asset_checksum(&sums)?.to_owned()), None),
                Err(error) => {
                    let message =
                        format!("cannot get checksums for patched engine release {tag}: {error}");
                    if recorded.patched(&data, &patch) {
                        // A managed release can lag a local patched install; keep
                        // the verified local build instead of failing the check.
                        (None, Some(format!("{message}; using verified local build")))
                    } else if error.status.is_some() {
                        return Err(message);
                    } else {
                        (None, Some(message))
                    }
                }
            }
        };
    let expected = managed_update_digest(data, recorded, &patch, remote_digest.as_deref())
        .map_err(|error| {
            format!(
                "{}: {error}",
                release_check_skipped.as_deref().unwrap_or("offline")
            )
        })?;
    let Some(expected) = expected else {
        crate::live::harden_vapor_forge_config();
        return Ok(json!({
            "installed": true, "updated": false, "already_up_to_date": true,
            "release_check_skipped": release_check_skipped,
            "restart_steam_required": false, "status": detect(),
        }));
    };
    let url = format!("{base}/{MANAGED_ASSET}");
    let archive = paths::engine_cache()
        .join("downloads")
        .join(&tag)
        .join(MANAGED_ASSET);
    let (sha256, size) = match http::sha256_file(&archive) {
        Ok(hash) if hash.eq_ignore_ascii_case(expected) => (
            hash,
            std::fs::metadata(&archive)
                .map_err(|error| error.to_string())?
                .len(),
        ),
        _ => http::download(&url, &archive)
            .map_err(|error| format!("patched engine download failed: {error}"))?,
    };
    if !sha256.eq_ignore_ascii_case(expected) {
        return Err(format!("SHA-256 mismatch for patched engine release {tag}"));
    }
    let directory = extract(&archive, &tag, false)?;
    let expected_libraries = library_hashes(&directory)?;
    crate::live::harden_vapor_forge_config();
    let installer = run_installer(&directory, "install")?;
    let installed_libraries = library_hashes(data)?;
    if installed_libraries != expected_libraries {
        return Err("installed Vapor Forge libraries do not match the verified release".into());
    }
    finish_install(
        EngineMeta {
            schema_version: META_VERSION,
            variant: Some(Variant::Patched),
            tag: Some(tag),
            upstream_tag: Some(UPSTREAM_TAG.into()),
            upstream_commit: Some(UPSTREAM_COMMIT.into()),
            patch_set_sha256: Some(patch),
            library_sha256: installed_libraries,
            url: Some(url),
            asset: Some(MANAGED_ASSET.into()),
            archive_sha256: Some(sha256),
            size: Some(size),
            release_dir: Some(directory),
            installed_at: Some(crate::lua::stamp()),
        },
        installer,
    )
}

fn any_library(data: &Path) -> bool {
    library_paths().any(|path| data.join(path).is_file())
}

fn check_stock_install(recorded: &EngineMeta, present: bool) -> Result<(), String> {
    if present && recorded.variant == Some(Variant::Patched) {
        return Err("refusing to overwrite patched Vapor Forge with stock: stock can reintroduce Steam's \"Logged In Elsewhere\" logout; run exxa engine install without a tag".into());
    }
    Ok(())
}

pub fn install(tag: Option<&str>) -> Result<Value, String> {
    let data = paths::vf_data();
    let _lock = install_lock(&data)?;
    let recorded = meta();
    match tag {
        None => install_managed(&data, &recorded),
        Some(tag) => {
            check_stock_install(&recorded, any_library(&data))?;
            install_stock(tag, &data, &recorded)
        }
    }
}

pub fn ensure(if_installed: bool) -> Result<Value, String> {
    if !if_installed {
        return install(None);
    }
    let data = paths::vf_data();
    if any_library(&data) {
        let _lock = install_lock(&data)?;
        if any_library(&data) {
            return install_managed(&data, &meta());
        }
    }
    Ok(json!({
        "installed": false, "updated": false, "skipped": "not_installed",
        "restart_steam_required": false,
    }))
}

fn install_stock(tag: &str, data: &Path, recorded: &EngineMeta) -> Result<Value, String> {
    let release = releases(20)?
        .into_iter()
        .find(|release| release.get("tag").and_then(Value::as_str) == Some(tag))
        .ok_or_else(|| format!("release {tag} has no linux tarball"))?;
    let tag = release
        .get("tag")
        .and_then(Value::as_str)
        .unwrap_or("unknown")
        .to_string();
    let url = release
        .get("url")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let asset = release
        .get("asset")
        .and_then(Value::as_str)
        .unwrap_or("engine.tar.gz")
        .to_string();
    if url.is_empty() {
        return Err("release has no download URL".into());
    }
    let archive = paths::engine_cache().join("downloads").join(&asset);
    let reuse = archive.is_file()
        && recorded.tag.as_deref() == Some(tag.as_str())
        && recorded
            .archive_sha256
            .as_deref()
            .map(|expected| {
                http::sha256_file(&archive)
                    .map(|actual| actual == expected)
                    .unwrap_or(false)
            })
            .unwrap_or(false);
    let (sha256, size) = if reuse {
        (
            http::sha256_file(&archive).map_err(|error| error.to_string())?,
            std::fs::metadata(&archive).map(|m| m.len()).unwrap_or(0),
        )
    } else {
        if archive.exists() {
            let _ = std::fs::remove_file(&archive);
        }
        http::download(&url, &archive).map_err(|error| format!("download failed: {error}"))?
    };
    let directory = extract(&archive, &tag, reuse)?;
    let installer = run_installer(&directory, "install")?;
    finish_install(
        EngineMeta {
            schema_version: META_VERSION,
            variant: Some(Variant::Stock),
            upstream_tag: Some(tag.clone()),
            tag: Some(tag),
            library_sha256: library_hashes(data)?,
            url: Some(url),
            asset: Some(asset),
            archive_sha256: Some(sha256),
            size: Some(size),
            release_dir: Some(directory),
            installed_at: Some(crate::lua::stamp()),
            ..EngineMeta::default()
        },
        installer,
    )
}

fn finish_install(info: EngineMeta, installer: Vec<String>) -> Result<Value, String> {
    write_meta(&paths::engine_meta(), &info)?;
    Ok(json!({
        "installed": true,
        "updated": true,
        "restart_steam_required": true,
        "version": info.tag,
        "sha256": info.archive_sha256,
        "installer": installer,
        "status": detect(),
    }))
}

fn manual_uninstall() -> Vec<String> {
    let mut done = Vec::new();
    for arch in ARCHES {
        for name in LIBS {
            let path = paths::vf_data().join(arch).join(name);
            if path.exists() && std::fs::remove_file(&path).is_ok() {
                done.push(format!("removed {}", path.display()));
            }
        }
    }
    for dropin in crate::paths::systemd_dropins() {
        if dropin.exists() && std::fs::remove_file(&dropin).is_ok() {
            done.push(format!("removed {}", dropin.display()));
        }
    }
    let _ = Command::new("systemctl")
        .args(["--user", "daemon-reload"])
        .stdout(Stdio::null())
        .status();
    done
}

pub fn uninstall() -> Result<Value, String> {
    let _lock = install_lock(&paths::vf_data())?;
    let info = meta();
    let output = if let Some(directory) = info
        .release_dir
        .filter(|path| path.join("install.sh").is_file())
    {
        run_installer(&directory, "uninstall")?
    } else {
        manual_uninstall()
    };
    let _ = std::fs::remove_file(paths::engine_meta());
    Ok(json!({ "installed": false, "removed": true, "output": output, "status": detect() }))
}

pub fn log(lines: usize) -> Value {
    let path = paths::steam_log();
    let Ok(text) = std::fs::read_to_string(&path) else {
        return json!({ "path": path.display().to_string(), "lines": [], "error": "Steam console log not found" });
    };
    let tail: Vec<&str> = text.lines().rev().take(6000).collect();
    let mut picked = Vec::new();
    let mut skipped = 0;
    for line in tail.into_iter().rev() {
        if !line.contains(LOG_TAG) {
            continue;
        }
        if line.contains(NOISE_TAG) {
            skipped += 1;
            continue;
        }
        picked.push(line.to_string());
    }
    let total = picked.len();
    let keep = lines.clamp(1, 1000);
    let start = total.saturating_sub(keep);
    json!({
        "path": path.display().to_string(),
        "lines": picked[start..].to_vec(),
        "total": total,
        "skipped": skipped,
    })
}

pub fn check_script(text: &str, path_hint: &str) -> Value {
    let tool = luac();
    let Some(tool) = tool else {
        return json!({ "path": path_hint, "ok": false, "tool": null, "output": "luac not installed", "lint": [] });
    };
    let dir = paths::cache_home().join("lua-check");
    let _ = std::fs::create_dir_all(&dir);
    let target = dir.join(format!("{}.lua", std::process::id()));
    if std::fs::write(&target, text).is_err() {
        return json!({ "path": path_hint, "ok": false, "tool": tool, "output": "cannot write temp file", "lint": [] });
    }
    let output = Command::new(&tool).arg("-p").arg(&target).output();
    let _ = std::fs::remove_file(&target);
    match output {
        Ok(result) => {
            let mut text = String::from_utf8_lossy(&result.stdout).into_owned();
            text.push_str(&String::from_utf8_lossy(&result.stderr));
            json!({
                "path": path_hint,
                "ok": result.status.success(),
                "tool": tool,
                "output": text.trim(),
                "lint": [],
            })
        }
        Err(error) => {
            json!({ "path": path_hint, "ok": false, "tool": tool, "output": error.to_string(), "lint": [] })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Libraries(PathBuf);

    impl Libraries {
        fn new() -> Self {
            let root = std::env::temp_dir().join(format!(
                "exxa-engine-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            std::fs::create_dir(&root).unwrap();
            for arch in ARCHES {
                std::fs::create_dir(root.join(arch)).unwrap();
            }
            for name in library_paths() {
                std::fs::write(root.join(&name), &name).unwrap();
            }
            Self(root)
        }

        fn metadata(&self) -> EngineMeta {
            EngineMeta {
                schema_version: META_VERSION,
                variant: Some(Variant::Patched),
                upstream_tag: Some(UPSTREAM_TAG.into()),
                upstream_commit: Some(UPSTREAM_COMMIT.into()),
                patch_set_sha256: Some(patch_set_sha256()),
                library_sha256: library_hashes(&self.0).unwrap(),
                ..EngineMeta::default()
            }
        }
    }

    impl Drop for Libraries {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn patch_identity_matches_release_recipe() {
        let expected = "5ba6967df345431ef44d5e33288c462916514738686a92290d667543d8dfa440";
        assert_eq!(patch_set_sha256(), expected);
        assert_eq!(patch_set_sha256(), expected);
    }

    #[test]
    fn v2_metadata_roundtrips_but_legacy_metadata_cannot_claim_the_fix() {
        let files = Libraries::new();
        let path = files.0.join("exxatools-engine.json");
        let metadata = files.metadata();
        write_meta(&path, &metadata).unwrap();
        let decoded: EngineMeta = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        assert!(decoded.patched(&files.0, &patch_set_sha256()));
        assert_eq!(decoded.library_sha256, metadata.library_sha256);
        assert!(!decoded.patched(&files.0, "obsolete-patch"));

        let old: EngineMeta =
            serde_json::from_value(json!({ "tag": "v0.2.0", "sha256": "legacy-digest" })).unwrap();
        assert_eq!(old.tag.as_deref(), Some("v0.2.0"));
        assert_eq!(old.archive_sha256.as_deref(), Some("legacy-digest"));
        assert!(!old.patched(&files.0, &patch_set_sha256()));
    }

    #[test]
    fn same_tag_rebuild_needs_install_even_when_local_libraries_match() {
        let files = Libraries::new();
        let mut metadata = files.metadata();
        let patch = patch_set_sha256();
        let first_digest = "a".repeat(64);
        let rebuilt_digest = "b".repeat(64);
        metadata.tag = Some(format!("vapor-forge-{UPSTREAM_TAG}-exxa-{}", &patch[..12]));
        metadata.archive_sha256 = Some(first_digest.clone());

        assert_eq!(
            managed_update_digest(&files.0, &metadata, &patch, Some(&first_digest)),
            Ok(None)
        );
        assert_eq!(
            managed_update_digest(&files.0, &metadata, &patch, Some(&rebuilt_digest)),
            Ok(Some(rebuilt_digest.as_str()))
        );
        assert_eq!(
            managed_update_digest(&files.0, &metadata, &patch, None),
            Ok(None)
        );
        std::fs::write(files.0.join("i686/libvapor_forge.so"), "tampered").unwrap();
        assert!(managed_update_digest(&files.0, &metadata, &patch, None).is_err());
        assert_eq!(
            managed_update_digest(&files.0, &metadata, &patch, Some(&first_digest)),
            Ok(Some(first_digest.as_str()))
        );
    }

    #[test]
    fn changing_or_removing_any_library_invalidates_patched_status() {
        let files = Libraries::new();
        let metadata = files.metadata();
        for name in library_paths() {
            let path = files.0.join(&name);
            assert!(metadata.patched(&files.0, &patch_set_sha256()));
            std::fs::write(&path, "overwritten").unwrap();
            assert!(!metadata.patched(&files.0, &patch_set_sha256()));
            std::fs::remove_file(&path).unwrap();
            assert!(!metadata.patched(&files.0, &patch_set_sha256()));
            std::fs::write(&path, name).unwrap();
        }
    }

    #[test]
    fn stock_cannot_replace_recorded_patched_engine_even_if_outdated() {
        let files = Libraries::new();
        let mut metadata = files.metadata();
        metadata.patch_set_sha256 = Some("old".into());
        let error = check_stock_install(&metadata, any_library(&files.0)).unwrap_err();
        assert!(error.contains("Logged In Elsewhere"), "{error}");
        assert!(check_stock_install(&metadata, false).is_ok());
        assert!(check_stock_install(&EngineMeta::default(), true).is_ok());
    }

    #[test]
    fn release_checksum_must_be_unique_and_name_the_exact_asset() {
        let digest = "a".repeat(64);
        let entry = format!("{digest}  {MANAGED_ASSET}");
        assert_eq!(asset_checksum(&entry), Ok(digest.as_str()));
        assert!(asset_checksum(&format!("{entry}\n{entry}")).is_err());
        assert!(asset_checksum(&format!("short  {MANAGED_ASSET}")).is_err());
        assert!(asset_checksum(&format!("{digest}  other.tar.gz")).is_err());
    }
}
