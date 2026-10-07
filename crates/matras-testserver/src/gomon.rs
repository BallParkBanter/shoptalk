//! The `ru.corp.comms` plugin and the gomon media API, emulated.
//!
//! Both halves live in this one process: the plugin routes under
//! `/plugins/ru.corp.comms/api/v1`, the media API at `/v1` on the same origin
//! (a join URL's origin *is* the media API's base). Media itself is a real
//! LiveKit server — `livekit-server --dev` — for which `/v1/calls/{id}/join`
//! mints genuine HS256 tokens with `identity = connection_id`. Reactions and
//! moderation notices go into the room the way the real service sends them:
//! LiveKit's `SendData` with no sender, on topic `conf`.
//!
//! ```sh
//! podman run --rm -d --name lk -p 7880:7880 -p 7881:7881 -p 7882:7882/udp \
//!   docker.io/livekit/livekit-server:v1.9.12 --dev --bind 0.0.0.0 --node-ip 127.0.0.1
//! ```
//!
//! `POST /plugins/ru.corp.comms/api/v1/_dev/ring` makes Lena call whoever asks
//! (in the DM), and `MM_GOMON_RING_AFTER=<secs>` does it once on its own —
//! that is how an incoming call is shown without a second client.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use base64::Engine;
use serde_json::{json, Value};

use super::{channel_name, now, user, App, DM_LENA, LENA, ME};

mod parity;

const RING_SECONDS: u64 = 30;

#[derive(Default)]
pub struct Calls {
    calls: HashMap<String, Call>,
    /// One-time handoff code → (user, call).
    codes: HashMap<String, (String, String)>,
    /// Media bearer token → user.
    tokens: HashMap<String, String>,
    invitations: HashMap<String, Invitation>,
    next: i64,
    /// Chat, lobby, recording, SIP…: see `parity`.
    parity: HashMap<String, parity::Parity>,
}

struct Call {
    id: String,
    channel_id: String,
    state: &'static str,
    host: String,
    post_id: String,
    conns: Vec<Conn>,
    /// Connection ids, oldest first — the order is the queue.
    hands: Vec<String>,
    /// Everyone who has been in it, for the card's names.
    seen: Vec<String>,
    missed: Vec<String>,
    started_at: i64,
}

struct Conn {
    id: String,
    uid: String,
    name: String,
    device_id: String,
}

struct Invitation {
    id: String,
    call_id: String,
    channel_id: String,
    invitee: String,
    state: &'static str,
}

fn display_name(uid: &str) -> String {
    let u = user(uid);
    format!(
        "{} {}",
        u["first_name"].as_str().unwrap_or_default(),
        u["last_name"].as_str().unwrap_or_default()
    )
}

fn is_live(state: &str) -> bool {
    matches!(state, "STARTING" | "ACTIVE" | "EMPTY_GRACE")
}

fn hex(n: usize) -> String {
    use std::hash::{BuildHasher, Hasher};
    let mut out = String::new();
    while out.len() < n {
        let mut h = std::collections::hash_map::RandomState::new().build_hasher();
        h.write_i64(now());
        out.push_str(&format!("{:016x}", h.finish()));
    }
    out.truncate(n);
    out
}

fn err(status: StatusCode, code: &str) -> Response {
    (
        status,
        Json(json!({"error": {"code": code, "message": code}})),
    )
        .into_response()
}

/// The Mattermost user behind `Authorization: Bearer tok-<uid>`.
pub fn mm_user(headers: &HeaderMap) -> String {
    headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer tok-"))
        .map(str::to_string)
        .unwrap_or_else(|| ME.to_string())
}

impl App {
    fn media_user(&self, headers: &HeaderMap) -> Option<String> {
        let token = headers
            .get("authorization")?
            .to_str()
            .ok()?
            .strip_prefix("Bearer ")?;
        self.gomon.lock().unwrap().tokens.get(token).cloned()
    }

    /// Something in a call changed: wakes `/v1/events` long polls.
    fn bump(&self) {
        self.cursor.send_modify(|c| *c += 1);
    }

    fn join_url(&self, uid: &str, call_id: &str) -> String {
        let code = hex(32);
        self.gomon
            .lock()
            .unwrap()
            .codes
            .insert(code.clone(), (uid.to_string(), call_id.to_string()));
        format!("{}/call/{call_id}#code={code}", self.public_url)
    }

