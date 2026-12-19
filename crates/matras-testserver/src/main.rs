//! A fake Mattermost server, just real enough to exercise the client.
//!
//! It is not a mock in the unit-test sense — it holds actual state, assigns
//! real ids, and pushes the same websocket events the real server does,
//! including the double-encoded payloads (`posted.post` as a JSON *string*) and
//! the inconsistent key casing. Getting those wrong here would defeat the
//! purpose: the point is to catch the client mis-parsing what the server
//! actually sends.
//!
//! ```sh
//! cargo run -p matras-testserver           # listens on 127.0.0.1:8065
//! ```
//!
//! Log in with any username and password. A background "colleague" posts every
//! few seconds so live updates are visible without a second client, and every
//! fifth of those goes into the seeded thread.
//!
//! Seeding and behavior come from the environment: `MM_HISTORY`,
//! `MM_CHANNELS`, `MM_THREAD_REPLIES`, `MM_BOT_SECONDS`, `MM_TESTSERVER_ADDR`,
//! and `MM_DUPLICATE_POSTS=1` to send every `posted` event twice.

use std::collections::HashMap;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::Request;
use axum::extract::{Path, Query, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use serde_json::{json, Value};
use tokio::sync::{broadcast, watch};

mod gomon;

const ME: &str = "uuuuuuuuuuuuuuuuuuuuuuuume";
const LENA: &str = "uuuuuuuuuuuuuuuuuuuuuulena";
const MIKK: &str = "uuuuuuuuuuuuuuuuuuuuuumikk";
const SARA: &str = "uuuuuuuuuuuuuuuuuuuuuusara";
/// Bots posting the way Bo's do (shoptalk #19): Seerr's webhook, and a
/// ClaudeCast bridge bot.
const SEERR_BOT: &str = "uuuuuuuuuuuuuuuuuuuuuseerr";
const RIG_BOT: &str = "uuuuuuuuuuuuuuuuuuuuuuurig";
const TEAM: &str = "tttttttttttttttttttttttcor";
const GENERAL: &str = "cccccccccccccccccccccgener";
const DEV: &str = "ccccccccccccccccccccccdeve";
const DM_LENA: &str = "cccccccccccccccccccccdmlen";
// shoptalk #14: enough channels to fill the Mattermost-style list: a private
// favorite, two custom categories, a muted channel, a draft, more DMs.
const SITE: &str = "ccccccccccccccccccccccsite";
const RELEASE: &str = "cccccccccccccccccccccrelea";
const RANDOM: &str = "cccccccccccccccccccccrando";
const FIELD: &str = "cccccccccccccccccccccfield";
const SEERR: &str = "cccccccccccccccccccccseerr";
const FAMILY: &str = "ccccccccccccccccccccfamily";
const BUILDLOG: &str = "cccccccccccccccccccbuildlg";
/// A channel with no messages at all (shoptalk #24).
const QUIET: &str = "ccccccccccccccccccccquiet0";
const DM_MIKK: &str = "cccccccccccccccccccccdmmik";
const DM_SARA: &str = "cccccccccccccccccccccdmsar";

/// The hand-written extra channels: id, name, display name, type, total
/// messages, unread, mentions, muted.
const EXTRA: &[(&str, &str, &str, &str, i64, i64, i64, bool)] = &[
    (SITE, "site-photos", "📷 Site photos", "O", 8, 2, 0, false),
    (
        RELEASE,
        "release-plan",
        "📋 Release plan",
        "P",
        5,
        0,
        0,
        false,
    ),
    (RANDOM, "random", "Random", "O", 9, 3, 0, true),
    (FIELD, "field-notes", "Field notes", "O", 4, 0, 0, false),
    (
        SEERR,
        "seerr-requests",
        "🎬 Seerr requests",
        "O",
        3,
        1,
        0,
        false,
    ),
    (FAMILY, "family-app", "👪 family-app", "O", 4, 0, 0, false),
    (
        BUILDLOG,
        "build-logs",
        "📝 build-logs",
        "O",
        40,
        0,
        0,
        false,
    ),
    (QUIET, "quiet-room", "quiet-room", "O", 0, 0, 0, false),
];

fn extra(
    channel_id: &str,
) -> Option<&'static (
    &'static str,
    &'static str,
    &'static str,
    &'static str,
    i64,
    i64,
    i64,
    bool,
)> {
    EXTRA.iter().find(|e| e.0 == channel_id)
}

fn dm_peer(channel_id: &str) -> Option<&'static str> {
    match channel_id {
        DM_LENA => Some(LENA),
        DM_MIKK => Some(MIKK),
        DM_SARA => Some(SARA),
        _ => None,
    }
}
/// Stands in for the seeded thread's root id in the colleague bot's script.
const THREAD: &str = "<thread>";

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64
}

/// Mattermost ids are exactly 26 lowercase alphanumerics, and the client
/// validates that, so pad rather than truncate.
fn id(prefix: &str, n: i64) -> String {
    let mut s = String::from(prefix);
    let tail = format!("{n}");
    while s.len() + tail.len() < 26 {
        s.push('0');
    }
    s.push_str(&tail);
    s.truncate(26);
    s
}

struct Post {
    v: Value,
}

#[derive(Default)]
struct Db {
    posts: Vec<Post>,
    next_id: i64,
    /// The seeded thread's root, so the colleague bot can answer in it. Its id
    /// is generated, so it cannot be written into the bot's script.
    thread_root: String,
}

struct App {
    db: Mutex<Db>,
    events: broadcast::Sender<Value>,
    conn: AtomicI64,
    /// The emulated `ru.corp.comms` plugin and gomon media API.
    gomon: Mutex<gomon::Calls>,
    /// `/v1/events` cursor; bumped on every call change.
    cursor: watch::Sender<i64>,
    http: reqwest::Client,
    /// Taps on card buttons, by `post/action` (shoptalk #42).
    taps: Mutex<std::collections::BTreeMap<String, u32>>,
    /// This server's own origin, which join URLs (and so the media API) use.
    public_url: String,
    livekit_url: String,
}

impl App {
    /// Broadcasts an event. Each socket stamps its own monotonic sequence,
    /// which the client validates strictly; `broadcast.user_id` limits it to
    /// that user's sockets, as on the real server.
    fn emit(&self, event: &str, data: Value, broadcast_: Value) {
        let _ = self.events.send(json!({
            "event": event,
            "data": data,
            "broadcast": broadcast_,
        }));
    }

    fn add_post_with_pending(
        &self,
        channel_id: &str,
        user_id: &str,
        message: &str,
        root_id: &str,
        pending_post_id: &str,
    ) -> Value {
        let mut post = self.add_post(channel_id, user_id, message, root_id);
        // The real server echoes this back so clients can retire their
        // optimistic copy; not doing so makes every sent message appear twice.
        post["pending_post_id"] = json!(pending_post_id);
        let post_id = post["id"].clone();
        let mut db = self.db.lock().unwrap();
        if let Some(stored) = db.posts.iter_mut().find(|p| p.v["id"] == post_id) {
            stored.v["pending_post_id"] = json!(pending_post_id);
        }
        post
    }

    fn add_post(&self, channel_id: &str, user_id: &str, message: &str, root_id: &str) -> Value {
        let mut db = self.db.lock().unwrap();
        db.next_id += 1;
        let post_id = id("p", db.next_id);
        // Seeding happens inside one millisecond, and a real server would not
        // hand out identical timestamps for a whole conversation — nudge each
        // post forward so ordering is deterministic.
        let at = now() + db.next_id;
        let post = json!({
            "id": post_id,
            "create_at": at,
            "update_at": at,
            "edit_at": 0,
            "delete_at": 0,
            "is_pinned": false,
            "user_id": user_id,
            "channel_id": channel_id,
            "root_id": root_id,
            "original_id": "",
            "message": message,
            "type": "",
            "props": {},
            "hashtags": "",
            "file_ids": [],
            "pending_post_id": "",
            "reply_count": 0,
            "last_reply_at": 0,
            "participants": null,
            "metadata": {},
        });
        db.posts.push(Post { v: post.clone() });

        // Keep the root's reply_count honest — the client renders it.
        if !root_id.is_empty() {
            let replies = db
                .posts
                .iter()
                .filter(|p| p.v["root_id"] == root_id)
                .count() as i64;
            if let Some(root) = db.posts.iter_mut().find(|p| p.v["id"] == root_id) {
                root.v["reply_count"] = json!(replies);
                root.v["last_reply_at"] = json!(at);
            }
        }
        post
    }

    fn post_channel_event(&self, post: &Value, mentions: Vec<&str>) {
        // A resuming client is replayed events it may already have applied, so
        // the same post really does arrive twice. `MM_DUPLICATE_POSTS=1` makes
        // that the normal case instead of a race that has to be won.
        if std::env::var("MM_DUPLICATE_POSTS").as_deref() == Ok("1") {
            self.emit_channel_event(post, &mentions);
        }
        self.emit_channel_event(post, &mentions);
    }

