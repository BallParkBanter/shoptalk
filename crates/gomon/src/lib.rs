//! A native client for gomon calls: the `ru.corp.comms` Mattermost plugin, the
//! gomon media API and LiveKit — the last on webrtc-rs, without LiveKit's own
//! SDK, whose prebuilt libwebrtc would break the offline flatpak and Android
//! builds.
//!
//! # Shape of the thing
//!
//! ```text
//! this crate ──HTTPS──► Mattermost /plugins/ru.corp.comms/api/v1   plugin: join_url, call cards, ringing
//!            ──HTTPS──► media API (origin of join_url) /v1/…       seat, roles, hands, moderation, chat
//!            ──WSS────► LiveKit /rtc (protobuf)                     signalling
//!            ◄──DTLS/SRTP──► LiveKit SFU (pion)                     media, two peer connections
//! ```
//!
//! The normative reference is matras-mobile's `app/products/gomon/` (itself
//! following comms' meeting-web); `docs/GOMON.md` has the protocol notes and
//! the traps.
//!
//! # Usage
//!
//! ```no_run
//! # async fn run(client: mattermost_api::Client) -> gomon::Result<()> {
//! let started = gomon::plugin::start_call(&client, "channel-id", true).await?;
//! let call = gomon::CallSession::join(&client, &started.join_url, "matras-1234").await?;
//! let mut updates = call.subscribe();
//! let mic = call.unmute().await?;
//! // write Opus into `mic` with gomon::write_audio_sample …
//! call.leave().await?;
//! # Ok(())
//! # }
//! ```

pub mod call;
pub mod conf;
pub mod error;
pub mod media;
pub mod plugin;
pub mod room;
pub mod rtc;
pub mod signal;

pub use call::CallSession;
pub use conf::ServerMsg;
pub use error::{GomonError, Result};
pub use media::MediaApi;
pub use room::{write_audio_sample, CallUpdate, Rejoin, RemoteTrack, Room};

/// The LiveKit protocol types `CallUpdate` speaks in (`ParticipantInfo`,
/// `TrackSource`, `DisconnectReason`, …).
pub use livekit_protocol as proto;

// Re-exported so the UI drives media without depending on `webrtc` itself,
// and cannot drift to another version of it.
pub use webrtc::media::Sample;
pub use webrtc::track::track_local::track_local_static_sample::TrackLocalStaticSample;
pub use webrtc::track::track_remote::TrackRemote;
/// `marshal()` on an RTP packet, for feeding a decoder the bytes as they came.
pub use webrtc::util::Marshal;
