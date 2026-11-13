//! The Mattermost side: the `ru.corp.comms` plugin.
//!
//! The plugin owns *which* call a channel has and hands out join URLs; it does
//! not carry media or call state beyond a summary. Everything here mirrors
//! matras-mobile `app/products/gomon/client/rest.ts`, `constants.ts` and
//! `actions.ts`.
//!
//! Routes live under `/plugins/ru.corp.comms/api/v1` — not `/api/v4` — and use
//! the normal Mattermost session, so [`mattermost_api::Client`]'s bearer auth
//! is all they need.

use std::collections::HashMap;

use mattermost_api::ws::{Data, Event};
use mattermost_api::Client;
use serde::Deserialize;
use serde_json::Value;

use crate::error::Result;

pub const PLUGIN_ID: &str = "ru.corp.comms";

/// The call card the plugin posts into the channel.
pub const POST_TYPE: &str = "custom_comms_call";

/// `sub_type` of the plugin's push notifications.
pub const PUSH_SUB_TYPE: &str = "comms_call";

/// States in which a call can still be joined. `ENDING`, `ENDED` and `FAILED`
/// are not. The media API's `Call.state` uses the same names.
pub const LIVE_STATES: [&str; 3] = ["STARTING", "ACTIVE", "EMPTY_GRACE"];

pub fn is_live_state(state: &str) -> bool {
    LIVE_STATES.contains(&state)
}

fn route(client: &Client, path: &str) -> String {
    client.plugin_url(PLUGIN_ID, &format!("/api/v1{path}"))
}

/// Whether the plugin is installed and enabled.
///
/// Read from the webapp manifests, as the mobile client does: the route is
/// open to every user, whereas `/plugins/statuses` needs a system admin.
pub async fn is_enabled(client: &Client) -> Result<bool> {
    #[derive(Deserialize)]
    struct Manifest {
        id: String,
    }
    let url = format!("{}/api/v4/plugins/webapp", client.site_url());
    let manifests: Vec<Manifest> = client.get_url(&url, "plugin manifests").await?;
    Ok(manifests.iter().any(|m| m.id == PLUGIN_ID))
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct StartedCall {
    pub call_id: String,
    /// The channel already had a live call; this is it.
    #[serde(default)]
    pub reused: bool,
    pub join_url: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct JoinUrl {
    pub join_url: String,
}

/// `GomonCallView` in the mobile client: the plugin's summary of a channel's
/// call.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct CallView {
    pub call_id: String,
    #[serde(default)]
    pub channel_id: String,
    #[serde(default)]
    pub state: String,
    #[serde(default)]
    pub card_post_id: Option<String>,
    #[serde(default)]
    pub participants: Option<u32>,
    #[serde(default)]
    pub participant_names: Option<String>,
    #[serde(default)]
    pub participant_ids: Option<String>,
    #[serde(default)]
    pub started_at: Option<i64>,
    /// Whether the current user is in it.
    #[serde(default)]
    pub in_call: Option<bool>,
}

impl CallView {
    pub fn is_live(&self) -> bool {
        is_live_state(&self.state)
    }
}

/// What the invitation routes answer. `join_url` comes only with `accept`.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct InvitationReply {
    #[serde(default)]
    pub state: Option<String>,
    #[serde(default)]
    pub join_url: Option<String>,
}

/// Starts a call in a channel — or returns the live one (`reused`).
pub async fn start_call(client: &Client, channel_id: &str, video: bool) -> Result<StartedCall> {
    let body = serde_json::json!({ "channel_id": channel_id, "video": video });
    Ok(client
        .post_url(&route(client, "/calls"), Some(&body), "gomon start call")
        .await?)
}

/// A fresh join URL for an existing call. Each carries a one-time code, so
/// one is needed per join, including a rejoin.
pub async fn join_call(client: &Client, call_id: &str) -> Result<JoinUrl> {
    Ok(client
        .post_url(
            &route(client, &format!("/join/{call_id}")),
            Option::<&()>::None,
            "gomon join call",
        )
        .await?)
}

/// The channel's call, if any. A non-live one (just ended) can come back too:
/// check [`CallView::is_live`].
pub async fn channel_call(client: &Client, channel_id: &str) -> Result<Option<CallView>> {
    #[derive(Deserialize)]
    struct Reply {
        #[serde(default)]
        call: Option<CallView>,
    }
    let reply: Reply = client
        .get_url(
            &route(client, &format!("/channels/{channel_id}/call")),
            "gomon channel call",
        )
        .await?;
    Ok(reply.call)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InvitationAction {
    /// "It rang here": tells the caller the invitee's device received it.
    Ack,
    Accept,
    Decline,
}

impl InvitationAction {
    fn as_str(self) -> &'static str {
        match self {
            InvitationAction::Ack => "ack",
            InvitationAction::Accept => "accept",
            InvitationAction::Decline => "decline",
        }
    }
}

