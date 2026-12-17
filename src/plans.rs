//! Plan sources: `.lua` files that carry depot keys and manifest pins.
//!
//! Every configured source is fetched. Steam's current catalog is the freshness
//! authority; if it is offline, the largest gid per depot is the fallback. Keys
//! merge across sources, while enabled flags and fallback sizes stay local.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicBool, Ordering};

use serde_json::{json, Value};

use crate::state::{self, Settings};
use crate::steamctl;

pub struct PlanSource {
    pub name: String,
    pub kind: Kind,
}

pub enum Kind {
    Hubcap(String),
    Ryuu(String),
    Catalog,
    Manilua,
    Steamtools,
    Keyless {
        url: String,
        label: String,
    },
    Custom {
        url: String,
        header: Option<(String, String)>,
    },
}

/// Built-in sources in the order they are tried. A source without a key is
/// skipped instead of failing the whole request.
pub fn sources(settings: &Settings) -> Vec<PlanSource> {
    let mut out = Vec::new();
    // Steam catalog is always available as a keyless fallback (no depot keys).
    out.push(PlanSource {
        name: "catalog".into(),
        kind: Kind::Catalog,
    });
    if !settings.manilua_disabled {
        out.push(PlanSource {
            name: "manilua".into(),
            kind: Kind::Manilua,
        });
    }
    if !settings.steamtools_disabled {
        out.push(PlanSource {
            name: "steamtools".into(),
            kind: Kind::Steamtools,
        });
    }
    if !settings.manilua_github_disabled {
        out.push(PlanSource {
            name: "manilua_github".into(),
            kind: Kind::Keyless {
                url:
                    "https://raw.githubusercontent.com/manilua-hub/ManifestHub3/{appid}/{appid}.lua"
                        .into(),
                label: "manilua github".into(),
            },
        });
    }
    if !settings.steamtools_github_disabled {
        out.push(PlanSource {
            name: "steamtools_github".into(),
            kind: Kind::Keyless {
                url: "https://raw.githubusercontent.com/steamtools-games/ManifestHub3/{appid}/{appid}.lua".into(),
                label: "steamtools github".into(),
            },
        });
    }
    if !settings.manifesthub_disabled {
        // The ManifestHub mirrors are the broadest keyless key base: a plain
        // raw file per app, no API key, no quota.
        for (name, repo) in [
            ("manifesthub", "steamtoolsapp/ManifestHub"),
            ("manifesthub_alt", "SteamAutoCracks/ManifestHub"),
            ("manifesthub_upd", "BlankTMing/ManifestAutoUpdate"),
        ] {
            out.push(PlanSource {
                name: name.into(),
                kind: Kind::Keyless {
                    url: format!(
                        "https://raw.githubusercontent.com/{repo}/{{appid}}/{{appid}}.lua"
                    ),
                    label: repo.to_string(),
                },
            });
        }
    }
    if !settings.hubcap_key.trim().is_empty() {
        out.push(PlanSource {
            name: "hubcap".into(),
            kind: Kind::Hubcap(settings.hubcap_key.clone()),
        });
    }
    if !settings.ryuu_key.trim().is_empty() {
        out.push(PlanSource {
            name: "ryuu".into(),
            kind: Kind::Ryuu(settings.ryuu_key.clone()),
        });
    }
    for (name, spec) in &settings.plan_sources {
        let Some(object) = spec.as_object() else {
            continue;
        };
        let Some(url) = object
            .get("url")
            .and_then(Value::as_str)
            .filter(|value| value.contains("{appid}"))
        else {
            continue;
        };
        let header = object
            .get("header")
            .and_then(Value::as_str)
            .and_then(|pair| pair.split_once(':'))
            .map(|(key, value)| (key.trim().to_string(), value.trim().to_string()));
        out.push(PlanSource {
            name: name.clone(),
            kind: Kind::Custom {
                url: url.to_string(),
                header,
            },
        });
    }
    out
}

impl PlanSource {
    fn fetch(&self, appid: u64) -> Result<String, String> {
        match &self.kind {
            Kind::Catalog => {
                let catalog = crate::steam::catalog(appid).map_err(|e| e.to_string())?;
                let branch = "public";
                let depots = catalog_depots(Some(&catalog), branch);
                if depots.is_empty() {
                    return Err(format!("no downloadable depots found for {appid}"));
                }
                let depots: Vec<Value> = depots
                    .into_iter()
                    .map(|(depot_id, (gid, size))| {
                        json!({ "depot_id": depot_id, "gid": gid, "size": size, "enabled": true })
                    })
                    .collect();
                let name = catalog
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let dlc: Vec<u64> = catalog
                    .get("dlc")
                    .and_then(Value::as_array)
                    .map(|list| list.iter().filter_map(Value::as_u64).collect())
                    .unwrap_or_default();
                let text = crate::lua::render_plan(
                    appid,
                    &name,
                    branch,
                    &depots,
                    &BTreeMap::new(),
                    &dlc,
                    &crate::vfsys::stamp(),
                    "catalog",
                );
                Ok(text)
            }
            Kind::Hubcap(key) => crate::hubcap::fetch(key, appid)
                .map(|fetched| fetched.lua)
                .map_err(|error| error.to_string()),
            Kind::Ryuu(key) => {
                let url = format!("https://generator.ryuu.lol/api/download/{appid}?file_type=lua");
                let body = crate::http::get_with_headers(&url, &[("X-Auth-Key", key.trim())])
                    .map_err(ryuu_error)?;
                let text = String::from_utf8_lossy(&body).into_owned();
                if text.trim_start().starts_with('<') {
                    return Err("ryuu answered with an HTML page (login or challenge)".into());
                }
                if text.trim().is_empty() {
                    return Err("ryuu returned an empty file".into());
                }
                Ok(text)
            }
            Kind::Manilua => keyless_lua(
                &format!("https://maniluahub.com/api/files/{appid}/lua"),
                "manilua",
            ),
            Kind::Steamtools => keyless_lua(
                &format!("https://steamtools.games/api/files/{appid}/lua"),
                "steamtools",
            ),
            Kind::Keyless { url, label } => {
                keyless_lua(&url.replace("{appid}", &appid.to_string()), label)
            }
            Kind::Custom { url, header } => {
                let target = url.replace("{appid}", &appid.to_string());
                let headers: Vec<(&str, &str)> = header
                    .as_ref()
                    .map(|(key, value)| vec![(key.as_str(), value.as_str())])
                    .unwrap_or_default();
                let body = crate::http::get_with_headers(&target, &headers)
                    .map_err(|error| error.to_string())?;
                Ok(String::from_utf8_lossy(&body).into_owned())
            }
        }
    }

    fn parse(&self, lua: &str, appid: u64) -> SourcePlan {
        let mut parsed = crate::hubcap::parse_lua(lua, Some(appid));
        let manifest_only_registry = matches!(
            self.kind,
            Kind::Manilua | Kind::Steamtools | Kind::Keyless { .. }
        ) && parsed
            .depots
            .iter()
            .all(|depot| depot["key"].as_str().is_none_or(str::is_empty));
        if manifest_only_registry {
            parsed.dlc.clear();
        }
        SourcePlan {
            name: self.name.clone(),
            parsed,
            manifest_only_registry,
        }
    }
}

struct SourcePlan {
    name: String,
    parsed: crate::hubcap::Parsed,
    manifest_only_registry: bool,
}

fn keyless_lua(url: &str, label: &str) -> Result<String, String> {
    let body = crate::http::get_with(url, None, None).map_err(|error| error.to_string())?;
    let text = String::from_utf8_lossy(&body).into_owned();
    validate_registry_lua(&text, label)?;
    Ok(text)
}

pub(crate) const EMPTY_REGISTRY_RESULT: &str = "has no usable depot keys or manifests for this app";

fn validate_registry_lua(text: &str, label: &str) -> Result<(), String> {
    if text.trim_start().starts_with('<') {
        return Err(format!("{label} answered with an HTML page"));
    }
    let parsed = crate::hubcap::parse_lua(text, None);
    let keys = || {
        parsed
            .depots
            .iter()
            .filter_map(|depot| depot["key"].as_str())
    };
    if keys().any(|key| !key.is_empty() && key.bytes().any(|byte| byte != b'0')) {
        return Ok(());
    }
    // Some registries return all-zero keys for unknown apps. A manifest-only
    // plan has pins but does not advertise any keys, including placeholders.
    if keys().all(str::is_empty)
        && parsed.depots.iter().any(|depot| {
            depot["depot_id"].as_u64().is_some_and(|id| id > 0)
                && depot["gid"]
                    .as_str()
                    .and_then(|gid| gid.parse::<u64>().ok())
                    .is_some_and(|gid| gid > 0)
        })
    {
        return Ok(());
    }
    Err(format!("{label} {EMPTY_REGISTRY_RESULT}"))
}

fn fetch_all_sources(appid: u64, settings: &Settings) -> (Vec<SourcePlan>, Vec<Value>) {
    let (plans, failures, _) = fetch_sources_filtered(appid, settings, false, PlanSource::fetch);
    (plans, failures)
}

const RYUU_KEY_REJECTED: &str =
    "Ryuu rejected the API key. It may have expired; update or clear it in Settings.";

fn ryuu_error(error: crate::http::HttpError) -> String {
    match error.status {
        Some(401 | 403) => RYUU_KEY_REJECTED.to_string(),
        _ => error.to_string(),
    }
}

/// Automatic refreshes can skip quota-carrying sources (Hubcap and Ryuu).
fn fetch_sources_filtered(
    appid: u64,
    settings: &Settings,
    skip_quota: bool,
    mut fetch: impl FnMut(&PlanSource, u64) -> Result<String, String>,
) -> (Vec<SourcePlan>, Vec<Value>, bool) {
    let mut plans = Vec::new();
    let mut failures = Vec::new();
    let mut quota_sources_skipped = false;
    for source in sources(settings) {
        if skip_quota && matches!(source.kind, Kind::Hubcap(_) | Kind::Ryuu(_)) {
            quota_sources_skipped = true;
            continue;
        }
        match fetch(&source, appid) {
            Ok(lua) => {
                let plan = source.parse(&lua, appid);
                if plan.parsed.appid.is_none() {
                    failures.push(
                        json!({ "provider": source.name, "error": "the file has no app id" }),
                    );
                } else {
                    plans.push(plan);
                }
            }
            Err(error) => {
                let mut failure = json!({ "provider": source.name, "error": error });
                if matches!(source.kind, Kind::Custom { .. }) {
                    failure["custom"] = json!(true);
                }
                failures.push(failure);
            }
        }
    }
    (plans, failures, quota_sources_skipped)
}

pub(crate) fn prioritized_source_errors(failures: &[Value]) -> Vec<(u8, &str, &str)> {
    let mut errors: Vec<_> = failures
        .iter()
        .filter_map(|entry| {
            let provider = entry["provider"].as_str()?;
            let error = entry["error"].as_str()?;
            let priority = match (provider, error) {
                ("hubcap", crate::hubcap::KEY_REJECTED) | ("ryuu", RYUU_KEY_REJECTED) => 0,
                _ if entry["custom"] == true => 1,
                (
                    "catalog" | "manilua" | "steamtools" | "manilua_github" | "steamtools_github",
                    _,
                ) => 2,
                _ => 1,
            };
            Some((priority, provider, error))
        })
        .collect();
    errors.sort_by_key(|&(priority, _, _)| priority);
    errors
}

pub(crate) fn source_warning(priority: u8, provider: &str, error: &str) -> String {
    if priority == 0 {
        error.to_string()
    } else {
        format!("{provider}: {error}")
    }
}

