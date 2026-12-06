//! Self-update for source installations: fetch the current `main`, build it,
//! and install the new companion binary without changing session integration.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde_json::{json, Value};

pub const REPOSITORY: &str = "https://github.com/BetterCrusader1/ExxaTools.git";
pub const BRANCH: &str = "main";

/// The checkout used by `install.sh`. Keeping it inside ExxaTools' data dir
/// makes the install independent from wherever the user happened to clone first.
pub fn managed_source_dir() -> PathBuf {
    crate::paths::data_home().join("exxatools/source")
}

fn env_source_dir() -> Option<PathBuf> {
    std::env::var_os("EXXATOOLS_SOURCE")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
}

fn git_checkout(dir: PathBuf) -> Option<PathBuf> {
    (dir.join(".git").exists() && dir.join("Cargo.toml").is_file()).then_some(dir)
}

/// The source tree this installation should update. An explicit override wins;
/// otherwise use the checkout the running binary was built from when it still
/// exists, and finally fall back to the managed install location.
pub fn source_dir() -> PathBuf {
    if let Some(dir) = env_source_dir() {
        return dir;
    }
    if let Some(dir) = crate::live::checkout().and_then(git_checkout) {
        return dir;
    }
    managed_source_dir()
}

fn cargo() -> Option<PathBuf> {
    let home = crate::paths::home().join(".cargo/bin/cargo");
    if home.is_file() {
        return Some(home);
    }
    std::env::var_os("PATH").and_then(|path| {
        std::env::split_paths(&path)
            .map(|dir| dir.join("cargo"))
            .find(|candidate| candidate.is_file())
    })
}

fn command_error(command: &Command, error: std::io::Error) -> String {
    format!(
        "cannot run {}: {error}",
        command.get_program().to_string_lossy()
    )
}

fn git(root: &Path, args: &[&str], what: &str) -> Result<String, String> {
    let output = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(args)
        .output()
        .map_err(|error| format!("cannot run git: {error}"))?;
    if output.status.success() {
        return Ok(String::from_utf8_lossy(&output.stdout).trim().to_string());
    }
    let detail = String::from_utf8_lossy(&output.stderr).trim().to_string();
    Err(format!("{what} failed: {detail}"))
}

fn ensure_clean(root: &Path) -> Result<(), String> {
    let status = git(root, &["status", "--porcelain"], "git status")?;
    if status.is_empty() {
        return Ok(());
    }
    Err(format!(
        "{} has local changes; commit or stash them before updating",
        root.display()
    ))
}

fn clone_repository(root: &Path) -> Result<(), String> {
    if root.exists() && !root.join(".git").exists() {
        return Err(format!(
            "{} exists but is not an ExxaTools git checkout; move it away or set EXXATOOLS_SOURCE",
            root.display()
        ));
    }
    if root.join(".git").exists() {
        return Ok(());
    }
    if let Some(parent) = root.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|error| format!("cannot create {}: {error}", parent.display()))?;
    }
    let mut command = Command::new("git");
    command
        .args(["clone", "--branch", BRANCH, REPOSITORY])
        .arg(root)
        .stdin(Stdio::null());
    let output = command
        .output()
        .map_err(|error| command_error(&command, error))?;
    if output.status.success() {
        return Ok(());
    }
    let detail = String::from_utf8_lossy(&output.stderr).trim().to_string();
    Err(format!("git clone failed: {detail}"))
}

/// Fetch `main` and fast-forward the checkout. Returns `(cloned, before, after)`.
fn sync_checkout(root: &Path) -> Result<(bool, String, String), String> {
    let cloned = !root.join(".git").exists();
    clone_repository(root)?;
    git(root, &["fetch", "origin"], "git fetch")?;
    ensure_clean(root)?;
    let branch = git(
        root,
        &["rev-parse", "--abbrev-ref", "HEAD"],
        "git branch lookup",
    )?;
    if branch != BRANCH {
        git(root, &["checkout", BRANCH], "git checkout")?;
    }
    let (before, after) = fast_forward_main(|args, what| git(root, args, what))?;
    Ok((cloned, before, after))
}

fn fast_forward_main(
    mut git: impl FnMut(&[&str], &str) -> Result<String, String>,
) -> Result<(String, String), String> {
    let commits = git(
        &["rev-list", "--count", &format!("origin/{BRANCH}..HEAD")],
        "git local commit count",
    )?;
    if commits != "0" {
        return Err(format!(
            "local {BRANCH} has commits not on origin/{BRANCH}; save them on a separate branch and align {BRANCH} with origin/{BRANCH}, or use a clean checkout"
        ));
    }
    let before = git(&["rev-parse", "HEAD"], "git revision lookup")?;
    git(
        &["merge", "--ff-only", &format!("origin/{BRANCH}")],
        "git fast-forward",
    )?;
    let after = git(&["rev-parse", "HEAD"], "git revision lookup")?;
    Ok((before, after))
}