    /// Rewrites the call card and tells the channel, the way the plugin edits
    /// its post on every state change.
    fn sync_call(&self, call_id: &str) {
        let (post_id, channel_id, props, participants) = {
            let g = self.gomon.lock().unwrap();
            let Some(c) = g.calls.get(call_id) else {
                return;
            };
            let names: Vec<String> = c.seen.iter().map(|u| display_name(u)).collect();
            (
                c.post_id.clone(),
                c.channel_id.clone(),
                json!({
                    "call_id": c.id,
                    "state": c.state,
                    "participants": c.conns.len(),
                    "participant_names": names.join(", "),
                    "missed": c.missed.join(", "),
                    "recording_url": "",
                    "started_at": c.started_at,
                }),
                c.conns.iter().map(|k| k.uid.clone()).collect::<Vec<_>>(),
            )
        };
        let state = props["state"].clone();
        let post = {
            let mut db = self.db.lock().unwrap();
            db.posts.iter_mut().find(|p| p.v["id"] == post_id).map(|p| {
                p.v["props"] = props;
                p.v["update_at"] = json!(now());
                p.v.clone()
            })
        };
        if let Some(post) = post {
            self.emit(
                "post_edited",
                json!({ "post": serde_json::to_string(&post).unwrap() }),
                json!({ "channel_id": channel_id }),
            );
        }
        let data = json!({"call_id": call_id, "channel_id": channel_id, "state": state});
        self.emit(
            "custom_ru.corp.comms_call_state",
            data.clone(),
            json!({ "channel_id": channel_id }),
        );
        for uid in participants {
            self.emit(
                "custom_ru.corp.comms_my_call",
                data.clone(),
                json!({ "user_id": uid }),
            );
        }
        self.bump();
    }

    /// Starts a call by `uid` in `channel_id`, or returns the live one.
    fn start_call(self: &Arc<Self>, uid: &str, channel_id: &str) -> (String, bool) {
        if let Some(c) = self
            .gomon
            .lock()
            .unwrap()
            .calls
            .values()
            .find(|c| c.channel_id == channel_id && is_live(c.state))
        {
            return (c.id.clone(), true);
        }
        let mut post = self.add_post(channel_id, uid, "", "");
        let post_id = post["id"].as_str().unwrap().to_string();
        let call_id = {
            let mut g = self.gomon.lock().unwrap();
            g.next += 1;
            // The LiveKit room is named after the call, and two testservers
            // may share one LiveKit: keep their rooms apart.
            let call_id = format!("call-{}-{}", std::process::id(), g.next);
            g.calls.insert(
                call_id.clone(),
                Call {
                    id: call_id.clone(),
                    channel_id: channel_id.to_string(),
                    state: "STARTING",
                    host: uid.to_string(),
                    post_id: post_id.clone(),
                    conns: Vec::new(),
                    hands: Vec::new(),
                    seen: Vec::new(),
                    missed: Vec::new(),
                    started_at: now(),
                },
            );
            call_id
        };
        // The card is posted as the plugin's custom type.
        {
            let mut db = self.db.lock().unwrap();
            if let Some(p) = db.posts.iter_mut().find(|p| p.v["id"] == post_id.as_str()) {
                p.v["type"] = json!("custom_comms_call");
                p.v["props"] = json!({"call_id": call_id, "state": "STARTING", "participants": 0});
                post = p.v.clone();
            }
        }
        self.post_channel_event(&post, vec![]);
        self.sync_call(&call_id);

        // A DM rings the other side.
        if channel_id == DM_LENA {
            let invitee = if uid == LENA { ME } else { LENA };
            self.invite(&call_id, channel_id, uid, invitee);
        }
        (call_id, false)
    }

