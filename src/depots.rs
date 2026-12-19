//! End-to-end depot pipeline: every key source, then Steam itself.
//!
//! `plans::fetch_plan` already aggregates all plan sources (catalog, keyless
//! registries, ManifestHub mirrors, Hubcap, Ryuu, custom URLs) and saves the
//! keys it learns into `state.depot_keys`. This module takes that saved plan
//! and makes Steam use it:
//!
//! 1. keys are merged into `config/config.vdf` - Steam's own persistence for
//!    depot decryption keys, sent back to Valve with the account;
//! 2. `appmanifest_<appid>.acf` gets its `InstalledDepots` pinned to the
//!    planned gids and its update flags cleared;
//! 3. the Lua plan is (re)written for Vapor Forge;
//! 4. the result is verified depot by depot.
//!
//! Every write refuses while Steam is running, because Steam rewrites both
//! files on exit.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use crate::appmanifest::{self, PinnedDepot};
use crate::plans;
use crate::state;
use crate::steamctl;
use crate::vdf;

#[derive(Debug, Clone, Copy)]
pub struct Options {
    /// Merge depot keys into Steam's config.vdf.
    pub install: bool,
    /// Pin InstalledDepots in the appmanifest and stop the update loop.
    pub sync_acf: bool,
    /// Re-run every plan source first; fall back to the saved plan on failure.
    pub refresh: bool,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            install: true,
            sync_acf: true,
            refresh: true,
        }
    }
}

pub fn config_path(steam_root: &Path) -> PathBuf {
    steam_root.join("config/config.vdf")
}

// --------------------------------------------------------------- plan -> pins

fn depot_id(depot: &Value) -> Option<u64> {
    depot.get("depot_id").and_then(Value::as_u64)
}

/// Is this depot actually installable? The key is the truth: the saved
/// `enabled` flag is a snapshot from the last fetch, and a key that arrived
/// later (or from config.vdf) must re-enable the depot without a refetch.
fn depot_enabled(depot: &Value, keys: &BTreeMap<String, String>) -> bool {
    let enabled = depot
        .get("enabled")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let disabled_for_key = depot
        .get("disabled_for_missing_key")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    // A depot the plan marked disabled for a missing key stays off until a
    // key shows up, then turns back on with no refetch. A depot the user
    // turned off by hand (enabled=false, no missing-key marker) stays off
    // even when a key exists.
    if disabled_for_key {
        return depot_key(depot, keys).is_some();
    }
    enabled
}

fn depot_gid(depot: &Value) -> Option<String> {
    let gid = match depot.get("gid")? {
        Value::String(text) => text.clone(),
        Value::Number(number) => number.to_string(),
        _ => return None,
    };
    (!gid.is_empty() && gid != "0").then_some(gid)
}

fn depot_key(depot: &Value, keys: &BTreeMap<String, String>) -> Option<String> {
    let id = depot_id(depot)?;
    depot
        .get("key")
        .and_then(Value::as_str)
        .and_then(state::valid_key)
        .or_else(|| {
            keys.get(&id.to_string())
                .and_then(|key| state::valid_key(key))
        })
}

/// What a saved plan can actually pin: depots with both a manifest gid and a
/// key. The rest is returned by id so nothing disappears silently.
pub struct Selection {
    pub pins: Vec<PinnedDepot>,
    pub keys: BTreeMap<u64, String>,
    pub missing_keys: Vec<u64>,
    pub missing_gids: Vec<u64>,
}

pub fn select(record: &Value, keys: &BTreeMap<String, String>) -> Selection {
    let mut out = Selection {
        pins: Vec::new(),
        keys: BTreeMap::new(),
        missing_keys: Vec::new(),
        missing_gids: Vec::new(),
    };
    let Some(depots) = record.get("depots").and_then(Value::as_array) else {
        return out;
    };
    for depot in depots {
        // The key set is the truth, not the saved flag: a key that arrived
        // after the plan was fetched must re-enable its depot here.
        if !depot_enabled(depot, keys) {
            continue;
        }
        // Shared depots mount without a key of their own, so a keyless plan
        // entry for one is fine; every other depot needs its key or the whole
        // install fails when Steam asks. Skip the ones we cannot deliver.
        let shared = depot
            .get("shared")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let Some(id) = depot_id(depot) else {
            continue;
        };
        let Some(gid) = depot_gid(depot) else {
            out.missing_gids.push(id);
            continue;
        };
        let Some(key) = depot_key(depot, keys) else {
            if !shared {
                out.missing_keys.push(id);
            }
            continue;
        };
        out.keys.insert(id, key);
        out.pins.push(PinnedDepot {
            depot_id: id,
            manifest: gid,
            size: depot.get("size").and_then(Value::as_u64),
        });
    }
    // The workshop depot carries the app id itself and is not part of the
    // plan depots, but Steam needs its key for workshop downloads or the
    // scheduler fails the app. Install the key without pinning it: Steam
    // does not list the workshop depot in InstalledDepots.
    if let Some(appid) = record.get("appid").and_then(Value::as_u64) {
        if let std::collections::btree_map::Entry::Vacant(entry) = out.keys.entry(appid) {
            if let Some(key) = keys
                .get(&appid.to_string())
                .and_then(|key| state::valid_key(key))
            {
                entry.insert(key);
            }
        }
    }
    out
}