fn build(root: &Path) -> Result<PathBuf, String> {
    let cargo = cargo().ok_or_else(|| {
        "cargo not found; install Rust with https://rustup.rs or rerun install.sh".to_string()
    })?;
    let mut command = Command::new(&cargo);
    command
        .args(["build", "--release", "--locked"])
        .current_dir(root)
        .env("EXXA_NO_SETUP", "1")
        .env("CARGO_TARGET_DIR", root.join("target"))
        .env_remove("LD_AUDIT")
        .env_remove("LD_PRELOAD")
        .env_remove("LD_LIBRARY_PATH");
    if let Some(bin) = cargo.parent() {
        let path = std::env::var_os("PATH").unwrap_or_default();
        let mut paths = vec![bin.to_path_buf()];
        paths.extend(std::env::split_paths(&path));
        if let Ok(joined) = std::env::join_paths(paths) {
            command.env("PATH", joined);
        }
    }
    let status = command
        .status()
        .map_err(|error| command_error(&command, error))?;
    if !status.success() {
        return Err("cargo build failed".into());
    }
    let binary = root.join("target/release/exxa");
    if binary.is_file() {
        Ok(binary)
    } else {
        Err(format!("build finished without {}", binary.display()))
    }
}

fn absolute_dir(path: PathBuf) -> PathBuf {
    std::env::current_dir()
        .map(|current| absolute_dir_from(&path, &current))
        .unwrap_or(path)
}

fn absolute_dir_from(path: &Path, current: &Path) -> PathBuf {
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        current.join(path)
    }
}

fn ensure_engine(binary: &Path) -> Result<Value, String> {
    let mut command = Command::new(binary);
    command
        .args(["engine", "ensure", "--if-installed"])
        .env_remove("LD_AUDIT")
        .env_remove("LD_PRELOAD")
        .env_remove("LD_LIBRARY_PATH");
    let output = command
        .output()
        .map_err(|error| command_error(&command, error))?;
    if !output.status.success() {
        return Err(format!(
            "engine ensure exited with {}: {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    if !output.stderr.is_empty() {
        eprint!("{}", String::from_utf8_lossy(&output.stderr));
    }
    serde_json::from_slice(&output.stdout)
        .map_err(|error| format!("invalid engine ensure output: {error}"))
}

/// Update ExxaTools from the repository and install the result. The running
/// server notices the replaced companion and re-executes itself.
pub fn update() -> Result<Value, String> {
    let root = absolute_dir(source_dir());
    eprintln!("update: syncing {}", root.display());
    let (cloned, before, after) = sync_checkout(&root)?;
    if cloned || before != after {
        eprintln!(
            "update: {} -> {}",
            short_revision(&before),
            short_revision(&after)
        );
    } else {
        eprintln!("update: sources are current; rebuilding anyway");
    }

    eprintln!("update: building release binary");
    let binary = build(&root)?;

    // Existing launchers and autostart entries already point at the stable
    // companion path. Do not rerun setup here: update must not recreate
    // integration pieces the user deliberately removed.
    let companion_changed = crate::steamctl::install_companion_from(&binary)?;
    let (engine, engine_warning) = match ensure_engine(&binary) {
        Ok(result) => (result, None),
        Err(error) => {
            eprintln!("update: warning: could not ensure patched Vapor Forge: {error}");
            (Value::Null, Some(error))
        }
    };
    Ok(json!({
        "source": root.display().to_string(),
        "cloned": cloned,
        "before": before,
        "after": after,
        "sources_changed": cloned || before != after,
        "binary": binary.display().to_string(),
        "companion": crate::paths::companion_bin().display().to_string(),
        "companion_changed": companion_changed,
        "engine_updated": engine["updated"].as_bool().unwrap_or(false),
        "restart_steam_required": engine["restart_steam_required"].as_bool().unwrap_or(false),
        "engine": engine,
        "engine_warning": engine_warning,
    }))
}

fn short_revision(revision: &str) -> String {
    revision.chars().take(12).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn current_main_is_unchanged_and_behind_main_fast_forwards() {
        for after in ["original", "upstream"] {
            let expected: [(&[&str], &str); 4] = [
                (&["rev-list", "--count", "origin/main..HEAD"], "0"),
                (&["rev-parse", "HEAD"], "original"),
                (&["merge", "--ff-only", "origin/main"], ""),
                (&["rev-parse", "HEAD"], after),
            ];
            let mut commands = expected.into_iter();
            let result = fast_forward_main(|args, _| {
                let (expected_args, output) = commands.next().expect("unexpected git command");
                assert_eq!(args, expected_args);
                Ok(output.into())
            });
            assert!(commands.next().is_none());
            assert_eq!(result.unwrap(), ("original".into(), after.into()));
        }
    }

    #[test]
    fn ahead_and_diverged_main_are_rejected_before_merging() {
        for local_commits in ["1", "2"] {
            let error = fast_forward_main(|args, _| {
                assert_eq!(args, ["rev-list", "--count", "origin/main..HEAD"]);
                Ok(local_commits.into())
            })
            .unwrap_err();
            assert!(error.contains("local main has commits not on origin/main"));
            assert!(error.contains("save them on a separate branch"));
        }
    }

    #[test]
    fn managed_source_lives_under_exxatools_data() {
        assert!(managed_source_dir().ends_with("exxatools/source"));
    }

    #[test]
    fn short_revisions_keep_twelve_characters() {
        assert_eq!(short_revision("0123456789abcdef"), "0123456789ab");
    }

    #[test]
    fn relative_source_dirs_become_absolute() {
        assert_eq!(
            absolute_dir_from(Path::new("checkout"), Path::new("/work")),
            PathBuf::from("/work/checkout")
        );
        assert_eq!(
            absolute_dir_from(Path::new("/opt/checkout"), Path::new("/work")),
            PathBuf::from("/opt/checkout")
        );
    }
}
