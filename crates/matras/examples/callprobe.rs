//! Joins a gomon call as a headless participant and logs what the wire
//! carries — the second party for an end-to-end check of the app.
//!
//! ```sh
//! MM_URL=http://127.0.0.1:8065 MM_USER=lena MM_PASSWORD=x RUST_LOG=debug \
//!   cargo run -p matras --example callprobe -- <channel_id> [seconds] [camera,screen,mute]
//! ```
//!
//! Joins the channel's live call, or starts one. It unmutes (unless `mute`)
//! and sends the default microphone; `camera` and `screen` send a GStreamer
//! test picture (`MATRAS_CAMERA` / `MATRAS_SCREEN` choose another source).
//! Every remote track is read and its RTP counted, so the log says whether
//! media really flows. Credentials: `MM_URL` with `MM_TOKEN`, or with
//! `MM_USER` / `MM_PASSWORD`.
//!
//! The audio and video pipelines are the app's own modules, included verbatim
//! rather than reimplemented — a probe that tests different code tests nothing.

use std::time::Duration;

use gomon::{CallSession, CallUpdate};
use mattermost_api::Client;

#[path = "../src/audio.rs"]
#[allow(dead_code)] // device switching is the app's
mod audio;
#[path = "../src/runtime.rs"]
#[allow(dead_code)] // the example only needs the Tokio handle
mod runtime;
#[path = "../src/video.rs"]
#[allow(dead_code, unused_imports)] // the window half of it needs a GTK main loop
mod video;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "callprobe=debug,gomon=info".into()),
        )
        .init();

    let mut args = std::env::args().skip(1);
    let channel_id = args
        .next()
        .ok_or("usage: callprobe <channel_id> [seconds] [extras]")?;
    let seconds: u64 = args.next().and_then(|s| s.parse().ok()).unwrap_or(30);
    let extras = args.next().unwrap_or_default();

    let server = std::env::var("MM_URL")?;
    let client = Client::new(&server)?;
    let rt = runtime::runtime();
    rt.block_on(async {
        match std::env::var("MM_TOKEN") {
            Ok(token) => client.set_token(token),
            Err(_) => {
                let user = std::env::var("MM_USER")?;
                let password = std::env::var("MM_PASSWORD")?;
                client.login(&user, &password, None).await?;
            }
        }
        Ok::<_, Box<dyn std::error::Error>>(())
    })?;

    let (session, audio, _senders) = rt.block_on(async {
        let live = gomon::plugin::channel_call(&client, &channel_id)
            .await?
            .filter(|c| c.is_live());
        let join_url = match live {
            Some(call) => {
                gomon::plugin::join_call(&client, &call.call_id)
                    .await?
                    .join_url
            }
            None => {
                gomon::plugin::start_call(&client, &channel_id, false)
                    .await?
                    .join_url
            }
        };
        let session = CallSession::join(&client, &join_url, "callprobe").await?;
        tracing::info!(
            call_id = %session.call_id(),
            connection = %session.connection_id(),
            "joined"
        );

        let audio =
            audio::AudioIo::start(session.clone(), None, None).map_err(std::io::Error::other)?;
        if !extras.contains("mute") {
            audio.set_track(session.unmute().await?);
            tracing::info!("unmuted; microphone is live");
        }
        let mut senders = Vec::new();
        if extras.contains("camera") {
            let source = std::env::var("MATRAS_CAMERA")
                .unwrap_or_else(|_| "videotestsrc is-live=true pattern=ball".into());
            let track = session.start_video(640, 480).await?;
            let sender = video::VideoSender::from_source(track.clone(), &source)?;
            sender.answer_keyframe_requests(session.keyframe_requests(&track));
            senders.push(sender);
            tracing::info!("camera is live");
        }
        if extras.contains("screen") {
            let source = std::env::var("MATRAS_SCREEN")
                .unwrap_or_else(|_| "videotestsrc is-live=true pattern=smpte".into());
            let track = session.start_screen_share(1280, 720).await?;
            let sender = video::VideoSender::from_source(track.clone(), &source)?;
            sender.answer_keyframe_requests(session.keyframe_requests(&track));
            senders.push(sender);
            tracing::info!("screen share is live");
        }
        Ok::<_, Box<dyn std::error::Error>>((session, audio, senders))
    })?;

    // Everything below stays on this thread: `AudioIo` owns the cpal streams,
    // which are not `Send`.
    rt.block_on(async {
        let mut updates = session.subscribe();
        // Tracks that arrived before the subscription.
        let mut pending = session
            .remote_tracks()
            .into_iter()
            .map(|t| CallUpdate::RemoteTrack {
                identity: t.identity,
                source: t.source,
                track_sid: t.track_sid,
                track: t.track,
            });
        let deadline = tokio::time::Instant::now() + Duration::from_secs(seconds);
        loop {
            let update = match pending.next() {
                Some(u) => Ok(u),
                None => tokio::select! {
                    _ = tokio::time::sleep_until(deadline) => break,
                    u = updates.recv() => u,
                },
            };
            match update {
                Ok(CallUpdate::RemoteTrack {
                    identity,
                    source,
                    track,
                    ..
                }) => {
                    let kind = source.as_str_name();
                    tracing::info!(%identity, kind, "remote track");
                    if source == gomon::proto::TrackSource::Microphone {
                        audio.play(identity, track);
                    } else {
                        // Count video RTP rather than decode it.
                        tokio::spawn(async move {
                            let mut packets = 0u64;
                            while track.read_rtp().await.is_ok() {
                                packets += 1;
                                if packets % 200 == 0 {
                                    tracing::info!(%identity, kind, packets, "video RTP");
                                }
                            }
                        });
                    }
                }
                Ok(CallUpdate::Speakers(s)) => tracing::debug!(?s, "speakers"),
                Ok(CallUpdate::Snapshot(call)) => tracing::info!(
                    state = %call.state,
                    connections = call.connections.len(),
                    "snapshot"
                ),
                Ok(CallUpdate::Ended(reason)) => {
                    tracing::info!(?reason, "ended");
                    break;
                }
                Ok(other) => tracing::info!(?other, "update"),
                Err(tokio::sync::broadcast::error::RecvError::Lagged(n)) => {
                    tracing::warn!(skipped = n, "lagged");
                }
                Err(_) => break,
            }
        }
    });

    rt.block_on(session.leave())?;
    tracing::info!("left the call");
    Ok(())
}
