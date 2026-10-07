# gomon protocol notes

gomon is our own call service: a LiveKit SFU (server 1.9–1.13), a media API
(comms `services/communication`) and the Mattermost plugin `ru.corp.comms`.
It replaces Mattermost Calls. The client lives in `crates/gomon`.

Sources, in order of authority:

* **matras-mobile `app/products/gomon/`** — the React Native fork already did
  this migration and is the normative reference for everything above the
  media plane: `client/rest.ts` (plugin routes), `constants.ts`, `actions.ts`
  (websocket events), `components/call_post.tsx` (the call card),
  `native/api.ts` (media API, event long-poll, `parseJoinUrl`),
  `native/use_call.ts` (the call engine, which is meeting-web's `InCall`),
  `native/call_core/conf.ts` and `chat.ts`, and `docs/gomon-native-calls.md`.
* **`livekit-protocol` 0.8** (`livekit.rs`, generated from
  `livekit_rtc.proto` / `livekit_models.proto`) for the signal messages.
* livekit-client 2.x behaviour (as the mobile app and the web run it) for the
  order of signal messages, and livekit-server's `types.ProtocolVersion`
  gates.

Why not LiveKit's Rust SDK: it ships a prebuilt libwebrtc, which breaks the
offline flatpak build and the Android build of this app. LiveKit's SFU is
pion-based, so webrtc-rs 0.17 — already in the app for Calls — talks to it
fine; only signalling had to be written.

---

## 1. Topology

```text
client ──HTTPS──► Mattermost /plugins/ru.corp.comms/api/v1   which call, join_url, card post, ringing
       ──HTTPS──► media API = origin of join_url, /v1/…       seat, roles, hands, moderation, chat, events
       ──WSS────► LiveKit <livekit_url>/rtc                   protobuf signalling
       ◄─DTLS/SRTP─► LiveKit SFU                              two peer connections
```

Three services, three credentials: the Mattermost session (plugin), a media
API bearer token (from redeeming the join URL's code), a LiveKit JWT (from
`/join`). Nothing reuses another's.

## 2. Plugin (`plugin.rs`)

Routes under `/plugins/ru.corp.comms/api/v1`, Mattermost bearer auth
(`client/rest.ts`):

| route | answer |
|---|---|
| `POST /calls {channel_id, video}` | `{call_id, reused, join_url}` — `reused`: the channel already had a live call |
| `POST /join/{call_id}` | `{join_url}` — a fresh one-time code each time |
| `GET /channels/{id}/call` | `{call: CallView \| null}` — may be a just-ended call; check the state |
| `POST /invitations/{id}/{ack\|accept\|decline}` | `{state, join_url?}` |
| `POST /channels/{id}/{accept\|decline}` | same; for a push, where only the channel is known |

Detection: plugin id in `GET /api/v4/plugins/webapp` (any user may read it;
`/plugins/statuses` needs an admin). Same as the mobile
`checkIsGomonPluginEnabled`.

Websocket events (`actions.ts` `handleGomonEvents`):
`custom_ru.corp.comms_incoming {invitation_id, call_id, inviter_name,
channel_id, state}`, `_incoming_closed {invitation_id}`, `_call_state` and
`_my_call {call_id, channel_id, state}`. Payloads are plain objects, not the
double-encoded strings of core events.

Live states are `STARTING`, `ACTIVE`, `EMPTY_GRACE`; `ENDING`, `ENDED`,
`FAILED` are not joinable. The call card is post type `custom_comms_call` with
props `call_id`, `state`, `participants` (number; read as `Number(x)||0`),
`participant_names`, `missed` (`"Name:reason, Name2:reason"` — only names are
shown), `recording_url`.

Traps:

* **An `incoming` with `state: DISPATCHING` must be acked**
  (`/invitations/{id}/ack`) or the caller sees "not delivered".
* **Accept from a push can 404/409**: the invitation is already gone. Fall
  back to `channel_call` + `join_call` (mobile `acceptGomonFromPush`).

## 3. Media API (`media.rs`)

The base is the **origin of `join_url`**, not Mattermost. `join_url` is
`https://host/call/<call_id>#code=<hex>`; the code is in the fragment so it
never reaches a log or a `Referer`.

```text
POST /v1/handoff/redeem {code}          → {token, call_id?}   code is single-use
POST /v1/calls/{id}/join {device_id}    → {connection_id, livekit_url, token, expires_at}
GET  /v1/calls/{id}                     → Call snapshot (connections, roles, conf: hands/spotlight/can)
GET  /v1/state                          → {cursor}
GET  /v1/events?after=&wait=20&device_id= → {events, cursor}   long poll
```

Errors are `{"error":{"code","message","details"}}`; callers branch on `code`
(`invalid_transition`, `forbidden`, `not_found`, …), never on the message.

Commands (`join`, `leave`, `end`, `hand`, moderation, chat post) carry an
`idempotency_key`, one per user action. `reactions` does not — the web sends
it as a plain request.

* **`redeem` works once.** A rejoin after a network loss keeps the media
  token and calls `/join` again; re-redeeming the old URL fails. Hence
  `CallSession::join_with`.
* **`call_id` from `redeem` wins over the URL's**: a re-created call is
  redeemed under its new id.
* **The event stream is a wake-up, not a log.** The web and mobile clients
  re-read the snapshot (and chat) on any non-empty batch. A 410 means the
  cursor fell out of the window — take a fresh one from `/v1/state`; a 401
  means stop.
* **Server verdicts come from the snapshot**: our connection in `REMOVED`,
  `SESSION_ENDED` or `AUTH_REVOKED`, or the call not live and not `ENDING`,
  ends the call screen (`applySnapshot`; `Call::exit_reason`).
* **`end` on an ending call answers `invalid_transition`** — that is success
  for "end for all".

Chat: `GET /v1/calls/{id}/chat?after_rev=N` returns messages *changed* after
revision N, deletions included; merge by id. `POST …/chat/messages {text}`
answers `{message}`.

## 4. LiveKit signalling (`signal.rs`, `room.rs`)

`<livekit_url>/rtc?access_token=…&auto_subscribe=1&sdk=rust&version=…&protocol=16`.
`http(s)` is rewritten to `ws(s)`; a path prefix is kept. Every frame is a
binary protobuf `SignalRequest` / `SignalResponse`. Protocol 16 is what
livekit-client 2.x sends; the server-side gates that matter (subscriber
primary, speaker updates, transceiver reuse) are all far below it.

```text
 ← JoinResponse        participant (identity = connection_id), other_participants,
                       ice_servers, subscriber_primary, ping_interval/timeout
 ← Offer (subscriber)  → Answer (echo the offer's id)
 ⇄ Trickle {candidate_init: JSON RTCIceCandidateInit, target}
 → AddTrack {cid,…}   ← TrackPublished {cid, track.sid}
 → Offer (publisher)  ← Answer
 → Mute {sid, muted}   ← Update (ParticipantInfo with track.muted)
 ← SpeakersChanged (deltas)   ← Mute (server-forced)   ← RefreshToken
 → Ping + PingReq      ← Pong / PongResp
 → Leave               ← Leave {reason}
```

Two peer connections: the **publisher** (we offer) and the **subscriber**
(the SFU offers). With `subscriber_primary` (the normal case) the subscriber
is negotiated right after the join and must connect first; the publisher is
negotiated lazily on the first publish, as livekit-client does.

Traps, most of them silent:

* **`AddTrackRequest` must precede the track in SDP, and `cid` must equal the
  track id in our `a=msid`.** The SFU pairs RTP with the request by that id.
  An unannounced track is negotiated happily and its media dropped.
* **Downstream data rides the primary connection.** Server packets
  (`RoomService.SendData`) arrive on data channels *the SFU* opens on the
  subscriber — listen to `on_data_channel` there, not only to the
  `_reliable`/`_lossy` channels we create on the publisher.
* **Remote candidates before the remote description are rejected** by
  webrtc-rs, and the SFU trickles as soon as it has a local description. They
  are queued per connection and flushed after `set_remote_description`.
* **Remote track attribution**: the subscribed track's id is the track sid,
  its stream id packs the participant sid (`PA_…|TR_…`). The
  `ParticipantUpdate` that announced the track always comes before the offer
  that carries it, so the roster resolves both to an identity and a source.
* **Updates can overtake each other**: `ParticipantInfo.version` orders them.
  A track that disappears from a participant's list is an unpublish.
* **No `ssrc-audio-level`, no speaker.** LiveKit's active-speaker detection
  reads the RTP extension; `write_sample` attaches none. Use
  `write_audio_sample` with the measured level.
* **Leaving the `audio/red` codec unregistered** makes the SFU send plain
  Opus from browsers that publish RED.
* **Muting is a signal, not silence**: the SFU stops forwarding a muted
  track. Turning the camera off mutes it (livekit-client does the same);
  stopping a screen share unpublishes it — remove the sender and re-offer;
  there is no unpublish message, the SFU infers it from SDP.
* **Callbacks hold `Weak<Room>`.** Peer connections own their callbacks and
  webrtc-rs does not drop them on `close()`; a strong reference is a cycle
  that leaks the RTC stack per call (mattermost-calls had exactly this bug).
  The integration test asserts the room is freed after `leave`.
* **`Leave` must be written before the socket closes.** The signal writer
  drains its queue when the last sender drops, then closes.

### Losing the transport (`Room::set_rejoin`, `call.rs` `rejoiner`)

A closed signal socket, no pong within the JoinResponse's
`ping_timeout` (+ one interval), a primary peer connection in `Failed`, or a
server `Leave` whose `action` is `RESUME`/`RECONNECT` (old servers:
`can_reconnect`) is a *lost link*, not the end of the call. As the mobile
engine (`use_call.ts` `transportLost`/`rejoin`) does:

1. `Connected(false)` — the reconnecting banner.
2. Every 3 s for up to 90 s: the media API snapshot first (an ended call or
   our connection `REMOVED`/`AUTH_REVOKED` ends the call as `RoomDeleted` /
   `ParticipantRemoved`, never as a network error), then `/join` with the
   same media token and device id (the join code was single-use).
   `invalid_transition`/404 → `RoomDeleted`, `forbidden`/401 →
   `ParticipantRemoved`, anything else → try again.
3. A fresh signal socket and two fresh peer connections (a `Link`) replace
   the old ones inside the same `Room`; the tracks that were published are
   announced again (`AddTrack` with the same cid, the mute state carried in
   `muted`) and added to the new publisher. **The `TrackLocalStaticSample`
   objects are the same**, so the UI's encoders keep writing; a track only
   binds to the new connection when it is added to it.
4. `Connected(true)`. Remote tracks of the old link are ended
   (`TrackEnded`), the new JoinResponse is the roster, and new
   `RemoteTrack`s follow.

After 90 s: `Ended(<the original reason>)`. A server `Leave` with
`DISCONNECT` (`ROOM_DELETED`, `PARTICIPANT_REMOVED`, `DUPLICATE_IDENTITY`, …)
ends at once without a rejoin. Without a rejoin installed (a bare
`Room::connect`) every loss is `Ended`, as before.

Traps:

* **A new seat is a new identity.** `/join` hands out a new
  `connection_id`, and our old participant lingers in the LiveKit room until
  the SFU times it out. `identity()` / `connection_id()` follow the new one;
  old identities are filtered out of the roster so we never show ourselves
  as someone else. (`identity()` stays `&str` by leaking one short string per
  join.)
* **The same identity can be in the roster twice** for a moment — a remote
  participant who rejoined under the same identity, old sid leaving after the
  new one arrived. `ParticipantLeft` is only sent when no sid with that
  identity remains, and a leaving participant's tracks are ended by sid, not
  by identity.
* **Old-link callbacks keep firing** while the old peer connections close.
  Every callback holds `Weak<Room>` + `Weak<Link>` and does nothing unless
  its link is the current one.
* **No LiveKit resume** (`/rtc?reconnect=1&sid=…` + ICE restart): it needs
  `SyncState` and ICE restarts on both connections, for the short blip a full
  rejoin also covers a second later. The cost is a fresh seat each time.

## 5. Server control messages (`conf.rs`)

The media API pushes `{type: reaction|muted|unmute_request, …}` JSON through
LiveKit's server `SendData` on topic **`conf`**. Such a packet has **no sender
identity**; participant tokens have no `canPublishData`. Anything with a
sender or another topic is not a control message (`parseServerData`).
`muted` reports a mute the server already applied; `unmute_request` is only a
request and must not unmute by itself.

## 6. Testing

`cargo test -p gomon` runs the parsers. `tests/livekit.rs` (ignored by
default; run instructions in the file) puts two of our own rooms into a local
`livekit-server --dev` 1.9.12 and checks: Opus RTP from A reaches B on a track
attributed to A's identity; camera and screen share arrive with their
sources; stopping the share ends it at B; A's mute shows in B's
`ParticipantUpdate`; a server `SendData` on `conf` is parsed at B; A's leave
removes it at B; the room is freed. The tone A sends is real Opus with its
measured level, and B must see A in `Speakers`. A second test drops A's
signal socket: A says `Connected(false)`, its rejoin callback fails once and
then hands out a seat with a new identity, A says `Connected(true)`, does not
see its old seat as a participant, and B receives RTP from A's republished
microphone — written by the same task into the same track object.

With a machine on two interfaces in one network, `--dev` can answer ICE from
the wrong address (mobile `docs/gomon-native-calls.md`, phase 4); pin
`rtc.node_ip` and `rtc.interfaces` in a config instead.

Not covered by tests yet: the publisher-primary path, the ping timeout (it
feeds the same rejoin as a closed socket, but a dev server cannot be made to
stop answering pings), an ICE `Failed` on a live call, a server-forced mute,
`RefreshToken`, the 90 s give-up, and the media API side of a rejoin against a
real comms deployment (the verdict mapping is unit-tested).