    fn invite(self: &Arc<Self>, call_id: &str, channel_id: &str, inviter: &str, invitee: &str) {
        let inv_id = {
            let mut g = self.gomon.lock().unwrap();
            g.next += 1;
            let inv_id = format!("inv-{}", g.next);
            g.invitations.insert(
                inv_id.clone(),
                Invitation {
                    id: inv_id.clone(),
                    call_id: call_id.to_string(),
                    channel_id: channel_id.to_string(),
                    invitee: invitee.to_string(),
                    state: "DISPATCHING",
                },
            );
            inv_id
        };
        self.emit(
            "custom_ru.corp.comms_incoming",
            json!({
                "invitation_id": inv_id,
                "call_id": call_id,
                "inviter_name": display_name(inviter),
                "channel_id": channel_id,
                "state": "DISPATCHING",
            }),
            json!({ "user_id": invitee }),
        );
        let app = self.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(RING_SECONDS)).await;
            // Nobody answered and nobody is in it: the call is over.
            if app.close_invitation(&inv_id, "MISSED") {
                let call_id = app
                    .gomon
                    .lock()
                    .unwrap()
                    .invitations
                    .get(&inv_id)
                    .map(|i| i.call_id.clone());
                let empty = call_id.as_ref().is_some_and(|id| {
                    app.gomon
                        .lock()
                        .unwrap()
                        .calls
                        .get(id)
                        .is_some_and(|c| c.conns.is_empty())
                });
                if let (true, Some(id)) = (empty, call_id) {
                    app.end_call(&id);
                }
            }
        });
    }

    /// Ends ringing for an invitation. Returns false if it was already closed.
    fn close_invitation(&self, inv_id: &str, state: &'static str) -> bool {
        let closed = {
            let mut g = self.gomon.lock().unwrap();
            let Some(inv) = g.invitations.get_mut(inv_id) else {
                return false;
            };
            if !matches!(inv.state, "DISPATCHING" | "RINGING") {
                return false;
            }
            inv.state = state;
            let (invitee, call_id) = (inv.invitee.clone(), inv.call_id.clone());
            if state != "ACCEPTED" {
                let reason = if state == "DECLINED" {
                    "declined"
                } else {
                    "no_answer"
                };
                if let Some(c) = g.calls.get_mut(&call_id) {
                    c.missed
                        .push(format!("{}:{reason}", display_name(&invitee)));
                }
            }
            (invitee, call_id)
        };
        self.emit(
            "custom_ru.corp.comms_incoming_closed",
            json!({ "invitation_id": inv_id }),
            json!({ "user_id": closed.0 }),
        );
        self.sync_call(&closed.1);
        true
    }

    fn end_call(self: &Arc<Self>, call_id: &str) {
        let pending: Vec<String> = {
            let mut g = self.gomon.lock().unwrap();
            let Some(c) = g.calls.get_mut(call_id) else {
                return;
            };
            if !is_live(c.state) {
                return;
            }
            c.state = "ENDED";
            c.conns.clear();
            c.hands.clear();
            g.invitations
                .values()
                .filter(|i| i.call_id == call_id && matches!(i.state, "DISPATCHING" | "RINGING"))
                .map(|i| i.id.clone())
                .collect()
        };
        for inv in pending {
            self.close_invitation(&inv, "MISSED");
        }
        self.sync_call(call_id);
        let app = self.clone();
        let room = call_id.to_string();
        tokio::spawn(async move {
            app.livekit("DeleteRoom", json!({ "room": room })).await;
        });
    }

    /// One LiveKit RoomService call (Twirp, JSON). Failures are logged: the
    /// call state here is the truth, the room only follows it.
    async fn livekit(&self, method: &str, body: Value) -> Option<Value> {
        let room = body["room"].as_str().unwrap_or_default();
        let token = livekit_token(
            json!({"roomAdmin": true, "roomCreate": true, "room": room}),
            "testserver",
            "",
        );
        let base = self
            .livekit_url
            .replacen("ws://", "http://", 1)
            .replacen("wss://", "https://", 1);
        let resp = self
            .http
            .post(format!("{base}/twirp/livekit.RoomService/{method}"))
            .bearer_auth(token)
            .json(&body)
            .send()
            .await;
        match resp {
            Ok(r) if r.status().is_success() => r.json().await.ok(),
            Ok(r) => {
                println!("livekit {method} -> {}", r.status());
                None
            }
            Err(e) => {
                println!("livekit {method} failed: {e}");
                None
            }
        }
    }

    /// A `conf` control message into the room: no sender, as the real
    /// service's server-side `SendData` has none.
    async fn send_conf(&self, call_id: &str, msg: Value, to: Option<&str>) {
        let data = base64::engine::general_purpose::STANDARD.encode(msg.to_string());
        let mut body = json!({
            "room": call_id, "data": data, "kind": "RELIABLE", "topic": "conf",
        });
        if let Some(identity) = to {
            body["destination_identities"] = json!([identity]);
        }
        self.livekit("SendData", body).await;
    }
}

