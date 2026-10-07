//! The rest of the media API the call UI uses beyond joining and hands:
//! meeting chat with files, the lobby and the door, co-hosts, guest links,
//! invitations, recording and SIP telephony — enough of each for the client
//! to be exercised end to end (matras-mobile phase 4 had `p4-mock-api.mjs`
//! for the same).
//!
//! Dev hooks, for the other side of a conversation without a second client:
//!
//! * `POST /v1/_dev/knock/{call}` `{"name"}` — a guest waits in the lobby;
//! * `POST /v1/_dev/chat/{call}` `{"text","from"?}` — Lena (or `from`) writes
//!   in the meeting chat (`@anton` mentions us).

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{json, Value};

use super::{display_name, err, hex, App, Calls};
use crate::{now, username, LENA, MIKK, SARA};

const MAX_FILE: usize = 5 << 20;

#[derive(Default)]
pub struct Parity {
    chat: Vec<Msg>,
    rev: i64,
    files: HashMap<String, (String, Vec<u8>)>,
    lobby: Vec<(String, String, &'static str)>,
    locked: bool,
    cohosts: Vec<String>,
    recording: Option<Value>,
    recordings: HashMap<String, &'static str>,
    legs: Vec<Value>,
}

struct Msg {
    id: i64,
    rev: i64,
    uid: String,
    guest: bool,
    created: i64,
    text: String,
    file: Option<Value>,
}

/// RFC 3339 in UTC, from Unix milliseconds.
fn iso(ms: i64) -> String {
    let (secs, days) = (ms / 1000 % 86400, ms / 1000 / 86400);
    // Howard Hinnant's civil_from_days.
    let z = days + 719_468;
    let era = z / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        secs / 3600,
        secs / 60 % 60,
        secs % 60
    )
}

fn ok() -> Response {
    Json(json!({})).into_response()
}

impl Parity {
    fn bump(&mut self) -> i64 {
        self.rev += 1;
        self.rev
    }

    fn message(&self, m: &Msg, viewer: &str) -> Value {
        let name = if m.guest {
            m.uid.clone()
        } else {
            display_name(&m.uid)
        };
        let mentions_me = !m.guest && m.text.contains(&format!("@{}", username(viewer)));
        json!({
            "id": m.id, "rev": m.rev, "created_at": iso(m.created), "source": "web",
            "author": {"kind": if m.guest { "guest" } else { "employee" }, "name": name,
                       "me": m.uid == viewer, "principal_id": m.uid},
            "text": m.text, "links": [], "mentions": [], "mentions_me": mentions_me,
            "file": m.file, "deleted": false, "deleted_by_moderator": false,
            "can_delete": m.uid == viewer,
        })
    }

    fn post(&mut self, uid: &str, guest: bool, text: &str, file: Option<Value>) -> i64 {
        let rev = self.bump();
        let id = self.chat.len() as i64 + 1;
        self.chat.push(Msg {
            id,
            rev,
            uid: uid.to_string(),
            guest,
            created: now(),
            text: text.to_string(),
            file,
        });
        id
    }
}

/// Adds what this module keeps to `GET /v1/calls/{id}`.
pub fn snapshot(g: &Calls, call_id: &str, uid: &str, origin: &str, v: &mut Value) {
    let p = g.parity.get(call_id);
    let host = v["host_id"] == uid;
    let cohosts = p.map(|p| p.cohosts.clone()).unwrap_or_default();
    if cohosts.iter().any(|c| c == uid) {
        v["my_role"] = json!("cohost");
    }
    v["cohost_ids"] = json!(cohosts);
    v["meet_url"] = json!(format!("{origin}/call/{call_id}"));
    v["locked"] = json!(p.is_some_and(|p| p.locked));
    v["lobby"] = json!(p
        .map(|p| p
            .lobby
            .iter()
            .map(|(id, name, state)| json!({"admission_id": id, "display_name": name, "state": state}))
            .collect::<Vec<_>>())
        .unwrap_or_default());
    v["recording"] = p.and_then(|p| p.recording.clone()).unwrap_or(Value::Null);
    v["recording_options"] = json!({
        "default": "90d", "allowed": ["30d", "90d", "365d", "unlimited"],
        "enabled": true, "summary_available": true,
    });
    v["sip"] = json!({
        "dial_in": {"numbers": ["+7 495 000-00-00"], "pin": "4821"},
        "can_dial": host,
        "legs": p.map(|p| p.legs.clone()).unwrap_or_default(),
    });
}