// ----------------------------------------------------------- config.vdf keys

/// `true` when the character before `index` is only whitespace back to a line
/// start: the occurrence is a key at the start of its line, not part of a path.
fn at_line_start(text: &str, index: usize) -> bool {
    text[..index]
        .rfind('\n')
        .map(|line| text[line + 1..index].trim().is_empty())
        .unwrap_or_else(|| text[..index].trim().is_empty())
}

/// Index of the first `"name"` at a line start at or after `from`.
fn find_key_line(text: &str, from: usize, name: &str) -> Option<usize> {
    let needle = format!("\"{name}\"");
    let mut at = from;
    while let Some(found) = text[at..].find(&needle) {
        let index = at + found;
        if at_line_start(text, index) {
            return Some(index);
        }
        at = index + needle.len();
    }
    None
}

/// Index of the `{` that closes the block opened at `open`, quote-aware.
pub fn block_end(text: &str, open: usize) -> Option<usize> {
    let bytes = text.as_bytes();
    let mut depth = 0usize;
    let mut quote = false;
    let mut index = open;
    while index < bytes.len() {
        match bytes[index] {
            b'"' => quote = !quote,
            b'{' if !quote => depth += 1,
            b'}' if !quote => {
                depth -= 1;
                if depth == 0 {
                    return Some(index);
                }
            }
            _ => {}
        }
        index += 1;
    }
    None
}

/// The span of Steam's own `depots` block inside config.vdf.
fn depots_span(text: &str) -> Result<(usize, usize), String> {
    let mut at = 0;
    for name in ["InstallConfigStore", "Software", "Valve", "Steam", "depots"] {
        let found = find_key_line(text, at, name)
            .ok_or_else(|| format!("config.vdf has no {name} section"))?;
        at = found + name.len() + 2;
    }
    let open = text[at..].find('{').ok_or("depots has no block")? + at;
    let end = block_end(text, open).ok_or("depots block is not closed")?;
    Ok((open, end))
}

fn config_depots_tree(block: &str) -> Option<Value> {
    vdf::parse(&format!("\"depots\"\n{block}")).ok()
}

fn has_decryption_key(depots: &Value, depot: &str) -> bool {
    vdf::child(depots, depot)
        .and_then(|node| vdf::child(node, "DecryptionKey"))
        .is_some()
}

/// Merge keys into the depots block of a config.vdf text.
///
/// Returns the new text, how many keys were added, and how many were already
/// there. Existing entries are never touched: Steam may have written a key
/// under the same depot that we could not have learned any other way.
pub fn merge_config_keys(
    text: &str,
    keys: &BTreeMap<u64, String>,
) -> Result<(String, usize, usize), String> {
    let (open, end) = depots_span(text)?;
    let block = &text[open..=end];
    let tree = config_depots_tree(block);

    let key_indent = block
        .lines()
        .skip(1)
        .find_map(|line| {
            let rest = line.trim_start();
            rest.starts_with('"')
                .then(|| line[..line.len() - rest.len()].to_string())
        })
        .unwrap_or_else(|| "\t\t\t\t\t".into());

    let mut added = 0usize;
    let mut present = 0usize;
    let mut entries = String::new();
    for (depot, key) in keys {
        let depot = depot.to_string();
        let known = tree
            .as_ref()
            .map(|tree| has_decryption_key(tree, &depot))
            .unwrap_or_else(|| {
                text[..end].contains(&format!("\"{depot}\"\n"))
                    && text[..end].contains(&format!("\"{key}\""))
            });
        if known {
            present += 1;
            continue;
        }
        entries.push_str(&format!(
            "{key_indent}\"{depot}\"\n{key_indent}{{\n{key_indent}\t\"DecryptionKey\"\t\t\"{key}\"\n{key_indent}}}\n"
        ));
        added += 1;
    }
    if added == 0 {
        return Ok((text.to_string(), 0, present));
    }
    let mut updated = String::with_capacity(text.len() + entries.len());
    updated.push_str(&text[..open + 1]);
    updated.push('\n');
    updated.push_str(&entries);
    updated.push_str(&text[open + 1..]);
    // The file must still parse and every inserted depot must be reachable.
    let tree = vdf::parse(&updated)
        .map_err(|error| format!("merged config.vdf would not parse: {error}"))?;
    // vdf::parse hands back the root's contents, so the top level is already
    // InstallConfigStore; find_key walks the rest of the chain.
    let depots_node =
        vdf::find_key(&tree, "depots").ok_or("merged config.vdf lost the depots section")?;
    for depot in keys.keys() {
        if !has_decryption_key(depots_node, &depot.to_string()) {
            return Err(format!("merged config.vdf lost depot {depot}"));
        }
    }
    Ok((updated, added, present))
}

