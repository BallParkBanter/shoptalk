//! Nura fork: who this build is.
//!
//! Everything here comes from `branding.env` and the git checkout, through
//! build.rs. Upstream Matras code reads [`crate::APP_ID`] and [`APP_NAME`];
//! nothing else in the tree names the app (see docs/FORK.md).

use adw::prelude::*;

/// The name people see.
pub const APP_NAME: &str = env!("NURA_APP_NAME");
/// Our own version (`branding.env`), not upstream's.
pub const VERSION: &str = env!("NURA_VERSION");
/// The Matras release this build is based on (the workspace version, which
/// the fork leaves as upstream sets it).
pub const UPSTREAM_VERSION: &str = env!("CARGO_PKG_VERSION");
/// Short git hash of the build, `-dirty` if it had uncommitted changes.
pub const GIT_HASH: &str = env!("NURA_GIT_HASH");
/// Build date, `YYYY-MM-DD`.
pub const BUILD_DATE: &str = env!("NURA_BUILD_DATE");

/// Read by `nura-versions` with `grep -ao 'nura-build:[^;]*'` from the
/// installed binary (nura-design docs/RELEASES.md).
#[used]
static NURA_BUILD_MARK: &str = concat!(
    "nura-build:",
    env!("NURA_VERSION"),
    ":",
    env!("NURA_GIT_HASH"),
    ":",
    env!("NURA_BUILD_DATE"),
    ";"
);

const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

/// `(year, month name, day)` of the build date, if it parses.
fn date_parts(date: &str) -> Option<(&str, &'static str, u32)> {
    let mut it = date.splitn(3, '-');
    let y = it.next()?;
    let m: usize = it.next()?.parse().ok()?;
    let d: u32 = it.next()?.parse().ok()?;
    Some((y, MONTHS.get(m.checked_sub(1)?)?, d))
}

/// `0.1.0 (547d0f2, Dec 6 2026)`: the About dialog's version.
pub fn version_long() -> String {
    let date = date_parts(BUILD_DATE)
        .map(|(y, m, d)| format!("{m} {d} {y}"))
        .unwrap_or_else(|| BUILD_DATE.to_string());
    format!("{VERSION} ({GIT_HASH}, {date})")
}

/// `based on Matras 1.2.1`.
pub fn based_on() -> String {
    format!("based on Matras {UPSTREAM_VERSION}")
}

/// `Version 0.1.0 · build 547d0f2 · Dec 6 · based on Matras 1.2.1`: the last
/// line of the settings, as in every Nura app.
pub fn footer() -> String {
    let date = date_parts(BUILD_DATE)
        .map(|(_, m, d)| format!("{m} {d}"))
        .unwrap_or_else(|| BUILD_DATE.to_string());
    format!(
        "Version {VERSION} · build {GIT_HASH} · {date} · {}",
        based_on()
    )
}

/// What About, Troubleshooting, Debugging Information shows.
pub fn debug_info() -> String {
    format!(
        "{APP_NAME} {}\napp id {}\n{}\nhttps://altlinux.space/toxblh/matras\n",
        version_long(),
        crate::APP_ID,
        based_on()
    )
}

/// The settings page's last group: one dim, selectable version line.
pub fn version_group() -> adw::PreferencesGroup {
    let label = gtk::Label::builder()
        .label(footer())
        .wrap(true)
        .selectable(true)
        .justify(gtk::Justification::Center)
        .css_classes(["dim-label", "caption"])
        .margin_top(12)
        .build();
    let group = adw::PreferencesGroup::new();
    group.add(&label);
    group
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_lines_follow_the_nura_format() {
        assert_eq!(date_parts("2026-12-06"), Some(("2026", "Dec", 6)));
        assert_eq!(date_parts("unknown"), None);
        assert!(version_long().starts_with(&format!("{VERSION} (")));
        assert!(footer().starts_with(&format!("Version {VERSION} · build ")));
        assert!(footer().ends_with(&format!("based on Matras {UPSTREAM_VERSION}")));
    }

    #[test]
    fn the_build_mark_is_what_nura_versions_greps_for() {
        assert!(NURA_BUILD_MARK.starts_with(&format!("nura-build:{VERSION}:")));
        assert!(NURA_BUILD_MARK.ends_with(';'));
        assert_eq!(NURA_BUILD_MARK.matches(':').count(), 3);
    }

    #[test]
    fn branding_is_complete() {
        assert!(!APP_NAME.is_empty());
        assert!(crate::APP_ID.contains('.'), "a reverse-DNS app id");
        assert!(!env!("NURA_APP_BIN").contains('/'));
    }
}
