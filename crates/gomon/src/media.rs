//! The gomon media API (`services/communication`).
//!
//! This is the service the call itself lives in: who is connected, roles,
//! hands, moderation, chat — and the LiveKit token. It is served from the
//! origin of the plugin's `join_url`, not from Mattermost, and authenticates
//! with its own bearer token, obtained by redeeming the one-time code in that
//! URL. Mirrors matras-mobile `app/products/gomon/native/api.ts` (itself a copy
//! of meeting-web's `src/api.ts`).
//!
//! # Join sequence
//!
//! ```text
//!  plugin   POST /plugins/ru.corp.comms/api/v1/calls → join_url
//!  parse    https://gomon…/call/<call_id>#code=<hex>
//!  media    POST /v1/handoff/redeem {code}           → {token, call_id}
//!           POST /v1/calls/<id>/join {device_id}     → {connection_id, livekit_url, token}
//!  livekit  wss://…/rtc?access_token=<that token>     (see `signal`)
//! ```
//!
//! The code is single-use: a rejoin after a dropped network needs no new code
//! (the media token is still good), only a new `/join`.

use std::sync::{Arc, RwLock};
use std::time::Duration;

use reqwest::Method;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::{GomonError, Result};

/// Where a join URL points.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JoinTarget {
    /// `scheme://host[:port]`, lowercased: the media API's base.
    pub origin: String,
    pub call_id: String,
    /// The one-time handoff code from the fragment.
    pub code: String,
}

/// Parses `https://host/call/<id>#code=<hex>` (`parseJoinUrl` in api.ts).
///
/// The code is in the *fragment* so it never reaches a server log or a
/// `Referer`; it is hex, and anything else in the fragment is ignored.
pub fn parse_join_url(join_url: &str) -> Option<JoinTarget> {
    let url = url::Url::parse(join_url).ok()?;
    let host = url.host_str()?;
    let origin = match url.port() {
        Some(port) => format!("{}://{}:{}", url.scheme(), host, port),
        None => format!("{}://{}", url.scheme(), host),
    }
    .to_lowercase();

    let mut segments = url.path_segments()?;
    segments.find(|s| *s == "call")?;
    let call_id = segments.next().filter(|s| !s.is_empty())?;
    let call_id = percent_decode(call_id);

    let code = url.fragment()?.split('&').find_map(|kv| {
        let v = kv.strip_prefix("code=")?;
        (!v.is_empty() && v.chars().all(|c| c.is_ascii_hexdigit())).then(|| v.to_string())
    })?;
    Some(JoinTarget {
        origin,
        call_id,
        code,
    })
}

fn percent_decode(s: &str) -> String {
    url::form_urlencoded::parse(format!("x={s}").as_bytes())
        .next()
        .map(|(_, v)| v.into_owned())
        .unwrap_or_else(|| s.to_string())
}

fn enc(s: &str) -> String {
    url::form_urlencoded::byte_serialize(s.as_bytes()).collect()
}

// ---------------------------------------------------------------------- types

