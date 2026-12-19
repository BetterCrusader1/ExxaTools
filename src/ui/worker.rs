//! The GTK thread never waits on the network. Every command runs on a plain
//! thread and reports back through one channel the shell drains on the main loop.

use std::collections::HashSet;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;

use crate::ui::covers;
use crate::ui::model::{DoctorReport, Game};

#[derive(Clone, Debug)]
pub struct SettingsDraft {
    pub country: String,
    pub hubcap_key: String,
    pub ryuu_key: String,
    pub default_source: String,
    pub manifest_providers: Vec<String>,
    pub auto_update_plans: bool,
}

#[derive(Clone, Debug)]
pub enum Command {
    LoadLibrary,
    Search { id: u64, term: String },
    LoadDiscover,
    LoadDoctor,
    Add { appid: u64, name: String },
    ManageDlc(u64),
    ImportPlan(std::path::PathBuf),
    Sync(u64),
    UseSteamUpdates(u64),
    Remove(u64),
    Launch(u64),
    Fix(u64),
    Depots(u64),
    RestartSteam,
    SaveSettings(SettingsDraft),
    CopyDiagnostics,
    SyncAll,
    LoadHero(u64),
    SetTheme(String),
}

impl Command {
    /// Commands that take Steam down on purpose and bring it back themselves.
    fn restarts_steam(&self) -> bool {
        matches!(
            self,
            Self::Fix(_) | Self::UseSteamUpdates(_) | Self::Depots(_) | Self::RestartSteam
        )
    }
}

#[derive(Debug)]
pub enum Event {
    Library(Vec<Game>),
    Search {
        id: u64,
        games: Vec<Game>,
    },
    Discover(Vec<Game>),
    Doctor(DoctorReport),
    NoManifestUpdate(Option<u64>),
    WorkshopBlocked {
        item: u64,
        missing_keys: bool,
    },
    Toast {
        text: String,
        error: bool,
    },
    Clipboard(String),
    RefreshLibrary,
    SettingsReload,
    SteamRestarted,
    Imported(Result<(u64, String, usize), String>),
    /// The answer to an Add: `error` is None on success.
    Added {
        appid: u64,
        name: String,
        error: Option<String>,
    },
    Hero {
        appid: u64,
        path: Option<std::path::PathBuf>,
        logo: Option<std::path::PathBuf>,
    },
    Theme(String),
}

#[derive(Clone)]
pub struct Worker {
    commands: Sender<(Command, Option<SteamRestart>)>,
    steam_restarts: Arc<AtomicUsize>,
}

/// Counts one command that restarts Steam, from the click until it is done.
struct SteamRestart(Arc<AtomicUsize>);

impl Drop for SteamRestart {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

impl Worker {
    pub fn start() -> (Self, Receiver<Event>) {
        let (command_tx, command_rx) = channel::<(Command, Option<SteamRestart>)>();
        let (event_tx, event_rx) = channel::<Event>();
        heap::limit_arenas();
        std::thread::spawn(move || {
            while let Ok((command, restart)) = command_rx.recv() {
                let events = event_tx.clone();
                std::thread::spawn(move || {
                    let _restart = restart;
                    run(command, events);
                    heap::trim();
                });
            }
        });
        (
            Self {
                commands: command_tx,
                steam_restarts: Arc::new(AtomicUsize::new(0)),
            },
            event_rx,
        )
    }

    pub fn send(&self, command: Command) {
        let restart = command.restarts_steam().then(|| {
            self.steam_restarts.fetch_add(1, Ordering::SeqCst);
            SteamRestart(self.steam_restarts.clone())
        });
        let _ = self.commands.send((command, restart));
    }

