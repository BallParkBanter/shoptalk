//! A LiveKit room on webrtc-rs: signalling, the two peer connections, local
//! tracks and the remote roster.
//!
//! # Shape
//!
//! LiveKit uses **two** peer connections per participant:
//!
//! * the *publisher* — we offer, the SFU answers. Carries our tracks and the
//!   `_reliable` / `_lossy` data channels we create.
//! * the *subscriber* — the SFU offers, we answer. Carries everyone else.
//!
//! `JoinResponse.subscriber_primary` (true unless the token says the
//! participant only publishes) makes the subscriber the connection that has to
//! come up first: the SFU offers it right after the join, with its own data
//! channels in it, and sends us "downstream" data — the server's `conf`
//! packets — over *those*. The publisher is then negotiated lazily, on the
//! first publish, as livekit-client does.
//!
//! # Publishing
//!
//! A track is announced before it exists in SDP: `AddTrackRequest{cid}` →
//! `TrackPublishedResponse{cid, track.sid}` → add it to the publisher → offer.
//! The SFU pairs the incoming RTP track with the request by `cid` == the
//! track id in our `a=msid` line. An offer carrying a track it was not told
//! about is accepted and the media dropped, without an error.
//!
//! # Lifetimes
//!
//! Every webrtc-rs callback holds a `Weak<Room>`: the peer connections own
//! their callbacks, the room owns the peer connections, and webrtc-rs does not
//! clear handlers on `close()` — a strong reference would be a cycle that
//! leaks the whole RTC stack per call (the bug mattermost-calls once had).

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex as StdMutex, Weak};
use std::time::{Duration, Instant};

use livekit_protocol::{
    self as proto, data_packet, leave_request, participant_info, signal_request, signal_response,
    AddTrackRequest, DataPacket, DisconnectReason, JoinResponse, LeaveRequest, MuteTrackRequest,
    ParticipantInfo, SignalRequest, SignalResponse, SignalTarget, TrackInfo, TrackSource,
    TrackType, TrickleRequest,
};
use prost::Message as _;
use tokio::sync::{broadcast, mpsc, oneshot, watch, Mutex};
use webrtc::data_channel::data_channel_init::RTCDataChannelInit;
use webrtc::data_channel::data_channel_message::DataChannelMessage;
use webrtc::data_channel::RTCDataChannel;
use webrtc::ice_transport::ice_candidate::{RTCIceCandidate, RTCIceCandidateInit};
use webrtc::media::Sample;
use webrtc::peer_connection::peer_connection_state::RTCPeerConnectionState;
use webrtc::peer_connection::sdp::session_description::RTCSessionDescription;
use webrtc::peer_connection::RTCPeerConnection;
use webrtc::rtcp::payload_feedbacks::picture_loss_indication::PictureLossIndication;
use webrtc::rtp_transceiver::rtp_codec::RTPCodecType;
use webrtc::rtp_transceiver::rtp_sender::RTCRtpSender;
use webrtc::track::track_local::track_local_static_sample::TrackLocalStaticSample;
use webrtc::track::track_local::TrackLocal;
use webrtc::track::track_remote::TrackRemote;

use crate::conf::{self, ServerMsg};
use crate::error::{GomonError, Result};
use crate::media::Call;
use crate::{rtc, signal};

const JOIN_TIMEOUT: Duration = Duration::from_secs(10);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const PUBLISH_TIMEOUT: Duration = Duration::from_secs(10);
const ANSWER_TIMEOUT: Duration = Duration::from_secs(10);

/// What a UI needs to render a call.
#[derive(Debug, Clone)]
pub enum CallUpdate {
    /// The primary peer connection came up (`true`) or dropped (`false`).
    Connected(bool),
    /// A remote participant joined or changed: name, tracks, track mute.
    /// `identity` is the media API's `connection_id`.
    ParticipantUpdated(Box<ParticipantInfo>),
    ParticipantLeft {
        identity: String,
    },
    /// Everyone speaking right now, by identity — ours included.
    Speakers(Vec<String>),
    /// Remote media, attributed to a participant and a source (microphone,
    /// camera, screen share).
    RemoteTrack {
        identity: String,
        source: TrackSource,
        track_sid: String,
        track: Arc<TrackRemote>,
    },
    /// A remote participant stopped publishing a track.
    TrackEnded {
        identity: String,
        source: TrackSource,
        track_sid: String,
    },
    /// Our microphone state — also when the server muted us.
    MuteChanged {
        muted: bool,
    },
    /// A server control message (`conf` topic).
    Server(ServerMsg),
    /// A fresh media-API snapshot (only from [`crate::CallSession`]).
    Snapshot(Box<Call>),
    Error(String),
    /// The room is gone for us. `ClientInitiated` after our own `leave`;
    /// `SignalClose`, `ConnectionTimeout` and `MediaFailure` are the network.
    Ended(DisconnectReason),
}