pub fn install_config_keys(
    steam_root: &Path,
    keys: &BTreeMap<u64, String>,
) -> Result<Value, String> {
    if keys.is_empty() {
        return Ok(json!({ "added": 0, "present": 0, "skipped": "no keys to install" }));
    }
    if steamctl::is_running() && std::env::var("EXXATOOLS_STEAM_ROOT").is_err() {
        return Err("close Steam before writing config.vdf".into());
    }
    let path = config_path(steam_root);
    let text = std::fs::read_to_string(&path)
        .map_err(|error| format!("cannot read {}: {error}", path.display()))?;
    let (updated, added, present) = merge_config_keys(&text, keys)?;
    if added > 0 {
        let backup = path.with_file_name("config.vdf.exxatools.bak");
        let _ = std::fs::write(&backup, &text);
        let temp = path.with_file_name("config.vdf.exxatools.tmp");
        std::fs::write(&temp, &updated).map_err(|error| error.to_string())?;
        std::fs::rename(&temp, &path).map_err(|error| error.to_string())?;
    }
    Ok(json!({
        "path": path.display().to_string(),
        "added": added,
        "present": present,
    }))
}

/// Does config.vdf already carry a key for this depot?
pub fn config_has_key(text: &str, depot: u64) -> bool {
    let Ok((open, end)) = depots_span(text) else {
        return false;
    };
    match config_depots_tree(&text[open..=end]) {
        Some(tree) => has_decryption_key(&tree, &depot.to_string()),
        None => text[..end].contains(&format!("\"{depot}\"")),
    }
}

/// Every depot key Steam has already resolved into config.vdf, by depot id.
/// Anything here is a key Steam itself trusts, which is exactly the set a
/// re-pin must never lose.
pub fn read_config_keys(text: &str) -> BTreeMap<u64, String> {
    let mut out = BTreeMap::new();
    let Ok((open, end)) = depots_span(text) else {
        return out;
    };
    let Some(tree) = config_depots_tree(&text[open..=end]) else {
        return out;
    };
    if let Some(map) = tree.as_object() {
        for (depot, node) in map {
            let Some(id) = depot.parse::<u64>().ok() else {
                continue;
            };
            let Some(key) = vdf::child(node, "DecryptionKey")
                .and_then(|value| value.as_str())
                .and_then(state::valid_key)
            else {
                continue;
            };
            out.insert(id, key);
        }
    }
    out
}

// -------------------------------------------------------------------- verify

pub fn verify(appid: u64) -> Value {
    let st = state::load().unwrap_or_default();
    let config = steamctl::root()
        .and_then(|root| std::fs::read_to_string(config_path(&root)).ok())
        .unwrap_or_default();
    let Some(data) = appmanifest::read(appid).ok().flatten() else {
        return json!({
            "appid": appid,
            "installed": false,
            "problems": ["no appmanifest yet: let Steam start the install once"],
        });
    };
    let mut problems = Vec::new();
    let mut in_config_count = 0usize;
    for depot in &data.depots {
        let id: u64 = depot.depot_id.parse().unwrap_or(0);
        let in_config = config_has_key(&config, id);
        // A key is usable when Steam's config.vdf or the saved plan carries it;
        // Vapor Forge reads both.
        let has_key = st.depot_keys.contains_key(&depot.depot_id) || in_config;
        let has_manifest = depot
            .manifest
            .as_deref()
            .is_some_and(|manifest| !manifest.is_empty() && manifest != "0");
        if in_config {
            in_config_count += 1;
        }
        if !has_key || !has_manifest {
            problems.push(json!({
                "depot_id": id,
                "key": has_key,
                "manifest": has_manifest,
            }));
        }
    }
    json!({
        "appid": appid,
        "installed": true,
        "state_flags": data.state_flags,
        "depots": data.depots.len(),
        "keys_in_config": in_config_count,
        "problems": problems,
    })
}

