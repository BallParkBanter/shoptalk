//! Two of our own rooms against a real LiveKit server.
//!
//! Ignored by default: it needs a LiveKit dev server on 127.0.0.1:7880 with the
//! dev keys (`devkey` / `secret`):
//!
//! ```sh
//! podman run --rm -d --name lk -p 7880:7880 -p 7881:7881 -p 7882:7882/udp \
//!     docker.io/livekit/livekit-server:v1.9.12 --dev --bind 0.0.0.0 --node-ip 127.0.0.1
//! cargo test -p gomon --test livekit -- --ignored --nocapture
//! podman stop lk
//! ```
//!
//! `LIVEKIT_URL`, `LIVEKIT_API_KEY` and `LIVEKIT_API_SECRET` override the
//! defaults.

use std::time::Duration;

use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use base64::Engine;
use gomon::proto::{DisconnectReason, TrackSource};
use gomon::{CallUpdate, Room, Sample, ServerMsg};
use hmac::{Hmac, Mac};
use sha2::Sha256;
use tokio::sync::broadcast;

fn env(key: &str, default: &str) -> String {
    std::env::var(key).unwrap_or_else(|_| default.to_string())
}

/// An HS256 LiveKit access token. `grants` is the `video` claim.
fn token(identity: &str, grants: serde_json::Value) -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let claims = serde_json::json!({
        "iss": env("LIVEKIT_API_KEY", "devkey"),
        "sub": identity,
        "name": format!("Name of {identity}"),
        "nbf": now - 10,
        "exp": now + 600,
        "video": grants,
    });
    let b64 = |v: &serde_json::Value| URL_SAFE_NO_PAD.encode(v.to_string());
    let signing_input = format!(
        "{}.{}",
        b64(&serde_json::json!({"alg": "HS256", "typ": "JWT"})),
        b64(&claims)
    );
    let mut mac =
        Hmac::<Sha256>::new_from_slice(env("LIVEKIT_API_SECRET", "secret").as_bytes()).unwrap();
    mac.update(signing_input.as_bytes());
    let sig = URL_SAFE_NO_PAD.encode(mac.finalize().into_bytes());
    format!("{signing_input}.{sig}")
}

fn participant_token(room: &str, identity: &str) -> String {
    // No canPublishData, as gomon issues them.
    token(
        identity,
        serde_json::json!({"room": room, "roomJoin": true, "canPublish": true, "canSubscribe": true, "canPublishData": false}),
    )
}

