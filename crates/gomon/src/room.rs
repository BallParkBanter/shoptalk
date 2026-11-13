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
//!
//! # Rejoin
//!
//! The signal socket and both peer connections live in a `Link`; a lost
//! transport ([`Room::set_rejoin`]) replaces the link and keeps the room, so
//! subscribers and the UI's `Arc<TrackLocalStaticSample>`s survive it.
//! Callbacks also hold a `Weak<Link>` and ignore a link that is not current.

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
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
use webrtc::data_channel::data_channel_state::RTCDataChannelState;
use webrtc::data_channel::RTCDataChannel;
use webrtc::ice_transport::ice_candidate::{RTCIceCandidate, RTCIceCandidateInit};
use webrtc::media::Sample;
use webrtc::peer_connection::peer_connection_state::RTCPeerConnectionState;
use webrtc::peer_connection::sdp::session_description::RTCSessionDescription;
use webrtc::peer_connection::RTCPeerConnection;
use webrtc::rtcp::payload_feedbacks::full_intra_request::FullIntraRequest;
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
/// How long a lost transport is rejoined before giving up — the mobile
/// engine's `REJOIN_FOR_MS`.
const REJOIN_FOR: Duration = Duration::from_secs(90);
const REJOIN_EVERY: Duration = Duration::from_secs(3);

/// What a UI needs to render a call.
#[derive(Debug, Clone)]
pub enum CallUpdate {
    /// The primary peer connection came up (`true`) or dropped (`false`).
    /// With a rejoin installed ([`Room::set_rejoin`]) `false` means
    /// "reconnecting": the room keeps trying and says `true` once it is back
    /// with our tracks republished, or [`CallUpdate::Ended`] when it gives up.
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
    /// `SignalClose`, `ConnectionTimeout` and `MediaFailure` are the network
    /// (after the rejoin window, if a rejoin is installed); `RoomDeleted`,
    /// `ParticipantRemoved` and `DuplicateIdentity` are server verdicts.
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

/// One attempt of [`Room::set_rejoin`]'s callback.
#[derive(Debug)]
pub enum Rejoin {
    /// A fresh seat: connect again with these.
    Seat { livekit_url: String, token: String },
    /// Not now (the network is still down); try again in a few seconds.
    Retry(String),
    /// The server says the call is over for us: end with this reason.
    End(DisconnectReason),
}

type RejoinFn = Arc<dyn Fn() -> Pin<Box<dyn Future<Output = Rejoin> + Send>> + Send + Sync>;

struct LocalTrack {
    track: Arc<TrackLocalStaticSample>,
    sender: Arc<RTCRtpSender>,
    sid: String,
    muted: bool,
    width: u32,
    height: u32,
}

#[derive(Clone, Copy)]
enum Slot {
    Mic,
    Camera,
    Screen,
}

const SLOTS: [(Slot, TrackSource); 3] = [
    (Slot::Mic, TrackSource::Microphone),
    (Slot::Camera, TrackSource::Camera),
    (Slot::Screen, TrackSource::ScreenShare),
];

/// One connection to the SFU: the signal socket and the two peer
/// connections. A rejoin replaces the whole link; the [`Room`] — its
/// updates, roster and local tracks — stays.
struct Link {
    /// `None` once closed; dropping it closes the websocket after whatever is
    /// queued has been written.
    signal: StdMutex<Option<mpsc::UnboundedSender<SignalRequest>>>,
    publisher: Arc<RTCPeerConnection>,
    subscriber: Arc<RTCPeerConnection>,
    subscriber_primary: bool,
    /// Our participant sid on this link.
    sid: String,
    answers: Mutex<mpsc::UnboundedReceiver<RTCSessionDescription>>,
    answer_tx: mpsc::UnboundedSender<RTCSessionDescription>,
    /// Serialises publisher offers: one in flight at a time.
    negotiation: Mutex<()>,
    /// Remote candidates that arrived before a remote description existed —
    /// webrtc-rs rejects them outright until then, and the SFU trickles from
    /// the moment it has a local description, which is before we have its.
    pending_ice: [Mutex<Vec<RTCIceCandidateInit>>; 2],
    last_pong: StdMutex<Instant>,
    /// Set the first time this link is reported lost, so it is reported once.
    lost: AtomicBool,
    /// Ours on the publisher; kept so they live as long as it.
    data_channels: Vec<Arc<RTCDataChannel>>,
}

impl Link {
    async fn new(
        join: &JoinResponse,
        signal_tx: mpsc::UnboundedSender<SignalRequest>,
    ) -> Result<Link> {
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
        let (answer_tx, answers) = mpsc::unbounded_channel();
        Ok(Link {
            signal: StdMutex::new(Some(signal_tx)),
            publisher,
            subscriber,
            subscriber_primary: join.subscriber_primary,
            sid: join
                .participant
                .as_ref()
                .map(|p| p.sid.clone())
                .unwrap_or_default(),
            answers: Mutex::new(answers),
            answer_tx,
            negotiation: Mutex::new(()),
            pending_ice: Default::default(),
            last_pong: StdMutex::new(Instant::now()),
            lost: AtomicBool::new(false),
            data_channels: vec![reliable, lossy],
        })
    }