// ----------------------------------------------------------------- full run

/// One run of the whole pipeline. Steps report their own errors instead of
/// aborting: a fetch failure must not lose the keys already known, and a
/// running Steam only blocks the two writes.
pub fn run(appid: u64, options: &Options) -> Result<Value, String> {
    plans::require_plan_updates(appid)?;
    let mut report = json!({ "appid": appid, "steps": {}, });

    let plan_note = if options.refresh {
        match plans::fetch_plan(appid, None) {
            Ok(_) => json!("refreshed"),
            Err(error) => {
                plans::require_plan_updates(appid)?;
                let saved = state::load()
                    .map(|st| st.apps.contains_key(&appid.to_string()))
                    .unwrap_or(false);
                if !saved {
                    return Err(error);
                }
                json!({ "stale": true, "error": error })
            }
        }
    } else {
        json!("saved")
    };
    report["steps"]["plan"] = plan_note;

    let mut st = state::load()?;
    // Keys Steam itself resolved into config.vdf are authoritative: a plan
    // saved before Steam fetched them must not lose a depot for it. They are
    // already in the state union repel built, but a bare `exxa depots` run
    // also goes through here, so union them here too.
    let mut config_keys = BTreeMap::new();
    if let Some(root) = steamctl::root() {
        if let Ok(text) = std::fs::read_to_string(config_path(&root)) {
            config_keys = read_config_keys(&text);
        }
    }
    for (depot, key) in &config_keys {
        st.depot_keys
            .entry(depot.to_string())
            .or_insert_with(|| key.clone());
    }
    let record = st
        .apps
        .get(&appid.to_string())
        .cloned()
        .ok_or_else(|| format!("no saved plan for {appid}"))?;
    let selection = select(&record, &st.depot_keys);

    if options.install {
        report["steps"]["config"] = match steamctl::root() {
            Some(root) => match install_config_keys(&root, &selection.keys) {
                Ok(summary) => summary,
                Err(error) => json!({ "error": error }),
            },
            None => json!({ "error": "no Steam root found" }),
        };
    }
    if options.sync_acf {
        report["steps"]["appmanifest"] = match appmanifest::sync_depots(appid, &selection.pins) {
            Ok(summary) => summary,
            Err(error) => json!({ "error": error }),
        };
    }
    report["steps"]["script"] = match plans::write_script(appid) {
        Ok(written) => json!({ "written": written }),
        Err(error) => json!({ "error": error }),
    };

    report["pinned"] = json!(selection
        .pins
        .iter()
        .map(|pin| pin.depot_id)
        .collect::<Vec<_>>());
    report["missing_keys"] = json!(selection.missing_keys);
    report["missing_gids"] = json!(selection.missing_gids);
    report["verify"] = verify(appid);
    Ok(report)
}

pub fn run_with_restart(appid: u64) -> Result<Value, String> {
    run_with_restart_args(appid, &[])
}

