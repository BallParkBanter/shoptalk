//! Nura fork: the first start under a new app id brings the old app's data along.
//!
//! The fork runs under its own Flatpak id (`branding.env` APP_ID), so it starts
//! with empty config, data and cache folders and its own keyring. Without this
//! module, moving from `ru.toxblh.Matras` (or from an earlier working name of
//! the fork) would mean signing in again and losing the open channel.
//!
//! What is copied, from the first id in `IMPORT_FROM` that has anything:
//!
//! | From (old id)                          | To (this id)              |
//! |----------------------------------------|---------------------------|
//! | `config/<id>/settings.json`            | same name                 |
//! | `config/<id>/session.json` (fallback)  | same name                 |
//! | `cache/<id>/snapshot.json`             | same name                 |
//! | `data/<id>/<host>.sqlite` (+wal/shm)   | same name                 |
//! | the session token in the old keyring   | this app's keyring        |
//!
//! Not copied: the HTTP/image cache (can be gigabytes, refills itself), the
//! sounds cache, a half-finished SSO sign-in.
//!
//! Rules: **copy only.** Nothing under the old id is written, moved or
//! deleted, and nothing already present under the new id is overwritten. A
//! marker file (`config/<this id>/nura-import.json`) records what was done so
//! it happens once. Demo runs (`MATRAS_DEMO*`) and `NURA_NO_IMPORT=1` skip it.
//!
//! Where the old token lives depends on how the old app ran:
//! * Flatpak with the Secret portal (the phone): oo7's file keyring
//!   `~/.var/app/<id>/data/keyrings/default.keyring`, encrypted with a key that
//!   gnome-keyring's portal keeps for that app id in the login keyring
//!   (attributes `xdg:schema=org.freedesktop.portal.Secret`, `app_id=<id>`).
//!   We read that key over the Secret Service (`--talk-name=org.freedesktop.secrets`
//!   is already in Matras's permissions) and open the file read-only.
//! * Outside a Flatpak: the host Secret Service, items `application=<id>`.
//! * No keyring at all: the plaintext `session.json`, copied with the files;
//!   session.rs then moves it into this app's keyring as it always has.
//!
//! The manifest needs `--filesystem=~/.var/app/<old id>:ro` for each old id.

use std::fs;
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use gtk::glib;
use serde_json::{json, Value};

/// Old app ids, newest first, from `branding.env`.
pub fn sources() -> Vec<&'static str> {
    parse_sources(env!("NURA_IMPORT_FROM"), crate::APP_ID)
}

fn parse_sources<'a>(list: &'a str, own: &str) -> Vec<&'a str> {
    list.split(',')
        .map(str::trim)
        .filter(|id| !id.is_empty() && *id != own)
        .collect()
}

fn skipped() -> bool {
    std::env::var_os("NURA_NO_IMPORT").is_some()
        || std::env::vars_os().any(|(k, _)| k.to_string_lossy().starts_with("MATRAS_DEMO"))
}

/// The config, data and cache base folders one app id used.
#[derive(Debug, Clone, PartialEq)]
struct Roots {
    config: PathBuf,
    data: PathBuf,
    cache: PathBuf,
}

impl Roots {
    fn has_anything(&self, id: &str) -> bool {
        self.config.join(id).is_dir()
            || self.data.join(id).is_dir()
            || self.cache.join(id).is_dir()
            || keyring_files(&self.data).next().is_some()
    }
}

/// Where an old id's folders may be, as this process sees them: its Flatpak
/// home `~/.var/app/<id>` first, then this process's own XDG folders (an old
/// copy that ran outside a Flatpak used those with an `<id>` subfolder).
fn candidate_roots(home: &Path, id: &str, own: &Roots) -> Vec<Roots> {
    let var = home.join(".var/app").join(id);
    vec![
        Roots {
            config: var.join("config"),
            data: var.join("data"),
            cache: var.join("cache"),
        },
        own.clone(),
    ]
}

fn own_roots() -> Roots {
    Roots {
        config: glib::user_config_dir(),
        data: crate::writable_data_dir(),
        cache: crate::cache::cache_root(),
    }
}

/// oo7 file keyrings under a data folder (legacy and v1 layouts).
fn keyring_files(data: &Path) -> impl Iterator<Item = PathBuf> {
    [
        data.join("keyrings/default.keyring"),
        data.join("keyrings/v1/default.keyring"),
    ]
    .into_iter()
    .filter(|p| p.is_file())
}