impl App {
    /// Runs `f` on a call's parity state, then wakes the event stream.
    fn parity<T>(&self, call_id: &str, f: impl FnOnce(&mut Parity) -> T) -> T {
        let out = {
            let mut g = self.gomon.lock().unwrap();
            f(g.parity.entry(call_id.to_string()).or_default())
        };
        self.bump();
        out
    }
}

type Shared = State<Arc<App>>;

// An axum Response is the error a handler returns as is.
#[allow(clippy::result_large_err)]
fn user_of(app: &App, headers: &HeaderMap) -> Result<String, Response> {
    app.media_user(headers)
        .ok_or_else(|| err(StatusCode::UNAUTHORIZED, "unauthorized"))
}

async fn chat_read(
    State(app): Shared,
    headers: HeaderMap,
    Path(call_id): Path<String>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let uid = match user_of(&app, &headers) {
        Ok(u) => u,
        Err(e) => return e,
    };
    let after: i64 = q.get("after_rev").and_then(|s| s.parse().ok()).unwrap_or(0);
    let mut g = app.gomon.lock().unwrap();
    let p = g.parity.entry(call_id).or_default();
    let messages: Vec<Value> = p
        .chat
        .iter()
        .filter(|m| m.rev > after)
        .map(|m| p.message(m, &uid))
        .collect();
    Json(json!({
        "messages": messages, "rev": p.rev, "can_post": true, "moderator": false,
        "files": {"can_upload": true, "max_bytes": MAX_FILE, "extensions": []},
    }))
    .into_response()
}

async fn chat_post(
    State(app): Shared,
    headers: HeaderMap,
    Path(call_id): Path<String>,
    Json(body): Json<Value>,
) -> Response {
    let uid = match user_of(&app, &headers) {
        Ok(u) => u,
        Err(e) => return e,
    };
    let text = body["text"].as_str().unwrap_or_default().trim().to_string();
    let file = body["file_id"].as_str().and_then(|id| {
        let g = app.gomon.lock().unwrap();
        let (name, bytes) = g.parity.get(&call_id)?.files.get(id)?;
        let image = [".png", ".jpg", ".jpeg", ".gif", ".webp"]
            .iter()
            .any(|e| name.to_lowercase().ends_with(e));
        Some(json!({"file_id": id, "name": name, "size": bytes.len(),
                    "mime": "application/octet-stream",
                    "kind": if image { "image" } else { "file" }}))
    });
    if text.is_empty() && file.is_none() {
        return err(StatusCode::BAD_REQUEST, "validation");
    }
    let message = app.parity(&call_id, |p| {
        let id = p.post(&uid, false, &text, file);
        p.message(&p.chat[id as usize - 1], &uid)
    });
    Json(json!({ "message": message })).into_response()
}

async fn chat_upload(
    State(app): Shared,
    headers: HeaderMap,
    Path(call_id): Path<String>,
    Query(q): Query<HashMap<String, String>>,
    body: Bytes,
) -> Response {
    if let Err(e) = user_of(&app, &headers) {
        return e;
    }
    let name = q.get("name").cloned().unwrap_or_else(|| "file".into());
    if name.ends_with(".exe") || name.ends_with(".sh") {
        return err(StatusCode::UNPROCESSABLE_ENTITY, "executable");
    }
    if body.len() > MAX_FILE {
        return (
            StatusCode::PAYLOAD_TOO_LARGE,
            Json(
                json!({"error": {"code": "too_large", "message": "too large",
                                  "details": {"max_bytes": MAX_FILE}}}),
            ),
        )
            .into_response();
    }
    let id = format!("file-{}", hex(12));
    let size = body.len();
    app.parity(&call_id, |p| {
        p.files.insert(id.clone(), (name.clone(), body.to_vec()))
    });
    Json(json!({"file": {"file_id": id, "name": name, "size": size,
                         "mime": "application/octet-stream", "kind": "file"}}))
    .into_response()
}

async fn file_link(State(app): Shared, Path(file_id): Path<String>) -> Response {
    let name = {
        let g = app.gomon.lock().unwrap();
        g.parity
            .values()
            .find_map(|p| p.files.get(&file_id).map(|(n, _)| n.clone()))
    };
    match name {
        Some(name) => Json(json!({
            "url": format!("{}/v1/_files/{file_id}", app.public_url),
            "expires_at": iso(now() + 300_000), "name": name,
        }))
        .into_response(),
        None => err(StatusCode::NOT_FOUND, "not_found"),
    }
}