    fn send(&self, message: signal_request::Message) {
        if let Some(tx) = self.signal.lock().unwrap().as_ref() {
            let _ = tx.send(SignalRequest {
                message: Some(message),
            });
        }
    }

    fn pc(&self, target: SignalTarget) -> &Arc<RTCPeerConnection> {
        match target {
            SignalTarget::Publisher => &self.publisher,
            SignalTarget::Subscriber => &self.subscriber,
        }
    }

    async fn close(&self) {
        // Closes the socket once the queue (a Leave, say) is written.
        self.signal.lock().unwrap().take();
        let _ = self.publisher.close().await;
        let _ = self.subscriber.close().await;
    }

    /// Offers on the publisher and waits for the answer.
    async fn negotiate(&self) -> Result<()> {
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
}

/// A joined LiveKit room.
pub struct Room {
    link: StdMutex<Arc<Link>>,
    updates: broadcast::Sender<CallUpdate>,
    /// Our identity. Leaked so [`Room::identity`] can hand out a `&str` while
    /// a rejoin may change it: one short string per (re)join.
    identity: StdMutex<&'static str>,
    /// Identities we had before a rejoin. Our old participant lingers in the
    /// room until the SFU times it out; it is not someone else.
    former: StdMutex<Vec<String>>,
    /// Remote participants by sid.
    roster: StdMutex<HashMap<String, ParticipantInfo>>,
    speakers: StdMutex<Vec<String>>,
    /// Live remote tracks by sid, for a UI that subscribed after they came.
    remote: StdMutex<HashMap<String, RemoteTrack>>,
    /// `AddTrackRequest`s waiting for their `TrackPublishedResponse`, by cid.
    pending_publish: StdMutex<HashMap<String, oneshot::Sender<TrackInfo>>>,
    mic: Mutex<Option<LocalTrack>>,
    camera: Mutex<Option<LocalTrack>>,
    screen: Mutex<Option<LocalTrack>>,
    muted: AtomicBool,
    token: StdMutex<String>,
    connected: watch::Sender<bool>,
    closed: AtomicBool,
    rejoin: StdMutex<Option<RejoinFn>>,
    /// A rejoin is under way; link losses meanwhile are its business.
    reconnecting: AtomicBool,
    /// Keyframe requests (PLI/FIR) for our video, by track id.
    keyframes: StdMutex<HashMap<String, Arc<tokio::sync::Notify>>>,
    /// Tones go out one at a time, in the order they were pressed — the
    /// first may wait for the publisher connection.
    dtmf: Mutex<()>,
}

fn target_index(target: SignalTarget) -> usize {
    match target {
        SignalTarget::Publisher => 0,
        SignalTarget::Subscriber => 1,
    }
}

/// RFC 4733 event code of a keypad key (`call_core/sip.ts` `dtmfCode`).
fn dtmf_code(digit: char) -> Option<u32> {
    match digit {
        '0'..='9' => digit.to_digit(10),
        '*' => Some(10),
        '#' => Some(11),
        _ => None,
    }
}

fn dtmf_packet(digit: char) -> Option<DataPacket> {
    Some(DataPacket {
        value: Some(data_packet::Value::SipDtmf(proto::SipDtmf {
            code: dtmf_code(digit)?,
            digit: digit.to_string(),
        })),
        ..Default::default()
    })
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

/// Whether a server `Leave` ends the call, or only this connection: newer
/// servers say so in `action`, older ones in `can_reconnect`.
fn leave_is_final(leave: &LeaveRequest) -> bool {
    leave.action() == leave_request::Action::Disconnect && !leave.can_reconnect
}

/// Opens the signal socket and waits for the `JoinResponse`.
async fn open(
    livekit_url: &str,
    token: &str,
) -> Result<(
    mpsc::UnboundedSender<SignalRequest>,
    mpsc::UnboundedReceiver<SignalResponse>,
    JoinResponse,
)> {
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
    Ok((signal_tx, signal_rx, join))
}

fn leak(s: &str) -> &'static str {
    // ponytail: leaks one identity per (re)join, a few dozen bytes; an
    // owned return type on identity() would avoid it but break the API.
    Box::leak(s.to_owned().into_boxed_str())
}

impl Room {
    /// Connects with a LiveKit access token and returns once media can flow
    /// (the primary peer connection is connected).
    pub async fn connect(livekit_url: &str, token: &str) -> Result<Arc<Room>> {
        let (signal_tx, signal_rx, join) = open(livekit_url, token).await?;
        let link = Arc::new(Link::new(&join, signal_tx).await?);
        let room = Arc::new(Room {
            link: StdMutex::new(link.clone()),
            updates: broadcast::channel(256).0,
            identity: StdMutex::new(leak(&join.participant.clone().unwrap_or_default().identity)),
            former: StdMutex::default(),
            roster: StdMutex::new(
                join.other_participants
                    .iter()
                    .map(|p| (p.sid.clone(), p.clone()))
                    .collect(),
            ),
            speakers: StdMutex::default(),
            remote: StdMutex::default(),
            pending_publish: StdMutex::default(),
            mic: Mutex::new(None),
            camera: Mutex::new(None),
            screen: Mutex::new(None),
            muted: AtomicBool::new(true),
            token: StdMutex::new(token.to_string()),
            connected: watch::channel(false).0,
            closed: AtomicBool::new(false),
            rejoin: StdMutex::new(None),
            reconnecting: AtomicBool::new(false),
            keyframes: StdMutex::default(),
            dtmf: Mutex::new(()),
        });
        room.attach(&link, &join, signal_rx);

        if !link.subscriber_primary {
            link.negotiate().await?;
        }
        if !room.wait_connected().await {
            room.shutdown(DisconnectReason::JoinFailure).await;
            return Err(GomonError::Timeout("media connection"));
        }
        Ok(room)
    }