fn marker_path(own: &Roots) -> PathBuf {
    own.config.join(crate::APP_ID).join("nura-import.json")
}

fn read_marker(own: &Roots) -> Value {
    fs::read_to_string(marker_path(own))
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_else(|| json!({}))
}

fn write_marker(own: &Roots, value: &Value) {
    let path = marker_path(own);
    if let Some(dir) = path.parent() {
        let _ = fs::create_dir_all(dir);
    }
    if let Err(e) = fs::write(
        &path,
        serde_json::to_string_pretty(value).unwrap_or_default(),
    ) {
        tracing::warn!("import: could not write {}: {e}", path.display());
    }
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Copies `from` to `to` unless `to` exists. Private (0600) like everything
/// this app writes. Through a temporary name, so a crash never leaves half a
/// file where the app looks.
fn copy_new(from: &Path, to: &Path) -> std::io::Result<bool> {
    if !from.is_file() || to.exists() {
        return Ok(false);
    }
    let dir = to.parent().expect("a file has a parent");
    fs::create_dir_all(dir)?;
    let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
    let tmp = to.with_extension("nura-import-tmp");
    let bytes = fs::read(from)?;
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&tmp)?;
    file.write_all(&bytes)?;
    file.sync_all()?;
    fs::rename(&tmp, to)?;
    Ok(true)
}

/// The files part, for one old id and one set of its folders. Returns what
/// was copied (paths relative to the base folders).
fn copy_files(id: &str, old: &Roots, own: &Roots) -> Vec<String> {
    let me = crate::APP_ID;
    let mut copied = Vec::new();
    let mut copy = |base_old: &Path, base_new: &Path, name: &str, label: &str| match copy_new(
        &base_old.join(id).join(name),
        &base_new.join(me).join(name),
    ) {
        Ok(true) => copied.push(format!("{label}/{name}")),
        Ok(false) => {}
        Err(e) => tracing::warn!("import: {label}/{name}: {e}"),
    };
    copy(&old.config, &own.config, "settings.json", "config");
    copy(&old.config, &own.config, "session.json", "config");
    copy(&old.cache, &own.cache, "snapshot.json", "cache");
    // The message store: one SQLite file per server, with its WAL beside it.
    // A store already under the new id wins; otherwise all parts are copied
    // together so the WAL never pairs with another database.
    if let Ok(entries) = fs::read_dir(old.data.join(id)) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if !name.ends_with(".sqlite") || own.data.join(me).join(&name).exists() {
                continue;
            }
            for suffix in ["-wal", "-shm", ""] {
                // The main file last: until it exists the store is "not there".
                copy(&old.data, &own.data, &format!("{name}{suffix}"), "data");
            }
        }
    }
    copied
}

/// Startup, before anything reads settings or the store: copy the old app's
/// files once. Never fails the start; problems are logged.
pub fn import_files() {
    if skipped() {
        return;
    }
    let own = own_roots();
    let mut marker = read_marker(&own);
    if marker.get("files").is_some() {
        return;
    }
    let home = glib::home_dir();
    let mut result = json!({ "from": Value::Null, "copied": [], "at": now() });
    'ids: for id in sources() {
        for old in candidate_roots(&home, id, &own) {
            if old.has_anything(id) {
                let copied = copy_files(id, &old, &own);
                tracing::info!("import: from {id} ({}): {copied:?}", old.config.display());
                result = json!({ "from": id, "copied": copied, "at": now() });
                break 'ids;
            }
        }
    }
    marker["files"] = result;
    write_marker(&own, &marker);
}

/// One signed-in account: server URL and token.
type Session = (String, String);

fn parse_session(secret: &[u8]) -> Option<Session> {
    let value: Value = serde_json::from_slice(secret).ok()?;
    let read = |key: &str| {
        value
            .get(key)
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    };
    Some((read("server")?, read("token")?))
}