async fn file_bytes(State(app): Shared, Path(file_id): Path<String>) -> Response {
    let g = app.gomon.lock().unwrap();
    match g.parity.values().find_map(|p| p.files.get(&file_id)) {
        Some((_, bytes)) => bytes.clone().into_response(),
        None => err(StatusCode::NOT_FOUND, "not_found"),
    }
}

/// `lock`, `cohosts`, `guest-links`, `invitations`, `recording/start|stop`,
/// `sip/dial`: everything addressed to a call.
async fn call_cmd(
    State(app): Shared,
    headers: HeaderMap,
    Path((call_id, what)): Path<(String, String)>,
    body: Option<Json<Value>>,
) -> Response {
    let uid = match user_of(&app, &headers) {
        Ok(u) => u,
        Err(e) => return e,
    };
    let body = body.map(|Json(b)| b).unwrap_or_default();
    let (host, channel_id) = {
        let g = app.gomon.lock().unwrap();
        let Some(c) = g.calls.get(&call_id) else {
            return err(StatusCode::NOT_FOUND, "not_found");
        };
        let co = g
            .parity
            .get(&call_id)
            .is_some_and(|p| p.cohosts.contains(&uid));
        (c.host == uid || co, c.channel_id.clone())
    };
    let moderated = !matches!(what.as_str(), "invitations");
    if moderated && !host {
        return err(StatusCode::FORBIDDEN, "forbidden");
    }
    match what.as_str() {
        "lock" => {
            let locked = body["locked"].as_bool().unwrap_or(false);
            app.parity(&call_id, |p| p.locked = locked);
            ok()
        }
        "cohosts" => {
            let user = body["user_id"].as_str().unwrap_or_default().to_string();
            app.parity(&call_id, |p| p.cohosts.push(user));
            ok()
        }
        "guest-links" => Json(json!({
            "link_id": format!("gl-{}", hex(8)), "url_token": hex(24),
            "expires_at": iso(now() + 86_400_000),
        }))
        .into_response(),
        "invitations" => {
            for invitee in body["invitees"].as_array().into_iter().flatten() {
                if let Some(invitee) = invitee.as_str() {
                    app.invite(&call_id, &channel_id, &uid, invitee);
                }
            }
            ok()
        }
        "recording-start" => {
            let rec = json!({
                "recording_id": format!("rec-{}", hex(8)), "state": "RECORDING",
                "started_at": iso(now()), "by": display_name(&uid),
                "mode": body["mode"], "retention": body["retention"], "summary": body["summary"],
            });
            println!("recording start: {body}");
            app.parity(&call_id, |p| p.recording = Some(rec));
            ok()
        }
        "recording-stop" => {
            app.parity(&call_id, |p| {
                if let Some(r) = p.recording.take() {
                    let id = r["recording_id"].as_str().unwrap_or_default().to_string();
                    p.recordings.insert(id, "READY");
                }
            });
            ok()
        }
        "sip-dial" => {
            let (number, name) = if let Some(n) = body["number"].as_str() {
                (n.to_string(), String::new())
            } else if let Some(u) = body["user_id"].as_str() {
                ("+7 900 000-00-01".to_string(), display_name(u))
            } else {
                ("+7 812 555-01-02".to_string(), "Ольга Смирнова".to_string())
            };
            if number.trim().len() < 3 {
                return err(StatusCode::BAD_REQUEST, "validation");
            }
            dial(&app, &call_id, &uid, number, name);
            ok()
        }
        _ => err(StatusCode::NOT_FOUND, "not_found"),
    }
}

/// A phone leg that rings and answers on its own: DIALING → RINGING → ANSWERED.
fn dial(app: &Arc<App>, call_id: &str, uid: &str, number: String, name: String) {
    let leg_id = format!("leg-{}", hex(8));
    let masked = format!(
        "{}••••{}",
        &number[..number.len().min(3)],
        &number[number.len().saturating_sub(2)..]
    );
    let leg = json!({
        "leg_id": leg_id, "direction": "outbound", "state": "DIALING", "number": number,
        "number_masked": masked, "display_name": name, "target_kind": "number",
        "connection_id": null, "reason": null, "sip_status": null,
        "created_at": iso(now()), "terminal": false, "requested_by": uid,
    });
    app.parity(call_id, |p| p.legs.insert(0, leg));
    let (app, call_id) = (app.clone(), call_id.to_string());
    tokio::spawn(async move {
        for (secs, state) in [(2, "RINGING"), (3, "ANSWERED")] {
            tokio::time::sleep(Duration::from_secs(secs)).await;
            let moved = app.parity(&call_id, |p| {
                let leg = p.legs.iter_mut().find(|l| l["leg_id"] == leg_id.as_str());
                match leg {
                    Some(l) if !l["terminal"].as_bool().unwrap_or(false) => {
                        l["state"] = json!(state);
                        true
                    }
                    _ => false,
                }
            });
            if !moved {
                return;
            }
        }
    });
}