    fn emit_channel_event(&self, post: &Value, mentions: &[&str]) {
        let channel_id = post["channel_id"].as_str().unwrap_or_default().to_string();
        let user_id = post["user_id"].as_str().unwrap_or_default();
        self.emit(
            "posted",
            json!({
                // The real server sends the post as a JSON *string*.
                "post": serde_json::to_string(post).unwrap(),
                "channel_type": if dm_peer(&channel_id).is_some() { "D" } else { "O" },
                "channel_display_name": channel_name(&channel_id),
                "channel_name": channel_id,
                "sender_name": username(user_id),
                "team_id": TEAM,
                "set_online": true,
                "mentions": serde_json::to_string(mentions).unwrap(),
            }),
            json!({ "channel_id": channel_id, "team_id": TEAM }),
        );
    }
}

fn username(user_id: &str) -> &'static str {
    match user_id {
        LENA => "lena",
        MIKK => "mikk",
        SARA => "sara",
        SEERR_BOT => "Seerr",
        RIG_BOT => "claude-code-rogstrix",
        _ => "anton",
    }
}

fn channel_name(channel_id: &str) -> String {
    if let Some(e) = extra(channel_id) {
        return e.2.to_string();
    }
    if dm_peer(channel_id).is_some() {
        return String::new();
    }
    match channel_id {
        DEV => "Development".to_string(),
        DM_LENA => String::new(),
        _ => match filler_index(channel_id) {
            Some(n) => format!("Channel {n:02}"),
            None => "General".to_string(),
        },
    }
}