// ───────────────────────────────────────────────────────────────── tokens

fn b64(bytes: &[u8]) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

/// A LiveKit access token, HS256 with the dev server's `devkey`/`secret`
/// (`LIVEKIT_API_KEY`/`LIVEKIT_API_SECRET` to override).
pub fn livekit_token(video: Value, identity: &str, name: &str) -> String {
    use hmac::{Hmac, Mac};
    let key = std::env::var("LIVEKIT_API_KEY").unwrap_or_else(|_| "devkey".into());
    let secret = std::env::var("LIVEKIT_API_SECRET").unwrap_or_else(|_| "secret".into());
    let at = now() / 1000;
    let header = b64(br#"{"alg":"HS256","typ":"JWT"}"#);
    let claims = b64(json!({
        "iss": key, "sub": identity, "name": name,
        "nbf": at - 10, "exp": at + 6 * 3600, "video": video,
    })
    .to_string()
    .as_bytes());
    let signing = format!("{header}.{claims}");
    let mut mac = Hmac::<sha2::Sha256>::new_from_slice(secret.as_bytes()).unwrap();
    mac.update(signing.as_bytes());
    format!("{signing}.{}", b64(&mac.finalize().into_bytes()))
}

// ─────────────────────────────────────────────────────────── plugin routes

async fn manifests() -> Json<Value> {
    Json(
        json!([{"id": "ru.corp.comms", "name": "Comms", "version": "1.0.0", "webapp": {"bundle_path": ""}}]),
    )
}

async fn p_start(
    State(app): State<Arc<App>>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Json<Value> {
    let uid = mm_user(&headers);
    let channel_id = body["channel_id"].as_str().unwrap_or_default();
    let (call_id, reused) = app.start_call(&uid, channel_id);
    let join_url = app.join_url(&uid, &call_id);
    Json(json!({"call_id": call_id, "reused": reused, "join_url": join_url}))
}

async fn p_join(
    State(app): State<Arc<App>>,
    headers: HeaderMap,
    Path(call_id): Path<String>,
) -> Response {
    let live = app
        .gomon
        .lock()
        .unwrap()
        .calls
        .get(&call_id)
        .is_some_and(|c| is_live(c.state));
    if !live {
        return err(StatusCode::CONFLICT, "call_not_live");
    }
    Json(json!({"join_url": app.join_url(&mm_user(&headers), &call_id)})).into_response()
}

async fn p_channel_call(
    State(app): State<Arc<App>>,
    headers: HeaderMap,
    Path(channel_id): Path<String>,
) -> Json<Value> {
    let uid = mm_user(&headers);
    let g = app.gomon.lock().unwrap();
    let call = g
        .calls
        .values()
        .filter(|c| c.channel_id == channel_id)
        .max_by_key(|c| c.started_at)
        .map(|c| {
            json!({
                "call_id": c.id, "channel_id": c.channel_id, "state": c.state,
                "card_post_id": c.post_id, "participants": c.conns.len(),
                "participant_names": c.conns.iter().map(|k| k.name.clone()).collect::<Vec<_>>().join(", "),
                "participant_ids": c.conns.iter().map(|k| k.uid.clone()).collect::<Vec<_>>().join(","),
                "started_at": c.started_at,
                "in_call": c.conns.iter().any(|k| k.uid == uid),
            })
        });
    Json(json!({ "call": call }))
}

async fn p_invitation(
    State(app): State<Arc<App>>,
    headers: HeaderMap,
    Path((inv_id, action)): Path<(String, String)>,
) -> Response {
    let uid = mm_user(&headers);
    let inv = {
        let g = app.gomon.lock().unwrap();
        g.invitations
            .get(&inv_id)
            .filter(|i| i.invitee == uid)
            .map(|i| (i.state, i.call_id.clone()))
    };
    let Some((state, call_id)) = inv else {
        return err(StatusCode::NOT_FOUND, "not_found");
    };
    answer(&app, &uid, &inv_id, state, &call_id, &action)
}

fn answer(
    app: &Arc<App>,
    uid: &str,
    inv_id: &str,
    state: &str,
    call_id: &str,
    action: &str,
) -> Response {
    match action {
        "ack" => {
            if let Some(i) = app.gomon.lock().unwrap().invitations.get_mut(inv_id) {
                if i.state == "DISPATCHING" {
                    i.state = "RINGING";
                }
            }
            Json(json!({"state": "RINGING"})).into_response()
        }
        "accept" => {
            if !app.close_invitation(inv_id, "ACCEPTED") && state != "ACCEPTED" {
                return err(StatusCode::CONFLICT, "invitation_closed");
            }
            let join_url = app.join_url(uid, call_id);
            Json(json!({"state": "ACCEPTED", "join_url": join_url})).into_response()
        }
        "decline" => {
            app.close_invitation(inv_id, "DECLINED");
            Json(json!({"state": "DECLINED"})).into_response()
        }
        _ => err(StatusCode::NOT_FOUND, "not_found"),
    }
}

async fn p_channel_answer(
    State(app): State<Arc<App>>,
    headers: HeaderMap,
    Path((channel_id, action)): Path<(String, String)>,
) -> Response {
    let uid = mm_user(&headers);
    let inv = {
        let g = app.gomon.lock().unwrap();
        g.invitations
            .values()
            .find(|i| {
                i.channel_id == channel_id
                    && i.invitee == uid
                    && matches!(i.state, "DISPATCHING" | "RINGING")
            })
            .map(|i| (i.id.clone(), i.state, i.call_id.clone()))
    };
    let Some((inv_id, state, call_id)) = inv else {
        return err(StatusCode::NOT_FOUND, "not_found");
    };
    answer(&app, &uid, &inv_id, state, &call_id, &action)
}

/// Development only: Lena calls the requester in their DM.
async fn p_dev_ring(State(app): State<Arc<App>>) -> Json<Value> {
    let (call_id, reused) = app.start_call(LENA, DM_LENA);
    // Lena's call is still up: ring again rather than do nothing.
    if reused {
        app.invite(&call_id, DM_LENA, LENA, ME);
    }
    Json(json!({ "call_id": call_id }))
}

// ──────────────────────────────────────────────────────────── media routes

async fn m_redeem(State(app): State<Arc<App>>, Json(body): Json<Value>) -> Response {
    let code = body["code"].as_str().unwrap_or_default();
    let mut g = app.gomon.lock().unwrap();
    let Some((uid, call_id)) = g.codes.remove(code) else {
        return err(StatusCode::UNAUTHORIZED, "invalid_code");
    };
    let token = format!("mt-{}", hex(32));
    g.tokens.insert(token.clone(), uid);
    Json(json!({"token": token, "call_id": call_id})).into_response()
}

async fn m_join(
    State(app): State<Arc<App>>,
    headers: HeaderMap,
    Path(call_id): Path<String>,
    Json(body): Json<Value>,
) -> Response {
    let Some(uid) = app.media_user(&headers) else {
        return err(StatusCode::UNAUTHORIZED, "unauthorized");
    };
    let device_id = body["device_id"].as_str().unwrap_or_default().to_string();
    let name = display_name(&uid);
    let conn_id = {
        let mut g = app.gomon.lock().unwrap();
        g.next += 1;
        let conn_id = format!("conn-{}", g.next);
        let Some(c) = g.calls.get_mut(&call_id) else {
            return err(StatusCode::NOT_FOUND, "not_found");
        };
        if !is_live(c.state) {
            return err(StatusCode::CONFLICT, "invalid_transition");
        }
        // The same device again is a reconnect: it replaces its old seat.
        c.conns
            .retain(|k| !(k.uid == uid && k.device_id == device_id && !device_id.is_empty()));
        c.conns.push(Conn {
            id: conn_id.clone(),
            uid: uid.clone(),
            name: name.clone(),
            device_id,
        });
        if !c.seen.contains(&uid) {
            c.seen.push(uid.clone());
        }
        c.state = "ACTIVE";
        conn_id
    };
    app.sync_call(&call_id);
    let token = livekit_token(
        json!({"room": call_id, "roomJoin": true, "canPublish": true,
               "canSubscribe": true, "canPublishData": false}),
        &conn_id,
        &name,
    );
    Json(json!({
        "connection_id": conn_id,
        "livekit_url": app.livekit_url,
        "token": token,
        "expires_at": "",
    }))
    .into_response()
}

async fn m_leave(
    State(app): State<Arc<App>>,
    headers: HeaderMap,
    Path(conn_id): Path<String>,
) -> Response {
    if app.media_user(&headers).is_none() {
        return err(StatusCode::UNAUTHORIZED, "unauthorized");
    }
    let (call_id, empty) = {
        let mut g = app.gomon.lock().unwrap();
        let Some(c) = g
            .calls
            .values_mut()
            .find(|c| c.conns.iter().any(|k| k.id == conn_id))
        else {
            return Json(json!({})).into_response();
        };
        c.conns.retain(|k| k.id != conn_id);
        c.hands.retain(|k| k != &conn_id);
        (c.id.clone(), c.conns.is_empty())
    };
    // ponytail: no EMPTY_GRACE window; the last one out ends it at once.
    if empty {
        app.end_call(&call_id);
    } else {
        app.sync_call(&call_id);
    }
    Json(json!({})).into_response()
}

async fn m_end(
    State(app): State<Arc<App>>,
    headers: HeaderMap,
    Path(call_id): Path<String>,
) -> Response {
    let Some(uid) = app.media_user(&headers) else {
        return err(StatusCode::UNAUTHORIZED, "unauthorized");
    };
    let host = app
        .gomon
        .lock()
        .unwrap()
        .calls
        .get(&call_id)
        .map(|c| c.host.clone());
    match host {
        None => err(StatusCode::NOT_FOUND, "not_found"),
        Some(h) if h != uid => err(StatusCode::FORBIDDEN, "forbidden"),
        Some(_) => {
            app.end_call(&call_id);
            Json(json!({})).into_response()
        }
    }
}

async fn m_call(
    State(app): State<Arc<App>>,
    headers: HeaderMap,
    Path(call_id): Path<String>,
) -> Response {
    let Some(uid) = app.media_user(&headers) else {
        return err(StatusCode::UNAUTHORIZED, "unauthorized");
    };
    let g = app.gomon.lock().unwrap();
    let Some(c) = g.calls.get(&call_id) else {
        return err(StatusCode::NOT_FOUND, "not_found");
    };
    let host = c.host == uid;
    let hands: Vec<Value> = c
        .hands
        .iter()
        .enumerate()
        .filter_map(|(i, conn)| {
            let k = c.conns.iter().find(|k| &k.id == conn)?;
            Some(json!({
                "connection_ids": [k.id], "display_name": k.name, "kind": "employee",
                "principal_id": k.uid, "position": i + 1,
            }))
        })
        .collect();
    let my_hand = c
        .hands
        .iter()
        .position(|conn| c.conns.iter().any(|k| &k.id == conn && k.uid == uid));
    let mut v = json!({
        "call_id": c.id,
        "state": c.state,
        "title": channel_name(&c.channel_id),
        "host_id": c.host,
        "cohost_ids": [],
        "my_role": if host { "host" } else { "participant" },
        "connections": c.conns.iter().map(|k| json!({
            "connection_id": k.id, "principal_id": k.uid, "kind": "employee",
            "display_name": k.name, "state": "CONNECTED", "device_id": k.device_id,
        })).collect::<Vec<_>>(),
        "invitations": g.invitations.values().filter(|i| i.call_id == c.id).map(|i| json!({
            "invitation_id": i.id, "invitee_id": i.invitee,
            "invitee_name": display_name(&i.invitee), "state": i.state,
        })).collect::<Vec<_>>(),
        "conf": {
            "hands": hands,
            "spotlight": [],
            "my_hand": {"raised": my_hand.is_some(), "position": my_hand.map(|p| p + 1)},
            "can": {
                "raise_hand": true, "react": true, "lower_other_hand": host,
                "mute_other": host, "mute_all": host, "request_unmute": host,
                "spotlight": false,
            },
        },
        "locked": false,
        "lobby": [],
    });
    parity::snapshot(&g, &call_id, &uid, &app.public_url, &mut v);
    Json(v).into_response()
}

/// Our own connection in a call, for commands that act "as me".
fn my_conn(app: &App, uid: &str, call_id: &str) -> Option<(String, String)> {
    let g = app.gomon.lock().unwrap();
    let c = g.calls.get(call_id)?;
    let k = c.conns.iter().rev().find(|k| k.uid == uid)?;
    Some((k.id.clone(), k.name.clone()))
}

async fn m_hand(
    State(app): State<Arc<App>>,
    headers: HeaderMap,
    Path(call_id): Path<String>,
    Json(body): Json<Value>,
) -> Response {
    let Some(uid) = app.media_user(&headers) else {
        return err(StatusCode::UNAUTHORIZED, "unauthorized");
    };
    let Some((conn, _)) = my_conn(&app, &uid, &call_id) else {
        return err(StatusCode::CONFLICT, "not_in_call");
    };
    let raised = body["raised"].as_bool().unwrap_or(false);
    if let Some(c) = app.gomon.lock().unwrap().calls.get_mut(&call_id) {
        c.hands.retain(|k| k != &conn);
        if raised {
            c.hands.push(conn);
        }
    }
    app.bump();
    Json(json!({})).into_response()
}

async fn m_react(
    State(app): State<Arc<App>>,
    headers: HeaderMap,
    Path(call_id): Path<String>,
    Json(body): Json<Value>,
) -> Response {
    let Some(uid) = app.media_user(&headers) else {
        return err(StatusCode::UNAUTHORIZED, "unauthorized");
    };
    let Some((conn, name)) = my_conn(&app, &uid, &call_id) else {
        return err(StatusCode::CONFLICT, "not_in_call");
    };
    let msg = json!({
        "type": "reaction", "reaction": body["reaction"], "connection_id": conn,
        "name": name, "at": now().to_string(),
    });
    app.send_conf(&call_id, msg, None).await;
    Json(json!({})).into_response()
}

/// Host moderation: `mute`, `mute-all`, `request-unmute`, `remove`,
/// `hands/lower`.
async fn m_moderate(
    State(app): State<Arc<App>>,
    headers: HeaderMap,
    Path((call_id, what)): Path<(String, String)>,
    Json(body): Json<Value>,
) -> Response {
    let Some(uid) = app.media_user(&headers) else {
        return err(StatusCode::UNAUTHORIZED, "unauthorized");
    };
    let (host, others) = {
        let g = app.gomon.lock().unwrap();
        let Some(c) = g.calls.get(&call_id) else {
            return err(StatusCode::NOT_FOUND, "not_found");
        };
        (
            c.host == uid,
            c.conns
                .iter()
                .filter(|k| k.uid != uid)
                .map(|k| k.id.clone())
                .collect::<Vec<_>>(),
        )
    };
    if !host {
        return err(StatusCode::FORBIDDEN, "forbidden");
    }
    let by = display_name(&uid);
    let target = body["connection_id"].as_str().map(str::to_string);
    match what.as_str() {
        "mute" | "mute-all" => {
            let all = what == "mute-all";
            let targets = if all {
                others
            } else {
                target.into_iter().collect()
            };
            for conn in &targets {
                mute_participant(&app, &call_id, conn).await;
                app.send_conf(
                    &call_id,
                    json!({"type": "muted", "by": by, "all": all}),
                    Some(conn),
                )
                .await;
            }
            Json(json!({"muted_connections": targets.len()})).into_response()
        }
        "request-unmute" => {
            if let Some(conn) = target {
                app.send_conf(
                    &call_id,
                    json!({"type": "unmute_request", "by": by, "request_id": hex(8)}),
                    Some(&conn),
                )
                .await;
            }
            Json(json!({})).into_response()
        }
        "remove" => {
            if let Some(conn) = target {
                app.livekit(
                    "RemoveParticipant",
                    json!({"room": call_id, "identity": conn}),
                )
                .await;
                if let Some(c) = app.gomon.lock().unwrap().calls.get_mut(&call_id) {
                    c.conns.retain(|k| k.id != conn);
                }
                app.sync_call(&call_id);
            }
            Json(json!({})).into_response()
        }
        "hands" => {
            if let Some(c) = app.gomon.lock().unwrap().calls.get_mut(&call_id) {
                match &target {
                    Some(conn) => c.hands.retain(|k| k != conn),
                    None => c.hands.clear(),
                }
            }
            app.bump();
            Json(json!({})).into_response()
        }
        _ => err(StatusCode::NOT_FOUND, "not_found"),
    }
}

/// Mutes someone's microphone server-side, as the real service does before it
/// tells them.
async fn mute_participant(app: &App, call_id: &str, identity: &str) {
    let Some(p) = app
        .livekit(
            "GetParticipant",
            json!({"room": call_id, "identity": identity}),
        )
        .await
    else {
        return;
    };
    for t in p["tracks"].as_array().into_iter().flatten() {
        if t["source"] == "MICROPHONE" {
            app.livekit(
                "MutePublishedTrack",
                json!({"room": call_id, "identity": identity, "track_sid": t["sid"], "muted": true}),
            )
            .await;
        }
    }
}

async fn m_state(State(app): State<Arc<App>>) -> Json<Value> {
    Json(json!({ "cursor": *app.cursor.borrow() }))
}

async fn m_events(
    State(app): State<Arc<App>>,
    headers: HeaderMap,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    if app.media_user(&headers).is_none() {
        return err(StatusCode::UNAUTHORIZED, "unauthorized");
    }
    let after: i64 = q.get("after").and_then(|s| s.parse().ok()).unwrap_or(0);
    let wait: u64 = q.get("wait").and_then(|s| s.parse().ok()).unwrap_or(20);
    let mut rx = app.cursor.subscribe();
    let _ = tokio::time::timeout(
        Duration::from_secs(wait.min(30)),
        rx.wait_for(|c| *c > after),
    )
    .await;
    let cursor = *app.cursor.borrow();
    // The client only needs "something happened"; it re-reads the snapshot.
    let events: Vec<Value> = (after + 1..=cursor)
        .take(50)
        .map(|n| json!({"seq": n, "type": "call.changed"}))
        .collect();
    Json(json!({ "events": events, "cursor": cursor })).into_response()
}

/// `api` is the `/api/v4` router; the plugin and media routes go beside it.
pub fn routes(api: Router<Arc<App>>) -> Router<Arc<App>> {
    let plugin = Router::new()
        .route("/calls", post(p_start))
        .route("/join/{call}", post(p_join))
        .route("/channels/{channel}/call", get(p_channel_call))
        .route("/channels/{channel}/{action}", post(p_channel_answer))
        .route("/invitations/{inv}/{action}", post(p_invitation))
        .route("/_dev/ring", post(p_dev_ring));
    let media = Router::new()
        .route("/handoff/redeem", post(m_redeem))
        .route("/calls/{call}", get(m_call))
        .route("/calls/{call}/join", post(m_join))
        .route("/calls/{call}/end", post(m_end))
        .route("/calls/{call}/hand", post(m_hand))
        .route("/calls/{call}/reactions", post(m_react))
        .route("/calls/{call}/hands/lower", post(m_moderate_lower))
        .route("/calls/{call}/{what}", post(m_moderate))
        .route("/connections/{conn}/leave", post(m_leave))
        .route("/state", get(m_state))
        .route("/events", get(m_events));
    let media = parity::routes(media);
    Router::new()
        .nest("/api/v4", api.route("/plugins/webapp", get(manifests)))
        .nest("/plugins/ru.corp.comms/api/v1", plugin)
        .nest("/v1", media)
}

async fn m_moderate_lower(
    state: State<Arc<App>>,
    headers: HeaderMap,
    Path(call_id): Path<String>,
    body: Json<Value>,
) -> Response {
    m_moderate(state, headers, Path((call_id, "hands".into())), body).await
}

/// Seeds an ended call's card, so a fresh channel already shows one.
pub fn seed(app: &App) {
    let post = app.add_post(super::DEV, LENA, "", "");
    let mut db = app.db.lock().unwrap();
    if let Some(p) = db.posts.iter_mut().find(|p| p.v["id"] == post["id"]) {
        p.v["type"] = json!("custom_comms_call");
        p.v["props"] = json!({
            "call_id": "call-seeded", "state": "ENDED", "participants": 0,
            "participant_names": "Lena Petrova, Mikk Tamm",
            "missed": "Sara Okafor:no_answer",
            "recording_url": format!("{}/rec/call-seeded", app.public_url),
        });
    }
}

/// `MM_GOMON_RING_AFTER=<secs>`: Lena calls once, on her own.
pub async fn ring_later(app: Arc<App>) {
    let Some(secs) = std::env::var("MM_GOMON_RING_AFTER")
        .ok()
        .and_then(|s| s.parse().ok())
    else {
        return;
    };
    tokio::time::sleep(Duration::from_secs(secs)).await;
    app.start_call(LENA, DM_LENA);
}
