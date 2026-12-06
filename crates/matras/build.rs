use std::path::Path;
use std::process::Command;

// Bundle the Adwaita symbolic icons the UI names into the binary. On the
// desktop these come from the system icon theme; an Android APK has no such
// theme, so without this every toolbar button is a broken-image placeholder.
// Compiled into a gresource and registered at startup (see `run`).
//
// glib-compile-resources is invoked directly rather than through
// glib-build-tools: that crate pulls `glib` into the build-dependency graph,
// whose *-sys build scripts read the cross build's PKG_CONFIG_PATH and leak
// aarch64 link paths into the host build-script link. A bare command has no
// such graph.
fn main() {
    nura_identity();
    let out_dir = std::env::var("OUT_DIR").unwrap();
    let xml = "icons/matras.gresource.xml";
    let out = Path::new(&out_dir).join("matras-icons.gresource");

    let status = Command::new("glib-compile-resources")
        .arg("--sourcedir=icons")
        .arg("--target")
        .arg(&out)
        .arg(xml)
        .status()
        .expect("glib-compile-resources must be on PATH");
    assert!(status.success(), "glib-compile-resources failed");

    println!("cargo:rerun-if-changed={xml}");
    println!("cargo:rerun-if-changed=icons/scalable");
}

/// Nura fork: the app's name, id and version come from `branding.env` at the
/// repository root (the one place that names the app; see docs/FORK.md), and
/// the build's git hash and date are baked in the way every Nura app does it
/// (nura-design docs/RELEASES.md). All of it reaches the code as `env!()`.
fn nura_identity() {
    let manifest = std::env::var("CARGO_MANIFEST_DIR").unwrap();
    let root = Path::new(&manifest).join("../..");
    let branding = root.join("branding.env");
    println!("cargo:rerun-if-changed={}", branding.display());
    let text = std::fs::read_to_string(&branding).expect("branding.env at the repository root");
    let mut seen = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let value = value.trim().trim_matches('"');
        println!(
            "cargo:rustc-env=NURA_{}={value}",
            key.trim().trim_start_matches("NURA_")
        );
        seen.push(key.trim().trim_start_matches("NURA_").to_string());
    }
    for key in [
        "APP_NAME",
        "APP_ID",
        "APP_BIN",
        "APP_SLUG",
        "APP_REPO_URL",
        "VERSION",
        "IMPORT_FROM",
    ] {
        assert!(
            seen.iter().any(|k| k == key),
            "branding.env is missing {key}"
        );
    }

    println!("cargo:rerun-if-env-changed=NURA_GIT_HASH");
    println!("cargo:rerun-if-env-changed=NURA_BUILD_DATE");
    println!("cargo:rerun-if-env-changed=SOURCE_DATE_EPOCH");
    let git = |args: &[&str]| -> Option<String> {
        let out = Command::new("git")
            .arg("-C")
            .arg(&root)
            .args(args)
            .output()
            .ok()?;
        out.status
            .success()
            .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
    };
    let hash = match std::env::var("NURA_GIT_HASH") {
        Ok(h) if !h.trim().is_empty() => h.trim().to_string(),
        _ => match git(&["rev-parse", "--short=7", "HEAD"]).filter(|h| !h.is_empty()) {
            Some(h) => {
                for flag in ["--git-dir", "--git-common-dir"] {
                    if let Some(d) = git(&["rev-parse", "--path-format=absolute", flag]) {
                        let mut watch =
                            vec!["HEAD".to_string(), "index".into(), "packed-refs".into()];
                        watch.extend(git(&["symbolic-ref", "-q", "HEAD"]));
                        // Only files that exist: a missing one makes cargo rerun every build.
                        for name in watch {
                            let file = Path::new(&d).join(name);
                            if file.exists() {
                                println!("cargo:rerun-if-changed={}", file.display());
                            }
                        }
                    }
                }
                // Tracked files only: build output must not mark a build dirty.
                let dirty = git(&["status", "--porcelain", "--untracked-files=no"])
                    .is_some_and(|s| !s.is_empty());
                if dirty {
                    format!("{h}-dirty")
                } else {
                    h
                }
            }
            None => "unknown".into(),
        },
    };
    let date = match std::env::var("NURA_BUILD_DATE") {
        Ok(d) if !d.trim().is_empty() => d.trim().to_string(),
        _ => {
            let mut cmd = Command::new("date");
            if let Ok(epoch) = std::env::var("SOURCE_DATE_EPOCH") {
                cmd.arg("-u").arg(format!("-d@{}", epoch.trim()));
            }
            cmd.arg("+%Y-%m-%d")
                .output()
                .ok()
                .filter(|o| o.status.success())
                .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
                .unwrap_or_else(|| "unknown".into())
        }
    };
    println!("cargo:rustc-env=NURA_GIT_HASH={hash}");
    println!("cargo:rustc-env=NURA_BUILD_DATE={date}");
}