pub async fn invitation(
    client: &Client,
    invitation_id: &str,
    action: InvitationAction,
) -> Result<InvitationReply> {
    Ok(client
        .post_url(
            &route(
                client,
                &format!("/invitations/{invitation_id}/{}", action.as_str()),
            ),
            Option::<&()>::None,
            "gomon invitation",
        )
        .await?)
}

/// Accept or decline by channel, for when only the channel is known (a push
/// notification). [`InvitationAction::Ack`] has no channel route.
///
/// The rung invitation may already be gone (404/409); the mobile client then
/// falls back to [`channel_call`] + [`join_call`].
pub async fn channel_invitation(
    client: &Client,
    channel_id: &str,
    accept: bool,
) -> Result<InvitationReply> {
    let action = if accept { "accept" } else { "decline" };
    Ok(client
        .post_url(
            &route(client, &format!("/channels/{channel_id}/{action}")),
            Option::<&()>::None,
            "gomon channel invitation",
        )
        .await?)
}

// ------------------------------------------------------------------ websocket

/// A typed `custom_ru.corp.comms_*` websocket event.
#[derive(Debug, Clone, PartialEq)]
pub enum PluginEvent {
    /// Someone is calling us. `state == "DISPATCHING"` means nobody has acked
    /// yet: ack it, or the caller sees "not delivered".
    Incoming {
        invitation_id: String,
        call_id: String,
        inviter_name: String,
        channel_id: String,
        state: String,
    },
    /// The invitation was answered elsewhere, declined, or timed out: stop
    /// ringing. `state` says which — `ACCEPTED`, `DECLINED`, `EXPIRED`,
    /// `CANCELLED` (the caller gave up), `BUSY`, `FAILED`.
    IncomingClosed {
        invitation_id: String,
        state: String,
    },
    /// A channel's call changed state (to everyone in the channel).
    CallState {
        call_id: String,
        channel_id: String,
        state: String,
    },
    /// Our own call changed state (to our other sessions). Same shape.
    MyCall {
        call_id: String,
        channel_id: String,
        state: String,
    },
}

fn s(data: &Data, key: &str) -> String {
    data.get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

/// Parses a plugin event; `None` for anything else.
pub fn parse_event(event: &Event) -> Option<PluginEvent> {
    let Event::Other { event, data, .. } = event else {
        return None;
    };
    let name = event.strip_prefix("custom_ru.corp.comms_")?;
    Some(match name {
        "incoming" => PluginEvent::Incoming {
            invitation_id: s(data, "invitation_id"),
            call_id: s(data, "call_id"),
            inviter_name: s(data, "inviter_name"),
            channel_id: s(data, "channel_id"),
            state: s(data, "state"),
        },
        "incoming_closed" => PluginEvent::IncomingClosed {
            invitation_id: s(data, "invitation_id"),
            state: s(data, "state"),
        },
        "call_state" => PluginEvent::CallState {
            call_id: s(data, "call_id"),
            channel_id: s(data, "channel_id"),
            state: s(data, "state"),
        },
        "my_call" => PluginEvent::MyCall {
            call_id: s(data, "call_id"),
            channel_id: s(data, "channel_id"),
            state: s(data, "state"),
        },
        _ => return None,
    })
}

// ----------------------------------------------------------------- call card

/// The props of a [`POST_TYPE`] post: the call card, kept up to date by the
/// plugin editing the post.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct CallPost {
    pub call_id: String,
    pub state: String,
    pub participants: u32,
    /// Comma-separated display names, as the plugin writes them.
    pub participant_names: String,
    /// Who was invited but never joined, names only.
    pub missed: Vec<String>,
    pub recording_url: Option<String>,
    /// What a phone or a meeting room dials in with; empty when there is none.
    pub pin: String,
}

impl CallPost {
    pub fn from_props(props: &HashMap<String, Value>) -> CallPost {
        let str_prop = |k: &str| match props.get(k) {
            Some(Value::String(s)) => s.clone(),
            Some(Value::Number(n)) => n.to_string(),
            _ => String::new(),
        };
        CallPost {
            call_id: str_prop("call_id"),
            state: str_prop("state"),
            // A number, but the mobile client reads it as `Number(x) || 0`
            // because older plugin builds wrote a string.
            participants: str_prop("participants").parse().unwrap_or(0),
            participant_names: str_prop("participant_names"),
            // "Name:reason, Name2:reason" — only the names are shown.
            missed: str_prop("missed")
                .split(',')
                .filter_map(|m| {
                    let name = m.split(':').next().unwrap_or_default().trim();
                    (!name.is_empty()).then(|| name.to_string())
                })
                .collect(),
            recording_url: match props.get("recording_url") {
                Some(Value::String(s)) if !s.is_empty() => Some(s.clone()),
                _ => None,
            },
            pin: str_prop("pin"),
        }
    }

