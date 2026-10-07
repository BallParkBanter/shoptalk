//! The LiveKit signal connection: a websocket of protobuf frames.
//!
//! Every frame is a binary `SignalRequest` (to the server) or `SignalResponse`
//! (from it) from `livekit_models.proto`/`livekit_rtc.proto`, as typed by the
//! `livekit-protocol` crate. No JSON, no envelope, no sequence numbers.

use futures_util::{SinkExt, StreamExt};
use livekit_protocol::{SignalRequest, SignalResponse};
use prost::Message as _;
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message;

use crate::error::{GomonError, Result};

/// The signalling protocol we speak. 16 is what livekit-client 2.x sends; the
/// server gates behaviour on it (`types.ProtocolVersion` in livekit-server).
/// The parts that matter here are old: subscriber-primary (>2), speaker
/// updates (>2), transceiver reuse (>3) — webrtc-rs handles a reused
/// transceiver in a re-offer like any other.
pub const PROTOCOL_VERSION: u32 = 16;

/// `wss://host[/prefix]/rtc?access_token=…`.
///
/// The media API hands out `livekit_url` as LiveKit's own SDKs expect it, so
/// it may be `https://`; the SDKs rewrite the scheme, and so do we.
pub fn rtc_url(livekit_url: &str, token: &str) -> Result<String> {
    let mut url = url::Url::parse(livekit_url)
        .map_err(|e| GomonError::Protocol(format!("bad livekit url: {e}")))?;
    let scheme = match url.scheme() {
        "https" | "wss" => "wss",
        "http" | "ws" => "ws",
        other => return Err(GomonError::Protocol(format!("livekit url scheme {other}"))),
    };
    url.set_scheme(scheme)
        .map_err(|_| GomonError::Protocol("livekit url scheme".into()))?;
    let path = format!("{}/rtc", url.path().trim_end_matches('/'));
    url.set_path(&path);
    url.query_pairs_mut()
        .clear()
        .append_pair("access_token", token)
        // Subscribe to everything, as the web does; the UI decides what to
        // render.
        .append_pair("auto_subscribe", "1")
        .append_pair("sdk", "rust")
        .append_pair("version", env!("CARGO_PKG_VERSION"))
        .append_pair("protocol", &PROTOCOL_VERSION.to_string());
    Ok(url.into())
}

/// Connects and starts the reader and writer tasks.
///
/// Dropping every clone of the returned sender closes the socket *after* the
/// queued requests are written — so a `LeaveRequest` followed by a drop does
/// reach the server.
pub async fn connect(
    url: &str,
) -> Result<(
    mpsc::UnboundedSender<SignalRequest>,
    mpsc::UnboundedReceiver<SignalResponse>,
)> {
    let (ws, _) = tokio_tungstenite::connect_async_tls_with_config(
        url,
        None,
        false,
        mattermost_api::tls::ws_connector(),
    )
    .await?;
    let (mut sink, mut stream) = ws.split();

    let (req_tx, mut req_rx) = mpsc::unbounded_channel::<SignalRequest>();
    let (resp_tx, resp_rx) = mpsc::unbounded_channel();

    tokio::spawn(async move {
        while let Some(req) = req_rx.recv().await {
            if let Err(e) = sink.send(Message::binary(req.encode_to_vec())).await {
                tracing::debug!(error = %e, "gomon: signal write failed");
                return;
            }
        }
        let _ = sink.close().await;
    });

    tokio::spawn(async move {
        while let Some(frame) = stream.next().await {
            let bytes = match frame {
                Ok(Message::Binary(b)) => b,
                Ok(Message::Close(_)) | Err(_) => break,
                Ok(_) => continue,
            };
            match SignalResponse::decode(bytes.as_ref()) {
                Ok(resp) => {
                    if resp_tx.send(resp).is_err() {
                        break;
                    }
                }
                Err(e) => tracing::warn!(error = %e, "gomon: undecodable signal frame"),
            }
        }
        // Dropping resp_tx is how the session learns the socket is gone.
    });

    Ok((req_tx, resp_rx))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rtc_url_rewrites_scheme_and_keeps_prefix() {
        let u = rtc_url("https://lk.example.ru/livekit/", "a.b.c").unwrap();
        assert!(u.starts_with("wss://lk.example.ru/livekit/rtc?access_token=a.b.c&"));
        assert!(u.contains("auto_subscribe=1"));
        assert!(u.contains("protocol=16"));

        let u = rtc_url("ws://127.0.0.1:7880", "t").unwrap();
        assert!(u.starts_with("ws://127.0.0.1:7880/rtc?access_token=t"));
        assert!(rtc_url("ftp://x", "t").is_err());
    }

    #[test]
    fn requests_round_trip_as_protobuf() {
        use livekit_protocol::{signal_request, MuteTrackRequest};
        let req = SignalRequest {
            message: Some(signal_request::Message::Mute(MuteTrackRequest {
                sid: "TR_1".into(),
                muted: true,
            })),
        };
        let back = SignalRequest::decode(req.encode_to_vec().as_slice()).unwrap();
        assert_eq!(back, req);
    }
}