#[derive(Debug, Clone, Default, Deserialize)]
pub struct Redeemed {
    pub token: String,
    /// The call the code was issued for; may differ from the URL's after a
    /// call was re-created.
    #[serde(default)]
    pub call_id: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct JoinResult {
    /// Our LiveKit identity, and the key for everything per-connection
    /// (`leave`, `mute`, `remove`, hands, reactions).
    pub connection_id: String,
    pub livekit_url: String,
    pub token: String,
    #[serde(default)]
    pub expires_at: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct Connection {
    pub connection_id: String,
    #[serde(default)]
    pub principal_id: Option<String>,
    /// `employee`, `guest` or `room`.
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub display_name: String,
    /// Final states are `REMOVED`, `SESSION_ENDED`, `AUTH_REVOKED`.
    #[serde(default)]
    pub state: String,
    #[serde(default)]
    pub device_id: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct Invitation {
    pub invitation_id: String,
    #[serde(default)]
    pub invitee_id: String,
    #[serde(default)]
    pub invitee_name: String,
    #[serde(default)]
    pub state: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct Admission {
    pub admission_id: String,
    #[serde(default)]
    pub display_name: String,
    #[serde(default)]
    pub state: String,
}

/// A raised hand. One person may hold it from several connections.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct Hand {
    #[serde(default)]
    pub connection_ids: Vec<String>,
    #[serde(default)]
    pub display_name: String,
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub principal_id: Option<String>,
    #[serde(default)]
    pub position: Option<u32>,
    #[serde(default)]
    pub raised_at: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct Spotlight {
    pub connection_id: String,
    /// `camera` or `screen`.
    #[serde(default)]
    pub source: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct MyHand {
    #[serde(default)]
    pub raised: bool,
    #[serde(default)]
    pub position: Option<u32>,
}

/// What *we* may do. The server decides; the UI only hides what it says no to.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct Caps {
    #[serde(default)]
    pub raise_hand: bool,
    #[serde(default)]
    pub react: bool,
    #[serde(default)]
    pub lower_other_hand: bool,
    #[serde(default)]
    pub mute_other: bool,
    #[serde(default)]
    pub mute_all: bool,
    #[serde(default)]
    pub request_unmute: bool,
    #[serde(default)]
    pub spotlight: bool,
}

/// The conference part of a snapshot (`call_core/conf.ts`). Absent means
/// nothing is allowed, which is what `Default` gives.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct Conf {
    #[serde(default)]
    pub hands: Vec<Hand>,
    #[serde(default)]
    pub spotlight: Vec<Spotlight>,
    #[serde(default)]
    pub my_hand: MyHand,
    #[serde(default)]
    pub can: Caps,
}

impl Conf {
    pub fn hand_of(&self, connection_id: &str) -> Option<&Hand> {
        self.hands
            .iter()
            .find(|h| h.connection_ids.iter().any(|c| c == connection_id))
    }
}

/// `GET /v1/calls/{id}`: the call as the server sees it.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct Call {
    pub call_id: String,
    /// `STARTING`, `ACTIVE`, `EMPTY_GRACE`, `ENDING`, `ENDED`, `FAILED`.
    pub state: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub host_id: Option<String>,
    #[serde(default)]
    pub cohost_ids: Vec<String>,
    /// `host`, `cohost`, `participant`, `invitee`, `guest`, `none`.
    #[serde(default)]
    pub my_role: String,
    #[serde(default)]
    pub connections: Vec<Connection>,
    #[serde(default)]
    pub invitations: Vec<Invitation>,
    #[serde(default)]
    pub code: Option<String>,
    #[serde(default)]
    pub meet_url: Option<String>,
    #[serde(default)]
    pub conf: Option<Conf>,
    #[serde(default)]
    pub locked: bool,
    #[serde(default)]
    pub lobby: Vec<Admission>,
    #[serde(default)]
    pub pin: Option<String>,
    #[serde(default)]
    pub created_at: Option<String>,
    /// The recording in progress, if any (everyone sees it, guests too).
    #[serde(default)]
    pub recording: Option<CallRecording>,
    /// What a moderator may choose when starting one.
    #[serde(default)]
    pub recording_options: Option<RecOptions>,
    /// Telephony, present when the organisation has a SIP trunk.
    #[serde(default)]
    pub sip: Option<SipView>,
}

impl Call {
    /// Host or co-host: the one who sees the lobby and moderates.
    pub fn moderator(&self) -> bool {
        matches!(self.my_role.as_str(), "host" | "cohost")
    }

    /// Guests waiting for a moderator.
    pub fn waiting(&self) -> impl Iterator<Item = &Admission> {
        self.lobby.iter().filter(|a| a.state == "WAITING_LOBBY")
    }

    pub fn is_live(&self) -> bool {
        crate::plugin::is_live_state(&self.state)
    }

    /// Why this snapshot means we are out of the call, if it does —
    /// `applySnapshot` in the mobile engine: our connection in a final state
    /// (`REMOVED`, `SESSION_ENDED`, `AUTH_REVOKED`), or the call no longer
    /// live (`SESSION_ENDED`). `ENDING` is not final yet.
    pub fn exit_reason(&self, connection_id: &str) -> Option<&str> {
        const FINAL: [&str; 3] = ["REMOVED", "SESSION_ENDED", "AUTH_REVOKED"];
        if let Some(c) = self.connection(connection_id) {
            if FINAL.contains(&c.state.as_str()) {
                return Some(&c.state);
            }
        }
        (!self.is_live() && self.state != "ENDING").then_some("SESSION_ENDED")
    }

    pub fn connection(&self, connection_id: &str) -> Option<&Connection> {
        self.connections
            .iter()
            .find(|c| c.connection_id == connection_id)
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct ChatAuthor {
    /// `employee`, `guest` or `bot`.
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub me: bool,
    #[serde(default)]
    pub principal_id: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct ChatFile {
    pub file_id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub mime: String,
    #[serde(default)]
    pub size: u64,
    /// `image` or `file`.
    #[serde(default)]
    pub kind: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct ChatMention {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub me: bool,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct ChatMessage {
    pub id: i64,
    /// Bumped on every change (a deletion included): what `after_rev` filters.
    pub rev: i64,
    #[serde(default)]
    pub author: ChatAuthor,
    /// `web` or `mattermost`.
    #[serde(default)]
    pub source: String,
    #[serde(default)]
    pub created_at: String,
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub links: Vec<String>,
    #[serde(default)]
    pub mentions: Vec<ChatMention>,
    #[serde(default)]
    pub mentions_me: bool,
    #[serde(default)]
    pub file: Option<ChatFile>,
    #[serde(default)]
    pub deleted: bool,
    #[serde(default)]
    pub deleted_by_moderator: bool,
    #[serde(default)]
    pub can_delete: bool,
}

/// `GET /v1/calls/{id}/chat?after_rev=N`: messages changed after `N`,
/// deletions included, so a client merges by id.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct ChatPage {
    #[serde(default)]
    pub messages: Vec<ChatMessage>,
    #[serde(default)]
    pub rev: i64,
    #[serde(default)]
    pub can_post: bool,
    #[serde(default)]
    pub moderator: bool,
    #[serde(default)]
    pub files: Option<ChatFilesPolicy>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct ChatFilesPolicy {
    #[serde(default)]
    pub can_upload: bool,
    /// 0: no limit announced.
    #[serde(default)]
    pub max_bytes: u64,
    #[serde(default)]
    pub extensions: Vec<String>,
}

/// A short-lived link to a chat file.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct FileLink {
    pub url: String,
    #[serde(default)]
    pub expires_at: String,
    #[serde(default)]
    pub name: String,
}

// ----------------------------------------------------------------- recording

/// `call.recording` (contracts/openapi-rec.yaml).
#[derive(Debug, Clone, Default, Deserialize)]
pub struct CallRecording {
    pub recording_id: String,
    /// `REQUESTED`, `STARTING`, `RETRY_PENDING`, `RECORDING`, `STOPPING`,
    /// `FINALIZING`, then `READY` / `PARTIAL` / `FAILED`.
    #[serde(default)]
    pub state: String,
    #[serde(default)]
    pub started_at: String,
    /// Who started it, a display name.
    #[serde(default)]
    pub by: String,
}

impl CallRecording {
    pub fn starting(&self) -> bool {
        matches!(
            self.state.as_str(),
            "REQUESTED" | "STARTING" | "RETRY_PENDING"
        )
    }
    pub fn stopping(&self) -> bool {
        matches!(self.state.as_str(), "STOPPING" | "FINALIZING")
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct RecOptions {
    /// The default retention, e.g. `90d`.
    #[serde(default)]
    pub default: String,
    #[serde(default)]
    pub allowed: Vec<String>,
    /// False: the server has no recording storage.
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub summary_available: bool,
}

/// `GET /v1/recordings/{id}`: how a stopped recording ended.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct RecordingInfo {
    #[serde(default)]
    pub state: String,
    #[serde(default)]
    pub outcome_reason: Option<String>,
}

// ----------------------------------------------------------------------- sip

/// One phone line in the call.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct Leg {
    pub leg_id: String,
    /// `inbound` or `outbound`.
    #[serde(default)]
    pub direction: String,
    #[serde(default)]
    pub state: String,
    #[serde(default)]
    pub number: String,
    #[serde(default)]
    pub number_masked: String,
    #[serde(default)]
    pub display_name: String,
    #[serde(default)]
    pub reason: Option<String>,
    #[serde(default)]
    pub sip_status: Option<u32>,
    #[serde(default)]
    pub terminal: bool,
    #[serde(default)]
    pub requested_by: Option<String>,
}

impl Leg {
    pub fn in_flight(&self) -> bool {
        matches!(self.state.as_str(), "DIALING" | "RINGING")
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct DialIn {
    #[serde(default)]
    pub numbers: Vec<String>,
    #[serde(default)]
    pub pin: Option<String>,
}

/// `call.sip`.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct SipView {
    #[serde(default)]
    pub dial_in: Option<DialIn>,
    #[serde(default)]
    pub legs: Vec<Leg>,
    #[serde(default)]
    pub can_dial: bool,
}

impl SipView {
    /// Whether there is anything to show: the organisation has telephony.
    pub fn present(&self) -> bool {
        self.can_dial
            || self.dial_in.as_ref().is_some_and(|d| !d.numbers.is_empty())
            || !self.legs.is_empty()
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct DirEmployee {
    pub id: String,
    #[serde(default)]
    pub display_name: String,
    #[serde(default)]
    pub number: String,
    #[serde(default)]
    pub label: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct PartnerNumber {
    #[serde(default)]
    pub number_masked: String,
    #[serde(rename = "ref", default)]
    pub reference: i64,
    #[serde(default)]
    pub label: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct DirPartner {
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub company: String,
    #[serde(default)]
    pub numbers: Vec<PartnerNumber>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct Directory {
    #[serde(default)]
    pub employees: Vec<DirEmployee>,
    #[serde(default)]
    pub partners: Vec<DirPartner>,
}

/// Who to dial: `POST /v1/calls/{id}/sip/dial`'s body.
#[derive(Debug, Clone)]
pub enum DialTarget {
    Number(String),
    Employee(String),
    Partner { id: String, reference: i64 },
}

// --------------------------------------------------------------------- misc

#[derive(Debug, Clone, Default, Deserialize)]
pub struct UserRef {
    pub id: String,
    #[serde(default)]
    pub username: String,
    #[serde(default)]
    pub display_name: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct GuestLink {
    pub link_id: String,
    #[serde(default)]
    pub url_token: String,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub expires_at: String,
}

// --------------------------------------------------------------------- client

/// A client for one media API origin.
#[derive(Clone)]
pub struct MediaApi {
    http: reqwest::Client,
    origin: String,
    token: Arc<RwLock<Option<String>>>,
}

impl std::fmt::Debug for MediaApi {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MediaApi")
            .field("origin", &self.origin)
            .finish()
    }
}

#[derive(Deserialize)]
struct ErrorBody {
    #[serde(default)]
    error: Option<ErrorInner>,
}

#[derive(Deserialize)]
struct ErrorInner {
    #[serde(default)]
    code: Option<String>,
    #[serde(default)]
    message: Option<String>,
}

/// Builds the error for a non-2xx answer. A body that is not the API's
/// envelope (a proxy's HTML page, say) still yields a usable error, with the
/// code `internal` as the web client assumes.
fn media_error(status: u16, body: &str, path: &str) -> GomonError {
    let inner = serde_json::from_str::<ErrorBody>(body)
        .ok()
        .and_then(|b| b.error);
    let code = inner
        .as_ref()
        .and_then(|e| e.code.clone())
        .unwrap_or_else(|| "internal".into());
    let message = inner
        .and_then(|e| e.message)
        .filter(|m| !m.is_empty())
        .unwrap_or_else(|| format!("{path}: HTTP {status}"));
    GomonError::Media {
        status,
        code,
        message,
    }
}

fn idempotency_key() -> String {
    let bytes: [u8; 16] = rand::random();
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

impl MediaApi {
    /// `http` should be [`mattermost_api::Client::http`], so the media API
    /// gets the same TLS setup as Mattermost itself.
    pub fn new(http: reqwest::Client, origin: impl Into<String>) -> MediaApi {
        MediaApi {
            http,
            origin: origin.into().trim_end_matches('/').to_string(),
            token: Arc::default(),
        }
    }

    pub fn origin(&self) -> &str {
        &self.origin
    }

    pub fn token(&self) -> Option<String> {
        self.token.read().unwrap().clone()
    }

    /// Reuses a token from an earlier redeem — the code cannot be redeemed
    /// twice, so a re-created call joins with the old session.
    pub fn set_token(&self, token: impl Into<String>) {
        *self.token.write().unwrap() = Some(token.into());
    }

    async fn req<T: DeserializeOwned>(
        &self,
        method: Method,
        path: &str,
        body: Option<Value>,
    ) -> Result<T> {
        let mut req = self.http.request(method, format!("{}{path}", self.origin));
        if let Some(token) = self.token() {
            req = req.bearer_auth(token);
        }
        if let Some(body) = body {
            req = req.json(&body);
        }
        let resp = req.send().await?;
        let status = resp.status();
        let text = resp.text().await?;
        if !status.is_success() {
            return Err(media_error(status.as_u16(), &text, path));
        }
        // Some commands answer 204 or an empty body; `{}` decodes into any
        // all-defaults type and into `Value`.
        let text = if text.trim().is_empty() { "{}" } else { &text };
        Ok(serde_json::from_str(text)?)
    }

    /// A command: a POST carrying an idempotency key, one per user action, so
    /// a retried request is not applied twice.
    async fn cmd<T: DeserializeOwned>(&self, path: &str, body: Value) -> Result<T> {
        let mut body = match body {
            Value::Object(map) => map,
            _ => serde_json::Map::new(),
        };
        body.insert("idempotency_key".into(), idempotency_key().into());
        self.req(Method::POST, path, Some(Value::Object(body)))
            .await
    }

    async fn cmd_ok(&self, path: &str, body: Value) -> Result<()> {
        let _: Value = self.cmd(path, body).await?;
        Ok(())
    }

    fn call_path(call_id: &str) -> String {
        format!("/v1/calls/{}", enc(call_id))
    }

    /// One-time handoff code → session token, stored on this client.
    pub async fn redeem(&self, code: &str) -> Result<Redeemed> {
        let r: Redeemed = self
            .req(
                Method::POST,
                "/v1/handoff/redeem",
                Some(serde_json::json!({ "code": code })),
            )
            .await?;
        self.set_token(r.token.clone());
        Ok(r)
    }

    /// Takes a seat in the call. `device_id` identifies this app instance, so
    /// the server can tell a second device from a reconnect of this one.
    pub async fn join(&self, call_id: &str, device_id: &str) -> Result<JoinResult> {
        self.cmd(
            &format!("{}/join", Self::call_path(call_id)),
            serde_json::json!({ "device_id": device_id }),
        )
        .await
    }

    pub async fn leave(&self, connection_id: &str) -> Result<()> {
        self.cmd_ok(
            &format!("/v1/connections/{}/leave", enc(connection_id)),
            Value::Null,
        )
        .await
    }

    /// Ends the call for everyone (host / co-host).
    pub async fn end(&self, call_id: &str) -> Result<()> {
        self.cmd_ok(&format!("{}/end", Self::call_path(call_id)), Value::Null)
            .await
    }

    pub async fn call(&self, call_id: &str) -> Result<Call> {
        self.req(Method::GET, &Self::call_path(call_id), None).await
    }

    pub async fn hand(&self, call_id: &str, raised: bool) -> Result<()> {
        self.cmd_ok(
            &format!("{}/hand", Self::call_path(call_id)),
            serde_json::json!({ "raised": raised }),
        )
        .await
    }

    /// Sends a reaction (`thumbs_up`, `clap`, `heart`, `laugh`, `wow`,
    /// `party`). The server fans it out as a `conf` data packet; it is not a
    /// command, so no idempotency key — exactly as the web sends it.
    pub async fn react(&self, call_id: &str, reaction: &str, connection_id: &str) -> Result<()> {
        let _: Value = self
            .req(
                Method::POST,
                &format!("{}/reactions", Self::call_path(call_id)),
                Some(serde_json::json!({ "reaction": reaction, "connection_id": connection_id })),
            )
            .await?;
        Ok(())
    }

    // ------------------------------------------------------------ moderation
    //
    // Host and co-hosts; `Conf::can` says which of these we may use.

    pub async fn mute(&self, call_id: &str, connection_id: &str) -> Result<()> {
        self.cmd_ok(
            &format!("{}/mute", Self::call_path(call_id)),
            serde_json::json!({ "connection_id": connection_id }),
        )
        .await
    }

    /// Returns how many connections were muted.
    pub async fn mute_all(&self, call_id: &str) -> Result<u32> {
        #[derive(Deserialize)]
        struct R {
            #[serde(default)]
            muted_connections: u32,
        }
        let r: R = self
            .cmd(
                &format!("{}/mute-all", Self::call_path(call_id)),
                Value::Null,
            )
            .await?;
        Ok(r.muted_connections)
    }

    /// Asks someone to unmute; they get an `unmute_request` data packet.
    pub async fn request_unmute(&self, call_id: &str, connection_id: &str) -> Result<()> {
        self.cmd_ok(
            &format!("{}/request-unmute", Self::call_path(call_id)),
            serde_json::json!({ "connection_id": connection_id }),
        )
        .await
    }

    pub async fn remove(&self, call_id: &str, connection_id: &str) -> Result<()> {
        self.cmd_ok(
            &format!("{}/remove", Self::call_path(call_id)),
            serde_json::json!({ "connection_id": connection_id }),
        )
        .await
    }

    /// Lowers one connection's hand, or everyone's with `None`.
    pub async fn lower_hand(&self, call_id: &str, connection_id: Option<&str>) -> Result<()> {
        let body = match connection_id {
            Some(id) => serde_json::json!({ "connection_id": id }),
            None => serde_json::json!({ "all": true }),
        };
        self.cmd_ok(&format!("{}/hands/lower", Self::call_path(call_id)), body)
            .await
    }

    pub async fn lock(&self, call_id: &str, locked: bool) -> Result<()> {
        self.cmd_ok(
            &format!("{}/lock", Self::call_path(call_id)),
            serde_json::json!({ "locked": locked }),
        )
        .await
    }

    // ------------------------------------------------------------------ chat

    /// Messages changed after `after_rev` (0 for the whole history).
    pub async fn chat(&self, call_id: &str, after_rev: i64) -> Result<ChatPage> {
        self.req(
            Method::GET,
            &format!("{}/chat?after_rev={after_rev}", Self::call_path(call_id)),
            None,
        )
        .await
    }

    pub async fn post_chat(&self, call_id: &str, text: &str) -> Result<ChatMessage> {
        #[derive(Deserialize)]
        struct R {
            message: ChatMessage,
        }
        let r: R = self
            .cmd(
                &format!("{}/chat/messages", Self::call_path(call_id)),
                serde_json::json!({ "text": text }),
            )
            .await?;
        Ok(r.message)
    }

    /// Sends a message, optionally with an uploaded file.
    pub async fn post_chat_file(
        &self,
        call_id: &str,
        text: &str,
        file_id: &str,
    ) -> Result<ChatMessage> {
        #[derive(Deserialize)]
        struct R {
            message: ChatMessage,
        }
        let r: R = self
            .cmd(
                &format!("{}/chat/messages", Self::call_path(call_id)),
                serde_json::json!({ "text": text, "file_id": file_id }),
            )
            .await?;
        Ok(r.message)
    }

    pub async fn delete_chat(&self, message_id: i64) -> Result<ChatMessage> {
        #[derive(Deserialize)]
        struct R {
            message: ChatMessage,
        }
        let r: R = self
            .cmd(
                &format!("/v1/chat/messages/{message_id}/delete"),
                Value::Null,
            )
            .await?;
        Ok(r.message)
    }

    /// Uploads a chat file as the raw request body, its name in the query —
    /// as the web's XHR does. The message that carries it is a second step.
    pub async fn upload_chat_file(
        &self,
        call_id: &str,
        name: &str,
        bytes: Vec<u8>,
    ) -> Result<ChatFile> {
        #[derive(Deserialize)]
        struct R {
            file: ChatFile,
        }
        let path = format!("{}/chat/files?name={}", Self::call_path(call_id), enc(name));
        let mut req = self
            .http
            .post(format!("{}{path}", self.origin))
            .header("Content-Type", "application/octet-stream")
            .body(bytes);
        if let Some(token) = self.token() {
            req = req.bearer_auth(token);
        }
        let resp = req.send().await?;
        let status = resp.status();
        let text = resp.text().await?;
        if !status.is_success() {
            return Err(media_error(status.as_u16(), &text, &path));
        }
        Ok(serde_json::from_str::<R>(&text)?.file)
    }

    /// A short-lived link to a chat file; `inline` for showing an image.
    pub async fn file_link(&self, file_id: &str, inline: bool) -> Result<FileLink> {
        let q = if inline { "?inline=1" } else { "" };
        self.req(
            Method::GET,
            &format!("/v1/chat/files/{}/link{q}", enc(file_id)),
            None,
        )
        .await
    }

    // ------------------------------------------------- people and the door

    pub async fn make_cohost(&self, call_id: &str, user_id: &str) -> Result<()> {
        self.cmd_ok(
            &format!("{}/cohosts", Self::call_path(call_id)),
            serde_json::json!({ "user_id": user_id }),
        )
        .await
    }

    /// Lets a guest in from the lobby (`admit`) or turns them away.
    pub async fn admission(&self, admission_id: &str, admit: bool) -> Result<()> {
        let action = if admit { "admit" } else { "deny" };
        self.cmd_ok(
            &format!("/v1/admissions/{}/{action}", enc(admission_id)),
            Value::Null,
        )
        .await
    }

    /// A guest link valid for a day; the URL is `<origin>/guest/<url_token>`.
    pub async fn guest_link(&self, call_id: &str) -> Result<GuestLink> {
        self.cmd(
            &format!("{}/guest-links", Self::call_path(call_id)),
            serde_json::json!({ "ttl_seconds": 86400 }),
        )
        .await
    }

    pub fn guest_url(&self, link: &GuestLink) -> String {
        link.url
            .clone()
            .unwrap_or_else(|| format!("{}/guest/{}", self.origin, link.url_token))
    }

    pub async fn revoke_guest_link(&self, link_id: &str) -> Result<()> {
        self.cmd_ok(
            &format!("/v1/guest-links/{}/revoke", enc(link_id)),
            Value::Null,
        )
        .await
    }

    /// gomon's user directory (synced from Mattermost), for inviting.
    pub async fn users(&self, q: &str) -> Result<Vec<UserRef>> {
        #[derive(Deserialize)]
        struct R {
            #[serde(default)]
            users: Vec<UserRef>,
        }
        let r: R = self
            .req(Method::GET, &format!("/v1/users?q={}", enc(q)), None)
            .await?;
        Ok(r.users)
    }

    pub async fn invite(&self, call_id: &str, user_ids: &[&str]) -> Result<()> {
        self.cmd_ok(
            &format!("{}/invitations", Self::call_path(call_id)),
            serde_json::json!({ "invitees": user_ids }),
        )
        .await
    }

    // ------------------------------------------------------------ recording

    /// `mode`: `video` or `audio`; `summary` only if the options offer it.
    pub async fn start_recording(
        &self,
        call_id: &str,
        retention: &str,
        mode: &str,
        summary: bool,
    ) -> Result<()> {
        self.cmd_ok(
            &format!("{}/recording/start", Self::call_path(call_id)),
            serde_json::json!({ "retention": retention, "mode": mode, "summary": summary }),
        )
        .await
    }

    pub async fn stop_recording(&self, call_id: &str) -> Result<()> {
        self.cmd_ok(
            &format!("{}/recording/stop", Self::call_path(call_id)),
            Value::Null,
        )
        .await
    }

    pub async fn recording(&self, recording_id: &str) -> Result<RecordingInfo> {
        self.req(
            Method::GET,
            &format!("/v1/recordings/{}", enc(recording_id)),
            None,
        )
        .await
    }

    // ------------------------------------------------------------------ sip

    pub async fn sip_dial(&self, call_id: &str, target: &DialTarget) -> Result<()> {
        let body = match target {
            DialTarget::Number(n) => serde_json::json!({ "number": n }),
            DialTarget::Employee(id) => serde_json::json!({ "user_id": id }),
            DialTarget::Partner { id, reference } => {
                serde_json::json!({ "partner_id": id, "partner_ref": reference })
            }
        };
        self.cmd_ok(&format!("{}/sip/dial", Self::call_path(call_id)), body)
            .await
    }

    /// `cancel`, `hangup` or `redial`.
    pub async fn sip_leg(&self, leg_id: &str, action: &str) -> Result<()> {
        self.cmd_ok(
            &format!("/v1/sip/legs/{}/{action}", enc(leg_id)),
            Value::Null,
        )
        .await
    }

    pub async fn sip_directory(&self, q: &str) -> Result<Directory> {
        self.req(
            Method::GET,
            &format!("/v1/sip/directory?q={}", enc(q)),
            None,
        )
        .await
    }

    // ---------------------------------------------------------------- events

    /// The current event cursor.
    pub async fn state(&self) -> Result<i64> {
        #[derive(Deserialize)]
        struct R {
            cursor: i64,
        }
        let r: R = self.req(Method::GET, "/v1/state", None).await?;
        Ok(r.cursor)
    }

    /// One long poll: events after `cursor`, held open up to 20 s.
    pub async fn events(&self, after: i64, device_id: &str) -> Result<EventBatch> {
        self.req(
            Method::GET,
            &format!(
                "/v1/events?after={after}&wait=20&device_id={}",
                enc(device_id)
            ),
            None,
        )
        .await
    }

    /// Runs the event stream until the session is rejected (401), calling
    /// `on_events` once per non-empty batch.
    ///
    /// Events are only a wake-up: the caller re-reads what it shows (the call
    /// snapshot, the chat) rather than applying them, as the web does. That
    /// keeps a missed or reordered event harmless. Abort the task to stop.
    pub async fn watch(&self, device_id: &str, mut on_events: impl FnMut()) {
        let mut cursor: Option<i64> = None;
        loop {
            let step = async {
                let after = match cursor {
                    Some(c) => c,
                    None => self.state().await?,
                };
                cursor = Some(after);
                self.events(after, device_id).await
            };
            match step.await {
                Ok(batch) => {
                    cursor = Some(batch.cursor);
                    if !batch.events.is_empty() {
                        on_events();
                    }
                }
                Err(e) => {
                    match e.status() {
                        // The cursor fell out of the server's window: start
                        // over from a fresh one. The caller re-reads anyway.
                        Some(410) => cursor = None,
                        Some(401) => {
                            tracing::info!("gomon: event stream rejected, stopping");
                            return;
                        }
                        _ => tracing::debug!(error = %e, "gomon: event poll failed"),
                    }
                    tokio::time::sleep(Duration::from_secs(3)).await;
                }
            }
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct EventBatch {
    #[serde(default)]
    pub events: Vec<Value>,
    pub cursor: i64,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn join_url_parses() {
        let t = parse_join_url("https://Gomon.Example.ru/call/abc-123#code=0fA9").unwrap();
        assert_eq!(t.origin, "https://gomon.example.ru");
        assert_eq!(t.call_id, "abc-123");
        assert_eq!(t.code, "0fA9");

        let t = parse_join_url("http://localhost:8080/app/call/x%20y?embed=rn#lang=ru&code=beef")
            .unwrap();
        assert_eq!(t.origin, "http://localhost:8080");
        assert_eq!(t.call_id, "x y");
        assert_eq!(t.code, "beef");
    }

    #[test]
    fn join_url_without_code_or_call_is_rejected() {
        assert!(parse_join_url("https://gomon/call/abc").is_none());
        assert!(parse_join_url("https://gomon/call/abc#code=").is_none());
        assert!(parse_join_url("https://gomon/call/abc#code=xyz").is_none());
        assert!(parse_join_url("https://gomon/meet/abc#code=00").is_none());
        assert!(parse_join_url("https://gomon/call/#code=00").is_none());
        assert!(parse_join_url("not a url").is_none());
    }

    #[test]
    fn errors_carry_the_server_code() {
        let e = media_error(
            409,
            r#"{"error":{"code":"invalid_transition","message":"call is ending"}}"#,
            "/v1/calls/x/join",
        );
        assert_eq!(e.code(), Some("invalid_transition"));
        assert_eq!(e.status(), Some(409));
        assert!(e.to_string().contains("call is ending"));

        // Not the API's envelope (a proxy page): still an error with a code.
        let e = media_error(502, "<html>bad gateway</html>", "/v1/state");
        assert_eq!(e.code(), Some("internal"));
        assert!(e.to_string().contains("/v1/state: HTTP 502"));
    }

    #[test]
    fn snapshot_decodes_with_conf() {
        let call: Call = serde_json::from_str(
            r#"{"call_id":"c","state":"ACTIVE","my_role":"host",
                "connections":[{"connection_id":"k1","kind":"employee","display_name":"Анна","state":"CONNECTED"}],
                "conf":{"hands":[{"connection_ids":["k1"],"display_name":"Анна","kind":"employee","position":1}],
                        "spotlight":[],"my_hand":{"raised":true,"position":1},
                        "can":{"raise_hand":true,"react":true,"mute_all":true}}}"#,
        )
        .unwrap();
        assert!(call.is_live());
        assert_eq!(call.connection("k1").unwrap().display_name, "Анна");
        let conf = call.conf.unwrap();
        assert_eq!(conf.hand_of("k1").unwrap().position, Some(1));
        assert!(conf.can.mute_all && !conf.can.mute_other);
    }

    #[test]
    fn exit_reason_follows_the_snapshot() {
        let call = |state: &str, conn: &str| Call {
            state: state.into(),
            connections: vec![Connection {
                connection_id: "me".into(),
                state: conn.into(),
                ..Default::default()
            }],
            ..Default::default()
        };
        assert_eq!(call("ACTIVE", "CONNECTED").exit_reason("me"), None);
        assert_eq!(call("ACTIVE", "REMOVED").exit_reason("me"), Some("REMOVED"));
        assert_eq!(call("ENDING", "CONNECTED").exit_reason("me"), None);
        assert_eq!(
            call("ENDED", "CONNECTED").exit_reason("me"),
            Some("SESSION_ENDED")
        );
    }

    #[test]
    fn idempotency_keys_differ() {
        assert_ne!(idempotency_key(), idempotency_key());
        assert_eq!(idempotency_key().len(), 32);
    }

    #[test]
    fn snapshot_parity_parts_parse() {
        let call: Call = serde_json::from_str(
            r#"{"call_id":"c","state":"ACTIVE","my_role":"cohost",
                "lobby":[{"admission_id":"a1","display_name":"Гость","state":"WAITING_LOBBY"},
                         {"admission_id":"a2","display_name":"X","state":"ADMITTED"}],
                "recording":{"recording_id":"r","state":"STARTING","started_at":"","by":"Анна"},
                "recording_options":{"default":"90d","allowed":["90d"],"enabled":true},
                "sip":{"dial_in":{"numbers":["+7"],"pin":null},"legs":[
                    {"leg_id":"l","direction":"outbound","state":"RINGING","number":"1",
                     "number_masked":"1","display_name":"","terminal":false}]}}"#,
        )
        .unwrap();
        assert!(call.moderator());
        assert_eq!(call.waiting().count(), 1);
        assert!(call.recording.as_ref().unwrap().starting());
        let sip = call.sip.unwrap();
        assert!(sip.present() && !sip.can_dial);
        assert!(sip.legs[0].in_flight());
        // An older server without these parts still parses.
        let bare: Call = serde_json::from_str(r#"{"call_id":"c","state":"ACTIVE"}"#).unwrap();
        assert!(!bare.moderator() && bare.recording.is_none() && bare.sip.is_none());
    }
}