fn import_keys(st: &mut state::State, plans: &[SourcePlan]) -> usize {
    let mut imported = 0;
    for plan in plans {
        for depot in &plan.parsed.depots {
            let Some(depot_id) = depot.get("depot_id").and_then(Value::as_u64) else {
                continue;
            };
            let key = depot.get("key").and_then(Value::as_str).unwrap_or("");
            if key.len() == 64 && st.depot_keys.get(&depot_id.to_string()) != Some(&key.to_string())
            {
                st.depot_keys.insert(depot_id.to_string(), key.to_string());
                imported += 1;
            }
        }
    }
    imported
}

fn catalog_depots(catalog: Option<&Value>, branch: &str) -> BTreeMap<u64, (String, Option<u64>)> {
    let mut out = BTreeMap::new();
    let Some(list) = catalog
        .and_then(|value| value.get("depots"))
        .and_then(Value::as_array)
    else {
        return out;
    };
    for depot in list {
        let Some(depot_id) = depot.get("depot_id").and_then(Value::as_u64) else {
            continue;
        };
        let Some(manifest) = crate::steam::pick_manifest(depot, branch) else {
            continue;
        };
        let gid = manifest.get("gid").and_then(Value::as_str).unwrap_or("");
        if gid.is_empty() {
            continue;
        }
        out.insert(
            depot_id,
            (
                gid.to_string(),
                manifest.get("size").and_then(Value::as_u64),
            ),
        );
    }
    out
}

/// `oslist` of every depot the catalog knows, keyed by depot id. An empty list
/// means the depot is platform-neutral. Depots missing from the catalog are not
/// in the map at all: they are shared redistributables or source-only entries.
fn catalog_oslists(catalog: Option<&Value>) -> BTreeMap<u64, Vec<String>> {
    let mut out = BTreeMap::new();
    let Some(list) = catalog
        .and_then(|value| value.get("depots"))
        .and_then(Value::as_array)
    else {
        return out;
    };
    for depot in list {
        let Some(depot_id) = depot.get("depot_id").and_then(Value::as_u64) else {
            continue;
        };
        let oslist: Vec<String> = depot
            .get("oslist")
            .and_then(Value::as_array)
            .map(|list| {
                list.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();
        out.insert(depot_id, oslist);
    }
    out
}

fn os_allows(oslist: &[String], os: &str) -> bool {
    oslist.is_empty() || oslist.iter().any(|value| value == os)
}

/// The platform this app is actually going to run on. A game with native depots
/// for the preferred OS uses them; a game without them runs through Proton, so
/// its Windows depots are the right ones and must stay.
fn effective_os(catalog: Option<&Value>, preferred: &str) -> String {
    let oslists = catalog_oslists(catalog);
    let has = |os: &str| {
        oslists
            .values()
            .any(|list| list.iter().any(|value| value == os))
    };
    if has(preferred) || !has("windows") {
        preferred.to_string()
    } else {
        "windows".to_string()
    }
}

fn has_usable_depot_key(depot: &Value) -> bool {
    depot["key"].as_str().is_some_and(|key| {
        key.len() == 64 && state::valid_key(key).is_some() && key.bytes().any(|byte| byte != b'0')
    })
}

struct ManifestCandidate<'a> {
    gid: &'a str,
    size: Option<u64>,
    keyed: bool,
    manifest_only: bool,
}

fn fresh_depots(
    plans: &[SourcePlan],
    catalog: Option<&Value>,
    branch: &str,
    os: &str,
) -> Vec<Value> {
    // A depot built for another OS must never enter the plan: platform depots
    // share file paths with the native ones (a macOS `launcher/dowser` next to
    // the Linux one), so mounting them overwrites the native files during the
    // download and the game cannot start. Depots the catalog does not list are
    // shared redistributables and are always kept.
    let oslists = catalog_oslists(catalog);
    let platform_ok = |depot_id: u64| match oslists.get(&depot_id) {
        Some(oslist) => os_allows(oslist, os),
        None => true,
    };
    let mut candidates: BTreeMap<u64, Vec<ManifestCandidate<'_>>> = BTreeMap::new();
    // The Steam catalog is authoritative for the branch. Manifest ids are random
    // 64-bit numbers, not a counter, so a bigger id is not a newer build: picking
    // the largest one across sources pinned the shared data depot to an old
    // build next to a current executable.
    let mut from_catalog: BTreeMap<u64, (String, Option<u64>)> = BTreeMap::new();
    if let Some(cat) = catalog {
        let cat_depots = catalog_depots(Some(cat), branch);
        for (depot_id, (gid, size)) in cat_depots {
            if !platform_ok(depot_id) {
                continue;
            }
            from_catalog.insert(depot_id, (gid, size));
        }
    }
    // Add plan source depots as candidates
    for plan in plans {
        for depot in &plan.parsed.depots {
            let Some(depot_id) = depot.get("depot_id").and_then(Value::as_u64) else {
                continue;
            };
            if !platform_ok(depot_id) {
                continue;
            }
            let gid = depot.get("gid").and_then(Value::as_str).unwrap_or("");
            if gid.is_empty() || !gid.chars().all(|ch| ch.is_ascii_digit()) {
                continue;
            }
            if plan.manifest_only_registry
                && (depot_id == 0 || !gid.parse::<u64>().is_ok_and(|gid| gid > 0))
            {
                continue;
            }
            candidates
                .entry(depot_id)
                .or_default()
                .push(ManifestCandidate {
                    gid,
                    size: depot.get("size").and_then(Value::as_u64),
                    keyed: has_usable_depot_key(depot),
                    manifest_only: plan.manifest_only_registry,
                });
        }
    }
    let mut out = Vec::new();
    for (depot_id, (gid, size)) in &from_catalog {
        let size = size.or_else(|| {
            candidates
                .get(depot_id)
                .and_then(|list| list.iter().find(|candidate| candidate.gid == gid))
                .and_then(|candidate| candidate.size)
        });
        out.push(json!({ "depot_id": depot_id, "gid": gid, "size": size }));
    }
    for (depot_id, list) in candidates {
        if from_catalog.contains_key(&depot_id) {
            continue;
        }
        let prefer_keyed = list.iter().any(|candidate| candidate.manifest_only);
        let rank = |candidate: &ManifestCandidate<'_>| {
            let gid = candidate.gid.parse::<u64>().unwrap_or(0);
            (prefer_keyed && candidate.keyed && gid != 0, gid)
        };
        let mut best = &list[0];
        for candidate in &list[1..] {
            if rank(candidate) > rank(best) {
                best = candidate;
            }
        }
        let mut entry = json!({ "depot_id": depot_id, "gid": best.gid, "size": best.size });
        // A manifest alone cannot establish that an unlisted depot is shared.
        if !oslists.contains_key(&depot_id) && list.iter().all(|candidate| candidate.manifest_only)
        {
            entry["requires_depot_key"] = json!(true);
        }
        out.push(entry);
    }
    out
}

fn preserve_previous(previous: &[Value], fresh: Vec<Value>) -> Vec<Value> {
    fresh
        .into_iter()
        .map(|mut entry| {
            let depot_id = entry.get("depot_id").and_then(Value::as_u64);
            if let Some(old) = previous
                .iter()
                .find(|old| old.get("depot_id").and_then(Value::as_u64) == depot_id)
            {
                if let Some(enabled) = old.get("enabled") {
                    entry["enabled"] = enabled.clone();
                }
                if let Some(disabled_for_missing_key) = old.get("disabled_for_missing_key") {
                    entry["disabled_for_missing_key"] = disabled_for_missing_key.clone();
                }
                if entry["size"].is_null() {
                    if let Some(size) = old.get("size") {
                        entry["size"] = size.clone();
                    }
                }
            }
            entry
        })
        .collect()
}

/// A depot with no key can never be mounted: Steam would retry an encrypted
/// mount and cancel the update with "content still encrypted". Keep the record
/// (a later key restores it) but switch it off so the renderer, the summary
/// and the doctor all agree on which depots are actually installable.
///
/// Depots the catalog does not list for this app are shared redistributables
/// (228981/228988 and friends): they are not encrypted, so they mount without
/// a key and must stay on.
fn sync_enabled(
    mut depots: Vec<Value>,
    keys: &BTreeMap<String, String>,
    own: Option<&BTreeSet<u64>>,
) -> Vec<Value> {
    for depot in depots.iter_mut() {
        let Some(id) = depot.get("depot_id").and_then(Value::as_u64) else {
            continue;
        };
        let keyed = keys
            .get(&id.to_string())
            .and_then(|key| state::valid_key(key))
            .is_some();
        // Without a catalog every keyless depot is treated as encrypted, so a
        // failed catalog fetch can never mount something undecryptable.
        let shared = !keyed
            && depot["requires_depot_key"] != true
            && own.is_some_and(|own| !own.contains(&id));
        if let Some(object) = depot.as_object_mut() {
            object.insert("enabled".into(), Value::Bool(keyed || shared));
            if !keyed && !shared {
                object
                    .entry("disabled_for_missing_key")
                    .or_insert(Value::Bool(true));
            } else {
                object.remove("disabled_for_missing_key");
            }
            if shared {
                object.insert("shared".into(), Value::Bool(true));
            } else {
                object.remove("shared");
            }
        }
    }
    depots
}

fn catalog_depot_ids(catalog: Option<&Value>) -> Option<BTreeSet<u64>> {
    catalog
        .and_then(|value| value.get("depots"))
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .filter_map(|depot| depot.get("depot_id").and_then(Value::as_u64))
                .collect::<BTreeSet<u64>>()
        })
        .filter(|set| !set.is_empty())
}

