//! `cargo build --release` in a checkout is the whole install: once the binary
//! is linked, a detached helper starts `exxa serve`, whose first run puts
//! `exxa` on PATH, enables autostart, routes the Steam icon through
//! `exxa steam` and installs the container wrapper.
//!
//! Skipped for debug builds, in CI, inside package builds (makepkg, dpkg,
//! flatpak) and with `EXXA_NO_SETUP=1`.

use std::path::PathBuf;
use std::process::{Command, Stdio};

fn skip() -> bool {
    if std::env::var("PROFILE").as_deref() != Ok("release") {
        return true;
    }
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("linux") {
        return true;
    }
    [
        "CI",
        "EXXA_NO_SETUP",
        "pkgdir",
        "srcdir",
        "DEB_BUILD_ARCH",
        "FLATPAK_ID",
    ]
    .iter()
    .any(|name| std::env::var_os(name).is_some_and(|value| !value.is_empty()))
}

fn quote(path: &std::path::Path) -> String {
    format!("'{}'", path.display().to_string().replace('\'', "'\\''"))
}

fn main() {
    println!("cargo:rerun-if-changed=src/build.rs");
    println!("cargo:rerun-if-env-changed=EXXA_NO_SETUP");
    if skip() {
        return;
    }
    // OUT_DIR is <target>/[<triple>/]release/build/exxa-<hash>/out.
    let Some(release) = std::env::var_os("OUT_DIR")
        .map(PathBuf::from)
        .and_then(|out| out.ancestors().nth(3).map(PathBuf::from))
    else {
        return;
    };
    let bin = quote(&release.join("exxa"));
    // Wait (up to 30 min) for a binary newer than this build script run whose
    // size has settled, then hand over to `exxa serve`. A clippy or check run
    // never links, so the helper just times out.
    let script = format!(
        "stamp=$(mktemp) || exit 0\n\
         i=0\n\
         while [ $i -lt 900 ]; do\n\
           if [ -x {bin} ] && [ {bin} -nt \"$stamp\" ]; then\n\
             a=$(stat -c %s {bin}); sleep 3; b=$(stat -c %s {bin})\n\
             if [ \"$a\" = \"$b\" ]; then rm -f \"$stamp\"; exec {bin} serve; fi\n\
           fi\n\
           i=$((i + 1)); sleep 2\n\
         done\n\
         rm -f \"$stamp\"\n"
    );
    let spawn = |program: &str, args: &[&str]| {
        Command::new(program)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .is_ok()
    };
    if !spawn("setsid", &["-f", "sh", "-c", &script]) {
        let _ = spawn("sh", &["-c", &format!("({script}) &")]);
    }
    println!(
        "cargo:warning=ExxaTools sets itself up when the build finishes (EXXA_NO_SETUP=1 to skip)"
    );
}