    /// True while a command sent from this window has Steam down on purpose.
    /// The window must not treat that gap as the person closing Steam.
    pub fn restarting_steam(&self) -> bool {
        self.steam_restarts.load(Ordering::SeqCst) > 0
    }
}

/// glibc gives each thread its own malloc arena and keeps freed memory in
/// it. Every command runs on a fresh thread and downloads art in parallel,
/// so without a cap the freed HTTP and JSON buffers stayed resident.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
mod heap {
    extern "C" {
        fn mallopt(param: i32, value: i32) -> i32;
        fn malloc_trim(pad: usize) -> i32;
    }

    const M_ARENA_MAX: i32 = -8;

    pub fn limit_arenas() {
        // SAFETY: plain glibc tunables; no pointers cross the boundary.
        unsafe {
            mallopt(M_ARENA_MAX, 2);
        }
    }

    pub fn trim() {
        // SAFETY: returns free heap pages to the OS; never touches live data.
        unsafe {
            malloc_trim(0);
        }
    }
}

#[cfg(not(all(target_os = "linux", target_env = "gnu")))]
mod heap {
    pub fn limit_arenas() {}
    pub fn trim() {}
}

fn run(command: Command, events: Sender<Event>) {
    match command {
        Command::LoadLibrary => {
            let mut games = library();
            mark_steam_installs(&mut games);
            decorate(&mut games);
            let _ = events.send(Event::Library(games));
        }
        Command::Search { id, term } => {
            let games = match search(&term) {
                Ok(mut games) => {
                    decorate(&mut games);
                    games
                }
                Err(error) => {
                    toast(&events, format!("Steam search failed: {error}"), true);
                    Vec::new()
                }
            };
            let _ = events.send(Event::Search { id, games });
        }
        Command::LoadDiscover => {
            let country = crate::state::load()
                .map(|state| state.settings.country)
                .unwrap_or_else(|_| "us".into());
            let mut games: Vec<Game> = crate::steam::discover(&country, 60)
                .iter()
                .filter_map(Game::from_discover)
                .collect();
            // A cold art cache costs ~7 s of downloads. Show what is already
            // on disk first, then replace it once every poster has arrived.
            let mut quick = games.clone();
            decorate_cached(&mut quick);
            quick.retain(|game| game.cover.is_some());
            if quick.len() >= QUICK_DISCOVER_MIN {
                quick.truncate(30);
                let _ = events.send(Event::Discover(quick));
            }
            decorate(&mut games);
            games.retain(|game| game.cover.is_some());
            games.truncate(30);
            feature(&mut games);
            let _ = events.send(Event::Discover(games));
        }
        Command::LoadDoctor => {
            let report = DoctorReport::from_value(&crate::doctor::run());
            let _ = events.send(Event::Doctor(report));
        }
        Command::ManageDlc(appid) => {
            if let Err(error) = crate::desktop::manage_dlc(appid) {
                toast(&events, error, true);
            }
        }
        Command::Add { appid, name } => {
            let result = add_with_plan(appid, &name);
            let added = result.is_ok();
            let _ = events.send(Event::Added {
                appid,
                name,
                error: result.err(),
            });
            if added {
                let _ = events.send(Event::RefreshLibrary);
            }
        }
        Command::ImportPlan(path) => {
            let _ = events.send(Event::Imported(crate::plans::import_file(&path)));
            let _ = events.send(Event::RefreshLibrary);
        }
        Command::Sync(appid) => {
            finish_sync(&events, Some(appid), crate::plans::refresh_plan(appid));
        }
        Command::UseSteamUpdates(appid) => {
            match crate::appmanifest::use_steam_updates(appid) {
                Ok(_) => toast(
                    &events,
                    "Steam now manages updates for this game.".into(),
                    false,
                ),
                Err(error) => toast(&events, error, true),
            }
            let _ = events.send(Event::RefreshLibrary);
        }
        Command::Remove(appid) => {
            match crate::state::update(|state| {
                let id = appid.to_string();
                state.steam_games.remove(&id);
                if state.apps.remove(&id).is_some() {
                    let _ = crate::vfsys::remove_script(appid);
                }
                Ok(())
            }) {
                Ok(()) => {
                    toast(&events, "Removed from the library".into(), false);
                    let _ = events.send(Event::RefreshLibrary);
                }
                Err(error) => toast(&events, error, true),
            }
        }
        Command::Launch(appid) => {
            if let Err(error) = crate::desktop::launch_game(appid) {
                toast(&events, error, true);
            }
        }
        Command::Fix(appid) => {
            match crate::appmanifest::patch_with_restart(appid, &crate::appmanifest::Mode::Fix) {
                Ok(_) => toast(
                    &events,
                    "Update flags repaired; Steam is back with the fixed manifest".into(),
                    false,
                ),
                Err(error) => toast(&events, error, true),
            }
        }
        Command::Depots(appid) => {
            match crate::depots::run_with_restart(appid) {
                Ok(report) => {
                    let pinned = report
                        .get("pinned")
                        .and_then(serde_json::Value::as_array)
                        .map(|list| list.len())
                        .unwrap_or(0);
                    let missing = report
                        .get("missing_keys")
                        .and_then(serde_json::Value::as_array)
                        .map(|list| list.len())
                        .unwrap_or(0);
                    let problems = report
                        .get("verify")
                        .and_then(|verify| verify.get("problems"))
                        .and_then(serde_json::Value::as_array)
                        .map(|list| list.len())
                        .unwrap_or(0);
                    let text = if problems == 0 {
                        format!(
                            "{pinned} depots pinned and keyed; Steam is back with them installed"
                        )
                    } else {
                        format!("{pinned} depots pinned; {missing} missing keys, {problems} depots still unverified")
                    };
                    toast(&events, text, problems != 0);
                }
                Err(error) => toast(&events, error, true),
            }
            let _ = events.send(Event::RefreshLibrary);
        }
        Command::RestartSteam => {
            match crate::steamctl::restart(&[]) {
                Ok(result) => {
                    let message = match result["elapsed_ms"].as_u64() {
                        Some(ms) => format!("Steam relaunched in {:.1} s", ms as f64 / 1000.0),
                        None => "Steam is restarting".into(),
                    };
                    toast(&events, message, false);
                }
                Err(error) => toast(&events, error, true),
            }
            let _ = events.send(Event::SteamRestarted);
        }
        Command::SaveSettings(draft) => {
            let result = crate::state::update(|state| {
                state.settings.country = draft.country.trim().to_lowercase();
                state.settings.hubcap_key = draft.hubcap_key.trim().to_string();
                state.settings.ryuu_key = draft.ryuu_key.trim().to_string();
                state.settings.default_source = draft.default_source.trim().to_string();
                state.settings.auto_update_plans = draft.auto_update_plans;
                let providers: Vec<String> = draft
                    .manifest_providers
                    .iter()
                    .map(|entry| entry.trim().to_string())
                    .filter(|entry| !entry.is_empty())
                    .collect();
                // Empty is a real choice too: every mirror was switched off.
                state.settings.manifest_providers = providers;
                Ok(())
            });
            // Ordering may have changed: republish the provider script so
            // Vapor Forge's hot-reload picks the new chain up at once.
            if let Ok(state) = crate::state::load() {
                let order = crate::lua::provider_order(&state);
                if order.is_empty() {
                    let _ = crate::vfsys::remove_provider();
                } else {
                    let _ = crate::lua::republish_provider(&order);
                }
            }
            match result {
                Ok(()) => toast(&events, "Settings saved".into(), false),
                Err(error) => toast(&events, error, true),
            }
            // Saving is a tracked UI state, not just a toast. Reload after both
            // outcomes so success becomes Saved and failure restores the draft.
            let _ = events.send(Event::SettingsReload);
        }
        Command::SyncAll => finish_sync(&events, None, crate::plans::refresh_manifests()),
        Command::LoadHero(appid) => {
            let path = covers::ensure_hero(appid);
            let logo = covers::ensure_asset(appid, covers::Asset::Logo);
            let _ = events.send(Event::Hero { appid, path, logo });
        }
        Command::SetTheme(value) => {
            let result = crate::state::update(|state| {
                state.settings.theme = value.clone();
                Ok(())
            });
            match result {
                Ok(()) => {
                    let _ = events.send(Event::Theme(value));
                }
                Err(error) => toast(&events, error, true),
            }
        }
        Command::CopyDiagnostics => {
            let text = serde_json::to_string_pretty(&crate::diagnostics::build())
                .unwrap_or_else(|error| format!("could not render diagnostics: {error}"));
            let _ = events.send(Event::Clipboard(text));
        }
    }
}

fn mark_steam_installs(games: &mut [Game]) {
    let libraries = crate::appmanifest::libraries();
    for game in games {
        game.steam_install = crate::appmanifest::manifest_in(&libraries, game.appid).is_some();
    }
}

fn library() -> Vec<Game> {
    let state = match crate::state::load() {
        Ok(state) => state,
        Err(_) => return Vec::new(),
    };
    let mut games: Vec<Game> = state
        .apps
        .values()
        .filter_map(|record| Game::from_record(&state, record))
        .collect();
    for (id, name) in &state.steam_games {
        if !state.apps.contains_key(id) {
            if let Ok(appid) = id.parse() {
                games.push(Game::from_steam(appid, name));
            }
        }
    }
    games.sort_by_key(|game| game.name.to_lowercase());
    games
}

fn search(term: &str) -> Result<Vec<Game>, String> {
    let term = term.trim();
    if term.is_empty() {
        return Ok(Vec::new());
    }
    let country = crate::state::load()
        .map(|state| state.settings.country)
        .unwrap_or_else(|_| "us".into());
    if let Ok(appid) = term.parse::<u64>() {
        if let Ok(info) = crate::steam::app_info(appid) {
            let name = info
                .get("name")
                .and_then(serde_json::Value::as_str)
                .unwrap_or(term);
            if let Some(game) = Game::from_search(&serde_json::json!({
                "appid": appid,
                "name": name,
            })) {
                return Ok(vec![game]);
            }
        }
    }
    Ok(crate::steam::search(term, &country)?
        .iter()
        .filter_map(Game::from_search)
        .collect())
}

/// Enough cached titles to fill the first screen of Discover.
const QUICK_DISCOVER_MIN: usize = 10;

/// Art that is already on disk, without touching the network.
fn decorate_cached(games: &mut [Game]) {
    for (index, game) in games.iter_mut().enumerate() {
        game.cover = covers::cached_cover(game.appid);
        game.capsule = covers::cached_asset(game.appid, covers::Asset::Capsule);
        if index < 8 {
            game.hero = covers::cached_asset(game.appid, covers::Asset::Hero);
            game.logo = covers::cached_asset(game.appid, covers::Asset::Logo);
        }
    }
}

fn decorate(games: &mut [Game]) {
    std::thread::scope(|scope| {
        for chunk in games.chunks_mut(3) {
            scope.spawn(move || {
                for game in chunk {
                    game.cover = game
                        .cover_url
                        .as_deref()
                        .and_then(|url| covers::ensure_cover_url(game.appid, url))
                        .or_else(|| covers::ensure_cover(game.appid));
                    game.capsule = covers::ensure_asset(game.appid, covers::Asset::Capsule);
                }
            });
        }
    });
}

/// The first popular titles also get hero art and a logo for Discover's
/// featured banner; Discover picks the first five that have a hero.
fn feature(games: &mut [Game]) {
    let count = games.len().min(8);
    std::thread::scope(|scope| {
        for game in &mut games[..count] {
            scope.spawn(move || {
                game.hero = covers::ensure_hero(game.appid);
                game.logo = covers::ensure_asset(game.appid, covers::Asset::Logo);
            });
        }
    });
}

fn source_errors(report: &serde_json::Value) -> Vec<(u8, &str, &str)> {
    crate::plans::prioritized_source_errors(
        report["failures"].as_array().map_or(&[][..], Vec::as_slice),
    )
}

fn empty_source_result(failure: &serde_json::Value) -> bool {
    failure["provider"].is_string()
        && failure["appid"].is_null()
        && failure["error"].as_str().is_some_and(|error| {
            error == "HTTP 404" || error.ends_with(crate::plans::EMPTY_REGISTRY_RESULT)
        })
}

fn finish_sync(
    events: &Sender<Event>,
    appid: Option<u64>,
    result: Result<serde_json::Value, String>,
) {
    let report = match result {
        Ok(report) => report,
        Err(error) => return toast(events, error, true),
    };
    let event = sync_event(&report, appid, crate::diagnose::blocked_workshop_item);
    let _ = events.send(event);
    let _ = events.send(Event::RefreshLibrary);
}

fn sync_event(
    report: &serde_json::Value,
    appid: Option<u64>,
    workshop_item: impl FnOnce(u64) -> Option<u64>,
) -> Event {
    let failures = report["failures"].as_array().map_or(&[][..], Vec::as_slice);
    // Steam can retry a mod even when every source reports a current game plan.
    if report["updated"] == 0 && failures.iter().all(empty_source_result) {
        let missing_keys = report["games_missing_keys"].as_u64().unwrap_or(0) > 0;
        if let Some(item) = appid.and_then(workshop_item) {
            return Event::WorkshopBlocked { item, missing_keys };
        }
        if !failures.is_empty() && !missing_keys {
            return Event::NoManifestUpdate(appid);
        }
    }
    let (text, error) = sync_feedback(report);
    Event::Toast { text, error }
}

fn sync_feedback(report: &serde_json::Value) -> (String, bool) {
    let updated = report["updated"].as_u64().unwrap_or(0);
    let mut failed_games = HashSet::new();
    let mut failures = report["failures"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|entry| Some((entry["appid"].as_u64()?, entry["error"].as_str()?)))
        .filter(|(appid, _)| failed_games.insert(*appid));
    let failure = failures.next();
    let games = if updated == 1 { "game" } else { "games" };
    let missing = report["games_missing_keys"].as_u64().unwrap_or(0);
    let mut seen_sources = HashSet::new();
    let mut warnings = Vec::new();
    let mut keyless = Vec::new();
    for (priority, provider, error) in source_errors(report) {
        if seen_sources.insert((provider, error)) {
            let warning = crate::plans::source_warning(priority, provider, error);
            if priority < 2 {
                warnings.push(warning);
            } else {
                keyless.push(warning);
            }
        }
    }
    if missing > 0 {
        warnings.push(if missing == 1 {
            "Depot keys are still missing for 1 game. Check your key sources in Settings.".to_string()
        } else {
            format!("Depot keys are still missing for {missing} games. Check your key sources in Settings.")
        });
    }
    warnings.extend(keyless);
    let mut message = match failure {
        Some((appid, error)) => {
            let failed = failures.count() + 1;
            match (updated, failed) {
                (0, 1) => format!("sync game {appid}: {error}"),
                (0, _) => format!("sync {failed} games (first error: game {appid}: {error})"),
                (_, 1) => format!("Synced {updated} {games}, but game {appid} reported an error: {error}"),
                (_, _) => format!("Synced {updated} {games}, but {failed} games reported errors (first error: game {appid}: {error})"),
            }
        }
        None if updated > 0 => format!("Synced {updated} {games}"),
        None if warnings.is_empty() => "Saved manifests are already current".to_string(),
        None => "No manifests updated".to_string(),
    };
    if !warnings.is_empty() {
        message.push_str(" — ");
        message.push_str(&warnings.join("; "));
    }
    (message, updated == 0 && failure.is_some())
}

fn toast(events: &Sender<Event>, text: String, error: bool) {
    let _ = events.send(Event::Toast { text, error });
}

/// One button, whole pipeline: a bare `steam://install` on an app Steam holds
/// no licence for only answers "No licenses". The licence, the keys and the
/// pinned manifests all come from the Vapor Forge script, so build the plan
/// first and let the install URI ride the restart that reloads it.
fn add_with_plan(appid: u64, name: &str) -> Result<(), String> {
    if appid == 0 || appid > u32::MAX as u64 {
        return Err("Invalid Steam app ID".into());
    }
    if std::env::var_os("EXXATOOLS_ADD_PLAIN").is_some() {
        return crate::desktop::add_game(appid, name);
    }
    let result = if crate::steamctl::is_running() {
        let uri = format!("steam://install/{appid}");
        crate::depots::run_with_restart_args(appid, &[uri])
            .and_then(|_| crate::desktop::record_added(appid, name))
    } else {
        crate::depots::run(appid, &crate::depots::Options::default())
            .and_then(|_| crate::desktop::add_game(appid, name))
    };
    // The server keeps plans and script views in memory: after the pipeline
    // rewrote them on disk, a full reload is what makes "fresh" true.
    let _ = crate::server::restart(crate::server::DEFAULT_PORT);
    let _ = crate::live::restart_gateway();
    result
}

#[cfg(test)]
mod tests {
    use super::{
        channel, run, sync_event, sync_feedback, Arc, AtomicUsize, Command, Event, Ordering,
        SteamRestart,
    };
    use serde_json::json;