/// `start_args` ride the relaunch: a request that needs the reloaded scripts
/// (an install) is queued by the very Steam start that loads them, with no
/// window where the URI races a booting client.
pub fn run_with_restart_args(appid: u64, start_args: &[String]) -> Result<Value, String> {
    plans::require_plan_updates(appid)?;
    let options = Options::default();
    if !steamctl::is_running() {
        let report = run(appid, &options)?;
        if !start_args.is_empty() {
            steamctl::start(start_args)?;
        }
        return Ok(report);
    }
    // Same contract as Repair: a pipeline that writes Steam's files needs
    // the client closed, and the person expects it back afterwards.
    if !appmanifest::running_apps().is_empty() {
        return Err("a game is running: close it before restarting Steam".into());
    }
    steamctl::shutdown(std::time::Duration::from_secs(45))?;
    match run(appid, &options) {
        Ok(report) => {
            steamctl::start(start_args)?;
            Ok(report)
        }
        Err(error) => {
            let _ = steamctl::start(&[]);
            Err(error)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CONFIG: &str = r#""InstallConfigStore"
{
	"Software"
	{
		"Valve"
		{
			"Steam"
			{
				"depots"
				{
					"228990"
					{
						"DecryptionKey"		"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
					}
				}
				"apps"
				{
					"620"
					{
						"depots"
						{
							"621"
							{
								"DecryptionKey"		"bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"
							}
						}
					}
				}
			}
		}
	}
}
"#;

    fn keys(pairs: &[(u64, &str)]) -> BTreeMap<u64, String> {
        pairs
            .iter()
            .map(|(id, key)| (*id, key.repeat(64 / key.len())))
            .collect()
    }

    #[test]
    fn finds_steams_own_depots_block_not_a_nested_one() {
        let (open, end) = depots_span(CONFIG).unwrap();
        let block = &CONFIG[open..=end];
        assert!(block.contains("\"228990\""));
        assert!(!block.contains("\"621\""));
    }

    #[test]
    fn adds_new_keys_and_keeps_existing_ones() {
        let (updated, added, present) =
            merge_config_keys(CONFIG, &keys(&[(228990, "aa"), (1158311, "cc")])).unwrap();
        assert_eq!((added, present), (1, 1));
        let tree = vdf::parse(&updated).unwrap();
        let depots = vdf::find_key(&tree, "depots").unwrap();
        assert!(vdf::child(depots, "1158311").is_some());
        assert_eq!(
            vdf::child(vdf::child(depots, "228990").unwrap(), "DecryptionKey")
                .and_then(Value::as_str),
            Some("a".repeat(64).as_str())
        );
    }

    #[test]
    fn a_config_without_a_depots_block_is_an_error_not_a_silent_skip() {
        let error =
            merge_config_keys("\"InstallConfigStore\"\n{\n}\n", &keys(&[(1, "aa")])).unwrap_err();
        assert!(error.contains("section"));
    }

    #[test]
    fn selection_reports_depots_it_cannot_pin() {
        let record = json!({
            "depots": [
                { "depot_id": 10, "gid": "111", "enabled": true },
                { "depot_id": 11, "gid": "222", "enabled": true },
                { "depot_id": 12, "gid": "", "enabled": true },
                { "depot_id": 13, "gid": "333", "enabled": false },
                { "depot_id": 14, "gid": "444", "enabled": true, "shared": true }
            ]
        });
        let mut known = BTreeMap::new();
        known.insert("10".to_string(), "d".repeat(64));
        let selection = select(&record, &known);
        assert_eq!(selection.pins.len(), 1);
        assert_eq!(selection.pins[0].depot_id, 10);
        assert_eq!(selection.missing_keys, vec![11]);
        assert_eq!(selection.missing_gids, vec![12]);
    }

    #[test]
    fn a_keyless_shared_depot_is_not_reported_missing() {
        let record = json!({
            "depots": [
                { "depot_id": 77, "gid": "999", "enabled": true, "shared": true }
            ]
        });
        let selection = select(&record, &BTreeMap::new());
        assert!(selection.pins.is_empty());
        assert!(selection.missing_keys.is_empty());
    }

    #[test]
    fn a_late_key_reenables_a_depot_saved_as_disabled() {
        // The EU5 case: the plan was fetched before the keys were known, so
        // every depot is saved disabled_for_missing_key. Once the keys land
        // in state the depot must pin again, with no refetch.
        let record = json!({
            "depots": [
                { "depot_id": 42, "gid": "123", "enabled": false, "disabled_for_missing_key": true }
            ]
        });
        let mut known = BTreeMap::new();
        known.insert("42".to_string(), "e".repeat(64));
        let selection = select(&record, &known);
        assert_eq!(selection.pins.len(), 1);
        assert_eq!(selection.pins[0].depot_id, 42);
        assert!(selection.missing_keys.is_empty());
    }

    #[test]
    fn a_user_disabled_depot_stays_off_even_with_a_key() {
        let record = json!({
            "depots": [
                { "depot_id": 43, "gid": "124", "enabled": false }
            ]
        });
        let mut known = BTreeMap::new();
        known.insert("43".to_string(), "f".repeat(64));
        let selection = select(&record, &known);
        assert!(selection.pins.is_empty());
    }

    #[test]
    fn workshop_key_is_installed_but_not_pinned() {
        let record = json!({
            "appid": 620,
            "depots": [
                { "depot_id": 621, "gid": "111", "enabled": true }
            ]
        });
        let mut known = BTreeMap::new();
        known.insert("621".to_string(), "a".repeat(64));
        known.insert("620".to_string(), "b".repeat(64));
        let selection = select(&record, &known);
        assert_eq!(selection.keys.get(&620), Some(&"b".repeat(64)));
        assert!(!selection.pins.iter().any(|pin| pin.depot_id == 620));
        assert_eq!(selection.pins.len(), 1);
    }
}