/// Waits for the first update `pick` accepts.
async fn expect<T>(
    rx: &mut broadcast::Receiver<CallUpdate>,
    what: &str,
    mut pick: impl FnMut(CallUpdate) -> Option<T>,
) -> T {
    let found = tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            match rx.recv().await {
                Ok(update) => {
                    if let Some(t) = pick(update) {
                        return t;
                    }
                }
                Err(broadcast::error::RecvError::Lagged(_)) => continue,
                Err(e) => panic!("updates closed while waiting for {what}: {e}"),
            }
        }
    })
    .await;
    found.unwrap_or_else(|_| panic!("timed out waiting for {what}"))
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a LiveKit dev server, see the module docs"]
async fn two_rooms_exchange_audio_mute_data_and_leave() {
    let url = env("LIVEKIT_URL", "ws://127.0.0.1:7880");
    let room_name = format!("gomon-test-{}", std::process::id());

    let a = Room::connect(&url, &participant_token(&room_name, "conn-a"))
        .await
        .expect("A connects");
    let b = Room::connect(&url, &participant_token(&room_name, "conn-b"))
        .await
        .expect("B connects");
    assert_eq!(a.identity(), "conn-a");
    // B joined second, so A came in its JoinResponse.
    assert!(b.participants().iter().any(|p| p.identity == "conn-a"));
    let mut rx = b.subscribe();

    // A publishes Opus. The payload need not be real Opus: the SFU relays RTP.
    let mic = a.unmute().await.expect("A publishes its microphone");
    let writer = tokio::spawn(async move {
        for i in 0..1500u32 {
            let sample = Sample {
                data: vec![0xf8, 0xff, 0xfe, (i % 256) as u8].into(),
                duration: Duration::from_millis(20),
                ..Default::default()
            };
            if gomon::write_audio_sample(&mic, &sample, if i % 2 == 0 { 30 } else { 90 })
                .await
                .is_err()
            {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    });

    let track = expect(&mut rx, "A's microphone at B", |u| match u {
        CallUpdate::RemoteTrack {
            identity,
            source,
            track,
            ..
        } if identity == "conn-a" => {
            assert_eq!(source, TrackSource::Microphone);
            Some(track)
        }
        _ => None,
    })
    .await;
    // A late subscriber seeds from the snapshot instead of the event.
    assert!(b
        .remote_tracks()
        .iter()
        .any(|t| t.identity == "conn-a" && t.source == TrackSource::Microphone));
    let (packet, _) = tokio::time::timeout(Duration::from_secs(10), track.read_rtp())
        .await
        .expect("RTP within 10 s")
        .expect("an RTP packet");
    assert!(!packet.payload.is_empty());
    println!(
        "B received RTP from A: pt={} ssrc={} {} bytes",
        packet.header.payload_type,
        packet.header.ssrc,
        packet.payload.len()
    );

    // Camera and screen share arrive tagged with their source; stopping the
    // share unpublishes it.
    let camera = a.start_video(640, 480).await.expect("A publishes a camera");
    let screen = a
        .start_screen_share(1280, 720)
        .await
        .expect("A publishes a screen");
    let video_writer = tokio::spawn(async move {
        // A tiny VP8 keyframe header is enough for RTP to flow.
        let frame = vec![0x10, 0x02, 0x00, 0x9d, 0x01, 0x2a, 0x10, 0x00, 0x10, 0x00];
        for _ in 0..1500 {
            for t in [&camera, &screen] {
                let s = Sample {
                    data: frame.clone().into(),
                    duration: Duration::from_millis(33),
                    ..Default::default()
                };
                let _ = t.write_sample(&s).await;
            }
            tokio::time::sleep(Duration::from_millis(33)).await;
        }
    });
    let mut sources = Vec::new();
    while sources.len() < 2 {
        let source = expect(&mut rx, "A's video at B", |u| match u {
            CallUpdate::RemoteTrack {
                identity, source, ..
            } if identity == "conn-a" && source != TrackSource::Microphone => Some(source),
            _ => None,
        })
        .await;
        sources.push(source);
    }
    sources.sort_by_key(|s| *s as i32);
    assert_eq!(sources, [TrackSource::Camera, TrackSource::ScreenShare]);
    println!("B received A's camera and screen share");
    a.stop_screen_share().await.unwrap();
    expect(&mut rx, "A's screen share ended at B", |u| match u {
        CallUpdate::TrackEnded {
            identity, source, ..
        } if identity == "conn-a" => (source == TrackSource::ScreenShare).then_some(()),
        _ => None,
    })
    .await;
    println!("B saw A's screen share end");
    video_writer.abort();

    // Mute travels as MuteTrackRequest and comes back as a ParticipantUpdate.
    a.mute().await.unwrap();
    expect(&mut rx, "A muted at B", |u| match u {
        CallUpdate::ParticipantUpdated(p) if p.identity == "conn-a" => p
            .tracks
            .iter()
            .any(|t| t.source() == TrackSource::Microphone && t.muted)
            .then_some(()),
        _ => None,
    })
    .await;
    println!("B saw A's microphone muted");

    // A server data packet, as the media API sends them (RoomService.SendData,
    // no sender), arrives as a conf message.
    let admin = token(
        "admin",
        serde_json::json!({"room": room_name, "roomAdmin": true}),
    );
    let http_url = url.replacen("ws", "http", 1);
    let resp = reqwest::Client::new()
        .post(format!("{http_url}/twirp/livekit.RoomService/SendData"))
        .bearer_auth(admin)
        .json(&serde_json::json!({
            "room": room_name,
            "data": STANDARD.encode(r#"{"type":"muted","by":"Модератор","all":true}"#),
            "kind": "RELIABLE",
            "topic": "conf",
        }))
        .send()
        .await
        .unwrap();
    assert!(resp.status().is_success(), "SendData: {}", resp.status());
    let msg = expect(&mut rx, "a conf packet at B", |u| match u {
        CallUpdate::Server(m) => Some(m),
        _ => None,
    })
    .await;
    assert_eq!(
        msg,
        ServerMsg::Muted {
            by: "Модератор".into(),
            all: true
        }
    );
    println!("B received the server packet: {msg:?}");

    // A leaves; B sees it go.
    let mut a_rx = a.subscribe();
    a.leave().await.unwrap();
    let reason = expect(&mut a_rx, "A's own Ended", |u| match u {
        CallUpdate::Ended(reason) => Some(reason),
        _ => None,
    })
    .await;
    assert_eq!(reason, DisconnectReason::ClientInitiated);
    expect(&mut rx, "A gone at B", |u| match u {
        CallUpdate::ParticipantLeft { identity } if identity == "conn-a" => Some(()),
        _ => None,
    })
    .await;
    assert!(b.participants().is_empty());
    assert!(b.remote_tracks().is_empty(), "A's tracks outlived A");
    println!("B saw A leave");
    writer.abort();

    // Dropping the room after leave() must not keep it alive: every callback
    // holds a Weak.
    let weak = std::sync::Arc::downgrade(&a);
    drop(a);
    assert!(weak.upgrade().is_none(), "Room leaked a strong reference");

    b.leave().await.unwrap();
}