    async fn wait_connected(&self) -> bool {
        let mut connected = self.connected.subscribe();
        // Reduced to a bool in the same statement: `wait_for` yields a
        // `watch::Ref`, a read guard, and holding it across an `await` would
        // make the join future !Send.
        let up = matches!(
            tokio::time::timeout(CONNECT_TIMEOUT, connected.wait_for(|c| *c)).await,
            Ok(Ok(_))
        );
        up
    }

    /// Wires a link's callbacks and tasks to the room. Every callback holds
    /// weak references and ignores a link that is no longer current.
    fn attach(
        self: &Arc<Self>,
        link: &Arc<Link>,
        join: &JoinResponse,
        signal_rx: mpsc::UnboundedReceiver<SignalResponse>,
    ) {
        for target in [SignalTarget::Publisher, SignalTarget::Subscriber] {
            let weak = Arc::downgrade(link);
            link.pc(target)
                .on_ice_candidate(Box::new(move |c: Option<RTCIceCandidate>| {
                    let weak = weak.clone();
                    Box::pin(async move {
                        // `None` is end-of-gathering; LiveKit has no use for it.
                        let (Some(link), Some(c)) = (weak.upgrade(), c) else {
                            return;
                        };
                        let Ok(init) = c.to_json() else { return };
                        let Ok(json) = serde_json::to_string(&init) else {
                            return;
                        };
                        link.send(signal_request::Message::Trickle(TrickleRequest {
                            candidate_init: json,
                            target: target as i32,
                            r#final: false,
                        }));
                    })
                }));
        }

        let primary = if link.subscriber_primary {
            &link.subscriber
        } else {
            &link.publisher
        };
        let (room_w, link_w) = (Arc::downgrade(self), Arc::downgrade(link));
        primary.on_peer_connection_state_change(Box::new(move |state| {
            let (room_w, link_w) = (room_w.clone(), link_w.clone());
            Box::pin(async move {
                let (Some(room), Some(link)) = (room_w.upgrade(), link_w.upgrade()) else {
                    return;
                };
                if !room.is_current(&link) {
                    return;
                }
                tracing::info!(?state, "gomon: primary peer connection");
                let up = state == RTCPeerConnectionState::Connected;
                room.connected.send_replace(up);
                // A rejoin announces itself, once its tracks are back.
                if !room.reconnecting.load(Ordering::SeqCst) {
                    room.emit(CallUpdate::Connected(up));
                }
                if state == RTCPeerConnectionState::Failed {
                    lost(&room, &link, DisconnectReason::MediaFailure);
                }
            })
        }));

        let (room_w, link_w) = (Arc::downgrade(self), Arc::downgrade(link));
        link.subscriber.on_track(Box::new(move |track, _, _| {
            let (room_w, link_w) = (room_w.clone(), link_w.clone());
            Box::pin(async move {
                if let (Some(room), Some(link)) = (room_w.upgrade(), link_w.upgrade()) {
                    if room.is_current(&link) {
                        room.remote_track(&link, track).await;
                    }
                }
            })
        }));

        // Downstream data: the SFU's own channels on the subscriber when it is
        // primary, ours on the publisher otherwise. Listen on all of them.
        let room_w = Arc::downgrade(self);
        link.subscriber.on_data_channel(Box::new(move |dc| {
            on_data(&room_w, &dc);
            Box::pin(async {})
        }));
        for dc in &link.data_channels {
            on_data(&Arc::downgrade(self), dc);
        }

        tokio::spawn(signal_loop(
            Arc::downgrade(self),
            Arc::downgrade(link),
            signal_rx,
        ));
        if join.ping_interval > 0 {
            tokio::spawn(ping_loop(
                Arc::downgrade(self),
                Arc::downgrade(link),
                Duration::from_secs(join.ping_interval as u64),
                Duration::from_secs(join.ping_timeout.max(join.ping_interval) as u64),
            ));
        }
    }