/// A remote track that is live right now; see [`Room::remote_tracks`].
#[derive(Clone)]
pub struct RemoteTrack {
    pub identity: String,
    pub source: TrackSource,
    pub track_sid: String,
    pub track: Arc<TrackRemote>,
}

struct LocalTrack {
    track: Arc<TrackLocalStaticSample>,
    sender: Arc<RTCRtpSender>,
    sid: String,
}

#[derive(Clone, Copy)]
enum Slot {
    Mic,
    Camera,
    Screen,
}

/// A joined LiveKit room.
pub struct Room {
    /// `None` once closed; dropping it closes the websocket after whatever is
    /// queued has been written.
    signal: StdMutex<Option<mpsc::UnboundedSender<SignalRequest>>>,
    publisher: Arc<RTCPeerConnection>,
    subscriber: Arc<RTCPeerConnection>,
    subscriber_primary: bool,
    updates: broadcast::Sender<CallUpdate>,
    local: ParticipantInfo,
    /// Remote participants by sid.
    roster: StdMutex<HashMap<String, ParticipantInfo>>,
    speakers: StdMutex<Vec<String>>,
    /// Live remote tracks by sid, for a UI that subscribed after they came.
    remote: StdMutex<HashMap<String, RemoteTrack>>,
    /// `AddTrackRequest`s waiting for their `TrackPublishedResponse`, by cid.
    pending_publish: StdMutex<HashMap<String, oneshot::Sender<TrackInfo>>>,
    answers: Mutex<mpsc::UnboundedReceiver<RTCSessionDescription>>,
    answer_tx: mpsc::UnboundedSender<RTCSessionDescription>,
    /// Serialises publisher offers: one in flight at a time.
    negotiation: Mutex<()>,
    /// Remote candidates that arrived before a remote description existed —
    /// webrtc-rs rejects them outright until then, and the SFU trickles from
    /// the moment it has a local description, which is before we have its.
    pending_ice: [Mutex<Vec<RTCIceCandidateInit>>; 2],
    mic: Mutex<Option<LocalTrack>>,
    camera: Mutex<Option<LocalTrack>>,
    screen: Mutex<Option<LocalTrack>>,
    muted: AtomicBool,
    token: StdMutex<String>,
    last_pong: StdMutex<Instant>,
    connected: watch::Sender<bool>,
    closed: AtomicBool,
    /// Kept so they live as long as the publisher.
    _data_channels: Vec<Arc<RTCDataChannel>>,
}

fn target_index(target: SignalTarget) -> usize {
    match target {
        SignalTarget::Publisher => 0,
        SignalTarget::Subscriber => 1,
    }
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or_default()
}