async fn leg_cmd(
    State(app): Shared,
    headers: HeaderMap,
    Path((leg_id, action)): Path<(String, String)>,
) -> Response {
    let uid = match user_of(&app, &headers) {
        Ok(u) => u,
        Err(e) => return e,
    };
    let found = {
        let g = app.gomon.lock().unwrap();
        g.parity.iter().find_map(|(call, p)| {
            p.legs
                .iter()
                .find(|l| l["leg_id"] == leg_id.as_str())
                .map(|l| (call.clone(), l.clone()))
        })
    };
    let Some((call_id, leg)) = found else {
        return err(StatusCode::NOT_FOUND, "not_found");
    };
    if action == "redial" {
        let number = leg["number"].as_str().unwrap_or_default().to_string();
        let name = leg["display_name"].as_str().unwrap_or_default().to_string();
        dial(&app, &call_id, &uid, number, name);
        return ok();
    }
    let state = if action == "cancel" {
        "CANCELLED"
    } else {
        "HUNG_UP"
    };
    app.parity(&call_id, |p| {
        if let Some(l) = p.legs.iter_mut().find(|l| l["leg_id"] == leg_id.as_str()) {
            l["state"] = json!(state);
            l["terminal"] = json!(true);
        }
    });
    ok()
}

async fn directory(Query(q): Query<HashMap<String, String>>) -> Json<Value> {
    let q = q.get("q").cloned().unwrap_or_default().to_lowercase();
    let employees: Vec<Value> = [LENA, MIKK, SARA]
        .iter()
        .enumerate()
        .map(|(i, u)| {
            json!({"id": u, "display_name": display_name(u),
                   "number": format!("+7 900 000-00-0{}", i + 1), "label": "мобильный"})
        })
        .filter(|e| {
            e["display_name"]
                .as_str()
                .unwrap_or_default()
                .to_lowercase()
                .contains(&q)
        })
        .collect();
    let partners: Vec<Value> = [
        json!({"id": "p-1", "name": "Ольга Смирнова", "company": "ООО Ромашка",
                "numbers": [{"number_masked": "+7 812 ••• •• 02", "ref": 0, "label": "рабочий"}]}),
    ]
    .into_iter()
    .filter(|p| {
        format!("{} {}", p["name"], p["company"])
            .to_lowercase()
            .contains(&q)
    })
    .collect();
    Json(json!({ "employees": employees, "partners": partners }))
}

async fn admission(
    State(app): Shared,
    headers: HeaderMap,
    Path((id, action)): Path<(String, String)>,
) -> Response {
    if let Err(e) = user_of(&app, &headers) {
        return e;
    }
    let call = {
        let g = app.gomon.lock().unwrap();
        g.parity
            .iter()
            .find(|(_, p)| p.lobby.iter().any(|(a, _, _)| a == &id))
            .map(|(c, _)| c.clone())
    };
    let Some(call) = call else {
        return err(StatusCode::NOT_FOUND, "not_found");
    };
    let state = if action == "admit" {
        "ADMITTED"
    } else {
        "DENIED"
    };
    app.parity(&call, |p| {
        for a in p.lobby.iter_mut().filter(|(a, _, _)| a == &id) {
            a.2 = state;
        }
    });
    ok()
}

async fn recording(State(app): Shared, Path(id): Path<String>) -> Response {
    let g = app.gomon.lock().unwrap();
    let state = g
        .parity
        .values()
        .find_map(|p| p.recordings.get(&id).copied());
    match state {
        Some(s) => Json(json!({"state": s, "outcome_reason": null})).into_response(),
        None => err(StatusCode::NOT_FOUND, "not_found"),
    }
}

async fn users(Query(q): Query<HashMap<String, String>>) -> Json<Value> {
    let q = q.get("q").cloned().unwrap_or_default().to_lowercase();
    let users: Vec<Value> = [LENA, MIKK, SARA]
        .iter()
        .map(|u| json!({"id": u, "username": username(u), "display_name": display_name(u)}))
        .filter(|u| {
            u["display_name"]
                .as_str()
                .unwrap_or_default()
                .to_lowercase()
                .contains(&q)
        })
        .collect();
    Json(json!({ "users": users }))
}