/// Secrets of every item matching `attributes`, read with the Secret
/// Service's own `SearchItems` + `GetSecrets` calls.
///
/// Not through oo7's `Item` wrapper: gnome-keyring 51 lists an item its
/// portal created since the daemon started, but answers "Object does not
/// exist" to any call on the item itself (found in the Nura VM, 2026-12-06).
/// The service-level calls work for those items too.
#[cfg(feature = "secret-service")]
async fn service_secrets(attributes: &[(&str, &str)]) -> Result<Vec<Vec<u8>>, String> {
    use oo7::zbus::{self, zvariant};
    use std::collections::HashMap;
    let e = |e: zbus::Error| e.to_string();
    let conn = zbus::Connection::session().await.map_err(e)?;
    let service = zbus::Proxy::new(
        &conn,
        "org.freedesktop.secrets",
        "/org/freedesktop/secrets",
        "org.freedesktop.Secret.Service",
    )
    .await
    .map_err(e)?;
    let attrs: HashMap<&str, &str> = attributes.iter().copied().collect();
    let (unlocked, locked): (
        Vec<zvariant::OwnedObjectPath>,
        Vec<zvariant::OwnedObjectPath>,
    ) = service.call("SearchItems", &(attrs,)).await.map_err(e)?;
    let mut items = unlocked;
    if !locked.is_empty() {
        // No prompt handling: if unlocking needs a password prompt, the
        // import is retried on a later start instead.
        let (done, _prompt): (Vec<zvariant::OwnedObjectPath>, zvariant::OwnedObjectPath) =
            service.call("Unlock", &(locked,)).await.map_err(e)?;
        items.extend(done);
    }
    if items.is_empty() {
        return Ok(Vec::new());
    }
    let (_, session): (zvariant::OwnedValue, zvariant::OwnedObjectPath) = service
        .call("OpenSession", &("plain", zvariant::Value::from("")))
        .await
        .map_err(e)?;
    type Secret = (zvariant::OwnedObjectPath, Vec<u8>, Vec<u8>, String);
    let secrets: Result<HashMap<zvariant::OwnedObjectPath, Secret>, String> = service
        .call("GetSecrets", &(&items, &session))
        .await
        .map_err(e);
    let _ = conn
        .call_method(
            Some("org.freedesktop.secrets"),
            session.as_str(),
            Some("org.freedesktop.Secret.Session"),
            "Close",
            &(),
        )
        .await;
    // Same order as the search returned them.
    let mut secrets = secrets?;
    Ok(items
        .iter()
        .filter_map(|path| secrets.remove(path).map(|(_, _, value, _)| value))
        .collect())
}

/// Every session the old app `id` stored, wherever it stored it.
#[cfg(feature = "secret-service")]
async fn old_sessions(
    id: &str,
    home: &Path,
    own: &Roots,
) -> Result<(Vec<Session>, &'static str), String> {
    let wanted = std::collections::HashMap::from([("application", id), ("type", "session")]);

    // 1. The old app's own file keyring (a Flatpak with the Secret portal),
    //    opened with the key gnome-keyring's portal keeps for that app id.
    //    Our own keyring folder is not the old app's.
    for old in candidate_roots(home, id, own)
        .into_iter()
        .filter(|r| r != own)
    {
        for file in keyring_files(&old.data) {
            let keys = service_secrets(&[
                ("xdg:schema", "org.freedesktop.portal.Secret"),
                ("app_id", id),
            ])
            .await
            .map_err(|e| format!("portal key: {e}"))?;
            let Some(key) = keys.into_iter().next() else {
                return Err(format!(
                    "{} exists but the portal key for {id} is missing",
                    file.display()
                ));
            };
            let keyring = oo7::file::Keyring::load(&file, oo7::Secret::from(key))
                .await
                .map_err(|e| format!("{}: {e}", file.display()))?;
            let items = keyring
                .search_items(&wanted)
                .await
                .map_err(|e| e.to_string())?;
            let found: Vec<Session> = items
                .iter()
                .filter_map(|item| parse_session(item.secret().as_bytes()))
                .collect();
            if !found.is_empty() {
                return Ok((found, "old file keyring"));
            }
        }
    }

    // 2. The host Secret Service (an old copy that ran outside a Flatpak).
    let found = service_secrets(&[("application", id), ("type", "session")])
        .await
        .map_err(|e| format!("secret service: {e}"))?
        .iter()
        .filter_map(|secret| parse_session(secret))
        .collect();
    Ok((found, "host secret service"))
}