fn random_hex() -> String {
    let bytes: [u8; 8] = rand::random();
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

impl Room {
    /// Connects with a LiveKit access token and returns once media can flow
    /// (the primary peer connection is connected).
    pub async fn connect(livekit_url: &str, token: &str) -> Result<Arc<Room>> {
        let url = signal::rtc_url(livekit_url, token)?;
        let (signal_tx, mut signal_rx) = signal::connect(&url).await?;

        let join = tokio::time::timeout(JOIN_TIMEOUT, async {
            while let Some(resp) = signal_rx.recv().await {
                if let Some(signal_response::Message::Join(join)) = resp.message {
                    return Ok(join);
                }
                if let Some(signal_response::Message::Leave(leave)) = resp.message {
                    return Err(GomonError::Disconnected(format!(
                        "refused: {:?}",
                        DisconnectReason::try_from(leave.reason).unwrap_or_default()
                    )));
                }
            }
            Err(GomonError::Disconnected("signal closed before join".into()))
        })
        .await
        .map_err(|_| GomonError::Timeout("join response"))??;

        let room = Room::build(join, signal_tx, token).await?;
        tokio::spawn(signal_loop(Arc::downgrade(&room), signal_rx));

        if !room.subscriber_primary {
            room.negotiate_publisher().await?;
        }

        let mut connected = room.connected.subscribe();
        // Reduced to a bool in the same statement: `wait_for` yields a
        // `watch::Ref`, a read guard, and holding it across the `await` below
        // would make the whole join future !Send.
        let up = matches!(
            tokio::time::timeout(CONNECT_TIMEOUT, connected.wait_for(|c| *c)).await,
            Ok(Ok(_))
        );
        if !up {
            room.shutdown(DisconnectReason::JoinFailure).await;
            return Err(GomonError::Timeout("media connection"));
        }
        Ok(room)
    }

    async fn build(
        join: JoinResponse,
        signal_tx: mpsc::UnboundedSender<SignalRequest>,
        token: &str,
    ) -> Result<Arc<Room>> {
        let publisher = rtc::peer_connection(&join.ice_servers).await?;
        let subscriber = rtc::peer_connection(&join.ice_servers).await?;

        // Data channels before anything is negotiated, so the first publisher
        // offer carries them. Participants cannot send data (no
        // canPublishData); they are here because the SFU sends on them when
        // the publisher is primary.
        let reliable = publisher
            .create_data_channel("_reliable", Some(RTCDataChannelInit::default()))
            .await?;
        let lossy = publisher
            .create_data_channel(
                "_lossy",
                Some(RTCDataChannelInit {
                    ordered: Some(false),
                    max_retransmits: Some(0),
                    ..Default::default()
                }),
            )
            .await?;

        let (updates, _) = broadcast::channel(256);
        let (answer_tx, answers) = mpsc::unbounded_channel();
        let roster = join
            .other_participants
            .iter()
            .map(|p| (p.sid.clone(), p.clone()))
            .collect();

        let room = Arc::new(Room {
            signal: StdMutex::new(Some(signal_tx)),
            publisher,
            subscriber,
            subscriber_primary: join.subscriber_primary,
            updates,
            local: join.participant.clone().unwrap_or_default(),
            roster: StdMutex::new(roster),
            speakers: StdMutex::default(),
            remote: StdMutex::default(),
            pending_publish: StdMutex::default(),
            answers: Mutex::new(answers),
            answer_tx,
            negotiation: Mutex::new(()),
            pending_ice: Default::default(),
            mic: Mutex::new(None),
            camera: Mutex::new(None),
            screen: Mutex::new(None),
            muted: AtomicBool::new(true),
            token: StdMutex::new(token.to_string()),
            last_pong: StdMutex::new(Instant::now()),
            connected: watch::channel(false).0,
            closed: AtomicBool::new(false),
            _data_channels: vec![reliable.clone(), lossy.clone()],
        });

        for (pc, target) in [
            (&room.publisher, SignalTarget::Publisher),
            (&room.subscriber, SignalTarget::Subscriber),
        ] {
            let weak = Arc::downgrade(&room);
            pc.on_ice_candidate(Box::new(move |c: Option<RTCIceCandidate>| {
                let weak = weak.clone();
                Box::pin(async move {
                    // `None` is end-of-gathering; LiveKit has no use for it.
                    let (Some(room), Some(c)) = (weak.upgrade(), c) else {
                        return;
                    };
                    let Ok(init) = c.to_json() else { return };
                    let Ok(json) = serde_json::to_string(&init) else {
                        return;
                    };
                    room.send(signal_request::Message::Trickle(TrickleRequest {
                        candidate_init: json,
                        target: target as i32,
                        r#final: false,
                    }));
                })
            }));
        }

        let primary = if room.subscriber_primary {
            &room.subscriber
        } else {
            &room.publisher
        };
        let weak = Arc::downgrade(&room);
        primary.on_peer_connection_state_change(Box::new(move |state| {
            let weak = weak.clone();
            Box::pin(async move {
                let Some(room) = weak.upgrade() else { return };
                tracing::info!(?state, "gomon: primary peer connection");
                let up = state == RTCPeerConnectionState::Connected;
                room.connected.send_replace(up);
                room.emit(CallUpdate::Connected(up));
                if state == RTCPeerConnectionState::Failed {
                    // ponytail: no ICE restart; the caller rejoins, as the
                    // mobile client does once LiveKit gives up.
                    tokio::spawn(async move {
                        room.shutdown(DisconnectReason::MediaFailure).await;
                    });
                }
            })
        }));

        let weak = Arc::downgrade(&room);
        room.subscriber.on_track(Box::new(move |track, _, _| {
            let weak = weak.clone();
            Box::pin(async move {
                if let Some(room) = weak.upgrade() {
                    room.remote_track(track).await;
                }
            })
        }));

        // Downstream data: the SFU's own channels on the subscriber when it is
        // primary, ours on the publisher otherwise. Listen on all of them.
        let weak = Arc::downgrade(&room);
        room.subscriber.on_data_channel(Box::new(move |dc| {
            on_data(&weak, &dc);
            Box::pin(async {})
        }));
        for dc in [&reliable, &lossy] {
            on_data(&Arc::downgrade(&room), dc);
        }

        if join.ping_interval > 0 {
            tokio::spawn(ping_loop(
                Arc::downgrade(&room),
                Duration::from_secs(join.ping_interval as u64),
                Duration::from_secs(join.ping_timeout.max(join.ping_interval) as u64),
            ));
        }
        Ok(room)
    }

    pub fn subscribe(&self) -> broadcast::Receiver<CallUpdate> {
        self.updates.subscribe()
    }

    /// Our identity — for gomon, the media API's `connection_id`.
    pub fn identity(&self) -> &str {
        &self.local.identity
    }

    /// The remote participants right now. Updates after this arrive as
    /// [`CallUpdate::ParticipantUpdated`] / [`CallUpdate::ParticipantLeft`].
    pub fn participants(&self) -> Vec<ParticipantInfo> {
        self.roster.lock().unwrap().values().cloned().collect()
    }

    /// The remote tracks we receive right now. `connect` returns after the
    /// first ones may already have been announced, and a broadcast does not
    /// replay: seed from this right after [`subscribe`](Room::subscribe).
    pub fn remote_tracks(&self) -> Vec<RemoteTrack> {
        self.remote.lock().unwrap().values().cloned().collect()
    }

    pub fn is_muted(&self) -> bool {
        self.muted.load(Ordering::SeqCst)
    }

    /// The latest access token: the SFU refreshes it during a long call.
    pub fn token(&self) -> String {
        self.token.lock().unwrap().clone()
    }

    pub(crate) fn emit(&self, update: CallUpdate) {
        let _ = self.updates.send(update);
    }

    fn send(&self, message: signal_request::Message) {
        if let Some(tx) = self.signal.lock().unwrap().as_ref() {
            let _ = tx.send(SignalRequest {
                message: Some(message),
            });
        }
    }

    fn slot(&self, slot: Slot) -> &Mutex<Option<LocalTrack>> {
        match slot {
            Slot::Mic => &self.mic,
            Slot::Camera => &self.camera,
            Slot::Screen => &self.screen,
        }
    }

    // ------------------------------------------------------------ publishing

    /// Starts sending audio and returns the track to write Opus into, with
    /// [`write_audio_sample`].
    ///
    /// The first call publishes the track; later ones only unmute it. Muting
    /// is signalled, and the SFU stops forwarding a muted track, so the
    /// encoder may keep running.
    pub async fn unmute(&self) -> Result<Arc<TrackLocalStaticSample>> {
        let track = self
            .publish_or_unmute(Slot::Mic, TrackSource::Microphone, 0, 0)
            .await?;
        self.muted.store(false, Ordering::SeqCst);
        self.emit(CallUpdate::MuteChanged { muted: false });
        Ok(track)
    }

    pub async fn mute(&self) -> Result<()> {
        self.set_muted(Slot::Mic, true).await;
        self.muted.store(true, Ordering::SeqCst);
        self.emit(CallUpdate::MuteChanged { muted: true });
        Ok(())
    }

    /// Starts the camera and returns the track to write VP8 into. The size is
    /// what the SFU plans its layers for.
    pub async fn start_video(
        &self,
        width: u32,
        height: u32,
    ) -> Result<Arc<TrackLocalStaticSample>> {
        self.publish_or_unmute(Slot::Camera, TrackSource::Camera, width, height)
            .await
    }

    /// Turns the camera off by muting it, as livekit-client does: others see
    /// the publication muted and show the avatar.
    pub async fn stop_video(&self) -> Result<()> {
        self.set_muted(Slot::Camera, true).await;
        Ok(())
    }

    pub async fn start_screen_share(
        &self,
        width: u32,
        height: u32,
    ) -> Result<Arc<TrackLocalStaticSample>> {
        self.publish_or_unmute(Slot::Screen, TrackSource::ScreenShare, width, height)
            .await
    }

    /// Unpublishes the screen share — livekit-client does that rather than
    /// muting, so a share that ended disappears for everyone. There is no
    /// signal message for it: the SFU unpublishes when the track leaves our
    /// SDP.
    pub async fn stop_screen_share(&self) -> Result<()> {
        let Some(local) = self.screen.lock().await.take() else {
            return Ok(());
        };
        self.publisher.remove_track(&local.sender).await?;
        self.negotiate_publisher().await
    }

    async fn set_muted(&self, slot: Slot, muted: bool) {
        if let Some(local) = self.slot(slot).lock().await.as_ref() {
            self.send(signal_request::Message::Mute(MuteTrackRequest {
                sid: local.sid.clone(),
                muted,
            }));
        }
    }

    async fn publish_or_unmute(
        &self,
        slot: Slot,
        source: TrackSource,
        width: u32,
        height: u32,
    ) -> Result<Arc<TrackLocalStaticSample>> {
        let mut guard = self.slot(slot).lock().await;
        if let Some(local) = guard.as_ref() {
            self.send(signal_request::Message::Mute(MuteTrackRequest {
                sid: local.sid.clone(),
                muted: false,
            }));
            return Ok(local.track.clone());
        }

        let audio = source == TrackSource::Microphone;
        let cid = format!("{}-{}", source.as_str_name().to_lowercase(), random_hex());
        let capability = if audio {
            rtc::opus_capability()
        } else {
            rtc::vp8_capability()
        };
        let track = Arc::new(TrackLocalStaticSample::new(
            capability,
            cid.clone(),
            format!("{}-{}", self.local.identity, random_hex()),
        ));

        let (tx, rx) = oneshot::channel();
        self.pending_publish.lock().unwrap().insert(cid.clone(), tx);
        self.send(signal_request::Message::AddTrack(AddTrackRequest {
            cid: cid.clone(),
            name: source.as_str_name().to_lowercase(),
            r#type: if audio {
                TrackType::Audio
            } else {
                TrackType::Video
            } as i32,
            source: source as i32,
            width,
            height,
            // We send plain Opus; RED is something only browsers add.
            disable_red: true,
            ..Default::default()
        }));
        let info = tokio::time::timeout(PUBLISH_TIMEOUT, rx).await;
        self.pending_publish.lock().unwrap().remove(&cid);
        let info = match info {
            Ok(Ok(info)) => info,
            Ok(Err(_)) => return Err(GomonError::Disconnected("signal closed".into())),
            Err(_) => return Err(GomonError::Timeout("track published")),
        };

        let sender = self
            .publisher
            .add_track(track.clone() as Arc<dyn TrackLocal + Send + Sync>)
            .await?;
        // RTCP must be read or the interceptors stall.
        let drain = sender.clone();
        tokio::spawn(async move {
            let mut buf = vec![0u8; 1500];
            while drain.read(&mut buf).await.is_ok() {}
        });
        *guard = Some(LocalTrack {
            track: track.clone(),
            sender,
            sid: info.sid,
        });
        drop(guard);
        self.negotiate_publisher().await?;
        Ok(track)
    }

    /// Offers on the publisher and waits for the answer.
    async fn negotiate_publisher(&self) -> Result<()> {
        let _guard = self.negotiation.lock().await;
        let mut answers = self.answers.lock().await;
        while answers.try_recv().is_ok() {}

        let offer = self.publisher.create_offer(None).await?;
        self.publisher.set_local_description(offer.clone()).await?;
        self.send(signal_request::Message::Offer(proto::SessionDescription {
            r#type: "offer".into(),
            sdp: offer.sdp,
            ..Default::default()
        }));
        let answer = tokio::time::timeout(ANSWER_TIMEOUT, answers.recv())
            .await
            .map_err(|_| GomonError::Timeout("publisher answer"))?
            .ok_or_else(|| GomonError::Disconnected("signal closed".into()))?;
        self.publisher.set_remote_description(answer).await?;
        self.flush_ice(SignalTarget::Publisher).await;
        Ok(())
    }

    // ---------------------------------------------------------------- remote

    async fn answer_subscriber(&self, offer: proto::SessionDescription) -> Result<()> {
        let desc = RTCSessionDescription::offer(offer.sdp)?;
        self.subscriber.set_remote_description(desc).await?;
        self.flush_ice(SignalTarget::Subscriber).await;
        let answer = self.subscriber.create_answer(None).await?;
        self.subscriber
            .set_local_description(answer.clone())
            .await?;
        self.send(signal_request::Message::Answer(proto::SessionDescription {
            r#type: "answer".into(),
            sdp: answer.sdp,
            // Newer servers match the answer to its offer by id.
            id: offer.id,
            ..Default::default()
        }));
        Ok(())
    }

    fn pc(&self, target: SignalTarget) -> &Arc<RTCPeerConnection> {
        match target {
            SignalTarget::Publisher => &self.publisher,
            SignalTarget::Subscriber => &self.subscriber,
        }
    }

    async fn add_ice(&self, target: SignalTarget, init: RTCIceCandidateInit) {
        // Hold the queue across the check, or a candidate can slip in between
        // the check and a flush and sit in the queue forever.
        let mut pending = self.pending_ice[target_index(target)].lock().await;
        if self.pc(target).remote_description().await.is_none() {
            pending.push(init);
            return;
        }
        drop(pending);
        if let Err(e) = self.pc(target).add_ice_candidate(init).await {
            tracing::debug!(error = %e, "gomon: rejected ice candidate");
        }
    }

    async fn flush_ice(&self, target: SignalTarget) {
        let queued = std::mem::take(&mut *self.pending_ice[target_index(target)].lock().await);
        for init in queued {
            if let Err(e) = self.pc(target).add_ice_candidate(init).await {
                tracing::debug!(error = %e, "gomon: rejected ice candidate");
            }
        }
    }

    /// Attributes a subscribed track. The SFU names it by track sid and packs
    /// the participant sid into the stream id (`PA_xxx|TR_xxx`); the roster,
    /// which always arrives before the offer that carries the track, maps
    /// those to an identity and a source.
    async fn remote_track(&self, track: Arc<TrackRemote>) {
        let track_sid = track.id();
        let participant_sid = track
            .stream_id()
            .split('|')
            .next()
            .unwrap_or_default()
            .to_string();
        let found = {
            let roster = self.roster.lock().unwrap();
            roster
                .get(&participant_sid)
                .or_else(|| {
                    roster
                        .values()
                        .find(|p| p.tracks.iter().any(|t| t.sid == track_sid))
                })
                .map(|p| {
                    let source = p
                        .tracks
                        .iter()
                        .find(|t| t.sid == track_sid)
                        .map(|t| t.source())
                        .unwrap_or_default();
                    (p.identity.clone(), source)
                })
        };
        let Some((identity, mut source)) = found else {
            tracing::warn!(%track_sid, "gomon: track from an unknown participant");
            return;
        };
        if source == TrackSource::Unknown {
            source = if track.kind() == RTPCodecType::Audio {
                TrackSource::Microphone
            } else {
                TrackSource::Camera
            };
        }
        if track.kind() == RTPCodecType::Video {
            // Video subscribed mid-stream is grey until the next keyframe.
            let _ = self
                .subscriber
                .write_rtcp(&[Box::new(PictureLossIndication {
                    sender_ssrc: 0,
                    media_ssrc: track.ssrc(),
                })])
                .await;
        }
        self.remote.lock().unwrap().insert(
            track_sid.clone(),
            RemoteTrack {
                identity: identity.clone(),
                source,
                track_sid: track_sid.clone(),
                track: track.clone(),
            },
        );
        self.emit(CallUpdate::RemoteTrack {
            identity,
            source,
            track_sid,
            track,
        });
    }

    fn participant_update(&self, infos: Vec<ParticipantInfo>) {
        for info in infos {
            if info.sid == self.local.sid {
                continue;
            }
            let previous = {
                let mut roster = self.roster.lock().unwrap();
                if info.state() == participant_info::State::Disconnected {
                    roster.remove(&info.sid)
                } else {
                    // Updates can overtake each other; `version` orders them.
                    if roster
                        .get(&info.sid)
                        .is_some_and(|p| p.version > info.version)
                    {
                        continue;
                    }
                    roster.insert(info.sid.clone(), info.clone())
                }
            };
            if let Some(prev) = &previous {
                for gone in prev
                    .tracks
                    .iter()
                    .filter(|t| !info.tracks.iter().any(|n| n.sid == t.sid))
                {
                    self.remote.lock().unwrap().remove(&gone.sid);
                    self.emit(CallUpdate::TrackEnded {
                        identity: prev.identity.clone(),
                        source: gone.source(),
                        track_sid: gone.sid.clone(),
                    });
                }
            }
            if info.state() == participant_info::State::Disconnected {
                if previous.is_some() {
                    self.remote
                        .lock()
                        .unwrap()
                        .retain(|_, t| t.identity != info.identity);
                    self.emit(CallUpdate::ParticipantLeft {
                        identity: info.identity,
                    });
                }
            } else {
                self.emit(CallUpdate::ParticipantUpdated(Box::new(info)));
            }
        }
    }

    fn speakers_changed(&self, changes: Vec<proto::SpeakerInfo>) {
        let identity_of = |sid: &str| {
            if sid == self.local.sid {
                return Some(self.local.identity.clone());
            }
            self.roster
                .lock()
                .unwrap()
                .get(sid)
                .map(|p| p.identity.clone())
        };
        let snapshot = {
            let mut speakers = self.speakers.lock().unwrap();
            for change in changes {
                let Some(identity) = identity_of(&change.sid) else {
                    continue;
                };
                speakers.retain(|s| *s != identity);
                if change.active {
                    speakers.push(identity);
                }
            }
            speakers.clone()
        };
        self.emit(CallUpdate::Speakers(snapshot));
    }

    async fn server_mute(&self, request: MuteTrackRequest) {
        let is_mic = self
            .mic
            .lock()
            .await
            .as_ref()
            .is_some_and(|l| l.sid == request.sid);
        if is_mic {
            self.muted.store(request.muted, Ordering::SeqCst);
            self.emit(CallUpdate::MuteChanged {
                muted: request.muted,
            });
        }
    }

    async fn handle(&self, resp: SignalResponse) {
        use signal_response::Message as M;
        let Some(message) = resp.message else { return };
        match message {
            M::Offer(offer) => {
                if let Err(e) = self.answer_subscriber(offer).await {
                    tracing::warn!(error = %e, "gomon: could not answer the subscriber offer");
                    self.emit(CallUpdate::Error(e.to_string()));
                }
            }
            M::Answer(answer) => match RTCSessionDescription::answer(answer.sdp) {
                Ok(desc) => {
                    let _ = self.answer_tx.send(desc);
                }
                Err(e) => tracing::warn!(error = %e, "gomon: bad publisher answer"),
            },
            M::Trickle(trickle) => {
                let target = trickle.target();
                match serde_json::from_str::<RTCIceCandidateInit>(&trickle.candidate_init) {
                    Ok(init) if !init.candidate.is_empty() => self.add_ice(target, init).await,
                    Ok(_) => {}
                    Err(e) => tracing::debug!(error = %e, "gomon: bad trickle"),
                }
            }
            M::Update(update) => self.participant_update(update.participants),
            M::TrackPublished(published) => {
                if let (Some(tx), Some(track)) = (
                    self.pending_publish.lock().unwrap().remove(&published.cid),
                    published.track,
                ) {
                    let _ = tx.send(track);
                }
            }
            M::SpeakersChanged(changed) => self.speakers_changed(changed.speakers),
            M::Mute(request) => self.server_mute(request).await,
            M::RefreshToken(token) => *self.token.lock().unwrap() = token,
            M::Pong(_) | M::PongResp(_) => *self.last_pong.lock().unwrap() = Instant::now(),
            M::Leave(leave) => {
                let reason = DisconnectReason::try_from(leave.reason).unwrap_or_default();
                tracing::info!(?reason, "gomon: server asked us to leave");
                self.shutdown(reason).await;
            }
            _ => {}
        }
    }

    fn handle_data(&self, bytes: &[u8]) {
        let Ok(packet) = DataPacket::decode(bytes) else {
            return;
        };
        if let Some(msg) = conf::parse_server_data(&packet) {
            self.emit(CallUpdate::Server(msg));
        } else if !matches!(packet.value, Some(data_packet::Value::User(_))) {
            tracing::trace!("gomon: ignoring a non-user data packet");
        }
    }

    // --------------------------------------------------------------- leaving

    /// Leaves the room. Tell the media API too ([`crate::CallSession::leave`]
    /// does): LiveKit only knows the media connection, not the seat.
    pub async fn leave(&self) -> Result<()> {
        if self.closed.load(Ordering::SeqCst) {
            return Ok(());
        }
        self.send(signal_request::Message::Leave(LeaveRequest {
            can_reconnect: false,
            reason: DisconnectReason::ClientInitiated as i32,
            action: leave_request::Action::Disconnect as i32,
            ..Default::default()
        }));
        self.shutdown(DisconnectReason::ClientInitiated).await;
        Ok(())
    }

    async fn shutdown(&self, reason: DisconnectReason) {
        if self.closed.swap(true, Ordering::SeqCst) {
            return;
        }
        // Closes the socket once the queue (a Leave, say) is written.
        self.signal.lock().unwrap().take();
        self.pending_publish.lock().unwrap().clear();
        self.remote.lock().unwrap().clear();
        let _ = self.publisher.close().await;
        let _ = self.subscriber.close().await;
        self.connected.send_replace(false);
        self.emit(CallUpdate::Ended(reason));
    }
}