    pub fn is_live(&self) -> bool {
        is_live_state(&self.state)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mattermost_api::ws::WsFrame;

    fn ev(json: &str) -> Option<PluginEvent> {
        let frame: WsFrame = serde_json::from_str(json).unwrap();
        parse_event(&Event::from_frame(&frame))
    }

    #[test]
    fn incoming_event_is_typed() {
        let e = ev(r#"{"event":"custom_ru.corp.comms_incoming","data":{
            "invitation_id":"inv1","call_id":"c1","inviter_name":"Анна",
            "channel_id":"ch1","state":"DISPATCHING"},"broadcast":{},"seq":3}"#);
        assert_eq!(
            e,
            Some(PluginEvent::Incoming {
                invitation_id: "inv1".into(),
                call_id: "c1".into(),
                inviter_name: "Анна".into(),
                channel_id: "ch1".into(),
                state: "DISPATCHING".into(),
            })
        );
    }

    #[test]
    fn closed_state_and_my_call_are_typed() {
        assert_eq!(
            ev(
                r#"{"event":"custom_ru.corp.comms_incoming_closed","data":{"invitation_id":"inv1","state":"EXPIRED"},"broadcast":{},"seq":1}"#
            ),
            Some(PluginEvent::IncomingClosed {
                invitation_id: "inv1".into(),
                state: "EXPIRED".into()
            })
        );
        assert_eq!(
            ev(
                r#"{"event":"custom_ru.corp.comms_call_state","data":{"call_id":"c","channel_id":"ch","state":"ENDED"},"broadcast":{},"seq":1}"#
            ),
            Some(PluginEvent::CallState {
                call_id: "c".into(),
                channel_id: "ch".into(),
                state: "ENDED".into()
            })
        );
        assert!(matches!(
            ev(
                r#"{"event":"custom_ru.corp.comms_my_call","data":{"call_id":"c","channel_id":"ch","state":"ACTIVE"},"broadcast":{},"seq":1}"#
            ),
            Some(PluginEvent::MyCall { .. })
        ));
    }

    #[test]
    fn other_events_are_ignored() {
        assert!(ev(r#"{"event":"posted","data":{},"broadcast":{},"seq":1}"#).is_none());
        assert!(ev(
            r#"{"event":"custom_com.mattermost.calls_call_state","data":{},"broadcast":{},"seq":1}"#
        )
        .is_none());
        assert!(ev(
            r#"{"event":"custom_ru.corp.comms_future_thing","data":{},"broadcast":{},"seq":1}"#
        )
        .is_none());
    }

    #[test]
    fn live_states() {
        assert!(is_live_state("EMPTY_GRACE"));
        assert!(!is_live_state("ENDING"));
        assert!(!is_live_state(""));
    }

    #[test]
    fn call_post_props_parse() {
        let props: HashMap<String, Value> = serde_json::from_str(
            r#"{"call_id":"c1","state":"ENDED","participants":"3",
                "participant_names":"Анна, Борис","missed":"Вера:no_answer, Гена:declined,",
                "recording_url":"https://gomon/rec/1"}"#,
        )
        .unwrap();
        let p = CallPost::from_props(&props);
        assert_eq!(p.call_id, "c1");
        assert!(!p.is_live());
        assert_eq!(p.participants, 3);
        assert_eq!(p.missed, vec!["Вера", "Гена"]);
        assert_eq!(p.recording_url.as_deref(), Some("https://gomon/rec/1"));

        let live: HashMap<String, Value> = serde_json::from_str(
            r#"{"call_id":"c2","state":"ACTIVE","participants":2,"recording_url":""}"#,
        )
        .unwrap();
        let p = CallPost::from_props(&live);
        assert!(p.is_live());
        assert_eq!(p.participants, 2);
        assert!(p.missed.is_empty());
        assert_eq!(p.recording_url, None);
    }

    #[test]
    fn channel_call_view_tolerates_missing_fields() {
        let v: CallView = serde_json::from_str(r#"{"call_id":"c","state":"STARTING"}"#).unwrap();
        assert!(v.is_live());
        assert_eq!(v.participants, None);
    }
}