/// Called before the stored sessions are read: if this app id has never
/// imported a session, copy the old app's into this app's keyring. A failure
/// (keyring locked, portal missing) is retried on the next start, three
/// times at most; "nothing there" is final.
#[cfg(feature = "secret-service")]
pub async fn import_sessions() {
    if skipped() {
        return;
    }
    let own = own_roots();
    let mut marker = read_marker(&own);
    let attempts = marker
        .pointer("/sessions/attempts")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    if marker.pointer("/sessions/done").and_then(Value::as_bool) == Some(true) || attempts >= 3 {
        return;
    }
    let home = glib::home_dir();
    let mut outcome = json!({ "done": true, "from": Value::Null, "count": 0, "at": now() });
    for id in sources() {
        match old_sessions(id, &home, &own).await {
            Ok((sessions, how)) if !sessions.is_empty() => {
                for (server, token) in &sessions {
                    crate::session::save_async(server, token).await;
                }
                tracing::info!("import: {} session(s) from {id} ({how})", sessions.len());
                outcome = json!({ "done": true, "from": id, "how": how, "count": sessions.len(), "at": now() });
                break;
            }
            Ok(_) => {}
            Err(e) => {
                tracing::warn!("import: sessions from {id}: {e}");
                outcome =
                    json!({ "done": false, "attempts": attempts + 1, "error": e, "at": now() });
                break;
            }
        }
    }
    marker["sessions"] = outcome;
    write_marker(&own, &marker);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("nura-import-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn roots(base: &Path) -> Roots {
        Roots {
            config: base.join("config"),
            data: base.join("data"),
            cache: base.join("cache"),
        }
    }

    #[test]
    fn sources_skip_blanks_and_our_own_id() {
        assert_eq!(
            parse_sources(" ru.toxblh.Matras, ,io.x.Own,io.x.Older ", "io.x.Own"),
            vec!["ru.toxblh.Matras", "io.x.Older"]
        );
    }

    #[test]
    fn copies_once_never_overwrites_and_leaves_the_old_files_alone() {
        let base = tmp("copy");
        let old = roots(&base.join("old"));
        let own = roots(&base.join("new"));
        let id = "ru.toxblh.Matras";
        let me = crate::APP_ID;
        fs::create_dir_all(old.config.join(id)).unwrap();
        fs::create_dir_all(old.cache.join(id).join("http")).unwrap();
        fs::create_dir_all(old.data.join(id)).unwrap();
        fs::write(
            old.config.join(id).join("settings.json"),
            r#"{"background":false}"#,
        )
        .unwrap();
        fs::write(old.config.join(id).join("sso-pending.json"), "{}").unwrap();
        fs::write(old.cache.join(id).join("snapshot.json"), "{}").unwrap();
        fs::write(old.cache.join(id).join("http/blob"), "big").unwrap();
        fs::write(old.data.join(id).join("mm.example.com.sqlite"), "db").unwrap();
        fs::write(old.data.join(id).join("mm.example.com.sqlite-wal"), "wal").unwrap();
        // Already there under the new id: must survive.
        fs::create_dir_all(own.cache.join(me)).unwrap();
        fs::write(own.cache.join(me).join("snapshot.json"), "mine").unwrap();

        let copied = copy_files(id, &old, &own);
        assert!(copied.contains(&"config/settings.json".to_string()));
        assert!(copied.contains(&"data/mm.example.com.sqlite".to_string()));
        assert!(copied.contains(&"data/mm.example.com.sqlite-wal".to_string()));
        assert!(!copied
            .iter()
            .any(|c| c.contains("sso-pending") || c.contains("http")));
        assert_eq!(
            fs::read_to_string(own.cache.join(me).join("snapshot.json")).unwrap(),
            "mine"
        );
        assert_eq!(
            fs::read_to_string(own.config.join(me).join("settings.json")).unwrap(),
            r#"{"background":false}"#
        );
        let mode = fs::metadata(own.data.join(me).join("mm.example.com.sqlite"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);
        // The old files are all still there, unchanged.
        assert_eq!(
            fs::read_to_string(old.data.join(id).join("mm.example.com.sqlite")).unwrap(),
            "db"
        );
        assert!(old.config.join(id).join("settings.json").exists());
        // A second run copies nothing.
        assert!(copy_files(id, &old, &own).is_empty());
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn flatpak_home_comes_first() {
        let own = roots(Path::new("/own"));
        let found = candidate_roots(Path::new("/home/me"), "ru.toxblh.Matras", &own);
        assert_eq!(
            found[0].config,
            Path::new("/home/me/.var/app/ru.toxblh.Matras/config")
        );
        assert_eq!(found[1], own);
    }

    #[test]
    fn a_session_needs_both_server_and_token() {
        assert_eq!(
            parse_session(br#"{"server":"https://mm.example.com","token":"t"}"#),
            Some(("https://mm.example.com".into(), "t".into()))
        );
        assert_eq!(
            parse_session(br#"{"server":"https://mm.example.com","token":""}"#),
            None
        );
        assert_eq!(parse_session(b"not json"), None);
    }
}