impl Drop for Room {
    fn drop(&mut self) {
        if self.closed.load(Ordering::SeqCst) {
            return;
        }
        // Dropped without leave(): the socket closes with the sender, but the
        // peer connections' own tasks would run on.
        let (publisher, subscriber) = (self.publisher.clone(), self.subscriber.clone());
        if let Ok(rt) = tokio::runtime::Handle::try_current() {
            rt.spawn(async move {
                let _ = publisher.close().await;
                let _ = subscriber.close().await;
            });
        }
    }
}

fn on_data(weak: &Weak<Room>, dc: &Arc<RTCDataChannel>) {
    let weak = weak.clone();
    dc.on_message(Box::new(move |msg: DataChannelMessage| {
        if let Some(room) = weak.upgrade() {
            room.handle_data(&msg.data);
        }
        Box::pin(async {})
    }));
}

async fn signal_loop(room: Weak<Room>, mut rx: mpsc::UnboundedReceiver<SignalResponse>) {
    while let Some(resp) = rx.recv().await {
        let Some(room) = room.upgrade() else { return };
        room.handle(resp).await;
    }
    if let Some(room) = room.upgrade() {
        room.shutdown(DisconnectReason::SignalClose).await;
    }
}

/// Pings at the server's interval and gives up after its timeout without a
/// pong. Both the legacy `ping` and `ping_req` are sent, as livekit-client
/// does; servers answer whichever they know.
async fn ping_loop(room: Weak<Room>, interval: Duration, timeout: Duration) {
    let mut tick = tokio::time::interval(interval);
    tick.tick().await;
    loop {
        tick.tick().await;
        let Some(room) = room.upgrade() else { return };
        if room.closed.load(Ordering::SeqCst) {
            return;
        }
        if room.last_pong.lock().unwrap().elapsed() > timeout + interval {
            tracing::warn!("gomon: no pong from the signal server");
            room.shutdown(DisconnectReason::ConnectionTimeout).await;
            return;
        }
        let ts = now_ms();
        room.send(signal_request::Message::Ping(ts));
        room.send(signal_request::Message::PingReq(proto::Ping {
            timestamp: ts,
            rtt: 0,
        }));
    }
}

/// Writes an Opus sample with the RTP audio-level extension attached.
///
/// LiveKit's active-speaker detection reads `ssrc-audio-level`, and
/// `write_sample` attaches no extensions: with it you are heard but never
/// shown speaking. `level_dbov` is the *measured* level of this packet in
/// −dBov (0 loudest, 127 silence, RFC 6464).
pub async fn write_audio_sample(
    track: &TrackLocalStaticSample,
    sample: &Sample,
    level_dbov: u8,
) -> Result<()> {
    use webrtc::rtp::extension::audio_level_extension::AudioLevelExtension;
    use webrtc::rtp::extension::HeaderExtension;

    let level = level_dbov.min(127);
    track
        .write_sample_with_extensions(
            sample,
            &[HeaderExtension::AudioLevel(AudioLevelExtension {
                level,
                voice: level < 127,
            })],
        )
        .await
        .map_err(GomonError::WebRtc)
}
