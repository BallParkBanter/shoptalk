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

use std::sync::Arc;
use std::time::Duration;

use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use base64::Engine;
use gomon::proto::{DisconnectReason, TrackSource};
use gomon::{CallUpdate, Rejoin, Room, Sample, ServerMsg, TrackLocalStaticSample};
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

/// Writes 30 s of a 440 Hz tone as real Opus, with its measured level in the
/// audio-level extension.
fn spawn_tone(mic: Arc<TrackLocalStaticSample>) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut enc =
            opus::Encoder::new(48_000, opus::Channels::Mono, opus::Application::Voip).unwrap();
        let mut phase = 0f32;
        for _ in 0..1500 {
            let pcm: Vec<f32> = (0..960)
                .map(|_| {
                    phase += 440.0 * std::f32::consts::TAU / 48_000.0;
                    0.3 * phase.sin()
                })
                .collect();
            let rms = (pcm.iter().map(|x| x * x).sum::<f32>() / pcm.len() as f32).sqrt();
            let dbov = (-20.0 * rms.log10()).clamp(0.0, 127.0) as u8;
            let sample = Sample {
                data: enc.encode_vec_float(&pcm, 1500).unwrap().into(),
                duration: Duration::from_millis(20),
                ..Default::default()
            };
            if gomon::write_audio_sample(&mic, &sample, dbov)
                .await
                .is_err()
            {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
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

    // A publishes a tone with its level: B hears it and sees A speak.
    let mic = a.unmute().await.expect("A publishes its microphone");
    let writer = spawn_tone(mic);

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

    expect(&mut rx, "A speaking at B", |u| match u {
        CallUpdate::Speakers(s) => s.iter().any(|i| i == "conn-a").then_some(()),
        _ => None,
    })
    .await;
    println!("B sees A speaking");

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

/// A loses its signal socket mid-call and rejoins under a new identity, as a
/// gomon rejoin does (a new seat is a new connection_id); its microphone track
/// object stays the same, and B hears it again.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a LiveKit dev server, see the module docs"]
async fn a_lost_signal_rejoins_and_media_flows_again() {
    let url = env("LIVEKIT_URL", "ws://127.0.0.1:7880");
    let room_name = format!("gomon-rejoin-{}", std::process::id());

    let a = Room::connect(&url, &participant_token(&room_name, "seat-1"))
        .await
        .expect("A connects");
    let b = Room::connect(&url, &participant_token(&room_name, "conn-b"))
        .await
        .expect("B connects");
    let mut rx = b.subscribe();
    let mut a_rx = a.subscribe();
    let writer = spawn_tone(a.unmute().await.expect("A publishes"));
    let first = expect(&mut rx, "A's microphone at B", |u| match u {
        CallUpdate::RemoteTrack {
            identity,
            track_sid,
            ..
        } if identity == "seat-1" => Some(track_sid),
        _ => None,
    })
    .await;

    let attempts = Arc::new(std::sync::atomic::AtomicU32::new(0));
    {
        let (url, room_name, attempts) = (url.clone(), room_name.clone(), attempts.clone());
        a.set_rejoin(move || {
            let n = attempts.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let seat = Rejoin::Seat {
                livekit_url: url.clone(),
                token: participant_token(&room_name, "seat-2"),
            };
            async move {
                // The first try finds the network still down.
                if n == 0 {
                    Rejoin::Retry("offline".into())
                } else {
                    seat
                }
            }
        });
    }

    a.drop_signal();
    expect(&mut a_rx, "A reconnecting", |u| match u {
        CallUpdate::Connected(false) => Some(()),
        CallUpdate::Ended(r) => panic!("A ended instead of rejoining: {r:?}"),
        _ => None,
    })
    .await;
    expect(&mut a_rx, "A back", |u| match u {
        CallUpdate::Connected(true) => Some(()),
        CallUpdate::Ended(r) => panic!("A ended instead of rejoining: {r:?}"),
        _ => None,
    })
    .await;
    assert_eq!(a.identity(), "seat-2");
    assert_eq!(attempts.load(std::sync::atomic::Ordering::SeqCst), 2);
    assert!(
        a.participants().iter().all(|p| p.identity != "seat-1"),
        "A sees its own old seat as someone else"
    );
    println!("A rejoined as seat-2");

    let track = expect(
        &mut rx,
        "A's microphone at B after the rejoin",
        |u| match u {
            CallUpdate::RemoteTrack {
                identity,
                track,
                track_sid,
                ..
            } if identity == "seat-2" => {
                assert_ne!(track_sid, first);
                Some(track)
            }
            _ => None,
        },
    )
    .await;
    let (packet, _) = tokio::time::timeout(Duration::from_secs(10), track.read_rtp())
        .await
        .expect("RTP within 10 s of the rejoin")
        .expect("an RTP packet");
    assert!(!packet.payload.is_empty());
    println!("B hears A again from the same local track");

    writer.abort();
    a.leave().await.unwrap();
    let weak = Arc::downgrade(&a);
    drop(a);
    assert!(weak.upgrade().is_none(), "a rejoined Room leaked");
    b.leave().await.unwrap();
}
