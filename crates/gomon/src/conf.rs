//! Server control messages: LiveKit data packets on topic `conf`.
//!
//! The media API pushes reactions and moderation notices into the room with
//! LiveKit's server `SendData`, so they arrive as a `UserPacket` with **no
//! sender identity**. Participants cannot publish data at all (their token has
//! no `canPublishData`); refusing anything with a sender is defence in depth,
//! as `call_core/conf.ts` (`parseServerData`) does.

use livekit_protocol::{data_packet, DataPacket};
use serde::Deserialize;

pub const TOPIC: &str = "conf";

/// The reactions the web offers, key → emoji. The server only relays keys.
pub const REACTIONS: [(&str, &str); 6] = [
    ("thumbs_up", "👍"),
    ("clap", "👏"),
    ("heart", "❤️"),
    ("laugh", "😂"),
    ("wow", "😮"),
    ("party", "🎉"),
];

pub fn emoji_of(key: &str) -> Option<&'static str> {
    REACTIONS.iter().find(|(k, _)| *k == key).map(|(_, e)| *e)
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ServerMsg {
    Reaction {
        reaction: String,
        /// The sender's connection id, i.e. their LiveKit identity.
        connection_id: String,
        #[serde(default)]
        name: String,
        #[serde(default)]
        at: String,
    },
    /// A moderator muted us (`all`: everyone). The server has already muted
    /// the track; this is only for telling the user who did it.
    Muted {
        #[serde(default)]
        by: String,
        #[serde(default)]
        all: bool,
    },
    /// A moderator asks us to unmute. Only a request: it must not unmute by
    /// itself.
    UnmuteRequest {
        #[serde(default)]
        by: String,
        #[serde(default)]
        request_id: String,
    },
}

/// The control message in a data packet, if it is one.
#[allow(deprecated)] // UserPacket.participant_identity: older servers fill only that
pub fn parse_server_data(packet: &DataPacket) -> Option<ServerMsg> {
    let Some(data_packet::Value::User(user)) = &packet.value else {
        return None;
    };
    if !packet.participant_identity.is_empty() || !user.participant_identity.is_empty() {
        return None;
    }
    if user.topic.as_deref() != Some(TOPIC) {
        return None;
    }
    serde_json::from_slice(&user.payload).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use livekit_protocol::UserPacket;

    fn packet(identity: &str, topic: Option<&str>, json: &str) -> DataPacket {
        DataPacket {
            participant_identity: identity.into(),
            value: Some(data_packet::Value::User(UserPacket {
                payload: json.as_bytes().to_vec(),
                topic: topic.map(Into::into),
                ..Default::default()
            })),
            ..Default::default()
        }
    }

    #[test]
    fn server_packets_on_conf_are_parsed() {
        let m = parse_server_data(&packet(
            "",
            Some("conf"),
            r#"{"type":"reaction","reaction":"clap","connection_id":"k1","name":"Анна","at":"t"}"#,
        ));
        assert_eq!(
            m,
            Some(ServerMsg::Reaction {
                reaction: "clap".into(),
                connection_id: "k1".into(),
                name: "Анна".into(),
                at: "t".into(),
            })
        );
        assert_eq!(
            parse_server_data(&packet(
                "",
                Some("conf"),
                r#"{"type":"muted","by":"Борис","all":true}"#
            )),
            Some(ServerMsg::Muted {
                by: "Борис".into(),
                all: true
            })
        );
        assert!(matches!(
            parse_server_data(&packet(
                "",
                Some("conf"),
                r#"{"type":"unmute_request","by":"Б","request_id":"r1"}"#
            )),
            Some(ServerMsg::UnmuteRequest { .. })
        ));
    }

    #[test]
    fn packets_with_a_sender_or_another_topic_are_refused() {
        let json = r#"{"type":"muted","by":"x"}"#;
        assert!(parse_server_data(&packet("someone", Some("conf"), json)).is_none());
        assert!(parse_server_data(&packet("", Some("chat"), json)).is_none());
        assert!(parse_server_data(&packet("", None, json)).is_none());
        assert!(parse_server_data(&packet("", Some("conf"), r#"{"type":"future"}"#)).is_none());
        assert!(parse_server_data(&packet("", Some("conf"), "not json")).is_none());
    }

    #[test]
    fn emoji_lookup() {
        assert_eq!(emoji_of("party"), Some("🎉"));
        assert_eq!(emoji_of("nope"), None);
    }
}