/// Extra open channels beyond the three hand-written ones. Three rows rebuild
/// too fast to time, so any work on how the sidebar redraws itself needs a
/// realistic list to show up at all — `MM_CHANNELS=100` is what the sidebar
/// profiling runs use.
fn filler_count() -> usize {
    std::env::var("MM_CHANNELS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(0)
}

fn filler_id(n: usize) -> String {
    id("cx", n as i64)
}

/// The inverse of `filler_id`, so the per-channel handlers can answer for a
/// generated channel without keeping a table of them.
fn filler_index(channel_id: &str) -> Option<usize> {
    channel_id.strip_prefix("cx")?.parse().ok()
}

fn user(user_id: &str) -> Value {
    if let Some(username) = match user_id {
        SEERR_BOT => Some("Seerr"),
        RIG_BOT => Some("claude-code-rogstrix"),
        _ => None,
    } {
        return json!({
            "id": user_id, "create_at": 1_700_000_000_000i64, "update_at": 1_700_000_000_000i64,
            "delete_at": 0, "username": username, "first_name": "", "last_name": "",
            "nickname": "", "email": "", "position": "", "roles": "system_user", "locale": "en",
            "is_bot": true, "last_picture_update": 1_700_000_000_000i64,
            "timezone": {"useAutomaticTimezone": "true", "automaticTimezone": "Europe/Tallinn", "manualTimezone": ""},
            "props": {}, "notify_props": {},
        });
    }
    let (username, first, last, position) = match user_id {
        LENA => ("lena", "Lena", "Petrova", "Media engineer"),
        MIKK => ("mikk", "Mikk", "Tamm", "Release manager"),
        SARA => ("sara", "Sara", "Okafor", "Protocol archaeologist"),
        _ => ("anton", "Anton", "Ivanov", "Desktop client"),
    };
    json!({
        "id": user_id,
        "create_at": 1_700_000_000_000i64,
        "update_at": 1_700_000_000_000i64,
        "delete_at": 0,
        "username": username,
        "first_name": first,
        "last_name": last,
        "nickname": "",
        "email": format!("{username}@example.com"),
        "position": position,
        "roles": "system_user",
        "locale": "en",
        "last_picture_update": 1_700_000_000_000i64,
        "timezone": {"useAutomaticTimezone": "true", "automaticTimezone": "Europe/Tallinn", "manualTimezone": ""},
        "props": if user_id == SARA {
            json!({"customStatus": r#"{"emoji":"coffee","text":"Reading rtcd","duration":"today"}"#})
        } else { json!({}) },
        "notify_props": {},
    })
}

fn channel(channel_id: &str) -> Value {
    if let Some(&(id, name, display, kind, total, _, _, _)) = extra(channel_id) {
        return json!({
            "id": id, "create_at": 1_700_000_000_000i64, "update_at": 1_700_000_000_000i64,
            "delete_at": 0, "team_id": TEAM, "type": kind, "display_name": display,
            "name": name, "header": "", "purpose": "", "last_post_at": now() - 3_600_000,
            "total_msg_count": total, "total_msg_count_root": total, "creator_id": SARA,
        });
    }
    if let Some(peer) = dm_peer(channel_id).filter(|_| channel_id != DM_LENA) {
        return json!({
            "id": channel_id, "create_at": 1_700_000_000_000i64, "update_at": 1_700_000_000_000i64,
            "delete_at": 0, "team_id": "", "type": "D", "display_name": "",
            "name": format!("{ME}__{peer}"), "header": "", "purpose": "",
            "last_post_at": now() - if peer == MIKK { 7_200_000 } else { 86_400_000 },
            "total_msg_count": 2, "total_msg_count_root": 2, "creator_id": peer,
        });
    }
    if let Some(n) = filler_index(channel_id) {
        return json!({
            "id": channel_id,
            "create_at": 1_700_000_000_000i64,
            "update_at": 1_700_000_000_000i64,
            "delete_at": 0,
            "team_id": TEAM,
            "type": "O",
            "display_name": channel_name(channel_id),
            "name": format!("channel-{n}"),
            "header": "",
            "purpose": "",
            "last_post_at": now(),
            "total_msg_count": 6,
            "total_msg_count_root": 6,
            "creator_id": SARA,
        });
    }
    let (name, display, kind, total) = match channel_id {
        DEV => ("development", "Development", "O", 12),
        DM_LENA => (
            // A DM's name is the two ids joined by a double underscore.
            Box::leak(format!("{ME}__{LENA}").into_boxed_str()) as &str,
            "",
            "D",
            3,
        ),
        _ => ("general", "General", "O", 6),
    };
    json!({
        "id": channel_id,
        "create_at": 1_700_000_000_000i64,
        "update_at": 1_700_000_000_000i64,
        "delete_at": 0,
        "team_id": if kind == "D" { "" } else { TEAM },
        "type": kind,
        "display_name": display,
        "name": name,
        "header": if channel_id == DEV { "Client work · protocol notes pinned" } else { "" },
        "purpose": "",
        "last_post_at": now(),
        "total_msg_count": total,
        "total_msg_count_root": total,
        "creator_id": SARA,
    })
}

fn membership(channel_id: &str, unread: i64, mentions: i64) -> Value {
    let total = channel(channel_id)["total_msg_count"].as_i64().unwrap_or(0);
    json!({
        "channel_id": channel_id,
        "user_id": ME,
        "roles": "channel_user",
        "last_viewed_at": now(),
        "msg_count": total - unread,
        "msg_count_root": total - unread,
        "mention_count": mentions,
        "mention_count_root": mentions,
        "urgent_mention_count": 0,
        "notify_props": if extra(channel_id).is_some_and(|e| e.7) {
            json!({"mark_unread": "mention"})
        } else {
            json!({})
        },
        "last_update_at": now(),
        "scheme_admin": false,
    })
}

// ────────────────────────────────────────────────────────────── handlers

/// Any password; the login name picks the account (`lena`, `mikk`, `sara`,
/// anything else is Anton), so a second client can be somebody else.
async fn login(Json(body): Json<Value>) -> Response {
    let uid = match body["login_id"].as_str().unwrap_or_default() {
        "lena" => LENA,
        "mikk" => MIKK,
        "sara" => SARA,
        _ => ME,
    };
    let mut headers = HeaderMap::new();
    // The token comes back in a *header*, not the body.
    headers.insert("Token", format!("tok-{uid}").parse().unwrap());
    (headers, Json(user(uid))).into_response()
}

async fn client_config() -> Json<Value> {
    Json(json!({
        "Version": "11.11.0",
        "SiteName": "Test Mattermost",
        "TeammateNameDisplay": "full_name",
        // Collapsed reply threads on, so the client exercises the CRT path.
        "CollapsedThreads": "default_on",
        "EnableCustomEmoji": "true",
        "PostPriority": "true",
    }))
}

async fn empty_object() -> Json<Value> {
    Json(json!({}))
}

async fn empty_array() -> Json<Value> {
    Json(json!([]))
}

async fn me(headers: HeaderMap) -> Json<Value> {
    Json(user(&gomon::mm_user(&headers)))
}

async fn my_teams() -> Json<Value> {
    Json(json!([{
        "id": TEAM,
        "create_at": 1_700_000_000_000i64,
        "update_at": 1_700_000_000_000i64,
        "delete_at": 0,
        "display_name": "Core Platform",
        "name": "core",
        "description": "",
        "type": "O",
        "allow_open_invite": false,
    }]))
}

async fn my_team_members() -> Json<Value> {
    Json(json!([{
        "team_id": TEAM, "user_id": ME, "roles": "team_user",
        "delete_at": 0, "scheme_user": true, "scheme_admin": false,
    }]))
}

async fn my_channels() -> Json<Value> {
    let mut out = vec![channel(GENERAL), channel(DEV), channel(DM_LENA)];
    out.extend(EXTRA.iter().map(|e| channel(e.0)));
    out.push(channel(DM_MIKK));
    out.push(channel(DM_SARA));
    out.extend((0..filler_count()).map(|n| channel(&filler_id(n))));
    Json(Value::Array(out))
}

async fn my_channel_members() -> Json<Value> {
    let mut out = vec![
        membership(GENERAL, 0, 0),
        membership(DEV, 4, 1),
        membership(DM_LENA, 1, 0),
        membership(DM_MIKK, 0, 0),
        membership(DM_SARA, 0, 0),
    ];
    out.extend(EXTRA.iter().map(|e| membership(e.0, e.5, e.6)));
    // Not all alike: a few carry mentions and a few are already read, so the
    // sidebar has badges, dots and plain rows to redraw rather than one shape.
    out.extend((0..filler_count()).map(|n| {
        membership(
            &filler_id(n),
            (n % 4) as i64,
            if n % 7 == 0 { 1 + (n % 3) as i64 } else { 0 },
        )
    }));
    Json(Value::Array(out))
}

async fn categories() -> Json<Value> {
    let mut channels = vec![GENERAL.to_string(), FIELD.to_string(), RANDOM.to_string()];
    channels.extend((0..filler_count()).map(filler_id));
    Json(json!({
        "categories": [
            {"id": "fav_cat", "user_id": ME, "team_id": TEAM, "sort_order": 0,
             "sorting": "alpha", "type": "favorites", "display_name": "Favorites",
             "muted": false, "collapsed": false, "channel_ids": [DEV, RELEASE]},
            {"id": "crew_cat", "user_id": ME, "team_id": TEAM, "sort_order": 5,
             "sorting": "alpha", "type": "custom", "display_name": "Site crew",
             "muted": false, "collapsed": false, "channel_ids": [SITE]},
            {"id": "channels_cat", "user_id": ME, "team_id": TEAM, "sort_order": 10,
             "sorting": "alpha", "type": "channels", "display_name": "Channels",
             "muted": false, "collapsed": false, "channel_ids": channels},
            {"id": "apps_cat", "user_id": ME, "team_id": TEAM, "sort_order": 15,
             "sorting": "alpha", "type": "custom", "display_name": "Apps",
             "muted": false, "collapsed": false, "channel_ids": [SEERR, FAMILY, BUILDLOG, QUIET]},
            {"id": "dm_cat", "user_id": ME, "team_id": TEAM, "sort_order": 20,
             "sorting": "recent", "type": "direct_messages", "display_name": "Direct Messages",
             "muted": false, "collapsed": false, "channel_ids": [DM_LENA, DM_MIKK, DM_SARA]}
        ],
        "order": ["fav_cat", "crew_cat", "channels_cat", "apps_cat", "dm_cat"]
    }))
}

/// One saved draft, so the Drafts row has something to count (shoptalk #14).
async fn drafts() -> Json<Value> {
    Json(json!([{
        "create_at": now() - 600_000, "update_at": now() - 600_000, "user_id": ME,
        "channel_id": FIELD, "root_id": "", "message": "Pour schedule for Thursday:",
        "file_ids": [], "props": {}
    }]))
}

fn post_list(app: &App, filter: impl Fn(&Value) -> bool) -> Value {
    let db = app.db.lock().unwrap();
    let mut matched: Vec<&Value> = db
        .posts
        .iter()
        .map(|p| &p.v)
        .filter(|p| filter(p))
        .collect();
    matched.sort_by_key(|p| -p["create_at"].as_i64().unwrap_or(0));

    let order: Vec<String> = matched
        .iter()
        .map(|p| p["id"].as_str().unwrap_or_default().to_string())
        .collect();
    let mut posts = serde_json::Map::new();
    for p in matched {
        posts.insert(p["id"].as_str().unwrap_or_default().to_string(), p.clone());
    }
    json!({
        "order": order,
        "posts": posts,
        // Empty both ways means "this page is the whole channel".
        "next_post_id": "",
        "prev_post_id": "",
        "first_inaccessible_post_time": 0,
    })
}

/// `MM_POSTS_DELAY_MS` slows the channel post fetches, to see what the client
/// shows while it waits on a slow network.
async fn posts_delay() {
    if let Some(ms) = std::env::var("MM_POSTS_DELAY_MS")
        .ok()
        .and_then(|v| v.parse().ok())
    {
        tokio::time::sleep(std::time::Duration::from_millis(ms)).await;
    }
}

async fn channel_posts(
    State(app): State<Arc<App>>,
    Path(channel_id): Path<String>,
    Query(q): Query<HashMap<String, String>>,
) -> Json<Value> {
    posts_delay().await;
    let since: i64 = q.get("since").and_then(|s| s.parse().ok()).unwrap_or(0);
    let crt = q.get("collapsedThreads").map(String::as_str) == Some("true");
    let before = q.get("before").map(String::as_str);
    let page = q.get("page").and_then(|s| s.parse().ok()).unwrap_or(0usize);
    let per_page = q
        .get("per_page")
        .and_then(|s| s.parse().ok())
        .unwrap_or(60usize)
        .clamp(1, 200);

    let db = app.db.lock().unwrap();
    let mut matched: Vec<Value> = db
        .posts
        .iter()
        .map(|p| &p.v)
        .filter(|p| {
            p["channel_id"] == channel_id.as_str()
                && p["update_at"].as_i64().unwrap_or(0) > since
                // Under CRT, replies live in threads and never in the channel feed.
                && (!crt || p["root_id"].as_str().unwrap_or_default().is_empty())
        })
        .cloned()
        .collect();
    matched.sort_by_key(|p| -p["create_at"].as_i64().unwrap_or(0));

    let start = before
        .and_then(|id| matched.iter().position(|post| post["id"] == id))
        .map_or_else(|| page.saturating_mul(per_page), |position| position + 1)
        .min(matched.len());
    let end = start.saturating_add(per_page).min(matched.len());
    let page = &matched[start..end];
    let order: Vec<String> = page
        .iter()
        .filter_map(|post| post["id"].as_str().map(str::to_string))
        .collect();
    let posts: serde_json::Map<String, Value> = page
        .iter()
        .filter_map(|post| Some((post["id"].as_str()?.to_string(), post.clone())))
        .collect();
    Json(json!({
        "order": order,
        "posts": posts,
        "next_post_id": if start > 0 { "newer" } else { "" },
        "prev_post_id": if end < matched.len() { "older" } else { "" },
        "first_inaccessible_post_time": 0,
    }))
}

async fn unread_posts(
    State(app): State<Arc<App>>,
    Path(channel_id): Path<String>,
    Query(q): Query<HashMap<String, String>>,
) -> Json<Value> {
    posts_delay().await;
    let crt = q.get("collapsedThreads").map(String::as_str) == Some("true");
    Json(post_list(&app, |p| {
        p["channel_id"] == channel_id.as_str()
            && (!crt || p["root_id"].as_str().unwrap_or_default().is_empty())
    }))
}

async fn post_thread(State(app): State<Arc<App>>, Path(post_id): Path<String>) -> Json<Value> {
    Json(post_list(&app, |p| {
        p["id"] == post_id.as_str() || p["root_id"] == post_id.as_str()
    }))
}

async fn create_post(State(app): State<Arc<App>>, Json(body): Json<Value>) -> Json<Value> {
    let channel_id = body["channel_id"].as_str().unwrap_or_default();
    let message = body["message"].as_str().unwrap_or_default();
    let root_id = body["root_id"].as_str().unwrap_or_default();
    let pending = body["pending_post_id"].as_str().unwrap_or_default();
    let post = app.add_post_with_pending(channel_id, ME, message, root_id, pending);
    app.post_channel_event(&post, vec![]);
    Json(post)
}

async fn users_by_ids(Json(ids): Json<Vec<String>>) -> Json<Value> {
    Json(Value::Array(ids.iter().map(|i| user(i)).collect()))
}

async fn users_query(Query(q): Query<HashMap<String, String>>) -> Json<Value> {
    let _ = q;
    Json(json!([
        user(ME),
        user(LENA),
        user(MIKK),
        user(SARA),
        user(SEERR_BOT),
        user(RIG_BOT)
    ]))
}

async fn statuses(Json(ids): Json<Vec<String>>) -> Json<Value> {
    // Lena drifts between online and away every `MM_AWAY_SECONDS` (default
    // 90), and — exactly like the real server, which publishes status_change
    // to that user's own sessions only — nobody else is told over the socket.
    let period = std::env::var("MM_AWAY_SECONDS")
        .ok()
        .and_then(|s| s.parse::<i64>().ok())
        .filter(|&s| s > 0)
        .unwrap_or(90);
    let lena = if (now() / 1000 / period) % 2 == 0 {
        "online"
    } else {
        "away"
    };
    Json(Value::Array(
        ids.iter()
            .map(|i| {
                let status = match i.as_str() {
                    LENA => lena,
                    MIKK => "away",
                    SARA => "dnd",
                    _ => "online",
                };
                json!({"user_id": i, "status": status, "manual": false,
                       "last_activity_at": now(), "dnd_end_time": 0})
            })
            .collect(),
    ))
}

/// A flat color per user, so "the right avatar for the right person" is
/// verifiable at a glance.
/// A picture to show for a fake file or link: a sky-blue field with a sun, `w` x `h`, as JPEG.
/// Different files get different hues, so a picture that shows the wrong file is visible.
fn picture(w: u32, h: u32, hue: u8) -> Vec<u8> {
    let mut img = image::RgbImage::new(w, h);
    let (cx, cy, r) = (w as i64 / 2, h as i64 / 2, (w.min(h) / 3) as i64);
    for (x, y, px) in img.enumerate_pixels_mut() {
        let (dx, dy) = (x as i64 - cx, y as i64 - cy);
        *px = if dx * dx + dy * dy < r * r {
            image::Rgb([255, 190, 30])
        } else {
            image::Rgb([hue, 120, 200 - (y * 80 / h) as u8])
        };
    }
    let mut out = std::io::Cursor::new(Vec::new());
    img.write_to(&mut out, image::ImageFormat::Jpeg).unwrap();
    out.into_inner()
}

fn jpeg(bytes: Vec<u8>) -> Response {
    ([(header::CONTENT_TYPE, "image/jpeg")], bytes).into_response()
}

/// The fake image files (`fimg...` ids from `seed_images`): full, preview (as the server makes
/// it, at most 1920 wide) and thumbnail (120 high).
fn file_size(file_id: &str) -> (u32, u32, u8) {
    match file_id.chars().last() {
        Some('2') => (600, 900, 90),
        Some('3') => (1600, 900, 160),
        _ => (800, 600, 40),
    }
}
async fn file_bytes(Path(file_id): Path<String>) -> Response {
    let (w, h, hue) = file_size(&file_id);
    jpeg(picture(w, h, hue))
}
async fn file_preview(Path(file_id): Path<String>) -> Response {
    let (w, h, hue) = file_size(&file_id);
    jpeg(picture(w, h, hue))
}
async fn file_thumbnail(Path(file_id): Path<String>) -> Response {
    let (w, h, hue) = file_size(&file_id);
    jpeg(picture(w * 120 / h, 120, hue))
}
/// The server's image proxy (`/api/v4/image?url=`), used for link pictures.
async fn proxied_image(Path(name): Path<String>) -> Response {
    // Posters are portrait, as Seerr's are (shoptalk #19).
    if let Some(n) = name.strip_prefix("poster-") {
        let hue = n
            .bytes()
            .fold(0u8, |a, b| a.wrapping_mul(31).wrapping_add(b));
        return jpeg(picture(400, 600, hue));
    }
    jpeg(picture(640, 360, 200))
}

async fn user_image(Path(user_id): Path<String>) -> Response {
    let rgb = match user_id.as_str() {
        LENA => [0xE8, 0x6A, 0x33],
        MIKK => [0x2E, 0x9E, 0x6B],
        SARA => [0x3B, 0x74, 0xD8],
        SEERR_BOT => [0x8B, 0x5C, 0xF6],
        RIG_BOT => [0xC8, 0x24, 0x2E],
        _ => [0xC9, 0x9A, 0x1E],
    };
    let mut img = image::RgbImage::new(128, 128);
    for (x, y, px) in img.enumerate_pixels_mut() {
        // A diagonal band makes it obvious this is a real image, not a color
        // block the client painted itself.
        let band = ((x + y) / 16) % 2 == 0;
        let scale = if band { 1.0 } else { 0.82 };
        *px = image::Rgb([
            (rgb[0] as f32 * scale) as u8,
            (rgb[1] as f32 * scale) as u8,
            (rgb[2] as f32 * scale) as u8,
        ]);
    }
    let mut png = std::io::Cursor::new(Vec::new());
    img.write_to(&mut png, image::ImageFormat::Png).unwrap();

    ([(header::CONTENT_TYPE, "image/png")], png.into_inner()).into_response()
}

async fn add_reaction(State(app): State<Arc<App>>, Json(body): Json<Value>) -> Json<Value> {
    let post_id = body["post_id"].as_str().unwrap_or_default().to_string();
    let emoji = body["emoji_name"].as_str().unwrap_or_default().to_string();
    let reaction = json!({
        "user_id": ME, "post_id": post_id, "emoji_name": emoji,
        "create_at": now(), "update_at": now(), "delete_at": 0,
        "channel_id": "",
    });
    apply_reaction(&app, &post_id, &reaction, true);
    app.emit(
        "reaction_added",
        // Again: a JSON string, not an object.
        json!({ "reaction": serde_json::to_string(&reaction).unwrap() }),
        json!({ "channel_id": "" }),
    );
    Json(reaction)
}

async fn remove_reaction(
    State(app): State<Arc<App>>,
    Path((user_id, post_id, emoji)): Path<(String, String, String)>,
) -> StatusCode {
    let reaction = json!({
        "user_id": user_id, "post_id": post_id, "emoji_name": emoji,
        "create_at": 0, "update_at": 0, "delete_at": now(), "channel_id": "",
    });
    apply_reaction(&app, &post_id, &reaction, false);
    app.emit(
        "reaction_removed",
        json!({ "reaction": serde_json::to_string(&reaction).unwrap() }),
        json!({ "channel_id": "" }),
    );
    StatusCode::OK
}

fn apply_reaction(app: &App, post_id: &str, reaction: &Value, add: bool) {
    let mut db = app.db.lock().unwrap();
    let Some(post) = db.posts.iter_mut().find(|p| p.v["id"] == post_id) else {
        return;
    };
    let list = post.v["metadata"]["reactions"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let mut list: Vec<Value> = list;
    if add {
        list.push(reaction.clone());
    } else {
        list.retain(|r| {
            !(r["user_id"] == reaction["user_id"] && r["emoji_name"] == reaction["emoji_name"])
        });
    }
    post.v["has_reactions"] = json!(!list.is_empty());
    post.v["metadata"]["reactions"] = json!(list);
}

async fn view_channel() -> Json<Value> {
    Json(json!({"status": "OK", "last_viewed_at_times": {}}))
}

async fn team_unreads() -> Json<Value> {
    Json(json!([{
        "team_id": TEAM, "msg_count": 5, "mention_count": 1,
        "mention_count_root": 1, "msg_count_root": 5,
        "thread_count": 1, "thread_mention_count": 1, "thread_urgent_mention_count": 0,
    }]))
}

/// `GET /users/{me}/teams/{team}/threads` — the CRT inbox.
async fn threads(State(app): State<Arc<App>>) -> Json<Value> {
    let db = app.db.lock().unwrap();
    let roots: Vec<Value> = db
        .posts
        .iter()
        .map(|p| &p.v)
        .filter(|p| p["reply_count"].as_i64().unwrap_or(0) > 0)
        .map(|p| {
            json!({
                "id": p["id"],
                "reply_count": p["reply_count"],
                "last_reply_at": p["last_reply_at"],
                "last_viewed_at": 0,
                "unread_replies": p["reply_count"],
                "unread_mentions": 0,
                "is_following": true,
                "post": p,
                "participants": [user(SARA), user(ME)],
            })
        })
        .collect();
    Json(json!({
        "threads": roots,
        "total": 0,
        "total_unread_threads": 0,
        "total_unread_mentions": 0,
    }))
}

async fn search_posts(State(app): State<Arc<App>>, Json(body): Json<Value>) -> Json<Value> {
    let terms = body["terms"].as_str().unwrap_or_default().to_lowercase();
    let needles: Vec<String> = terms
        .split_whitespace()
        .map(|t| t.trim_start_matches('@').to_string())
        .filter(|t| !t.is_empty())
        .collect();
    let mut list = post_list(&app, |p| {
        let message = p["message"].as_str().unwrap_or_default().to_lowercase();
        needles.iter().any(|n| message.contains(n))
    });
    list["matches"] = json!({});
    Json(list)
}

// ────────────────────────────────────────────────────────────── websocket

async fn websocket(
    ws: WebSocketUpgrade,
    headers: HeaderMap,
    State(app): State<Arc<App>>,
) -> Response {
    let uid = gomon::mm_user(&headers);
    ws.on_upgrade(move |socket| handle_socket(socket, app, uid))
}

async fn handle_socket(socket: WebSocket, app: Arc<App>, uid: String) {
    use futures_util::{SinkExt, StreamExt};
    let (mut sink, mut source) = socket.split();

    let conn_id = id("w", app.conn.fetch_add(1, Ordering::SeqCst));
    let mut events = app.events.subscribe();

    // `hello` is always sequence 0 of a stream, and each stream counts alone.
    let mut seq = 0i64;
    let hello = json!({
        "event": "hello",
        "data": {"connection_id": conn_id, "server_version": "11.11.0.test"},
        "broadcast": {},
        "seq": seq,
    });
    seq += 1;
    if sink
        .send(Message::Text(hello.to_string().into()))
        .await
        .is_err()
    {
        return;
    }

    loop {
        tokio::select! {
            event = events.recv() => {
                let Ok(mut event) = event else { continue };
                let to = event["broadcast"]["user_id"].as_str().unwrap_or_default();
                if !to.is_empty() && to != uid {
                    continue;
                }
                event["seq"] = json!(seq);
                seq += 1;
                if sink.send(Message::Text(event.to_string().into())).await.is_err() {
                    return;
                }
            }
            incoming = source.next() => {
                let Some(Ok(msg)) = incoming else { return };
                let Message::Text(text) = msg else { continue };
                let Ok(req) = serde_json::from_str::<Value>(&text) else { continue };
                // The client pings every 30s and closes the socket if the reply
                // does not arrive before the next tick.
                if req["action"] == "ping" {
                    let reply = json!({
                        "status": "OK",
                        "seq_reply": req["seq"],
                        "data": {"text": "pong", "version": "11.11.0"},
                    });
                    if sink.send(Message::Text(reply.to_string().into())).await.is_err() {
                        return;
                    }
                }
            }
        }
    }
}

// ────────────────────────────────────────────────────────────── seed & bot

fn seed(app: &App) -> String {
    // A scrollback long enough to page through. Seven seeded posts fit on one
    // screen, so pagination and scroll-anchor work cannot be exercised without
    // it. `MM_HISTORY=400` is what the profiling runs use.
    let history: usize = std::env::var("MM_HISTORY")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    for i in 0..history {
        let author = [SARA, MIKK, LENA, ME][i % 4];
        app.add_post(DEV, author, &format!("Backlog message {}", i + 1), "");
    }

    // The generated channels' own history, for timing channel switches between
    // busy conversations: a mix of short lines, long paragraphs, lists, code,
    // links and mentions, with a few reactions and threads, as a real team's
    // channels have. `MM_FILLER_HISTORY=60` is what the speed runs use.
    let filler_history: usize = std::env::var("MM_FILLER_HISTORY")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    const LINES: [&str; 10] = [
        "Morning! Build is green again.",
        "Pushed the fix for the reconnect loop. It waits for the socket to close before it opens a new one, so we no longer get two sessions fighting over the same token. Can someone try it on a slow network?",
        "Notes from today:\n- release moves to Thursday\n- **calls** need one more pass on the echo test\n- docs are in the wiki, see https://docs.example.org/release-notes",
        "@lena did the new icons land?",
        "```\n$ cargo test --release\ntest result: ok. 215 passed; 0 failed\n```",
        "Thanks, looks good to me :thumbsup:",
        "I read through the thread again and I think we should keep the old behavior for desktop and only change it on phones, where the header is too narrow for three buttons and the title. Happy to be told otherwise.",
        "Link for later: https://example.org/articles/how-we-cut-startup-time-in-half",
        "*Reminder:* standup is at 10:15 tomorrow, not 10:00.",
        "ok",
    ];
    for n in 0..filler_count() {
        let channel_id = filler_id(n);
        for i in 0..filler_history {
            let author = [SARA, MIKK, LENA, ME, LENA, SARA][(i + n) % 6];
            let post = app.add_post(&channel_id, author, LINES[(i * 7 + n) % LINES.len()], "");
            let post_id = post["id"].as_str().unwrap_or_default().to_string();
            if i % 9 == 4 {
                for (user_id, emoji) in [(LENA, "eyes"), (MIKK, "+1")] {
                    let reaction = json!({
                        "user_id": user_id, "post_id": post_id, "emoji_name": emoji,
                        "create_at": now(), "update_at": now(), "delete_at": 0, "channel_id": channel_id,
                    });
                    apply_reaction(app, &post_id, &reaction, true);
                }
            }
            if i % 13 == 6 {
                app.add_post(&channel_id, MIKK, "Agreed, doing it now.", &post_id);
            }
        }
    }

    seed_images(app);
    seed_markdown(app);
    seed_lookalikes(app);

    let root = app.add_post(
        DEV,
        SARA,
        "Reminder: MediaMap.sender_id is the *receiver's* session id. Parse the track id instead.",
        "",
    );
    let root_id = root["id"].as_str().unwrap().to_string();
    app.add_post(
        DEV,
        MIKK,
        "That explains the mis-attributed screen shares.",
        &root_id,
    );
    app.add_post(
        DEV,
        ME,
        "Adding a test for the screen-audio case.",
        &root_id,
    );

    // The same argument as `MM_HISTORY`, one panel to the right: two replies
    // fit on one screen, so nothing about the thread panel's virtualisation or
    // its scroll anchoring can be exercised against them.
    // `MM_THREAD_REPLIES=300` is what the profiling runs use.
    let thread_replies: usize = std::env::var("MM_THREAD_REPLIES")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    for i in 0..thread_replies {
        let author = [MIKK, LENA, SARA, ME][i % 4];
        app.add_post(DEV, author, &format!("Thread reply {}", i + 1), &root_id);
    }
    // The bot answers in this thread, so a reply can arrive without a hand
    // on the keyboard — which is the only way to watch the counter move.
    app.db.lock().unwrap().thread_root = root_id.clone();

    app.add_post(
        DEV,
        LENA,
        "Release notes draft is up — shout if the Calls section overstates things.",
        "",
    );
    app.add_post(
        DEV,
        MIKK,
        "@anton staging rejects binary websocket frames, hold the release.",
        "",
    );
    app.add_post(GENERAL, SARA, "Standup moved to 10:15 tomorrow.", "");
    app.add_post(DM_LENA, LENA, "Did the reconnect fix land?", "");

    // A couple of reactions on the root, so the emoji rendering has something
    // to show without anyone clicking.
    for (user_id, emoji) in [(LENA, "eyes"), (MIKK, "eyes"), (SARA, "tada")] {
        let reaction = json!({
            "user_id": user_id, "post_id": root_id, "emoji_name": emoji,
            "create_at": now(), "update_at": now(), "delete_at": 0, "channel_id": DEV,
        });
        apply_reaction(app, &root_id, &reaction, true);
    }
    root_id
}

/// Posts that carry pictures, the ways Mattermost sends them (shoptalk #9): attached image
/// files (one, and two in one post), a bare image link (an `image` embed), a link with an
/// Open Graph picture, and a Markdown image.
fn seed_images(app: &App) {
    // The host the client reaches this server by (MM_IMAGE_BASE, e.g. 10.0.2.2:8070 from the
    // Nura VM copy), for picture URLs written into posts.
    let base = std::env::var("MM_IMAGE_BASE")
        .or_else(|_| std::env::var("MM_TESTSERVER_ADDR"))
        .unwrap_or_else(|_| "127.0.0.1:8065".to_string());
    let file = |id: &str, name: &str| {
        let (w, h, _) = file_size(id);
        json!({"id": id, "user_id": LENA, "name": name, "extension": "jpg", "mime_type": "image/jpeg",
               "size": 120000, "width": w, "height": h, "has_preview_image": true})
    };
    let set = |post: &Value, metadata: Value, file_ids: Vec<&str>| {
        let id = post["id"].clone();
        let mut db = app.db.lock().unwrap();
        if let Some(p) = db.posts.iter_mut().find(|p| p.v["id"] == id) {
            p.v["metadata"] = metadata;
            p.v["file_ids"] = json!(file_ids);
        }
    };
    let p = app.add_post(DEV, LENA, "Photo from the site this morning", "");
    set(
        &p,
        json!({"files": [file("fimg00000000000000000001", "site.jpg")]}),
        vec!["fimg00000000000000000001"],
    );
    let p = app.add_post(DEV, MIKK, "Two more", "");
    set(
        &p,
        json!({"files": [file("fimg00000000000000000002", "tall.jpg"), file("fimg00000000000000000003", "wide.jpg")]}),
        vec!["fimg00000000000000000002", "fimg00000000000000000003"],
    );
    let url = format!("http://{base}/static/sun.jpg");
    let p = app.add_post(DEV, SARA, &url, "");
    set(
        &p,
        json!({"embeds": [{"type": "image", "url": url}],
                   "images": {url.clone(): {"width": 640, "height": 360, "format": "jpeg", "frame_count": 0}}}),
        vec![],
    );
    let link = "https://example.org/articles/site-report";
    let p = app.add_post(DEV, LENA, &format!("Report with a picture: {link}"), "");
    set(
        &p,
        json!({"embeds": [{"type": "opengraph", "url": link, "data": {
        "type": "article", "url": link, "title": "Site report, week 49", "description": "Pour done, framing starts Monday.",
        "site_name": "Example", "images": [{"url": format!("http://{base}/static/report.jpg"), "width": 640, "height": 360}]}}]}),
        vec![],
    );
    let p = app.add_post(
        DEV,
        MIKK,
        &format!("Inline: ![sun]({url}) and text after it."),
        "",
    );
    set(
        &p,
        json!({"images": {url.clone(): {"width": 640, "height": 360, "format": "jpeg", "frame_count": 0}}}),
        vec![],
    );
}

/// One post with every Markdown feature a Mattermost client draws (shoptalk #13), written the
/// way the ClaudeCast bots write, and one message attachment like Seerr's (shoptalk #15).
fn seed_markdown(app: &App) {
    let md = "## Build report\n\
**Bold**, *italic*, ~~struck~~, `inline code` and a [link](https://example.org/docs).\n\
Mentions: @lena, @anton and @here, channel ~general, tag #release, emoji :tada: :thumbsup:\n\n\
### Steps\n\
1. Pull the branch\n\
2. Run the tests\n   - unit\n   - replay\n\
3. Ship\n\n\
- one\n- two\n\n\
> A quoted line from the review.\n> And its second line.\n\n\
```rust\nfn main() {\n    println!(\"hello\");\n}\n```\n\n\
| Step | Status |\n| --- | --- |\n| Build | Done |\n| Tests | 215 passed |\n\n\
---\n\
Last line after a rule.";
    app.add_post(DEV, SARA, md, "");
    app.add_post(DEV, LENA, ":tada:", "");
    // A long code block: the Mattermost app folds it to 4 lines (shoptalk #13).
    let long: String = (1..=12)
        .map(|n| format!("step {n}: check the build\n"))
        .collect();
    app.add_post(DEV, SARA, &format!("Full log:\n```text\n{long}```"), "");

    let base = std::env::var("MM_IMAGE_BASE")
        .or_else(|_| std::env::var("MM_TESTSERVER_ADDR"))
        .unwrap_or_else(|_| "127.0.0.1:8065".to_string());
    let p = app.add_post(DEV, MIKK, "", "");
    let id = p["id"].clone();
    // The shape Bo's Seerr posts have: title, emoji line, two long fields, a poster.
    let p2 = app.add_post(DEV, MIKK, "", "");
    let id2 = p2["id"].clone();
    let mut db = app.db.lock().unwrap();
    if let Some(post) = db.posts.iter_mut().find(|x| x.v["id"] == id2) {
        post.v["props"] = json!({
            "from_bot": "true",
            "attachments": [{
                "color": "#9B5DE5",
                "title": "Made-up Sequel (2026)",
                "text": ":white_check_mark: Approved: \"Made-up Sequel (2026)\"",
                "fields": [
                    {"title": "Requested By:", "value": "BrayFam", "short": false},
                    {"title": "Status:", "value": "Processing", "short": false}
                ],
                "thumb_url": format!("http://{base}/static/poster.jpg")
            }]
        });
    }
    if let Some(post) = db.posts.iter_mut().find(|x| x.v["id"] == id) {
        post.v["props"] = json!({
            "from_bot": "true",
            "attachments": [{
                "color": "#9B5DE5",
                "pretext": "New request",
                "title": "Made-up Movie (2025)",
                "title_link": "https://example.org/movie/1",
                "text": "A film about a radio on a job site. :film_frames:",
                "fields": [
                    {"title": "Requested By:", "value": "Lena Petrova", "short": true},
                    {"title": "Status:", "value": "Pending approval", "short": true},
                    {"title": "Note:", "value": "Please add the 4K version if there is one.", "short": false}
                ],
                "thumb_url": format!("http://{base}/static/poster.jpg"),
                "footer": "Seerr",
                "ts": 1_765_000_000
            }]
        });
    }
}

fn set_post(app: &App, id: &Value, f: impl FnOnce(&mut Value)) {
    let mut db = app.db.lock().unwrap();
    if let Some(post) = db.posts.iter_mut().find(|x| x.v["id"] == *id) {
        f(&mut post.v);
    }
}

/// Channels with the same kinds of posts as Bo's Mattermost screenshots
/// (shoptalk #19), for comparing Shoptalk with the app side by side, and a
/// busy Markdown channel for the speed gate. Movie titles are real (they are
/// what Seerr posts); the posters are drawn here.
fn seed_lookalikes(app: &App) {
    let base = std::env::var("MM_IMAGE_BASE")
        .or_else(|_| std::env::var("MM_TESTSERVER_ADDR"))
        .unwrap_or_else(|_| "127.0.0.1:8065".to_string());
    let day = 86_400_000i64;
    let webhook = |props: Value| {
        let mut p = props;
        p["from_webhook"] = json!("true");
        p["from_bot"] = json!("true");
        p
    };
    // Seerr: one card per request, the poster on the right.
    let seerr = [
        (
            "Fight Club (1999)",
            ":tada: Available: \"Fight Club (1999)\" is now in Jellyfin",
            "Available",
            "fight",
            3,
        ),
        (
            "Containment (2015)",
            ":tada: Available: \"Containment (2015)\" is now in Jellyfin",
            "Available",
            "containment",
            3,
        ),
        (
            "Ghost Soldier (2026)",
            ":white_check_mark: Approved: \"Ghost Soldier (2026)\"",
            "Processing",
            "ghost",
            1,
        ),
        (
            "Avengers: Secret Wars (2027)",
            ":white_check_mark: Approved: \"Avengers: Secret Wars (2027)\"",
            "Processing",
            "avengers",
            0,
        ),
    ];
    for (title, text, status, poster, days_ago) in seerr {
        let p = app.add_post(SEERR, SEERR_BOT, "", "");
        let at = p["create_at"].as_i64().unwrap_or_else(now) - days_ago * day;
        set_post(app, &p["id"], |v| {
            v["create_at"] = json!(at);
            v["update_at"] = json!(at);
            v["props"] = webhook(json!({"attachments": [{
                "color": "#7D51D8",
                "title": title,
                "text": text,
                "fields": [
                    {"title": "Requested By:", "value": "BrayFam14", "short": false},
                    {"title": "Status:", "value": status, "short": false}
                ],
                "thumb_url": format!("http://{base}/static/poster-{poster}.jpg")
            }]}));
        });
    }

    // family-app: the bridge bot's tool lines and a long code block, as in
    // Bo's screenshot of the Mattermost app.
    let long: String = (1..=127)
        .map(|n| format!("    let step_{n} = keyboard.check({n});\n"))
        .collect();
    let file = "//! The on-screen keyboard (Phosh's OSK), for the message field.\n\
//!\n\
//! On a phone the keyboard opens when a text field is focused by touch, and\n\
//! field loses focus. While it is open the window is shorter.\n\
use gtk::prelude::*;\n\
pub fn osk_set_visible(visible: bool) {\n\
    if !has_touchscreen() {\n\
        return;\n\
    }\n\
}\n";
    for message in [
        format!("```\n{long}```"),
        "⚡ `sed -n 1,40p ~/projects/nura-design/crates/nura-ui/src/keyboard.rs; sed -n 105,420p ~/projects/nura-design/crates/nura-ui/src/keyboard.rs`".to_string(),
        format!("↳ ✓\n```\n{file}```"),
        "Both bundles are built. **0.6.0** is ready for the phone: `dist/shoptalk-0.6.0-aarch64.flatpak`".to_string(),
    ] {
        let p = app.add_post(FAMILY, RIG_BOT, &message, "");
        set_post(app, &p["id"], |v| v["props"] = webhook(json!({})));
    }

    seed_card_buttons(app);

    // build-logs: 40 posts of everything the Markdown renderer draws, for the
    // speed gate to scroll through.
    let samples = [
        "### Build report\n| Target | Result | Time |\n| --- | --- | --- |\n| aarch64 | :white_check_mark: pass | 4m 12s |\n| x86_64 | :white_check_mark: pass | 2m 48s |\n\n- tests: **284** passed\n- gate: all rows PASS",
        "```rust\nfn track_id(frame: &Frame) -> Option<u32> {\n    // not sender_id: that is the receiver's session\n    frame.header\n        .get(\"track\")\n        .and_then(|v| v.parse().ok())\n}\n\nfn main() {\n    let n = 42;\n    println!(\"{n}\");\n}\n```",
        "Run `cargo test --release` then `scripts/speed-gate.sh 0.6.0 v05`:\n```bash\ncd ~/projects/shoptalk\nexport PATH=$HOME/.cargo/bin:$PATH # toolchain\nscripts/test.sh\n```",
        "> Staging rejects binary websocket frames.\n> Hold the release until the proxy is fixed.\n\nAgreed, *holding*. See [the proxy notes](https://example.org/proxy) and ~~0.9.2~~ **0.9.3**.",
        "Release checklist:\n- [x] Tests\n- [x] Bundles for both phones\n- [ ] Check on the phone\n- [ ] Tag and push",
        "@anton the rollback is done :rocket: thanks @lena and @mikk :tada:",
        "```json\n{\n  \"version\": \"0.6.0\",\n  \"arch\": [\"aarch64\", \"x86_64\"],\n  \"tests\": 284,\n  \"gate\": true\n}\n```",
        "1. Pull the branch\n2. Run the tests\n   - unit\n   - replay\n3. Ship it\n\n---\nDone by **10:30**.",
    ];
    let authors = [RIG_BOT, SARA, RIG_BOT, MIKK, LENA, RIG_BOT, SARA, ME];
    for i in 0..40 {
        let author = authors[i % authors.len()];
        let p = app.add_post(BUILDLOG, author, samples[(i * 3) % samples.len()], "");
        if author == RIG_BOT {
            set_post(app, &p["id"], |v| v["props"] = webhook(json!({})));
        }
        if i % 5 == 2 {
            let post_id = p["id"].as_str().unwrap_or_default().to_string();
            for (user_id, emoji) in [(LENA, "eyes"), (ME, "+1")] {
                let reaction = json!({
                    "user_id": user_id, "post_id": post_id, "emoji_name": emoji,
                    "create_at": now(), "update_at": now(), "delete_at": 0, "channel_id": BUILDLOG,
                });
                apply_reaction(app, &post_id, &reaction, true);
            }
        }
    }
}

/// Cards with buttons in family-app (shoptalk #42), shaped like the bridge
/// bot's. Taps are tested here only: on the real server Stop ends a session.
fn seed_card_buttons(app: &App) {
    let card = |text: &str, root: &str, actions: Value| {
        let p = app.add_post(FAMILY, RIG_BOT, "", root);
        set_post(app, &p["id"], |v| {
            v["props"] = json!({"from_webhook": "true", "from_bot": "true", "attachments": [
                {"color": "#3DB887", "text": text, "actions": actions}
            ]});
        });
        p
    };
    let button = |id: &str, name: &str, style: &str| json!({"id": id, "name": name, "style": style, "type": "button"});
    card(
        "Which color should the button be?",
        "",
        json!([
            button("blue", ":large_blue_circle: Blue", "primary"),
            button("gray", "Gray", "default"),
            button("red", "Red", "danger"),
            button("long", "Use the same color as the Mattermost app, and ask me again later if it looks wrong", "default"),
            {"id": "odd", "name": "Never drawn", "type": "slider"},
        ]),
    );
    card(
        "What should play next?",
        "",
        json!([{"id": "song", "name": "Choose a song", "type": "select", "options": [
            {"text": "Salt in the Wires", "value": "1"},
            {"text": "Low Tide", "value": "2"},
            {"text": "The Long Way Around the Harbor, Part Two (Live at the Old Post Office)", "value": "3"}
        ]}]),
    );
    card("This card always says no.", "", json!([button("failbtn", "This one fails", "danger")]));
    let root = app.add_post(FAMILY, ME, "Please run the long check.", "");
    let root_id = root["id"].as_str().unwrap_or_default();
    card(WORKING, root_id, json!([button("stopthread", "Stop", "primary")]));
    card(WORKING, "", json!([button("stopbtn", "Stop", "primary")]));
}

const WORKING: &str = ":hourglass_flowing_sand: Working... (12s)";

/// Changes a post and tells every client, as the bridge bot's edits do.
fn edit_post(app: &App, post_id: &str, f: impl FnOnce(&mut Value)) {
    let changed = {
        let mut db = app.db.lock().unwrap();
        let Some(post) = db.posts.iter_mut().find(|x| x.v["id"] == *post_id) else {
            return;
        };
        f(&mut post.v);
        post.v["update_at"] = json!(now().max(post.v["update_at"].as_i64().unwrap_or(0) + 1));
        post.v.clone()
    };
    app.emit(
        "post_edited",
        json!({ "post": changed.to_string() }),
        json!({ "channel_id": changed["channel_id"] }),
    );
}

fn card_error(status: StatusCode, message: &str) -> (StatusCode, Json<Value>) {
    (
        status,
        Json(json!({"id": "api.post.do_action.error", "message": message, "status_code": status.as_u16()})),
    )
}

/// `POST /posts/{post}/actions/{action}`: a tap on a card's button.
async fn card_action(
    State(app): State<Arc<App>>,
    Path((post_id, action_id)): Path<(String, String)>,
    Json(body): Json<Value>,
) -> (StatusCode, Json<Value>) {
    *app.taps
        .lock()
        .unwrap()
        .entry(format!("{post_id}/{action_id}"))
        .or_default() += 1;
    let action = {
        let db = app.db.lock().unwrap();
        db.posts.iter().find(|x| x.v["id"] == *post_id).and_then(|x| {
            x.v["props"]["attachments"][0]["actions"]
                .as_array()?
                .iter()
                .find(|a| a["id"] == *action_id)
                .cloned()
        })
    };
    let Some(action) = action else {
        return card_error(StatusCode::NOT_FOUND, "That action does not exist.");
    };
    if action_id == "failbtn" {
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        return card_error(StatusCode::BAD_REQUEST, "The bot did not answer.");
    }
    if action_id.starts_with("stop") {
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(stop_ms())).await;
            edit_post(&app, &post_id, |v| {
                v["message"] = json!(":white_check_mark: Done.");
                v["props"]["attachments"] = json!([]);
            });
        });
    } else {
        let option = body["selected_option"].as_str().unwrap_or_default();
        let chosen = action["options"]
            .as_array()
            .and_then(|all| all.iter().find(|o| o["value"] == *option))
            .map_or(action["name"].clone(), |o| o["text"].clone());
        edit_post(&app, &post_id, |v| {
            let card = &mut v["props"]["attachments"][0];
            card["text"] = json!(format!("You chose: {}", chosen.as_str().unwrap_or_default()));
            card["actions"] = json!([]);
        });
    }
    (StatusCode::OK, Json(json!({"status": "OK", "trigger_id": "t"})))
}

/// How long Stop takes to show (`MM_STOP_MS`), so a busy button can be looked at.
fn stop_ms() -> u64 {
    std::env::var("MM_STOP_MS").ok().and_then(|s| s.parse().ok()).unwrap_or(1500)
}

/// `GET /debug/action-taps`: how many requests each button got.
async fn action_taps(State(app): State<Arc<App>>) -> Json<Value> {
    Json(json!(*app.taps.lock().unwrap()))
}

/// `MM_WORKING_TICK=1`: the Working cards count up, as the real bot's do, four
/// times a second so a test meets an edit under every tap.
async fn working_tick(app: Arc<App>) {
    for n in 13.. {
        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
        let cards: Vec<String> = {
            let db = app.db.lock().unwrap();
            db.posts
                .iter()
                .filter(|x| {
                    x.v["props"]["attachments"][0]["text"]
                        .as_str()
                        .is_some_and(|t| t.contains("Working..."))
                })
                .filter_map(|x| x.v["id"].as_str().map(String::from))
                .collect()
        };
        for id in cards {
            edit_post(&app, &id, |v| {
                v["props"]["attachments"][0]["text"] =
                    json!(format!(":hourglass_flowing_sand: Working... ({n}s)"));
            });
        }
    }
}

/// The slash command list (shoptalk #8): two built-ins and one custom one.
async fn commands() -> Json<Value> {
    Json(json!([
        {"trigger": "away", "auto_complete": true, "auto_complete_desc": "Set your status to away", "auto_complete_hint": ""},
        {"trigger": "shrug", "auto_complete": true, "auto_complete_desc": "Adds a shrug to your message", "auto_complete_hint": "[message]"},
        {"trigger": "seerr", "auto_complete": true, "auto_complete_desc": "Request a movie or show", "auto_complete_hint": "[title]"}
    ]))
}

/// Posts every few seconds so live updates are visible with one client open.
///
/// One of the lines lands in the seeded thread rather than in its channel:
/// whether the thread panel drags a reader to the end when a reply arrives can
/// only be seen with a reply actually arriving into an open thread.
async fn colleague(app: Arc<App>, thread_root: String) {
    let lines = [
        (LENA, DEV, "Rebased onto the reconnect branch.", ""),
        (
            MIKK,
            DEV,
            "@anton can you look at the ICE buffering patch?",
            "",
        ),
        (
            MIKK,
            DEV,
            "Confirmed against the track-id path as well.",
            thread_root.as_str(),
        ),
        (
            SARA,
            GENERAL,
            "Docs for the data channel are in the wiki now.",
            "",
        ),
        (LENA, DM_LENA, "It did — thanks.", ""),
        // Answers in the seeded thread, whose root id is only known at run
        // time — hence the placeholder.
        (SARA, DEV, "One more thought on that thread.", THREAD),
    ];
    let mut i = 0usize;
    loop {
        // Slow enough that a human — or a screenshot test — can click on
        // something before the list moves under them.
        let interval = std::env::var("MM_BOT_SECONDS")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(12);
        tokio::time::sleep(std::time::Duration::from_secs(interval)).await;
        let (user_id, channel_id, message, root) = lines[i % lines.len()];
        let root = match root {
            THREAD => app.db.lock().unwrap().thread_root.clone(),
            other => other.to_string(),
        };
        // With generated channels present, spread the noise across them: the
        // sidebar's redraw cost is per row, and it only shows when the badges
        // move around a long list rather than in the same three places.
        // A reply is the exception: it belongs to its root's channel.
        let channel_id = match filler_count() {
            _ if !root.is_empty() => channel_id.to_string(),
            0 => channel_id.to_string(),
            n => filler_id(i % n),
        };
        i += 1;
        let post = app.add_post(&channel_id, user_id, message, &root);
        let mentions = if message.contains("@anton") {
            vec![ME]
        } else {
            vec![]
        };
        app.post_channel_event(&post, mentions);
    }
}

#[tokio::main]
async fn main() {
    let (events, _) = broadcast::channel(256);
    let address =
        std::env::var("MM_TESTSERVER_ADDR").unwrap_or_else(|_| "127.0.0.1:8065".to_string());
    let app = Arc::new(App {
        db: Mutex::new(Db::default()),
        events,
        conn: AtomicI64::new(1),
        gomon: Mutex::default(),
        cursor: watch::channel(0).0,
        http: reqwest::Client::new(),
        taps: Mutex::default(),
        public_url: format!("http://{address}"),
        livekit_url: std::env::var("LIVEKIT_URL")
            .unwrap_or_else(|_| "ws://127.0.0.1:7880".to_string()),
    });
    let thread_root = seed(&app);
    gomon::seed(&app);
    tokio::spawn(colleague(app.clone(), thread_root));
    if std::env::var_os("MM_WORKING_TICK").is_some() {
        tokio::spawn(working_tick(app.clone()));
    }
    tokio::spawn(gomon::ring_later(app.clone()));

    let api = Router::new()
        .route("/users/login", post(login))
        .route("/teams/{team}/commands/autocomplete", get(commands))
        .route("/users/me/teams/{team}/drafts", get(drafts))
        .route("/users/logout", post(empty_object))
        .route("/config/client", get(client_config))
        .route("/license/client", get(empty_object))
        .route("/users/me", get(me))
        .route("/users/me/preferences", get(empty_array))
        .route("/users/me/teams", get(my_teams))
        .route("/users/me/teams/members", get(my_team_members))
        .route("/users/me/teams/unread", get(team_unreads))
        .route("/users/me/teams/{team}/channels", get(my_channels))
        .route(
            "/users/me/teams/{team}/channels/members",
            get(my_channel_members),
        )
        .route(
            "/users/me/teams/{team}/channels/categories",
            get(categories),
        )
        .route("/users/me/teams/{team}/threads", get(threads))
        .route("/users/{user}/teams/{team}/threads", get(threads))
        .route("/users/ids", post(users_by_ids))
        .route("/users", get(users_query))
        .route("/users/status/ids", post(statuses))
        .route("/users/{user}/image", get(user_image))
        .route("/files/{file}", get(file_bytes))
        .route("/files/{file}/thumbnail", get(file_thumbnail))
        .route("/files/{file}/preview", get(file_preview))
        .route("/image", get(proxied_image))
        .route(
            "/users/me/channels/{channel}/posts/unread",
            get(unread_posts),
        )
        .route("/channels/{channel}/posts", get(channel_posts))
        .route("/channels/members/me/view", post(view_channel))
        .route("/posts", post(create_post))
        .route("/posts/{post}/thread", get(post_thread))
        .route("/posts/{post}/actions/{action}", post(card_action))
        .route("/debug/action-taps", get(action_taps))
        .route("/reactions", post(add_reaction))
        .route(
            "/users/{user}/posts/{post}/reactions/{emoji}",
            delete(remove_reaction),
        )
        .route("/teams/{team}/posts/search", post(search_posts))
        .route("/emoji", get(empty_array))
        .route("/websocket", get(websocket));

    // Request logging: without it there is no way to tell "the client never
    // asked" from "the server answered wrongly", which is most of debugging.
    let router = gomon::routes(api)
        // Plain image URLs for image links and link previews (shoptalk #9).
        .route("/static/{name}", get(proxied_image))
        .with_state(app)
        .layer(middleware::from_fn(|req: Request, next: Next| async move {
            let method = req.method().clone();
            let path = req.uri().to_string();
            let response = next.run(req).await;
            println!("{method} {path} -> {}", response.status().as_u16());
            response
        }));

    let listener = tokio::net::TcpListener::bind(&address).await.unwrap();
    println!("fake Mattermost on http://{address} — any username and password will do");
    axum::serve(listener, router).await.unwrap();
}

#[cfg(test)]
mod card_tests {
    use super::*;

    fn app() -> Arc<App> {
        let app = Arc::new(App {
            db: Mutex::new(Db::default()),
            events: broadcast::channel(64).0,
            conn: AtomicI64::new(1),
            gomon: Mutex::default(),
            cursor: watch::channel(0).0,
            http: reqwest::Client::new(),
            taps: Mutex::default(),
            public_url: String::new(),
            livekit_url: String::new(),
        });
        seed_card_buttons(&app);
        app
    }

    /// The post that carries this action.
    fn post_with(app: &App, action: &str) -> Value {
        let db = app.db.lock().unwrap();
        db.posts
            .iter()
            .map(|p| p.v.clone())
            .find(|v| v["props"]["attachments"][0]["actions"].to_string().contains(&format!("\"{action}\"")))
            .unwrap()
    }

    fn now_of(app: &App, id: &Value) -> Value {
        let db = app.db.lock().unwrap();
        db.posts.iter().find(|p| p.v["id"] == *id).unwrap().v.clone()
    }

    async fn tap(app: &Arc<App>, post: &Value, action: &str, option: &str) -> StatusCode {
        let path = (post["id"].as_str().unwrap().to_string(), action.to_string());
        card_action(State(app.clone()), Path(path), Json(json!({"selected_option": option}))).await.0
    }

    #[tokio::test]
    async fn stop_turns_the_card_into_done() {
        let app = app();
        let p = post_with(&app, "stopbtn");
        assert_eq!(tap(&app, &p, "stopbtn", "").await, StatusCode::OK);
        tokio::time::sleep(std::time::Duration::from_millis(1700)).await;
        let after = now_of(&app, &p["id"]);
        assert_eq!(after["message"], ":white_check_mark: Done.");
        assert_eq!(after["props"]["attachments"], json!([]));
    }

    #[tokio::test]
    async fn a_failing_or_unknown_button_changes_nothing() {
        let app = app();
        let p = post_with(&app, "failbtn");
        assert_eq!(tap(&app, &p, "failbtn", "").await, StatusCode::BAD_REQUEST);
        assert_eq!(tap(&app, &p, "nope", "").await, StatusCode::NOT_FOUND);
        assert_eq!(now_of(&app, &p["id"]), p);
    }

    #[tokio::test]
    async fn a_menu_choice_is_named_and_taps_are_counted() {
        let app = app();
        let p = post_with(&app, "song");
        tap(&app, &p, "song", "2").await;
        assert_eq!(now_of(&app, &p["id"])["props"]["attachments"][0]["text"], "You chose: Low Tide");
        tap(&app, &p, "song", "2").await;
        let taps = action_taps(State(app.clone())).await.0;
        assert_eq!(taps[format!("{}/song", p["id"].as_str().unwrap())], 2);
    }
}