    fn link(&self) -> Arc<Link> {
        self.link.lock().unwrap().clone()
    }

    fn is_current(&self, link: &Arc<Link>) -> bool {
        Arc::ptr_eq(&self.link.lock().unwrap(), link)
    }

    pub fn subscribe(&self) -> broadcast::Receiver<CallUpdate> {
        self.updates.subscribe()
    }

    /// Our identity — for gomon, the media API's `connection_id`. A rejoin
    /// may change it.
    pub fn identity(&self) -> &str {
        *self.identity.lock().unwrap()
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

    /// Asks the sender of a remote video for a keyframe: the decoder lost
    /// packets, or has not seen a keyframe yet.
    pub async fn request_keyframe(&self, ssrc: u32) {
        send_pli(&self.link(), ssrc).await;
    }

    pub fn is_muted(&self) -> bool {
        self.muted.load(Ordering::SeqCst)
    }

    /// The latest access token: the SFU refreshes it during a long call.
    pub fn token(&self) -> String {
        self.token.lock().unwrap().clone()
    }

    /// Survive a lost transport (signal closed, no pong, ICE failed, a
    /// server `Leave` that allows reconnecting): instead of
    /// [`CallUpdate::Ended`], say `Connected(false)` and ask `rejoin` for a
    /// fresh seat every few seconds for up to 90 s, reconnect with it,
    /// republish our tracks — the same `TrackLocalStaticSample`s, so writers
    /// keep writing — and say `Connected(true)`. [`crate::CallSession`]
    /// installs one that asks the media API.
    pub fn set_rejoin<F, Fut>(&self, rejoin: F)
    where
        F: Fn() -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Rejoin> + Send + 'static,
    {
        *self.rejoin.lock().unwrap() = Some(Arc::new(move || Box::pin(rejoin())));
    }

    /// Test hook: closes the signal websocket as a network drop would,
    /// without a `Leave`.
    #[doc(hidden)]
    pub fn drop_signal(&self) {
        self.link().signal.lock().unwrap().take();
    }

    pub(crate) fn emit(&self, update: CallUpdate) {
        let _ = self.updates.send(update);
    }

    fn send(&self, message: signal_request::Message) {
        self.link().send(message);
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
        let link = self.link();
        // The sender belongs to a dead link while reconnecting; the slot is
        // empty now, so the rejoin will not bring the share back.
        if link.publisher.remove_track(&local.sender).await.is_err() {
            return Ok(());
        }
        link.negotiate().await
    }

    /// Fires when the SFU asks for a keyframe of `track` (one of ours, from
    /// [`Room::start_video`] or [`Room::start_screen_share`]). The encoder
    /// feeding it should then emit one; the same notify serves the track
    /// across rejoins.
    pub fn keyframe_requests(&self, track: &TrackLocalStaticSample) -> Arc<tokio::sync::Notify> {
        self.keyframes
            .lock()
            .unwrap()
            .entry(track.id().to_string())
            .or_default()
            .clone()
    }

    /// Sends a DTMF tone to the room's phone (SIP) participants — a keypad
    /// key, `0`–`9`, `*` or `#`, as livekit-client's `publishDtmf` does.
    pub async fn send_dtmf(&self, digit: char) -> Result<()> {
        let packet = dtmf_packet(digit)
            .ok_or_else(|| GomonError::Protocol(format!("not a DTMF key: {digit}")))?;
        let _turn = self.dtmf.lock().await;
        let link = self.link();
        let reliable = link
            .data_channels
            .first()
            .ok_or_else(|| GomonError::Disconnected("no data channel".into()))?;
        // With the subscriber primary, the publisher connection — and the
        // data channels on it — only comes up once something is published.
        // livekit-client negotiates it on demand; so do we.
        if reliable.ready_state() != RTCDataChannelState::Open {
            link.negotiate().await?;
            let open = tokio::time::timeout(PUBLISH_TIMEOUT, async {
                while reliable.ready_state() != RTCDataChannelState::Open {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
            })
            .await;
            if open.is_err() {
                return Err(GomonError::Timeout("data channel"));
            }
        }
        reliable
            .send(&bytes::Bytes::from(packet.encode_to_vec()))
            .await?;
        Ok(())
    }

    async fn set_muted(&self, slot: Slot, muted: bool) {
        if let Some(local) = self.slot(slot).lock().await.as_mut() {
            local.muted = muted;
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
        if let Some(local) = guard.as_mut() {
            local.muted = false;
            self.send(signal_request::Message::Mute(MuteTrackRequest {
                sid: local.sid.clone(),
                muted: false,
            }));
            return Ok(local.track.clone());
        }

        let link = self.link();
        let cid = format!("{}-{}", source.as_str_name().to_lowercase(), random_hex());
        let capability = if source == TrackSource::Microphone {
            rtc::opus_capability()
        } else {
            rtc::vp8_capability()
        };
        let track = Arc::new(TrackLocalStaticSample::new(
            capability,
            cid,
            format!("{}-{}", self.identity(), random_hex()),
        ));
        let sid = self
            .announce(&link, &track, source, width, height, false)
            .await?
            .sid;
        *guard = Some(LocalTrack {
            track: track.clone(),
            sender: self.add_sender(&link, &track).await?,
            sid,
            muted: false,
            width,
            height,
        });
        drop(guard);
        link.negotiate().await?;
        Ok(track)
    }

    /// `AddTrackRequest` → `TrackPublishedResponse`. The cid is the track's
    /// id, which is what our `a=msid` line carries.
    async fn announce(
        &self,
        link: &Link,
        track: &TrackLocalStaticSample,
        source: TrackSource,
        width: u32,
        height: u32,
        muted: bool,
    ) -> Result<TrackInfo> {
        let cid = track.id().to_string();
        let (tx, rx) = oneshot::channel();
        self.pending_publish.lock().unwrap().insert(cid.clone(), tx);
        link.send(signal_request::Message::AddTrack(AddTrackRequest {
            cid: cid.clone(),
            name: source.as_str_name().to_lowercase(),
            r#type: if source == TrackSource::Microphone {
                TrackType::Audio
            } else {
                TrackType::Video
            } as i32,
            source: source as i32,
            width,
            height,
            muted,
            // We send plain Opus; RED is something only browsers add.
            disable_red: true,
            ..Default::default()
        }));
        let info = tokio::time::timeout(PUBLISH_TIMEOUT, rx).await;
        self.pending_publish.lock().unwrap().remove(&cid);
        match info {
            Ok(Ok(info)) => Ok(info),
            Ok(Err(_)) => Err(GomonError::Disconnected("signal closed".into())),
            Err(_) => Err(GomonError::Timeout("track published")),
        }
    }

    async fn add_sender(
        &self,
        link: &Link,
        track: &Arc<TrackLocalStaticSample>,
    ) -> Result<Arc<RTCRtpSender>> {
        let sender = link
            .publisher
            .add_track(track.clone() as Arc<dyn TrackLocal + Send + Sync>)
            .await?;
        // RTCP must be read or the interceptors stall. Among it are the
        // SFU's keyframe requests: a new subscriber's PLI, forwarded to us,
        // and our encoder answering it is what keeps their tile from staying
        // grey until the next scheduled keyframe.
        let drain = sender.clone();
        let keyframe = self.keyframe_requests(track);
        tokio::spawn(async move {
            while let Ok((packets, _)) = drain.read_rtcp().await {
                if packets.iter().any(|p| {
                    p.as_any().is::<PictureLossIndication>() || p.as_any().is::<FullIntraRequest>()
                }) {
                    keyframe.notify_one();
                }
            }
        });
        Ok(sender)
    }

    // ---------------------------------------------------------------- remote

    /// Attributes a subscribed track. The SFU names it by track sid and packs
    /// the participant sid into the stream id (`PA_xxx|TR_xxx`); the roster,
    /// which always arrives before the offer that carries the track, maps
    /// those to an identity and a source.
    async fn remote_track(&self, link: &Link, track: Arc<TrackRemote>) {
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
            send_pli(link, track.ssrc()).await;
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

    fn is_me(&self, link: &Link, info: &ParticipantInfo) -> bool {
        info.sid == link.sid || self.former.lock().unwrap().contains(&info.identity)
    }

    fn participant_update(&self, link: &Link, infos: Vec<ParticipantInfo>) {
        for info in infos {
            if self.is_me(link, &info) {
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
            let gone = info.state() == participant_info::State::Disconnected;
            if let Some(prev) = &previous {
                for t in prev
                    .tracks
                    .iter()
                    .filter(|t| gone || !info.tracks.iter().any(|n| n.sid == t.sid))
                {
                    self.remote.lock().unwrap().remove(&t.sid);
                    self.emit(CallUpdate::TrackEnded {
                        identity: prev.identity.clone(),
                        source: t.source(),
                        track_sid: t.sid.clone(),
                    });
                }
            }
            // The same identity under a new sid (it rejoined) is still here.
            let still_here = || {
                self.roster
                    .lock()
                    .unwrap()
                    .values()
                    .any(|p| p.identity == info.identity)
            };
            if gone {
                if previous.is_some() && !still_here() {
                    self.emit(CallUpdate::ParticipantLeft {
                        identity: info.identity,
                    });
                }
            } else {
                self.emit(CallUpdate::ParticipantUpdated(Box::new(info)));
            }
        }
    }

    fn speakers_changed(&self, link: &Link, changes: Vec<proto::SpeakerInfo>) {
        let identity_of = |sid: &str| {
            if sid == link.sid {
                return Some(self.identity().to_string());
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
        let mut mic = self.mic.lock().await;
        if let Some(local) = mic.as_mut().filter(|l| l.sid == request.sid) {
            local.muted = request.muted;
            self.muted.store(request.muted, Ordering::SeqCst);
            self.emit(CallUpdate::MuteChanged {
                muted: request.muted,
            });
        }
    }

    async fn handle(self: &Arc<Self>, link: &Arc<Link>, resp: SignalResponse) {
        use signal_response::Message as M;
        let Some(message) = resp.message else { return };
        match message {
            M::Offer(offer) => {
                if let Err(e) = link.answer_subscriber(offer).await {
                    tracing::warn!(error = %e, "gomon: could not answer the subscriber offer");
                    self.emit(CallUpdate::Error(e.to_string()));
                }
            }
            M::Answer(answer) => match RTCSessionDescription::answer(answer.sdp) {
                Ok(desc) => {
                    let _ = link.answer_tx.send(desc);
                }
                Err(e) => tracing::warn!(error = %e, "gomon: bad publisher answer"),
            },
            M::Trickle(trickle) => {
                let target = trickle.target();
                match serde_json::from_str::<RTCIceCandidateInit>(&trickle.candidate_init) {
                    Ok(init) if !init.candidate.is_empty() => link.add_ice(target, init).await,
                    Ok(_) => {}
                    Err(e) => tracing::debug!(error = %e, "gomon: bad trickle"),
                }
            }
            M::Update(update) => self.participant_update(link, update.participants),
            M::TrackPublished(published) => {
                if let (Some(tx), Some(track)) = (
                    self.pending_publish.lock().unwrap().remove(&published.cid),
                    published.track,
                ) {
                    let _ = tx.send(track);
                }
            }
            M::SpeakersChanged(changed) => self.speakers_changed(link, changed.speakers),
            M::Mute(request) => self.server_mute(request).await,
            M::RefreshToken(token) => *self.token.lock().unwrap() = token,
            M::Pong(_) | M::PongResp(_) => *link.last_pong.lock().unwrap() = Instant::now(),
            M::Leave(leave) => {
                let reason = DisconnectReason::try_from(leave.reason).unwrap_or_default();
                tracing::info!(
                    ?reason,
                    action = leave.action,
                    "gomon: server asked us to leave"
                );
                if leave_is_final(&leave) {
                    self.shutdown(reason).await;
                } else {
                    lost(self, link, reason);
                }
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

    // ------------------------------------------------------------- rejoining

    /// Connects a fresh link in place of the dead one and republishes our
    /// tracks on it. The room — its subscribers, local tracks — stays.
    async fn relink(self: &Arc<Self>, livekit_url: &str, token: &str) -> Result<()> {
        let (signal_tx, signal_rx, join) = open(livekit_url, token).await?;
        let link = Arc::new(Link::new(&join, signal_tx).await?);

        // Whatever we saw on the old link is history: its remote tracks are
        // dead objects, and the new JoinResponse is the roster now.
        let identity = join.participant.clone().unwrap_or_default().identity;
        if identity != self.identity() {
            self.former
                .lock()
                .unwrap()
                .push(self.identity().to_string());
            *self.identity.lock().unwrap() = leak(&identity);
        }
        *self.token.lock().unwrap() = token.to_string();
        let old_tracks: Vec<RemoteTrack> = self
            .remote
            .lock()
            .unwrap()
            .drain()
            .map(|(_, t)| t)
            .collect();
        for t in old_tracks {
            self.emit(CallUpdate::TrackEnded {
                identity: t.identity,
                source: t.source,
                track_sid: t.track_sid,
            });
        }
        let old_roster = std::mem::take(&mut *self.roster.lock().unwrap());
        self.speakers.lock().unwrap().clear();
        self.emit(CallUpdate::Speakers(Vec::new()));
        *self.link.lock().unwrap() = link.clone();
        self.attach(&link, &join, signal_rx);
        let fresh: Vec<ParticipantInfo> = join
            .other_participants
            .into_iter()
            .filter(|p| !self.is_me(&link, p))
            .collect();
        for gone in old_roster
            .values()
            .filter(|p| !fresh.iter().any(|n| n.identity == p.identity))
        {
            self.emit(CallUpdate::ParticipantLeft {
                identity: gone.identity.clone(),
            });
        }
        self.participant_update(&link, fresh);

        if self.closed.load(Ordering::SeqCst) {
            link.close().await;
            return Err(GomonError::Disconnected("left while rejoining".into()));
        }

        let mut republished = false;
        for (slot, source) in SLOTS {
            let mut guard = self.slot(slot).lock().await;
            let Some(local) = guard.as_mut() else {
                continue;
            };
            local.sid = self
                .announce(
                    &link,
                    &local.track,
                    source,
                    local.width,
                    local.height,
                    local.muted,
                )
                .await?
                .sid;
            local.sender = self.add_sender(&link, &local.track).await?;
            republished = true;
        }
        if republished || !link.subscriber_primary {
            link.negotiate().await?;
        }
        if !self.wait_connected().await || link.lost.load(Ordering::SeqCst) {
            return Err(GomonError::Timeout("media connection"));
        }
        Ok(())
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
        self.link().close().await;
        self.pending_publish.lock().unwrap().clear();
        self.remote.lock().unwrap().clear();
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
        let link = self.link();
        if let Ok(rt) = tokio::runtime::Handle::try_current() {
            rt.spawn(async move { link.close().await });
        }
    }
}

/// A link died. Without a rejoin that is the end, as before; with one, the
/// room says it is reconnecting and the rejoin loop takes over.
async fn send_pli(link: &Link, ssrc: u32) {
    let _ = link
        .subscriber
        .write_rtcp(&[Box::new(PictureLossIndication {
            sender_ssrc: 0,
            media_ssrc: ssrc,
        })])
        .await;
}

fn lost(room: &Arc<Room>, link: &Arc<Link>, reason: DisconnectReason) {
    if link.lost.swap(true, Ordering::SeqCst)
        || !room.is_current(link)
        || room.closed.load(Ordering::SeqCst)
    {
        return;
    }
    tracing::warn!(?reason, "gomon: transport lost");
    let rejoin = room.rejoin.lock().unwrap().clone();
    let room = room.clone();
    let Some(rejoin) = rejoin else {
        tokio::spawn(async move { room.shutdown(reason).await });
        return;
    };
    if room.reconnecting.swap(true, Ordering::SeqCst) {
        return;
    }
    room.connected.send_replace(false);
    room.emit(CallUpdate::Connected(false));
    tokio::spawn(rejoin_loop(Arc::downgrade(&room), rejoin, reason));
}

/// The mobile engine's `rejoin`: a fresh seat every few seconds while the
/// call is live, for up to [`REJOIN_FOR`]. Only weak between attempts, so a
/// dropped room stops it.
///
/// No LiveKit resume (`/rtc?reconnect=1` + ICE restart): it would need
/// `SyncState` and ICE restarts on both connections for a case — a short
/// blip — that a full rejoin also covers, a second later.
async fn rejoin_loop(room: Weak<Room>, rejoin: RejoinFn, reason: DisconnectReason) {
    let deadline = Instant::now() + REJOIN_FOR;
    loop {
        if let Some(room) = room.upgrade() {
            room.link().close().await;
        }
        let outcome = rejoin().await;
        let Some(room) = room.upgrade() else { return };
        if room.closed.load(Ordering::SeqCst) {
            return;
        }
        let end = match outcome {
            Rejoin::Seat { livekit_url, token } => match room.relink(&livekit_url, &token).await {
                Ok(()) => {
                    room.reconnecting.store(false, Ordering::SeqCst);
                    if !room.link().lost.load(Ordering::SeqCst) {
                        tracing::info!("gomon: rejoined");
                        room.emit(CallUpdate::Connected(true));
                        return;
                    }
                    // Lost again in the gap; whoever saw it first goes on.
                    if room.reconnecting.swap(true, Ordering::SeqCst) {
                        return;
                    }
                    None
                }
                Err(e) => {
                    tracing::info!(error = %e, "gomon: rejoin attempt failed");
                    None
                }
            },
            Rejoin::Retry(why) => {
                tracing::debug!(%why, "gomon: rejoin later");
                None
            }
            Rejoin::End(verdict) => Some(verdict),
        };
        let end = end.or((Instant::now() >= deadline).then_some(reason));
        if let Some(reason) = end {
            room.reconnecting.store(false, Ordering::SeqCst);
            room.shutdown(reason).await;
            return;
        }
        drop(room);
        tokio::time::sleep(REJOIN_EVERY).await;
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

async fn signal_loop(
    room: Weak<Room>,
    link: Weak<Link>,
    mut rx: mpsc::UnboundedReceiver<SignalResponse>,
) {
    while let Some(resp) = rx.recv().await {
        let (Some(room), Some(link)) = (room.upgrade(), link.upgrade()) else {
            return;
        };
        if !room.is_current(&link) {
            return;
        }
        room.handle(&link, resp).await;
    }
    if let (Some(room), Some(link)) = (room.upgrade(), link.upgrade()) {
        lost(&room, &link, DisconnectReason::SignalClose);
    }
}

/// Pings at the server's interval; no pong within its `ping_timeout` is a
/// lost link. Both the legacy `ping` and `ping_req` are sent, as
/// livekit-client does; servers answer whichever they know.
async fn ping_loop(room: Weak<Room>, link: Weak<Link>, interval: Duration, timeout: Duration) {
    let mut tick = tokio::time::interval(interval);
    tick.tick().await;
    loop {
        tick.tick().await;
        let (Some(room), Some(link)) = (room.upgrade(), link.upgrade()) else {
            return;
        };
        if room.closed.load(Ordering::SeqCst) || link.lost.load(Ordering::SeqCst) {
            return;
        }
        if link.last_pong.lock().unwrap().elapsed() > timeout + interval {
            tracing::warn!("gomon: no pong from the signal server");
            lost(&room, &link, DisconnectReason::ConnectionTimeout);
            return;
        }
        let ts = now_ms();
        link.send(signal_request::Message::Ping(ts));
        link.send(signal_request::Message::PingReq(proto::Ping {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dtmf_packets_carry_the_rfc4733_code() {
        let code = |d| match dtmf_packet(d).and_then(|p| p.value) {
            Some(data_packet::Value::SipDtmf(t)) => Some((t.code, t.digit)),
            _ => None,
        };
        assert_eq!(code('5'), Some((5, "5".into())));
        assert_eq!(code('*'), Some((10, "*".into())));
        assert_eq!(code('#'), Some((11, "#".into())));
        assert_eq!(code('x'), None);
    }

    #[test]
    fn only_a_plain_disconnect_leave_is_final() {
        let leave = |action: leave_request::Action, can_reconnect| LeaveRequest {
            action: action as i32,
            can_reconnect,
            ..Default::default()
        };
        assert!(leave_is_final(&leave(
            leave_request::Action::Disconnect,
            false
        )));
        assert!(!leave_is_final(&leave(
            leave_request::Action::Disconnect,
            true
        )));
        assert!(!leave_is_final(&leave(
            leave_request::Action::Reconnect,
            false
        )));
        assert!(!leave_is_final(&leave(
            leave_request::Action::Resume,
            false
        )));
    }
}