fn dlc_union(plans: &[SourcePlan]) -> Vec<u64> {
    plans
        .iter()
        .flat_map(|plan| plan.parsed.dlc.iter().copied())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

/// Everything a plan record needs, gathered before the state transaction.
struct PlanDraft {
    appid: u64,
    branch: String,
    depots: Vec<Value>,
    dlc: Vec<u64>,
    providers: Vec<String>,
    resolved: Option<String>,
    source_depots: usize,
    /// Depot ids the app's own catalog lists; anything else in the plan is a
    /// shared redistributable depot. None when the catalog is unavailable.
    own_depots: Option<BTreeSet<u64>>,
}

/// Persists a plan record from prepared depots and returns the summary payload.
fn save_plan(draft: PlanDraft, plans: &[SourcePlan]) -> Result<Value, String> {
    let PlanDraft {
        appid,
        branch,
        depots,
        dlc,
        providers,
        resolved,
        source_depots,
        own_depots,
    } = draft;
    state::update(|fresh| {
        require_new_install(appid)?;
        let keys = import_keys(fresh, plans);
        let created = !fresh.apps.contains_key(&appid.to_string());
        let previous = fresh
            .apps
            .get(&appid.to_string())
            .and_then(|record| record.get("depots"))
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let depots = preserve_previous(&previous, depots);
        let depots = sync_enabled(depots, &fresh.depot_keys, own_depots.as_ref());
        let missing: Vec<u64> = depots
            .iter()
            .filter(|depot| {
                !depot
                    .get("shared")
                    .and_then(Value::as_bool)
                    .unwrap_or(false)
            })
            .filter_map(|depot| depot.get("depot_id").and_then(Value::as_u64))
            .filter(|id| !fresh.depot_keys.contains_key(&id.to_string()))
            .collect();
        let source = if providers.len() == 1 {
            providers[0].clone()
        } else if providers.is_empty() {
            "catalog".to_string()
        } else {
            "multi".to_string()
        };
        if created {
            fresh.apps.insert(appid.to_string(), json!({
                "appid": appid,
                "name": resolved.unwrap_or_else(|| appid.to_string()),
                "branch": branch,
                "depots": depots,
                "dlc": dlc.clone(),
                "source": source,
                "sources": &providers,
                "fixes": { "ticket": "forge", "steam_id": "", "avatar": 0, "purchase_time": 0, "online_fix": false },
                "updated": crate::vfsys::stamp(),
            }));
        } else if let Some(record) = fresh.apps.get_mut(&appid.to_string()) {
            record["depots"] = Value::Array(depots);
            record["sources"] = json!(&providers);
            record["source"] = json!(source);
            record["updated"] = json!(crate::vfsys::stamp());
        }
        Ok(json!({
            "appid": appid,
            "keys": keys,
            "depots": source_depots,
            "created_plan": created,
            "missing_keys": missing,
            "dlc": dlc,
        }))
    })
}

// Steam can create the appmanifest during a source request. Check both before
// fetching and inside the save transaction, including partially installed games.
fn require_new_install(appid: u64) -> Result<(), String> {
    if crate::appmanifest::manifest_path(appid).is_some() {
        return Err(
            "Steam already manages this installation. Select Properties → DLC in Steam.".into(),
        );
    }
    require_plan_updates(appid)
}

pub fn fetch_plan(appid: u64, name_hint: Option<&str>) -> Result<Value, String> {
    fetch_plan_internal(appid, name_hint, false)?
        .ok_or_else(|| format!("no depot keys for {appid}"))
}

fn fetch_plan_internal(
    appid: u64,
    name_hint: Option<&str>,
    recover_keys: bool,
) -> Result<Option<Value>, String> {
    require_new_install(appid)?;
    let settings = state::load()?;
    let branch = settings
        .apps
        .get(&appid.to_string())
        .and_then(|record| record.get("branch"))
        .and_then(Value::as_str)
        .unwrap_or("public")
        .to_string();
    let catalog = crate::steam::catalog(appid).ok();
    let resolved = name_hint.map(str::to_string).or_else(|| {
        catalog.as_ref().and_then(|catalog| {
            catalog
                .get("name")
                .and_then(Value::as_str)
                .map(str::to_string)
        })
    });
    let label = resolved.clone().unwrap_or_else(|| format!("app {appid}"));
    if sources(&settings.settings).is_empty() {
        // Without depot keys Steam downloads nothing usable, so a keyless plan
        // is never written: the add fails and says what is missing.
        return Err(format!(
            "Not added: no key source is set up, so there are no depot keys for {label}. Add a Hubcap or Ryuu key in Settings."
        ));
    }
    let (plans, failures) = fetch_all_sources(appid, &settings.settings);
    if plans.is_empty() {
        let reasons = prioritized_source_errors(&failures)
            .into_iter()
            .map(|(priority, provider, error)| {
                if error
                    .to_ascii_lowercase()
                    .contains(&provider.to_ascii_lowercase())
                {
                    error.to_string()
                } else {
                    source_warning(priority, provider, error)
                }
            })
            .collect::<Vec<_>>()
            .join("; ");
        return Err(format!(
            "Not added: no depot keys for {label} ({reasons}). Nothing was written; try again once the source answers."
        ));
    }
    let existing_os = state::load().ok().and_then(|st| {
        st.apps
            .get(&appid.to_string())
            .and_then(|record| record.get("os").and_then(Value::as_str))
            .filter(|value| !value.trim().is_empty())
            .map(str::to_string)
    });
    let os = effective_os(
        catalog.as_ref(),
        existing_os
            .as_deref()
            .unwrap_or(&settings.settings.default_os),
    );
    let depots = fresh_depots(&plans, catalog.as_ref(), &branch, &os);
    if recover_keys && !has_recoverable_keys(&plans, &depots) {
        return Ok(None);
    }
    if depots.is_empty() {
        return Err(format!("no downloadable depots found for {appid}"));
    }
    let providers: Vec<String> = plans.iter().map(|plan| plan.name.clone()).collect();
    let dlc = dlc_union(&plans);
    let count = plans
        .iter()
        .map(|plan| plan.parsed.depots.len())
        .sum::<usize>();
    let own_depots = catalog_depot_ids(catalog.as_ref());
    let summary = save_plan(
        PlanDraft {
            appid,
            branch: branch.clone(),
            depots,
            dlc,
            providers: providers.clone(),
            resolved,
            source_depots: count,
            own_depots,
        },
        &plans,
    )?;
    let installed = write_script(appid).unwrap_or(false);
    Ok(Some(json!({
        "provider": providers.join("+"),
        "providers": providers,
        "summary": summary,
        "installed": installed,
        "failures": failures,
    })))
}

fn has_recoverable_keys(plans: &[SourcePlan], depots: &[Value]) -> bool {
    plans
        .iter()
        .flat_map(|plan| &plan.parsed.depots)
        .any(|depot| {
            has_usable_depot_key(depot)
                && depots
                    .iter()
                    .any(|entry| entry["depot_id"] == depot["depot_id"])
        })
}

fn parse_local_plan(
    raw: &[u8],
    path: &std::path::Path,
) -> Result<(crate::hubcap::Parsed, Option<crate::hubcap::Fetched>), String> {
    let mut archive = if raw.starts_with(b"PK") {
        Some(crate::hubcap::from_zip(raw).map_err(|error| error.to_string())?)
    } else {
        None
    };
    let text = match &archive {
        Some(archive) => &archive.lua,
        None => std::str::from_utf8(raw)
            .map_err(|_| "choose a .lua plan or a ZIP containing one".to_string())?,
    };
    let declared_owner = text
        .trim_start_matches('\u{feff}')
        .lines()
        .take(32)
        .find_map(|line| {
            line.trim()
                .strip_prefix("-- @appid ")?
                .trim()
                .parse::<u32>()
                .ok()
                .filter(|id| *id != 0)
        });
    let lua_path = archive
        .as_ref()
        .and_then(|archive| archive.lua_name.as_deref())
        .map(std::path::Path::new)
        .unwrap_or(path);
    let filename_owner = lua_path
        .file_stem()
        .and_then(|stem| stem.to_str())
        .and_then(|stem| stem.parse::<u32>().ok())
        .filter(|id| *id != 0);
    let mut parsed = crate::hubcap::parse_lua(text, declared_owner.map(u64::from));
    if let Some(filename_owner) = filename_owner
        .map(u64::from)
        .filter(|&id| declared_owner.is_none() && parsed.appid != Some(id))
    {
        if !parsed.dlc.contains(&filename_owner) {
            return Err(format!(
                "the Lua plan does not register the filename App ID {filename_owner}"
            ));
        }
        parsed.dlc.retain(|&id| id != filename_owner);
        if let Some(first_app) = parsed.appid.replace(filename_owner) {
            parsed.dlc.insert(0, first_app);
        }
    }
    if parsed.appid.is_none() || parsed.depots.is_empty() {
        return Err("the .lua plan must contain a game app ID and at least one depot".into());
    }
    if let Some(archive) = &mut archive {
        let pinned_files: BTreeSet<String> = parsed
            .depots
            .iter()
            .filter_map(|depot| {
                let depot_id = depot["depot_id"].as_u64()?;
                let gid = depot["gid"].as_str()?;
                Some(format!("{depot_id}_{gid}.manifest"))
            })
            .collect();
        archive
            .manifest_data
            .retain(|(name, _)| pinned_files.contains(name));
    }
    Ok((parsed, archive))
}

pub fn import_file(path: &std::path::Path) -> Result<(u64, String, usize), String> {
    let raw = std::fs::read(path).map_err(|error| format!("cannot read the plan: {error}"))?;
    let (parsed, archive) = parse_local_plan(&raw, path)?;
    let appid = parsed.appid.ok_or("the .lua plan has no game app ID")?;
    require_plan_updates(appid)?;
    let catalog = crate::steam::catalog(appid).ok();
    let (name, missing_keys) = state::update(|st| {
        require_plan_updates(appid)?;
        apply_local_plan(st, &parsed, appid, catalog.as_ref())
    })?;
    if let Some(archive) = archive {
        archive
            .cache_manifests()
            .map_err(|error| format!("plan saved, but manifests could not be cached: {error}"))?;
    }
    if !write_script(appid).map_err(|error| format!("plan saved, but not installed: {error}"))? {
        return Err("plan saved, but it could not be installed".into());
    }
    Ok((appid, name, missing_keys))
}

fn apply_local_plan(
    st: &mut state::State,
    parsed: &crate::hubcap::Parsed,
    appid: u64,
    catalog: Option<&Value>,
) -> Result<(String, usize), String> {
    let existing = st.apps.get(&appid.to_string());
    let catalog = catalog.or_else(|| existing.and_then(|record| record.get("catalog")));
    let preferred_os = existing
        .and_then(|record| record["os"].as_str())
        .filter(|os| !os.trim().is_empty())
        .unwrap_or(&st.settings.default_os);
    let os = effective_os(catalog, preferred_os);
    let oslists = catalog_oslists(catalog);
    let imported_ids: BTreeSet<u64> = parsed
        .depots
        .iter()
        .filter_map(|depot| depot["depot_id"].as_u64())
        .collect();
    let mut matching_platform = false;
    let mut other_platform = false;
    if let Some(depots) = catalog.and_then(|catalog| catalog["depots"].as_array()) {
        for depot in depots {
            let Some(id) = depot["depot_id"]
                .as_u64()
                .filter(|id| imported_ids.contains(id))
            else {
                continue;
            };
            if depot["shared_install"] == true
                || depot["dlc_appid"].as_u64().is_some_and(|id| id != 0)
                || depot["depot_from_app"].as_u64().is_some_and(|id| id != 0)
            {
                continue;
            }
            if let Some(list) = oslists.get(&id).filter(|list| !list.is_empty()) {
                if os_allows(list, &os) {
                    matching_platform = true;
                } else {
                    other_platform = true;
                }
            }
        }
    }
    if other_platform && !matching_platform {
        return Err(format!(
            "the plan has platform-specific depots, but none for {os}; choose a matching plan or change the target platform"
        ));
    }
    let depots: Vec<Value> = parsed
        .depots
        .iter()
        .filter(|depot| {
            depot["depot_id"]
                .as_u64()
                .and_then(|id| oslists.get(&id))
                .is_none_or(|list| os_allows(list, &os))
        })
        .map(|depot| {
            let mut entry = json!({
                "depot_id": depot["depot_id"],
                "size": depot["size"],
            });
            crate::pins::set_depot_pin(&mut entry, depot["gid"].as_str().unwrap_or_default());
            entry
        })
        .collect();
    if depots.is_empty() {
        return Err(format!("the plan has no depots for {os}"));
    }
    let stamp = crate::vfsys::stamp();
    crate::hubcap::apply_to_state(st, parsed, &stamp, None, false, true);
    let depots = sync_enabled(depots, &st.depot_keys, None);
    let missing_keys = depots
        .iter()
        .filter(|depot| depot["enabled"] == false)
        .count();
    let record = st
        .apps
        .get_mut(&appid.to_string())
        .ok_or("could not save the plan")?;
    record["depots"] = json!(depots);
    record["dlc"] = json!(parsed.dlc);
    record["source"] = json!("local");
    record["updated"] = json!(stamp);
    Ok((
        record["name"].as_str().unwrap_or_default().to_string(),
        missing_keys,
    ))
}

/// Rebuilds every saved plan from all sources and the current Steam catalog.
pub fn refresh_manifests() -> Result<Value, String> {
    refresh_filtered(None, true)
}

pub fn require_plan_updates(appid: u64) -> Result<(), String> {
    if crate::vfsys::disabled_path(appid).exists() {
        return Err("This game uses Steam updates. Check Downloads in Steam.".into());
    }
    Ok(())
}

/// Rebuilds one plan, for the per-row action in the Steam panel.
pub fn refresh_plan(appid: u64) -> Result<Value, String> {
    require_plan_updates(appid)?;
    refresh_filtered(Some(appid), true)
}

struct RefreshInput {
    appid: u64,
    catalog: Result<Value, String>,
    sources: Vec<SourcePlan>,
    failures: Vec<Value>,
    quota_sources_skipped: bool,
}

static REFRESH_ACTIVE: AtomicBool = AtomicBool::new(false);
static AUTO_STARTED: AtomicBool = AtomicBool::new(false);

struct RefreshGuard;

impl RefreshGuard {
    fn new() -> Result<Self, String> {
        if REFRESH_ACTIVE.swap(true, Ordering::SeqCst) {
            Err("a plan update is already running".into())
        } else {
            Ok(Self)
        }
    }
}

impl Drop for RefreshGuard {
    fn drop(&mut self) {
        REFRESH_ACTIVE.store(false, Ordering::SeqCst);
    }
}

fn preserve_cli_branch(record: &Value, changed: bool, explicit: bool) -> bool {
    !(changed
        || explicit
            && record["depots"]
                .as_array()
                .is_some_and(|depots| depots.iter().any(crate::pins::is_user_pinned)))
}

fn skip_quota_on_refresh(record: &Value, explicit: bool, now: u64) -> bool {
    if explicit {
        return false;
    }
    record["depots"].as_array().is_some_and(|depots| {
        !depots.is_empty() && depots.iter().all(|depot| depot["enabled"] == true)
    }) || record["quota_checked"]
        .as_str()
        .and_then(|value| value.parse::<u64>().ok())
        .is_some_and(|then| now.saturating_sub(then) < 86_400)
}

fn refresh_source_input(
    appid: u64,
    st: &state::State,
    explicit: bool,
    now: u64,
    catalog: Result<Value, String>,
    fetch: impl FnMut(&PlanSource, u64) -> Result<String, String>,
) -> (RefreshInput, bool) {
    let skip_quota = st
        .apps
        .get(&appid.to_string())
        .is_some_and(|record| skip_quota_on_refresh(record, explicit, now));
    let (sources, failures, quota_sources_skipped) =
        fetch_sources_filtered(appid, &st.settings, skip_quota, fetch);
    (
        RefreshInput {
            appid,
            catalog,
            sources,
            failures,
            quota_sources_skipped,
        },
        skip_quota,
    )
}

fn refresh_filtered(only: Option<u64>, explicit: bool) -> Result<Value, String> {
    let _guard = RefreshGuard::new()?;
    let st = state::load()?;
    let appids: Vec<u64> = st
        .apps
        .values()
        .filter_map(|record| record.get("appid").and_then(Value::as_u64))
        .filter(|appid| only.map(|value| value == *appid).unwrap_or(true))
        .filter(|appid| !crate::vfsys::disabled_path(*appid).exists())
        .collect();
    if appids.is_empty() {
        return Ok(
            json!({ "updated": 0, "scripts": 0, "snapshots": 0, "failures": [], "games_missing_keys": 0 }),
        );
    }
    let now = crate::vfsys::stamp().parse::<u64>().unwrap_or(0);
    // Network and source I/O happen outside the writer transaction. The merge
    // later reads the newest state, so edits made meanwhile are not overwritten.
    let mut asked = Vec::new();
    let inputs: Vec<RefreshInput> = appids
        .iter()
        .map(|&appid| {
            let (input, skip_quota) = refresh_source_input(
                appid,
                &st,
                explicit,
                now,
                crate::steam::catalog(appid),
                PlanSource::fetch,
            );
            if !skip_quota {
                asked.push(appid);
            }
            input
        })
        .collect();
    let (refreshed, snapshots, mut failures) = state::update(|fresh| {
        // A handoff may finish while a provider request is in flight.
        let inputs = inputs
            .into_iter()
            .filter(|input| !crate::vfsys::disabled_path(input.appid).exists())
            .collect();
        let report = merge_refresh_inputs(fresh, inputs);
        for appid in &asked {
            if crate::vfsys::disabled_path(*appid).exists() {
                continue;
            }
            if let Some(record) = fresh.apps.get_mut(&appid.to_string()) {
                record["quota_checked"] = json!(crate::vfsys::stamp());
            }
        }
        Ok(report)
    })?;
    state::with_current(|current| {
        let mut updated: BTreeSet<_> = refreshed.into_iter().collect();
        let mut rewritten = 0;
        let mut games_missing_keys = 0;
        for appid in appids {
            if crate::vfsys::disabled_path(appid).exists() {
                continue;
            }
            let Some(record) = current.apps.get(&appid.to_string()) else {
                continue;
            };
            if has_missing_keys(current, record) {
                games_missing_keys += 1;
            }
            let path = crate::vfsys::script_path(appid);
            let text = crate::lua::render_record(record, &current.depot_keys);
            let preserve_branch = preserve_cli_branch(record, updated.contains(&appid), explicit);
            match crate::vfsys::sync_installed_script(&path, &text, preserve_branch) {
                Ok(true) => {
                    updated.insert(appid);
                    rewritten += 1;
                }
                Ok(false) => {}
                Err(error) => failures.push(json!({ "appid": appid, "error": error })),
            }
        }
        Ok(
            json!({ "updated": updated.len(), "scripts": rewritten, "snapshots": snapshots, "failures": failures, "games_missing_keys": games_missing_keys }),
        )
    })
}

fn has_missing_keys(st: &state::State, record: &Value) -> bool {
    state::app_summary(st, record)["missing_keys"]
        .as_array()
        .is_some_and(|keys| !keys.is_empty())
}

fn merge_refresh_inputs(
    st: &mut state::State,
    inputs: Vec<RefreshInput>,
) -> (Vec<u64>, usize, Vec<Value>) {
    let mut snapshots = 0;
    let mut failures: Vec<Value> = Vec::new();
    let mut refreshed: Vec<u64> = Vec::new();
    for input in inputs {
        let RefreshInput {
            appid,
            catalog,
            sources,
            failures: source_failures,
            quota_sources_skipped,
        } = input;
        failures.extend(source_failures);
        let keys_changed = import_keys(st, &sources);
        let keyed_now = st.depot_keys.clone();
        let provider_names: Vec<String> = sources.iter().map(|plan| plan.name.clone()).collect();
        let Some(record) = st.apps.get_mut(&appid.to_string()) else {
            continue;
        };
        let branch = record
            .get("branch")
            .and_then(Value::as_str)
            .unwrap_or("public")
            .to_string();
        let catalog = match catalog {
            Ok(catalog) => Some(catalog),
            Err(error) => match record.get("catalog").filter(|value| value.is_object()) {
                Some(snapshot) => {
                    snapshots += 1;
                    Some(snapshot.clone())
                }
                None if sources.is_empty() => {
                    failures.push(json!({ "appid": appid, "error": error }));
                    continue;
                }
                None => None,
            },
        };
        let previous = record
            .get("depots")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let preferred_os = record
            .get("os")
            .and_then(Value::as_str)
            .filter(|value| !value.trim().is_empty())
            .unwrap_or(&st.settings.default_os);
        let os = effective_os(catalog.as_ref(), preferred_os);
        let latest = fresh_depots(&sources, catalog.as_ref(), &branch, &os);
        let own = catalog_depot_ids(catalog.as_ref());
        // An explicit os override is a user decision to reshape the plan — a
        // Proton switch needs the Windows depots even though they were never
        // mounted before — so the previous-membership scope does not apply.
        let os_override = record
            .get("os")
            .and_then(Value::as_str)
            .is_some_and(|value| !value.trim().is_empty());
        let mut scoped = if previous.is_empty() || os_override {
            latest
        } else {
            latest
                .into_iter()
                .filter(|entry| {
                    let depot_id = entry.get("depot_id").and_then(Value::as_u64);
                    let outside_catalog = own
                        .as_ref()
                        .is_some_and(|own| depot_id.is_some_and(|id| !own.contains(&id)));
                    outside_catalog
                        || previous
                            .iter()
                            .any(|old| old.get("depot_id").and_then(Value::as_u64) == depot_id)
                })
                .collect()
        };
        let keep_unreported = quota_sources_skipped
            || (!os_override && sources.iter().any(|source| source.manifest_only_registry));
        if keep_unreported {
            let oslists = catalog_oslists(catalog.as_ref());
            let reported: BTreeSet<_> = scoped
                .iter()
                .filter_map(|entry| entry["depot_id"].as_u64())
                .collect();
            scoped.extend(
                previous
                    .iter()
                    .filter(|depot| {
                        depot["depot_id"].as_u64().is_some_and(|id| {
                            !reported.contains(&id)
                                && oslists.get(&id).is_none_or(|list| os_allows(list, &os))
                        })
                    })
                    .cloned(),
            );
        }
        let has_user_pins = previous.iter().any(crate::pins::is_user_pinned);
        if has_user_pins {
            let oslists = catalog_oslists(catalog.as_ref());
            for pin in previous
                .iter()
                .filter(|pin| crate::pins::is_user_pinned(pin))
            {
                let Some(id) = pin["depot_id"].as_u64() else {
                    continue;
                };
                if oslists.get(&id).is_some_and(|list| !os_allows(list, &os)) {
                    continue;
                }
                if let Some(entry) = scoped.iter_mut().find(|depot| depot["depot_id"] == id) {
                    *entry = pin.clone();
                } else {
                    scoped.push(pin.clone());
                }
            }
        }
        if quota_sources_skipped {
            let positions: BTreeMap<_, _> = previous
                .iter()
                .enumerate()
                .filter_map(|(index, depot)| Some((depot["depot_id"].as_u64()?, index)))
                .collect();
            scoped.sort_by_key(|depot| {
                depot["depot_id"]
                    .as_u64()
                    .and_then(|id| positions.get(&id).copied())
                    .unwrap_or(usize::MAX)
            });
        } else if keep_unreported || has_user_pins {
            scoped.sort_by_key(|depot| depot["depot_id"].as_u64());
        }
        let planned = preserve_previous(&previous, scoped);
        let planned = sync_enabled(planned, &keyed_now, own.as_ref());
        if planned.is_empty() {
            failures.push(json!({ "appid": appid, "error": "no downloadable depots in the catalog or sources" }));
            continue;
        }
        if planned != previous {
            record["depots"] = Value::Array(planned);
            record["updated"] = json!(crate::vfsys::stamp());
            refreshed.push(appid);
        } else if keys_changed > 0 {
            // A new key still needs a script rewrite even when no gid moved.
            refreshed.push(appid);
        }
        record["sources"] = json!(provider_names);
    }
    (refreshed, snapshots, failures)
}

/// Compatibility wrapper for the pure merge tests and offline callers.
#[cfg(test)]
fn merge_refresh(
    st: &mut state::State,
    catalogs: Vec<(u64, Result<Value, String>)>,
) -> (Vec<u64>, usize, Vec<Value>) {
    let inputs = catalogs
        .into_iter()
        .map(|(appid, catalog)| RefreshInput {
            appid,
            catalog,
            sources: Vec::new(),
            failures: Vec::new(),
            quota_sources_skipped: false,
        })
        .collect();
    merge_refresh_inputs(st, inputs)
}

/// One refresh on server start and then every thirty minutes. Steam starting the
/// companion server therefore also starts a freshness pass.
/// Remembers why a game has no keys (shown in System) or clears it.
fn record_key_error(appid: u64, reason: Option<&str>) {
    let _ = state::update(|state| {
        if let Some(record) = state
            .apps
            .get_mut(&appid.to_string())
            .and_then(Value::as_object_mut)
        {
            match reason {
                Some(reason) => {
                    record.insert("key_error".into(), Value::String(reason.to_string()));
                }
                None => {
                    record.remove("key_error");
                }
            }
        }
        Ok(())
    });
}

fn needs_keyless_recovery(current: &state::State, record: &Value) -> bool {
    let depots = record["depots"].as_array().map_or(&[][..], Vec::as_slice);
    if matches!(record["source"].as_str(), Some("local" | "import"))
        || depots.iter().any(crate::pins::is_user_pinned)
    {
        return false;
    }
    record["source"] == "catalog"
        || (depots
            .iter()
            .any(|depot| depot["disabled_for_missing_key"] == true)
            && depots.iter().all(|depot| {
                depot["depot_id"]
                    .as_u64()
                    .and_then(|id| current.depot_keys.get(&id.to_string()))
                    .and_then(|key| state::valid_key(key))
                    .is_none()
            }))
}

/// Retry catalog-only and manifest-only plans until a source supplies depot keys.
fn retry_keyless() {
    let Ok(current) = state::load() else { return };
    if !current.settings.background_plan_updates() {
        return;
    }
    let keyless: Vec<u64> = current
        .apps
        .values()
        .filter(|record| needs_keyless_recovery(&current, record))
        .filter_map(|record| record.get("appid").and_then(Value::as_u64))
        .collect();
    if keyless.is_empty() || sources(&current.settings).is_empty() {
        return;
    }
    for appid in keyless {
        if require_new_install(appid).is_err() {
            continue;
        }
        match fetch_plan_internal(appid, None, true) {
            Ok(Some(_)) => {
                record_key_error(appid, None);
                eprintln!("plans: keys found for {appid}");
            }
            Ok(None) => eprintln!("plans: still no keys for {appid}"),
            Err(error) => eprintln!("plans: retry for {appid} failed: {error}"),
        }
    }
}

pub fn start_auto_update() {
    if AUTO_STARTED.swap(true, Ordering::SeqCst) {
        return;
    }
    std::thread::spawn(|| {
        std::thread::sleep(std::time::Duration::from_secs(5));
        loop {
            let enabled = state::load()
                .map(|state| state.settings.background_plan_updates())
                .unwrap_or(false);
            if enabled {
                match refresh_filtered(None, false) {
                    Ok(report) => eprintln!(
                        "plans: auto update: {} changed, {} script(s), {} failure(s)",
                        report.get("updated").and_then(Value::as_u64).unwrap_or(0),
                        report.get("scripts").and_then(Value::as_u64).unwrap_or(0),
                        report
                            .get("failures")
                            .and_then(Value::as_array)
                            .map(Vec::len)
                            .unwrap_or(0)
                    ),
                    Err(error) => eprintln!("plans: auto update failed: {error}"),
                }
                retry_keyless();
            }
            std::thread::sleep(std::time::Duration::from_secs(30 * 60));
        }
    });
}

/// Rewrites the installed script from the saved plan, so keys that arrived after
/// the plan was created are picked up too.
pub fn write_script(appid: u64) -> Result<bool, String> {
    state::with_current(|st| {
        if crate::vfsys::disabled_path(appid).exists() {
            return Ok(false);
        }
        let Some(record) = st.apps.get(&appid.to_string()) else {
            return Ok(false);
        };
        let text = crate::lua::render_record(record, &st.depot_keys);
        crate::vfsys::write_script(appid, &text, true).map(|_| true)
    })
}

/// Re-push every saved app through the depot pipeline. Any keys Steam already
/// resolved are read from config.vdf first and merged into state, so a rerun
/// can never drop a depot behind a key it recovered on its own. Apps without
/// a key stay in the plan and get skipped, not hidden.
pub fn repel_all() -> Vec<Value> {
    let Ok(st) = state::load() else {
        return Vec::new();
    };
    let config_keys = steamctl::root()
        .and_then(|root| std::fs::read_to_string(root.join("config/config.vdf")).ok())
        .map(|text| crate::depots::read_config_keys(&text))
        .unwrap_or_default();
    if !config_keys.is_empty() {
        let _ = state::update(|fresh| {
            for (depot, key) in &config_keys {
                if !fresh.depot_keys.contains_key(&depot.to_string()) {
                    state::set_key(fresh, *depot, Some(key));
                }
            }
            Ok(())
        });
    }
    let options = crate::depots::Options {
        install: true,
        sync_acf: true,
        refresh: false,
    };
    let mut out = Vec::new();
    for appid in st.apps.keys() {
        let Some(appid) = appid.parse::<u64>().ok() else {
            continue;
        };
        match crate::depots::run(appid, &options) {
            Ok(report) => out.push(json!({
                "appid": appid,
                "pinned": report.get("pinned"),
                "missing_keys": report.get("missing_keys"),
                "missing_gids": report.get("missing_gids"),
            })),
            Err(error) => out.push(json!({ "appid": appid, "error": error })),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::path::Path;

    const IMPORT_LUA: &str = "\u{feff}addappid(620)\naddappid(621, 1, \"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\")\nsetManifestid(621, \"9044256803759256265\", 1200)\n";

    #[test]
    fn steam_updates_take_priority_over_saved_background_preferences() {
        let mut settings: state::Settings = serde_json::from_value(json!({
            "auto_update_plans": true
        }))
        .unwrap();
        assert!(!settings.background_plan_updates());
        settings.follow_steam_updates = false;
        assert!(settings.background_plan_updates());
        settings.auto_update_plans = false;
        assert!(!settings.background_plan_updates());
    }

    #[test]
    fn manual_refresh_queries_configured_quota_sources_even_for_enabled_depots() {
        let mut st = state::State::default();
        st.settings.hubcap_key = "hubcap-test-key".into();
        st.settings.ryuu_key = "ryuu-test-key".into();
        st.apps.insert(
            "620".into(),
            json!({
                "appid": 620, "depots": [{"enabled": true}], "quota_checked": "1000"
            }),
        );
        let queried = |explicit, now| {
            let mut names = Vec::new();
            refresh_source_input(620, &st, explicit, now, Ok(json!({})), |source, appid| {
                assert_eq!(appid, 620);
                if matches!(source.kind, Kind::Hubcap(_) | Kind::Ryuu(_)) {
                    names.push(source.name.clone());
                }
                Ok("addappid(620)".into())
            });
            names
        };
        assert_eq!(queried(true, 1001), ["hubcap", "ryuu"]);
        assert!(queried(false, 1001).is_empty());
        assert!(queried(false, 1000 + 86_400).is_empty());
        st.apps.get_mut("620").unwrap()["depots"][0]["enabled"] = json!(false);
        assert!(skip_quota_on_refresh(&st.apps["620"], false, 1001));
        assert!(!skip_quota_on_refresh(
            &st.apps["620"],
            false,
            1000 + 86_400
        ));
        assert!(!skip_quota_on_refresh(&st.apps["620"], true, 1001));
    }

    #[test]
    fn background_refresh_preserves_depots_reported_only_by_quota_sources() {
        let mut st = state::State::default();
        st.settings.manilua_disabled = true;
        st.settings.steamtools_disabled = true;
        st.settings.manilua_github_disabled = true;
        st.settings.steamtools_github_disabled = true;
        st.settings.hubcap_key = "hubcap-test-key".into();
        st.settings.ryuu_key = "ryuu-test-key".into();
        st.depot_keys.insert("621".into(), "a".repeat(64));
        st.apps.insert(
            "620".into(),
            json!({
                "appid": 620, "depots": [{"depot_id": 621, "gid": "100", "enabled": true}]
            }),
        );
        let catalog = |gid| {
            Ok(json!({
                "depots": [{"depot_id": 621, "manifests": {"public": {"gid": gid}}}]
            }))
        };
        let (manual, _) = refresh_source_input(
            620,
            &st,
            true,
            1000,
            catalog("200"),
            |source, _| {
                let (depot, gid) = match source.kind {
                    Kind::Hubcap(_) => (622, 300),
                    Kind::Ryuu(_) => (623, 400),
                    _ => return Ok("addappid(620)".into()),
                };
                let key = "a".repeat(64);
                Ok(format!("addappid(620)\naddappid({depot}, 1, \"{key}\")\nsetmanifestid({depot}, \"{gid}\", 50)"))
            },
        );
        merge_refresh_inputs(&mut st, vec![manual]);
        let saved = st.apps["620"]["depots"].as_array().unwrap().clone();
        assert_eq!(
            &saved[1..],
            &[
                json!({"depot_id": 622, "gid": "300", "size": 50, "enabled": true}),
                json!({"depot_id": 623, "gid": "400", "size": 50, "enabled": true}),
            ]
        );

        let (background, _) =
            refresh_source_input(620, &st, false, 1001, catalog("201"), |source, _| {
                assert!(!matches!(source.kind, Kind::Hubcap(_) | Kind::Ryuu(_)));
                Ok("addappid(620)".into())
            });
        let (refreshed, _, failures) = merge_refresh_inputs(&mut st, vec![background]);
        assert_eq!(refreshed, vec![620]);
        assert!(failures.is_empty());
        let depots = st.apps["620"]["depots"].as_array().unwrap();
        assert_eq!(depots[0]["gid"], "201");
        assert_eq!(&depots[1..], &saved[1..]);
    }

    #[test]
    fn quota_skipped_refresh_preserves_depot_order_and_leaves_plan_unchanged() {
        let mut st = state::State::default();
        for id in ["621", "622"] {
            st.depot_keys.insert(id.into(), "a".repeat(64));
        }
        let saved = json!([
            {"depot_id": 622, "gid": "200", "size": null, "enabled": true},
            {"depot_id": 621, "gid": "300", "size": 50, "enabled": true}
        ]);
        st.apps.insert(
            "620".into(),
            json!({"appid": 620, "depots": saved, "updated": "1000"}),
        );
        let (refreshed, _, failures) = merge_refresh_inputs(
            &mut st,
            vec![RefreshInput {
                appid: 620,
                catalog: Ok(json!({
                    "depots": [{"depot_id": 622, "manifests": {"public": {"gid": "200"}}}]
                })),
                sources: vec![],
                failures: vec![],
                quota_sources_skipped: true,
            }],
        );
        assert!(failures.is_empty());
        assert!(refreshed.is_empty());
        let record = &st.apps["620"];
        assert_eq!(record["depots"], saved);
        assert_eq!(record["updated"], "1000");
        assert!(preserve_cli_branch(record, refreshed.contains(&620), false));
    }

    #[test]
    fn ryuu_explains_auth_rejections() {
        for status in [401, 403] {
            assert_eq!(
                ryuu_error(ureq::Error::StatusCode(status).into()),
                "Ryuu rejected the API key. It may have expired; update or clear it in Settings."
            );
        }
    }

    #[test]
    fn refresh_reports_depots_disabled_for_missing_keys() {
        let mut state = state::State::default();
        let record = json!({"appid": 620, "depots": [
            {"depot_id": 621, "enabled": false, "disabled_for_missing_key": true},
            {"depot_id": 622, "enabled": true, "shared": true}
        ]});
        assert!(has_missing_keys(&state, &record));
        state.depot_keys.insert("621".into(), "a".repeat(64));
        assert!(!has_missing_keys(&state, &record));
    }

    #[test]
    fn api_key_free_registry_accepts_real_pins_but_not_placeholders() {
        let pins = "addappid(620)\nsetmanifestid(621, \"200\", 42)";
        assert!(validate_registry_lua(pins, "registry").is_ok());
        assert!(
            validate_registry_lua("addappid(620)\nsetmanifestid(621, \"0\")", "registry").is_err()
        );
        assert!(validate_registry_lua(
            &format!("{pins}\naddappid(621, 1, \"{}\")", "0".repeat(64)),
            "registry"
        )
        .is_err());
        assert!(validate_registry_lua("addappid(620)", "registry").is_err());
    }

    #[test]
    fn manifest_only_registry_updates_saved_pins_without_enabling_encrypted_depots() {
        let registry = PlanSource {
            name: "manilua".into(),
            kind: Kind::Manilua,
        };
        let lua = "addappid(620)\naddappid(990)\nsetmanifestid(621, \"200\", 42)\nsetmanifestid(622, \"300\")";
        let plan = registry.parse(lua, 620);
        assert!(plan.parsed.dlc.is_empty());
        let catalog = json!({"depots": [{"depot_id": 621, "manifests": {}}]});
        let mut state = state::State::default();
        state.apps.insert(
            "620".into(),
            json!({"appid": 620, "depots": [
                {"depot_id": 621, "gid": "100", "enabled": false, "disabled_for_missing_key": true}
            ]}),
        );

        let (refreshed, _, failures) = merge_refresh_inputs(
            &mut state,
            vec![RefreshInput {
                appid: 620,
                catalog: Ok(catalog),
                sources: vec![plan],
                failures: vec![json!({"provider": "hubcap", "error": crate::hubcap::KEY_REJECTED})],
                quota_sources_skipped: false,
            }],
        );
        assert_eq!(refreshed, vec![620]);
        assert_eq!(failures[0]["provider"], "hubcap");
        assert!(state.depot_keys.is_empty());
        assert_eq!(
            state.apps["620"]["depots"],
            json!([
                {"depot_id": 621, "gid": "200", "size": 42, "enabled": false, "disabled_for_missing_key": true},
                {"depot_id": 622, "gid": "300", "size": null, "enabled": false, "disabled_for_missing_key": true, "requires_depot_key": true}
            ])
        );
    }

    #[test]
    fn manifest_only_pin_is_kept_when_steam_omits_a_depot_without_manifests() {
        let raw = json!({"depots": {"621": {"manifests": {"public": {"gid": "200"}}}, "622": {}}});
        let catalog = json!({"depots": crate::steam::parse_depots(raw.get("depots"))});
        assert_eq!(catalog["depots"].as_array().unwrap().len(), 1);
        let source = PlanSource {
            name: "manilua".into(),
            kind: Kind::Manilua,
        }
        .parse("addappid(620)\nsetmanifestid(622, \"300\")", 620);
        let depots = fresh_depots(&[source], Some(&catalog), "public", "linux");
        let depots = sync_enabled(
            depots,
            &BTreeMap::new(),
            catalog_depot_ids(Some(&catalog)).as_ref(),
        );
        assert_eq!(depots[1]["depot_id"], 622);
        assert_eq!(depots[1]["gid"], "300");
        assert_eq!(depots[1]["enabled"], false);
    }

    #[test]
    fn successful_catalog_with_no_usable_manifests_keeps_only_valid_registry_pins() {
        let raw = json!({"depots": {"621": {"manifests": {"public": {}}}}});
        let catalog = json!({"depots": crate::steam::parse_depots(raw.get("depots"))});
        assert_eq!(catalog["depots"], json!([]));
        let source = PlanSource { name: "manilua".into(), kind: Kind::Manilua }.parse(
            "addappid(620)\nsetmanifestid(621, \"300\")\nsetmanifestid(622, \"00\")\nsetmanifestid(623, \"18446744073709551616\")",
            620,
        );
        let depots = fresh_depots(&[source], Some(&catalog), "public", "linux");
        assert_eq!(depots.len(), 1);
        assert_eq!(depots[0]["depot_id"], 621);
        assert_eq!(depots[0]["gid"], "300");
    }

    #[test]
    fn keyed_manifest_beats_larger_registry_pin_when_steam_omits_the_depot() {
        let catalog = json!({"depots": []});
        let registry = PlanSource {
            name: "manilua".into(),
            kind: Kind::Manilua,
        }
        .parse("addappid(620)\nsetmanifestid(621, \"300\", 30)", 620);
        let key = "a".repeat(64);
        let keyed = PlanSource {
            name: "steamtools".into(),
            kind: Kind::Steamtools,
        }
        .parse(
            &format!("addappid(620)\naddappid(621, 1, \"{key}\")\nsetmanifestid(621, \"200\", 20)"),
            620,
        );
        let depots = fresh_depots(&[registry, keyed], Some(&catalog), "public", "linux");
        assert_eq!(
            depots,
            vec![json!({"depot_id": 621, "gid": "200", "size": 20})]
        );
    }

    #[test]
    fn registry_pin_beats_keyed_zero_manifest() {
        let catalog = json!({"depots": []});
        let registry = PlanSource {
            name: "manilua".into(),
            kind: Kind::Manilua,
        }
        .parse("addappid(620)\nsetmanifestid(621, \"300\", 30)", 620);
        let key = "a".repeat(64);
        let keyed = PlanSource {
            name: "steamtools".into(),
            kind: Kind::Steamtools,
        }
        .parse(
            &format!("addappid(620)\naddappid(621, 1, \"{key}\")\nsetmanifestid(621, \"0\", 20)"),
            620,
        );
        assert_eq!(keyed.parsed.depots[0]["gid"], "0");
        let depots = fresh_depots(&[keyed, registry], Some(&catalog), "public", "linux");
        assert_eq!(
            depots,
            vec![json!({"depot_id": 621, "gid": "300", "size": 30})]
        );
    }

    #[test]
    fn partial_manifest_only_refresh_keeps_unreported_saved_depots() {
        let mut state = state::State::default();
        state.depot_keys.insert("622".into(), "a".repeat(64));
        let unreported = json!({"depot_id": 622, "gid": "150", "size": 80, "enabled": true});
        state.apps.insert(
            "620".into(),
            json!({"appid": 620, "depots": [
                {"depot_id": 621, "gid": "100", "enabled": false, "disabled_for_missing_key": true},
                unreported
            ]}),
        );
        let source = PlanSource {
            name: "manilua".into(),
            kind: Kind::Manilua,
        }
        .parse("addappid(620)\nsetmanifestid(621, \"200\")", 620);
        let (refreshed, _, failures) = merge_refresh_inputs(
            &mut state,
            vec![RefreshInput {
                appid: 620,
                catalog: Err("Steam catalog unavailable".into()),
                sources: vec![source],
                failures: vec![],
                quota_sources_skipped: false,
            }],
        );
        assert_eq!(refreshed, vec![620]);
        assert!(failures.is_empty());
        assert_eq!(state.apps["620"]["depots"][0]["gid"], "200");
        assert_eq!(state.apps["620"]["depots"][1], unreported);
    }

    #[test]
    fn manifest_only_plan_remains_eligible_until_a_source_returns_keys() {
        let registry = PlanSource {
            name: "manilua".into(),
            kind: Kind::Manilua,
        };
        let initial = registry.parse("addappid(620)\nsetmanifestid(621, \"200\")", 620);
        let mut state = state::State::default();
        let depots = fresh_depots(std::slice::from_ref(&initial), None, "public", "linux");
        assert!(!has_recoverable_keys(&[initial], &depots));
        let depots = sync_enabled(depots, &state.depot_keys, None);
        let record = json!({"appid": 620, "source": "manilua", "depots": depots});
        assert!(needs_keyless_recovery(&state, &record));

        let key = "a".repeat(64);
        let later = registry.parse(
            &format!("addappid(620)\naddappid(621, 1, \"{key}\")\nsetmanifestid(621, \"200\")"),
            620,
        );
        assert!(has_recoverable_keys(std::slice::from_ref(&later), &depots));
        assert_eq!(import_keys(&mut state, &[later]), 1);
        assert!(!needs_keyless_recovery(&state, &record));
    }

    #[test]
    fn keyless_recovery_skips_imported_and_user_pinned_plans() {
        let state = state::State::default();
        for source in ["local", "import"] {
            let record = json!({"appid": 620, "source": source, "depots": [
                {"depot_id": 621, "gid": "200", "enabled": false, "disabled_for_missing_key": true}
            ]});
            assert!(!needs_keyless_recovery(&state, &record));
        }
        for source in ["catalog", "manilua"] {
            let mut depot =
                json!({"depot_id": 621, "enabled": false, "disabled_for_missing_key": true});
            crate::pins::set_depot_pin(&mut depot, "200");
            let record = json!({"appid": 620, "source": source, "depots": [depot]});
            assert!(!needs_keyless_recovery(&state, &record));
        }
    }

    #[test]
    fn local_plan_supplies_app_id_keys_and_pins() {
        let (parsed, archive) =
            parse_local_plan(IMPORT_LUA.as_bytes(), Path::new("plan.lua")).unwrap();
        assert!(archive.is_none());
        assert_eq!(parsed.appid, Some(620));
        let mut state = state::State::default();
        assert_eq!(
            apply_local_plan(&mut state, &parsed, 620, None).unwrap(),
            ("620".into(), 0)
        );
        let script = crate::lua::render_record(&state.apps["620"], &state.depot_keys);
        assert!(script.contains("addappid(620)"));
        assert!(script.contains("addappid(621, 1, \"aaaaaaaa"));
        assert!(script.contains("setmanifestid(621, \"9044256803759256265\", 1200)"));

        state.apps.get_mut("620").unwrap()["depots"] = json!([]);
        apply_local_plan(&mut state, &parsed, 620, None).unwrap();
        assert_eq!(state.apps["620"]["depots"][0]["enabled"], true);
    }

    #[test]
    fn local_import_summary_counts_depots_suppressed_for_missing_keys() {
        let lua = format!("{IMPORT_LUA}setManifestid(622, \"42\")\nsetManifestid(623, \"43\")\n");
        let (parsed, _) = parse_local_plan(lua.as_bytes(), Path::new("620.lua")).unwrap();
        let mut state = state::State::default();
        let (_, missing) = apply_local_plan(&mut state, &parsed, 620, None).unwrap();
        assert_eq!(missing, 2);
        let record = &state.apps["620"];
        assert_eq!(record["depots"][1]["enabled"], false);
        assert_eq!(record["depots"][1]["disabled_for_missing_key"], true);
        assert_eq!(
            state::app_summary(&state, record)["missing_keys"],
            json!([622, 623])
        );
    }

    #[test]
    fn local_archive_keeps_the_plan_and_manifest_together() {
        let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        let options = zip::write::SimpleFileOptions::default();
        zip.start_file("620.lua", options).unwrap();
        let lua = format!(
            "addappid(650)\n{}",
            IMPORT_LUA.trim_start_matches('\u{feff}')
        );
        zip.write_all(lua.as_bytes()).unwrap();
        let manifest = [0xd0, 0x17, 0xf6, 0x71];
        zip.start_file("depotcache/621_9044256803759256265.manifest", options)
            .unwrap();
        zip.write_all(&manifest).unwrap();
        for name in ["620_9044256803759256265.manifest", "621_1234.manifest"] {
            zip.start_file(name, options).unwrap();
            zip.write_all(&manifest).unwrap();
        }
        let raw = zip.finish().unwrap().into_inner();
        let (parsed, archive) = parse_local_plan(&raw, Path::new("plan.zip")).unwrap();
        assert_eq!(parsed.appid, Some(620));
        assert!(parsed.dlc.contains(&650));
        assert_eq!(
            archive.unwrap().manifest_data,
            vec![("621_9044256803759256265.manifest".into(), manifest.to_vec())]
        );
        assert!(parse_local_plan(&manifest, Path::new("file.manifest")).is_err());
    }

    #[test]
    fn refresh_preserves_imported_pins_and_sizes() {
        let lua = format!("{IMPORT_LUA}addappid(622, 1, \"{}\")\n", "b".repeat(64));
        let (parsed, _) = parse_local_plan(lua.as_bytes(), Path::new("620.lua")).unwrap();
        let mut state = state::State::default();
        apply_local_plan(&mut state, &parsed, 620, None).unwrap();
        for gid in ["43", "44"] {
            let catalog = json!({"depots": [
                {"depot_id": 621, "manifests": {"public": {"gid": "42", "size": 9000}}},
                {"depot_id": 622, "manifests": {"public": {"gid": gid, "size": 1000}}}
            ]});
            let (_, _, failures) = merge_refresh(&mut state, vec![(620, Ok(catalog))]);
            assert!(failures.is_empty());
            assert_eq!(state.apps["620"]["depots"][0]["gid"], "9044256803759256265");
            assert_eq!(state.apps["620"]["depots"][0]["size"], 1200);
            assert_eq!(state.apps["620"]["depots"][1]["gid"], gid);
        }
    }

    #[test]
    fn manual_pin_on_an_unpinned_import_survives_refresh_until_cleared() {
        let lua = format!("addappid(620)\naddappid(621, 1, \"{}\")\n", "b".repeat(64));
        let (parsed, _) = parse_local_plan(lua.as_bytes(), Path::new("620.lua")).unwrap();
        let mut state = state::State::default();
        apply_local_plan(&mut state, &parsed, 620, None).unwrap();
        let catalog = json!({"depots": [
            {"depot_id": 621, "manifests": {"public": {"gid": "42"}}}
        ]});
        let (_, _, failures) = merge_refresh(&mut state, vec![(620, Ok(catalog.clone()))]);
        assert!(failures.is_empty());
        assert_eq!(state.apps["620"]["depots"][0]["gid"], "42");
        let installed = crate::lua::render_record(&state.apps["620"], &state.depot_keys);
        crate::pins::set_pin(&mut state, 620, 621, Some("17")).unwrap();
        let (refreshed, _, failures) = merge_refresh(&mut state, vec![(620, Ok(catalog.clone()))]);
        assert!(failures.is_empty());
        assert!(refreshed.is_empty());
        assert_eq!(state.apps["620"]["depots"][0]["gid"], "17");
        let desired = crate::lua::render_record(&state.apps["620"], &state.depot_keys);
        let path =
            std::env::temp_dir().join(format!("exxa-test-pin-sync-{}.lua", std::process::id()));
        std::fs::File::create_new(&path)
            .unwrap()
            .write_all(installed.as_bytes())
            .unwrap();
        assert!(crate::vfsys::sync_installed_script(&path, &desired, true).unwrap());
        assert!(std::fs::read_to_string(&path)
            .unwrap()
            .contains("setmanifestid(621, \"17\")"));
        assert!(!crate::vfsys::sync_installed_script(&path, &desired, true).unwrap());
        let mut other_branch = state.apps["620"].clone();
        other_branch["branch"] = json!("beta");
        let other_branch = crate::lua::render_record(&other_branch, &state.depot_keys);
        std::fs::write(&path, &other_branch).unwrap();
        let preserve = preserve_cli_branch(&state.apps["620"], false, false);
        assert!(preserve);
        assert!(!crate::vfsys::sync_installed_script(&path, &desired, preserve).unwrap());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), other_branch);
        let preserve = preserve_cli_branch(&state.apps["620"], false, true);
        assert!(!preserve);
        assert!(crate::vfsys::sync_installed_script(&path, &desired, preserve).unwrap());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), desired);
        std::fs::remove_file(&path).unwrap();
        assert!(!crate::vfsys::sync_installed_script(&path, &desired, true).unwrap());
        crate::pins::set_pin(&mut state, 620, 621, None).unwrap();
        let (_, _, failures) = merge_refresh(&mut state, vec![(620, Ok(catalog))]);
        assert!(failures.is_empty());
        assert_eq!(state.apps["620"]["depots"][0]["gid"], "42");
        assert!(!crate::pins::is_user_pinned(
            &state.apps["620"]["depots"][0]
        ));
        assert!(preserve_cli_branch(&state.apps["620"], false, true));
    }

    #[test]
    fn local_import_excludes_depots_for_other_platforms() {
        let lua = format!(
            "{IMPORT_LUA}addappid(622, 1, \"{key}\")\nsetmanifestid(622, \"42\")\n",
            key = "b".repeat(64)
        );
        let (parsed, _) = parse_local_plan(lua.as_bytes(), Path::new("620.lua")).unwrap();
        let mut state = state::State::default();
        let catalog = json!({"depots": [
            {"depot_id": 621, "oslist": ["linux"]},
            {"depot_id": 622, "oslist": ["windows"]}
        ]});
        apply_local_plan(&mut state, &parsed, 620, Some(&catalog)).unwrap();
        let script = crate::lua::render_record(&state.apps["620"], &state.depot_keys);
        assert!(script.contains("setmanifestid(621,"));
        assert!(!script.contains("setmanifestid(622,"));
    }

    #[test]
    fn local_import_does_not_accept_neutral_data_with_only_foreign_platform_depots() {
        let lua = format!("{IMPORT_LUA}addappid(622, 1, \"{}\")\n", "b".repeat(64));
        let (parsed, _) = parse_local_plan(lua.as_bytes(), Path::new("620.lua")).unwrap();
        let mut state = state::State::default();
        let catalog = json!({"depots": [
            {"depot_id": 621},
            {"depot_id": 622, "oslist": ["windows"]},
            {"depot_id": 623, "oslist": ["linux"]}
        ]});
        let error = apply_local_plan(&mut state, &parsed, 620, Some(&catalog)).unwrap_err();
        assert!(error.contains("none for linux"));
        assert!(state.apps.is_empty());
        assert!(state.depot_keys.is_empty());
    }

    #[test]
    fn declared_local_owner_takes_precedence_over_filename_and_first_app() {
        let lua = format!(
            "\u{feff}-- @appid 620\naddappid(650)\n{}",
            IMPORT_LUA.trim_start_matches('\u{feff}')
        );
        let (parsed, _) = parse_local_plan(lua.as_bytes(), Path::new("650.lua")).unwrap();
        assert_eq!(parsed.appid, Some(620));
        assert_eq!(parsed.dlc, vec![650]);
    }

    #[test]
    fn headerless_import_rejects_a_filename_for_an_unregistered_app() {
        assert!(parse_local_plan(IMPORT_LUA.as_bytes(), Path::new("650.lua")).is_err());
    }

    fn settings_with(hubcap: &str, ryuu: &str) -> Settings {
        Settings {
            hubcap_key: hubcap.into(),
            ryuu_key: ryuu.into(),
            ..Default::default()
        }
    }

    fn source(name: &str, appid: u64, depot_id: u64, gid: &str, key: &str) -> SourcePlan {
        SourcePlan {
            name: name.into(),
            manifest_only_registry: false,
            parsed: crate::hubcap::Parsed {
                appid: Some(appid),
                dlc: Vec::new(),
                depots: vec![json!({ "depot_id": depot_id, "gid": gid, "size": 42, "key": key })],
            },
        }
    }

    #[test]
    fn catalog_only_depots_carry_manifest_and_size() {
        let catalog = json!({
            "depots": [
                { "depot_id": 620, "manifests": { "public": { "gid": "123456789012345678", "size": 987 } } },
                { "depot_id": 621, "manifests": { "public": { "gid": "223456789012345678", "size": 5 } } },
            ]
        });
        let depots = fresh_depots(&[], Some(&catalog), "public", "linux");
        assert_eq!(depots.len(), 2);
        assert_eq!(depots[0]["depot_id"], 620);
        assert_eq!(depots[0]["gid"], "123456789012345678");
        assert_eq!(depots[0]["size"], 987);
        assert_eq!(depots[1]["depot_id"], 621);
    }

    #[test]
    fn catalog_wins_over_every_source() {
        let plans = vec![
            source("old", 620, 621, "100", &"a".repeat(64)),
            source("new", 620, 621, "200", &"b".repeat(64)),
        ];
        let catalog = json!({"depots": [{"depot_id": 621, "manifests": {"public": {"gid": "200", "size": 99}}}]});
        let depots = fresh_depots(&plans, Some(&catalog), "public", "linux");
        assert_eq!(depots[0]["gid"], "200");
        assert_eq!(depots[0]["size"], 99);
        let mut st = state::State::default();
        assert_eq!(
            import_keys(&mut st, &plans),
            2,
            "both sources contribute keys"
        );
    }

    #[test]
    fn catalog_gid_wins_even_when_a_source_gid_is_numerically_larger() {
        let plans = vec![source("stale", 620, 621, "900", &"a".repeat(64))];
        let catalog = json!({"depots": [{"depot_id": 621, "manifests": {"public": {"gid": "200", "size": 99}}}]});
        let depots = fresh_depots(&plans, Some(&catalog), "public", "linux");
        assert_eq!(depots.len(), 1);
        assert_eq!(
            depots[0]["gid"], "200",
            "an old build with a bigger id must not win"
        );
        assert_eq!(depots[0]["size"], 99);
    }

    #[test]
    fn offline_fallback_takes_the_largest_gid_per_depot() {
        let plans = vec![
            source("old", 620, 621, "100", ""),
            source("new", 620, 621, "200", ""),
        ];
        let depots = fresh_depots(&plans, None, "public", "linux");
        assert_eq!(depots[0]["gid"], "200");
        assert_eq!(depots[0]["size"], 42);
    }

    fn multi_source(appid: u64, depots: &[(u64, &str)]) -> SourcePlan {
        SourcePlan {
            name: "multi".into(),
            manifest_only_registry: false,
            parsed: crate::hubcap::Parsed {
                appid: Some(appid),
                dlc: Vec::new(),
                depots: depots
                    .iter()
                    .map(|(depot_id, gid)| json!({ "depot_id": depot_id, "gid": gid, "size": 42 }))
                    .collect(),
            },
        }
    }

    #[test]
    fn wrong_platform_depots_never_enter_the_plan() {
        // Mirrors the CK3 layout: platform depots share file paths, so mounting
        // the Windows or macOS ones overwrites the Linux files on disk.
        let catalog = json!({"depots": [
            { "depot_id": 100, "oslist": [], "manifests": { "public": { "gid": "10", "size": 1 } } },
            { "depot_id": 112, "oslist": ["windows"], "manifests": { "public": { "gid": "12", "size": 1 } } },
            { "depot_id": 113, "oslist": ["macos"], "manifests": { "public": { "gid": "13", "size": 1 } } },
            { "depot_id": 114, "oslist": ["linux"], "manifests": { "public": { "gid": "14", "size": 1 } } },
        ]});
        let plans = vec![multi_source(
            620,
            &[
                (100, "10"),
                (112, "12"),
                (113, "13"),
                (114, "14"),
                (228981, "15"),
            ],
        )];
        let os = effective_os(Some(&catalog), "linux");
        assert_eq!(os, "linux");
        let depots = fresh_depots(&plans, Some(&catalog), "public", &os);
        let ids: Vec<u64> = depots
            .iter()
            .filter_map(|depot| depot.get("depot_id").and_then(Value::as_u64))
            .collect();
        assert!(
            ids.contains(&100),
            "platform-neutral depot dropped: {ids:?}"
        );
        assert!(ids.contains(&114), "linux depot dropped: {ids:?}");
        assert!(
            ids.contains(&228981),
            "shared redistributable dropped: {ids:?}"
        );
        assert!(!ids.contains(&112), "windows depot survived: {ids:?}");
        assert!(!ids.contains(&113), "macos depot survived: {ids:?}");
    }

    #[test]
    fn windows_only_game_keeps_windows_depots_for_proton() {
        let catalog = json!({"depots": [
            { "depot_id": 112, "oslist": ["windows"], "manifests": { "public": { "gid": "12", "size": 1 } } },
        ]});
        let os = effective_os(Some(&catalog), "linux");
        assert_eq!(
            os, "windows",
            "a game without linux depots runs through proton"
        );
        let plans = vec![multi_source(620, &[(112, "12")])];
        let depots = fresh_depots(&plans, Some(&catalog), "public", &os);
        let ids: Vec<u64> = depots
            .iter()
            .filter_map(|depot| depot.get("depot_id").and_then(Value::as_u64))
            .collect();
        assert_eq!(ids, vec![112]);
    }

    #[test]
    fn offline_without_catalog_keeps_every_source_depot() {
        // No catalog means no oslist knowledge: nothing may be filtered away,
        // otherwise a Steam outage would silently gut every plan.
        let plans = vec![multi_source(620, &[(112, "12"), (114, "14")])];
        let depots = fresh_depots(&plans, None, "public", "linux");
        assert_eq!(depots.len(), 2);
    }

    #[test]
    fn refresh_merges_latest_record_and_skips_deleted_apps() {
        let mut fresh = state::State::default();
        fresh.apps.insert(
            "620".into(),
            json!({
                "appid": 620, "name": "old name", "branch": "public",
                "depots": [{"depot_id": 621, "gid": "1", "size": 10, "enabled": true}],
                "dlc": [], "fixes": {"ticket": "forge"},
            }),
        );
        fresh
            .apps
            .insert("650".into(), json!({"appid": 650, "depots": []}));
        let stale = fresh.clone();
        let catalog = json!({"depots": [{"depot_id": 621, "manifests": {
            "public": {"gid": "100", "size": 1000},
            "beta": {"gid": "200"}
        }}]});
        let fetched: Vec<_> = stale
            .apps
            .values()
            .map(|record| (record["appid"].as_u64().unwrap(), Ok(catalog.clone())))
            .collect();
        let record = fresh.apps.get_mut("620").unwrap();
        record["name"] = json!("renamed while fetching");
        record["branch"] = json!("beta");
        record["depots"][0]["enabled"] = json!(false);
        record["depots"][0]["size"] = json!(777);
        record["dlc"] = json!([99]);
        record["fixes"]["ticket"] = json!("manual");
        fresh.apps.remove("650");
        fresh
            .apps
            .insert("700".into(), json!({"appid": 700, "name": "new plan"}));
        fresh.codes.insert("later".into(), 7);
        fresh.depot_keys.insert("621".into(), "a".repeat(64));
        fresh.settings.theme = "light".into();
        fresh.plugins.insert("example".into(), false);
        fresh
            .plugin_config
            .insert("example".into(), Default::default());
        state::record_gid(&mut fresh, 620, 621, "50", Some(77), "beta");
        let before = serde_json::to_value(&fresh).unwrap();

        let (refreshed, snapshots, failures) = merge_refresh(&mut fresh, fetched);
        assert_eq!(refreshed, vec![620]);
        assert_eq!(snapshots, 0);
        assert!(failures.is_empty());
        let depots = &fresh.apps["620"]["depots"];
        assert_eq!(depots[0]["gid"], "200");
        // A key landed during the fetch, so the depot is mountable again.
        assert_eq!(depots[0]["enabled"], true);
        assert_eq!(depots[0]["size"], 777);
        let mut after = serde_json::to_value(&fresh).unwrap();
        after["apps"]["620"]["depots"] = before["apps"]["620"]["depots"].clone();
        after["apps"]["620"]
            .as_object_mut()
            .unwrap()
            .remove("updated");
        after["apps"]["620"]
            .as_object_mut()
            .unwrap()
            .remove("sources");
        assert_eq!(after, before);
    }

    #[test]
    fn refresh_uses_latest_offline_catalog_and_leaves_failures_untouched() {
        let mut fresh = state::State::default();
        fresh.apps.insert(
            "620".into(),
            json!({
                "appid": 620, "branch": "public", "updated": "old",
                "depots": [{"depot_id": 621, "gid": "old", "size": 5}],
                "catalog": {"depots": [{"depot_id": 621,
                    "manifests": {"public": {"gid": "new", "size": 42}}
                }]}
            }),
        );
        let untouched = json!({"appid": 650, "depots": [], "updated": "old"});
        fresh.apps.insert("650".into(), untouched.clone());
        let (refreshed, snapshots, failures) = merge_refresh(
            &mut fresh,
            vec![(620, Err("offline".into())), (650, Err("offline".into()))],
        );
        assert_eq!(refreshed, vec![620]);
        assert_eq!(snapshots, 1);
        assert_eq!(failures, vec![json!({"appid": 650, "error": "offline"})]);
        assert_eq!(fresh.apps["620"]["depots"][0]["gid"], "new");
        assert_eq!(fresh.apps["650"], untouched);
    }

    #[test]
    fn refresh_keeps_the_existing_depot_membership() {
        let mut fresh = state::State::default();
        fresh.apps.insert(
            "108600".into(),
            json!({
                "appid": 108600, "branch": "public", "updated": "old",
                "depots": [{"depot_id": 108603, "gid": "old", "size": 10}]
            }),
        );
        let catalog = json!({"depots": [
            {"depot_id": 108602, "manifests": {"public": {"gid": "200", "size": 20}}},
            {"depot_id": 108603, "manifests": {"public": {"gid": "300", "size": 30}}},
            {"depot_id": 108604, "manifests": {"public": {"gid": "400", "size": 40}}}
        ]});
        let (refreshed, _, _) = merge_refresh(&mut fresh, vec![(108600, Ok(catalog))]);
        assert_eq!(refreshed, vec![108600]);
        let depots = fresh.apps["108600"]["depots"].as_array().unwrap();
        assert_eq!(
            depots.len(),
            1,
            "background refresh must not mount every OS depot"
        );
        assert_eq!(depots[0]["depot_id"], 108603);
        assert_eq!(depots[0]["gid"], "300");
    }

    #[test]
    fn pin_only_depots_enter_the_plan() {
        let lua = "addappid(1158310)\nsetManifestid(228981,\"7613356809904826842\")\nsetmanifestid(1158311,\"7584914003502786044\",20381203637)\n";
        let parsed = crate::hubcap::parse_lua(lua, Some(1158310));
        let ids: Vec<u64> = parsed
            .depots
            .iter()
            .filter_map(|d| d.get("depot_id").and_then(Value::as_u64))
            .collect();
        assert!(ids.contains(&228981), "pin-only depot missing: {ids:?}");
        let plan = SourcePlan {
            name: "manilua".into(),
            parsed,
            manifest_only_registry: false,
        };
        let fresh = fresh_depots(&[plan], None, "public", "linux");
        let fresh_ids: Vec<u64> = fresh
            .iter()
            .filter_map(|d| d.get("depot_id").and_then(Value::as_u64))
            .collect();
        assert!(
            fresh_ids.contains(&228981),
            "fresh depots dropped it: {fresh_ids:?}"
        );
    }

    #[test]
    fn shared_depots_stay_on_without_keys() {
        let keys = BTreeMap::new();
        let own: BTreeSet<u64> = [621u64].into_iter().collect();
        let depots = vec![
            json!({ "depot_id": 621, "gid": "1" }),
            json!({ "depot_id": 228981, "gid": "2" }),
        ];
        let out = sync_enabled(depots, &keys, Some(&own));
        assert_eq!(
            out[0]["enabled"], false,
            "own keyless depot must switch off"
        );
        assert_eq!(out[1]["enabled"], true, "shared depot mounts without a key");
        assert_eq!(out[1]["shared"], true);
    }

    #[test]
    fn unchanged_plan_is_not_rewritten() {
        let mut fresh = state::State::default();
        fresh.depot_keys.insert("621".into(), "a".repeat(64));
        fresh.apps.insert(
            "620".into(),
            json!({
                "appid": 620, "branch": "public", "updated": "old",
                "depots": [{"depot_id": 621, "gid": "100", "size": 1000, "enabled": true}]
            }),
        );
        let catalog = json!({"depots": [{"depot_id": 621, "manifests": {"public": {"gid": "100", "size": 1000}}}]});
        let (refreshed, _, _) = merge_refresh(&mut fresh, vec![(620, Ok(catalog))]);
        assert!(refreshed.is_empty());
        assert_eq!(fresh.apps["620"]["updated"], "old");
    }

    #[test]
    fn skips_sources_without_keys() {
        let list = sources(&settings_with("", ""));
        let names: Vec<&str> = list.iter().map(|source| source.name.as_str()).collect();
        assert_eq!(
            names,
            vec![
                "catalog",
                "manilua",
                "steamtools",
                "manilua_github",
                "steamtools_github",
                "manifesthub",
                "manifesthub_alt",
                "manifesthub_upd"
            ]
        );
        let list = sources(&settings_with("", "abc"));
        let names: Vec<&str> = list.iter().map(|source| source.name.as_str()).collect();
        assert_eq!(
            names,
            vec![
                "catalog",
                "manilua",
                "steamtools",
                "manilua_github",
                "steamtools_github",
                "manifesthub",
                "manifesthub_alt",
                "manifesthub_upd",
                "ryuu"
            ]
        );
    }

    #[test]
    fn keeps_the_configured_order() {
        let list = sources(&settings_with("hub", "ryuu"));
        let names: Vec<&str> = list.iter().map(|source| source.name.as_str()).collect();
        assert_eq!(
            names,
            vec![
                "catalog",
                "manilua",
                "steamtools",
                "manilua_github",
                "steamtools_github",
                "manifesthub",
                "manifesthub_alt",
                "manifesthub_upd",
                "hubcap",
                "ryuu"
            ]
        );
    }

    #[test]
    fn custom_source_needs_appid_placeholder() {
        let mut settings = Settings::default();
        settings.plan_sources.insert(
            "bad".into(),
            json!({ "url": "http://example.com/fixed.lua" }),
        );
        settings.plan_sources.insert(
            "good".into(),
            json!({ "url": "http://127.0.0.1:1/lua/{appid}.lua" }),
        );
        let list = sources(&settings);
        let names: Vec<&str> = list.iter().map(|source| source.name.as_str()).collect();
        assert_eq!(
            names,
            vec![
                "catalog",
                "manilua",
                "steamtools",
                "manilua_github",
                "steamtools_github",
                "manifesthub",
                "manifesthub_alt",
                "manifesthub_upd",
                "good"
            ]
        );
    }

    #[test]
    fn falls_back_to_the_next_source() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for stream in listener.incoming().take(1) {
                let mut stream = stream.unwrap();
                let mut buffer = [0u8; 1024];
                let _ = stream.read(&mut buffer);
                let body = "addappid(620)\naddappid(621, 1, \"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\")\n";
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(response.as_bytes());
            }
        });
        let mut settings = Settings::default();
        settings.plan_sources.insert(
            "dead".into(),
            json!({ "url": "http://127.0.0.1:1/lua/{appid}.lua" }),
        );
        settings.plan_sources.insert(
            "live".into(),
            json!({ "url": format!("http://127.0.0.1:{port}/lua/{{appid}}.lua") }),
        );
        // Use a non-existent appid so catalog source fails, then dead fails, then live succeeds
        let list = sources(&settings);
        assert_eq!(
            list.len(),
            10,
            "catalog, seven keyless sources, plus both custom sources should register"
        );
        assert_eq!(list[0].name, "catalog");
        let mut tried = Vec::new();
        let mut lua = None;
        for source in list {
            tried.push(source.name.clone());
            if let Ok(text) = source.fetch(99999999) {
                lua = Some(text);
                break;
            }
        }
        // Every real registry answers a placeholder for an unknown app; the
        // all-zero key is rejected, so the chain reaches the live custom source.
        assert_eq!(
            tried,
            vec![
                "catalog",
                "manilua",
                "steamtools",
                "manilua_github",
                "steamtools_github",
                "manifesthub",
                "manifesthub_alt",
                "manifesthub_upd",
                "dead",
                "live"
            ]
        );
        assert!(lua.unwrap().contains("addappid(621"));
    }
}