async fn dev_knock(
    State(app): Shared,
    Path(call_id): Path<String>,
    body: Option<Json<Value>>,
) -> Response {
    let name = body
        .and_then(|Json(b)| b["name"].as_str().map(str::to_string))
        .unwrap_or_else(|| "Гость Петров".into());
    app.parity(&call_id, |p| {
        p.lobby
            .push((format!("adm-{}", hex(8)), name, "WAITING_LOBBY"))
    });
    ok()
}

async fn dev_chat(
    State(app): Shared,
    Path(call_id): Path<String>,
    Json(body): Json<Value>,
) -> Response {
    let text = body["text"].as_str().unwrap_or("Привет!").to_string();
    let from = body["from"].as_str().unwrap_or(LENA).to_string();
    let guest = body["guest"].as_bool().unwrap_or(false);
    app.parity(&call_id, |p| p.post(&from, guest, &text, None));
    ok()
}

async fn noop(State(app): Shared, headers: HeaderMap) -> Response {
    match user_of(&app, &headers) {
        Ok(_) => ok(),
        Err(e) => e,
    }
}

async fn rec_start(
    s: Shared,
    h: HeaderMap,
    Path(c): Path<String>,
    b: Option<Json<Value>>,
) -> Response {
    call_cmd(s, h, Path((c, "recording-start".into())), b).await
}
async fn rec_stop(
    s: Shared,
    h: HeaderMap,
    Path(c): Path<String>,
    b: Option<Json<Value>>,
) -> Response {
    call_cmd(s, h, Path((c, "recording-stop".into())), b).await
}
async fn sip_dial(
    s: Shared,
    h: HeaderMap,
    Path(c): Path<String>,
    b: Option<Json<Value>>,
) -> Response {
    call_cmd(s, h, Path((c, "sip-dial".into())), b).await
}
async fn lock(s: Shared, h: HeaderMap, Path(c): Path<String>, b: Option<Json<Value>>) -> Response {
    call_cmd(s, h, Path((c, "lock".into())), b).await
}
async fn cohosts(
    s: Shared,
    h: HeaderMap,
    Path(c): Path<String>,
    b: Option<Json<Value>>,
) -> Response {
    call_cmd(s, h, Path((c, "cohosts".into())), b).await
}
async fn guest_links(
    s: Shared,
    h: HeaderMap,
    Path(c): Path<String>,
    b: Option<Json<Value>>,
) -> Response {
    call_cmd(s, h, Path((c, "guest-links".into())), b).await
}
async fn invitations(
    s: Shared,
    h: HeaderMap,
    Path(c): Path<String>,
    b: Option<Json<Value>>,
) -> Response {
    call_cmd(s, h, Path((c, "invitations".into())), b).await
}

/// The media routes this module answers, added to `/v1`.
pub fn routes(media: Router<Arc<App>>) -> Router<Arc<App>> {
    media
        .route("/calls/{call}/chat", get(chat_read))
        .route("/calls/{call}/chat/messages", post(chat_post))
        .route("/calls/{call}/chat/files", post(chat_upload))
        .route("/chat/files/{file}/link", get(file_link))
        .route("/_files/{file}", get(file_bytes))
        .route("/calls/{call}/lock", post(lock))
        .route("/calls/{call}/cohosts", post(cohosts))
        .route("/calls/{call}/guest-links", post(guest_links))
        .route("/calls/{call}/invitations", post(invitations))
        .route("/calls/{call}/recording/start", post(rec_start))
        .route("/calls/{call}/recording/stop", post(rec_stop))
        .route("/calls/{call}/sip/dial", post(sip_dial))
        .route("/sip/legs/{leg}/{action}", post(leg_cmd))
        .route("/sip/directory", get(directory))
        .route("/admissions/{id}/{action}", post(admission))
        .route("/guest-links/{id}/revoke", post(noop))
        .route("/recordings/{id}", get(recording))
        .route("/users", get(users))
        .route("/diagnostics", post(noop))
        .route("/_dev/knock/{call}", post(dev_knock))
        .route("/_dev/chat/{call}", post(dev_chat))
}

#[cfg(test)]
mod tests {
    #[test]
    fn iso_dates() {
        assert_eq!(super::iso(0), "1970-01-01T00:00:00Z");
        assert_eq!(super::iso(1_700_000_000_000), "2023-11-14T22:13:20Z");
    }
}