    #[test]
    fn add_dispatches_once_and_preserves_steam_files() {
        use std::fs;
        use std::os::unix::fs::PermissionsExt;

        // Isolate launcher lookup and library paths from parallel tests.
        if std::env::var_os("EXXA_INSTALL_TEST_CHILD").is_none() {
            let dir = std::env::temp_dir().join(format!("exxa-install-{}", std::process::id()));
            fs::create_dir(&dir).unwrap();
            let status = std::process::Command::new(std::env::current_exe().unwrap())
                .arg("add_dispatches_once_and_preserves_steam_files")
                .current_dir(&dir)
                .env("EXXA_INSTALL_TEST_CHILD", "1")
                .env("EXXATOOLS_HOME", dir.join("config"))
                .env("EXXATOOLS_STEAM_ROOT", &dir)
                .env("EXXATOOLS_VF_HOME", dir.join("vf"))
                .env("EXXATOOLS_ADD_PLAIN", "1")
                .env("PATH", &dir)
                .status()
                .unwrap();
            fs::remove_dir_all(dir).unwrap();
            assert!(status.success());
            return;
        }

        fs::create_dir("steamapps").unwrap();
        fs::create_dir_all("vf/scripts").unwrap();
        fs::write("steam.sh", "#!/bin/sh\necho \"$@\" >> requests\n").unwrap();
        fs::set_permissions("steam.sh", fs::Permissions::from_mode(0o700)).unwrap();
        let appid = 325610;
        let path = "steamapps/appmanifest_325610.acf";
        let disabled = crate::vfsys::disabled_path(appid);
        let add = || {
            let (tx, rx) = channel();
            run(
                Command::Add {
                    appid,
                    name: "ATTILA".into(),
                },
                tx,
            );
            rx
        };
        let mut requests = String::new();
        for manifest in [
            None,
            Some(r#""StateFlags" "1026""#),
            Some(r#""StateFlags" "4""#),
        ] {
            if let Some(text) = manifest {
                fs::write(path, text).unwrap();
                fs::write(&disabled, "saved override").unwrap();
            }
            let events = add();
            assert!(matches!(
                events.recv().unwrap(),
                Event::Added { error: None, .. }
            ));
            assert!(matches!(events.recv().unwrap(), Event::RefreshLibrary));
            requests.push_str("steam://install/325610\n");
            assert_eq!(fs::read_to_string("requests").unwrap(), requests);
            assert_eq!(fs::read_to_string(path).ok().as_deref(), manifest);
            assert!(!crate::vfsys::script_path(appid).exists());
            assert!(crate::state::load().unwrap().apps.is_empty());
            assert_eq!(super::library().len(), 1);
        }
        run(Command::Launch(appid), channel().0);
        requests.push_str("steam://rungameid/325610\n");
        assert_eq!(fs::read_to_string("requests").unwrap(), requests);
        run(Command::Remove(appid), channel().0);
        assert!(super::library().is_empty());
        assert_eq!(fs::read_to_string(disabled).unwrap(), "saved override");
        fs::write("steam.sh", "#!/bin/sh\nexit 1\n").unwrap();
        assert!(matches!(
            add().recv().unwrap(),
            Event::Added { error: Some(_), .. }
        ));
        assert!(super::library().is_empty());
    }

    #[test]
    fn failed_import_sends_completion_and_refreshes_the_library() {
        let (tx, rx) = channel();
        run(Command::ImportPlan(std::path::PathBuf::new()), tx);
        assert!(matches!(rx.recv().unwrap(), Event::Imported(Err(error))
            if error.contains("cannot read the plan")));
        assert!(matches!(rx.recv().unwrap(), Event::RefreshLibrary));
    }

    #[test]
    fn empty_source_results_offer_verification_only_for_the_requested_game() {
        let report = json!({"updated": 0, "failures": [
            {"provider": "manilua", "error": "manilua has no usable depot keys or manifests for this app"},
            {"provider": "steamtools", "error": "HTTP 404"},
            {"provider": "manilua_github", "error": "HTTP 404"}
        ]});
        for appid in [Some(620), None] {
            let event = sync_event(&report, appid, |_| None);
            assert!(matches!(event, Event::NoManifestUpdate(id) if id == appid));
        }
    }

    #[test]
    fn unchanged_plans_still_surface_a_workshop_retry() {
        let report = json!({"updated": 0, "failures": []});
        let event = sync_event(&report, Some(620), |id| {
            assert_eq!(id, 620);
            Some(987)
        });
        assert!(matches!(
            event,
            Event::WorkshopBlocked {
                item: 987,
                missing_keys: false
            }
        ));
    }

    #[test]
    fn missing_keys_stay_visible_with_empty_sources_and_workshop_retries() {
        let report = json!({
            "updated": 0, "games_missing_keys": 1,
            "failures": [{"provider": "example", "error": "HTTP 404"}]
        });
        let event = sync_event(&report, Some(620), |_| Some(987));
        assert!(matches!(
            event,
            Event::WorkshopBlocked {
                item: 987,
                missing_keys: true
            }
        ));
        for appid in [Some(620), None] {
            let event = sync_event(&report, appid, |_| None);
            assert!(matches!(event, Event::Toast { text, .. } if text.contains("still missing")));
        }
    }

    #[test]
    fn source_misses_do_not_hide_updates_or_actionable_errors() {
        let miss = json!({"provider": "example", "error": "HTTP 404"});
        for (report, expected) in [
            (json!({"updated": 1, "failures": [miss]}), "Synced 1 game"),
            (json!({"updated": 0, "failures": []}), "already current"),
            (
                json!({"updated": 0, "failures": [miss, {"appid": 620, "error": "disk full"}]}),
                "disk full",
            ),
            (
                json!({"updated": 0, "failures": [miss, {"provider": "example", "error": "offline"}]}),
                "offline",
            ),
        ] {
            let event = sync_event(&report, Some(620), |_| None);
            assert!(matches!(event, Event::Toast { text, .. } if text.contains(expected)));
        }
    }

    #[test]
    fn sync_feedback_distinguishes_game_errors_from_source_warnings() {
        let warning = json!({ "provider": "example", "error": "offline" });
        let failure = json!({ "appid": 620, "error": "could not write the script" });
        assert_eq!(
            sync_feedback(&json!({ "updated": 0, "failures": [warning.clone(), failure.clone()] })),
            (
                "sync game 620: could not write the script — example: offline".into(),
                true
            )
        );
        assert_eq!(
            sync_feedback(&json!({ "updated": 1, "failures": [failure] })),
            (
                "Synced 1 game, but game 620 reported an error: could not write the script".into(),
                false
            )
        );
        assert_eq!(
            sync_feedback(&json!({ "updated": 0, "failures": [warning] })),
            ("No manifests updated — example: offline".into(), false)
        );
    }

    #[test]
    fn sync_feedback_counts_distinct_failed_games() {
        let failures = json!([
            {"appid": 9100003, "error": "offline"},
            {"appid": 9100003, "error": "could not write the script"},
            {"provider": "example", "error": "offline"},
            {"appid": 9100004, "error": "offline"}
        ]);
        assert_eq!(
            sync_feedback(&json!({ "updated": 1, "failures": failures })),
            ("Synced 1 game, but 2 games reported errors (first error: game 9100003: offline) — example: offline".into(), false)
        );
        assert_eq!(
            sync_feedback(&json!({ "updated": 0, "failures": failures })),
            (
                "sync 2 games (first error: game 9100003: offline) — example: offline".into(),
                true
            )
        );
    }

    #[test]
    fn sync_feedback_reports_rejected_hubcap_keys_and_missing_depot_keys() {
        let rejection = crate::hubcap::KEY_REJECTED;
        let failures = json!([{"provider": "hubcap", "error": rejection}]);
        assert_eq!(
            sync_feedback(&json!({"updated": 0, "failures": failures})),
            (format!("No manifests updated — {rejection}"), false)
        );
        let (message, _) =
            sync_feedback(&json!({"updated": 1, "failures": failures, "games_missing_keys": 1}));
        assert!(message.contains(rejection));
        assert!(message.contains("Depot keys are still missing"));
        assert_eq!(
            sync_feedback(&json!({"updated": 0, "games_missing_keys": 1})),
            ("No manifests updated — Depot keys are still missing for 1 game. Check your key sources in Settings.".into(), false)
        );
        assert_eq!(
            sync_feedback(&json!({"updated": 0, "failures": [], "games_missing_keys": 0})),
            ("Saved manifests are already current".into(), false)
        );
    }

    #[test]
    fn sync_prioritizes_auth_then_keyful_and_custom_errors() {
        let ryuu =
            "Ryuu rejected the API key. It may have expired; update or clear it in Settings.";
        let hubcap = crate::hubcap::KEY_REJECTED;
        let report = json!({
            "summary": {"missing_keys": [621]},
            "failures": [
                {"provider": "manilua", "error": "HTTP 404"},
                {"provider": "steamtools_github", "error": "HTTP 404"},
                {"provider": "hubcap", "error": "daily limit reached"},
                {"provider": "my-registry", "error": "offline", "custom": true},
                {"provider": "ryuu", "error": ryuu},
                {"provider": "hubcap", "error": hubcap}
            ]
        });
        assert_eq!(
            sync_feedback(&report),
            (format!("No manifests updated — {ryuu}; {hubcap}; hubcap: daily limit reached; my-registry: offline; manilua: HTTP 404; steamtools_github: HTTP 404"), false)
        );
    }

    #[test]
    fn only_commands_that_restart_steam_are_counted() {
        assert!(Command::RestartSteam.restarts_steam());
        assert!(Command::Fix(730).restarts_steam());
        assert!(!Command::SyncAll.restarts_steam());
        assert!(Command::UseSteamUpdates(620).restarts_steam());
        assert!(!Command::CopyDiagnostics.restarts_steam());
    }

    #[test]
    fn a_finished_restart_is_no_longer_counted() {
        let count = Arc::new(AtomicUsize::new(1));
        drop(SteamRestart(count.clone()));
        assert_eq!(count.load(Ordering::SeqCst), 0);
    }
}
