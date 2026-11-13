//! Calls over gomon: the `ru.corp.comms` plugin for which call a channel has
//! and who is being rung, the gomon media API and LiveKit for the call itself.
//!
//! The normative reference is matras-mobile `app/products/gomon/`
//! (`actions.ts`, `native/use_call.ts`): one call at a time, an incoming
//! invitation is acked when it arrives DISPATCHING, and a dropped network
//! rejoins with the already-redeemed media session.

use std::cell::Cell;
use std::rc::Rc;
use std::sync::{Arc, OnceLock};

use adw::prelude::*;
use gomon::plugin::{CallView, InvitationAction, PluginEvent};
use gomon::proto::{DisconnectReason, ParticipantInfo, TrackSource};
use gomon::{CallSession, CallUpdate, ServerMsg};
use gtk::glib;

use super::gomon_panels::human_error;
use super::gomon_stage::{StageAction, StageView, Tile};
use super::{call_dock::HostAction, Ui};
use crate::audio::AudioIo;
use crate::runtime;
use crate::state::ActiveCall;
use crate::video;

/// How long an unanswered incoming call keeps ringing here if the server
/// never says it is over.
const RING_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(45);

/// The incoming-call dialog on screen.
pub(super) struct Incoming {
    invitation_id: String,
    channel_id: String,
    dialog: adw::AlertDialog,
    inviter: String,
    /// The ringtone, until the invitation is answered or gone.
    _ring: Option<crate::sounds::Looping>,
}

thread_local! {
    /// A join is in flight; a second tap must not open a second session.
    static JOINING: Cell<bool> = const { Cell::new(false) };
    /// The chosen devices, `None` for the system's default.
    static DEVICES: std::cell::RefCell<Devices> = std::cell::RefCell::default();
    /// The "more" menu's device section, refilled when the stage opens.
    static DEVICE_MENU: std::cell::RefCell<Option<gtk::gio::Menu>> = const { std::cell::RefCell::new(None) };
    /// What `MATRAS_AUTOCALL` turns on once the first call is joined.
    static AUTO: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
}

#[derive(Default)]
struct Devices {
    mic: Option<String>,
    speakers: Option<String>,
    /// A GStreamer source, as `video::cameras` gives it.
    camera: Option<String>,
}

/// Identifies this app run to the media API, which tells a rejoin from a
/// second device by it (mobile: `matras-<random>`).
fn device_id() -> &'static str {
    static ID: OnceLock<String> = OnceLock::new();
    ID.get_or_init(|| format!("matras-{:08x}", glib::random_int()))
}

fn video_key(identity: &str, screen: bool) -> String {
    format!("{identity}:{}", if screen { "screen" } else { "camera" })
}

/// Whether a participant is sending a source right now (published, unmuted).
/// The picture LiveKit metadata names, as the web client reads it
/// (`avatarOf`): a media-API path, made absolute.
fn metadata_avatar(metadata: &str, origin: &str) -> Option<String> {
    let meta: serde_json::Value = serde_json::from_str(metadata).ok()?;
    let path = meta.get("avatar_url")?.as_str()?;
    path.starts_with("/v1/avatars/")
        .then(|| format!("{}{path}", origin.trim_end_matches('/')))
}

fn sending(info: &ParticipantInfo, source: TrackSource) -> bool {
    info.tracks.iter().any(|t| t.source() == source && !t.muted)
}

impl Ui {
    // ------------------------------------------------------------- joining

    /// The header button: leave the call we are in here, else join this
    /// channel's call or start one.
    pub(super) fn toggle_call(self: &Rc<Self>) {
        let (here, current) = {
            let st = self.state.borrow();
            let here = st
                .call
                .as_ref()
                .is_some_and(|c| Some(&c.channel_id) == st.current_channel.as_ref());
            (here, st.current_channel.clone())
        };
        if here {
            self.hang_up();
            return;
        }
        let Some(channel_id) = current else { return };
        let call_id = self
            .state
            .borrow()
            .call_ids
            .get(&channel_id)
            .cloned()
            .unwrap_or_default();
        self.join_call(channel_id, call_id);
    }

    /// Joins `call_id` in `channel_id`, or starts a call there when it is
    /// empty. One call at a time: while in one, this brings it back instead.
    pub(super) fn join_call(self: &Rc<Self>, channel_id: String, call_id: String) {
        let (active, gomon, client) = {
            let st = self.state.borrow();
            (
                st.call.as_ref().map(|c| c.channel_id.clone()),
                st.gomon,
                st.client.clone(),
            )
        };
        if let Some(active) = active {
            if active != channel_id {
                self.toast("Вы уже в звонке.");
            }
            self.select_channel(active);
            return;
        }
        if !gomon {
            self.toast("Звонки на этом сервере не включены.");
            return;
        }
        if JOINING.replace(true) {
            return;
        }
        tracing::info!(%channel_id, %call_id, "joining a gomon call");
        let ui = self.clone();
        let channel = channel_id.clone();
        runtime::spawn(
            async move {
                let join_url = if call_id.is_empty() {
                    gomon::plugin::start_call(&client, &channel, false)
                        .await?
                        .join_url
                } else {
                    gomon::plugin::join_call(&client, &call_id).await?.join_url
                };
                CallSession::join(&client, &join_url, device_id()).await
            },
            move |result| {
                JOINING.set(false);
                match result {
                    Ok(session) => ui.call_joined(session, channel_id, false),
                    Err(e) => {
                        tracing::warn!(error = %e, "could not join the call");
                        ui.toast(&format!(
                            "Не удалось подключиться к звонку: {}",
                            human_error(&e)
                        ));
                    }
                }
            },
        );
    }

    /// Starts audio for a freshly joined call and subscribes to its updates.
    fn call_joined(self: &Rc<Self>, session: Arc<CallSession>, channel_id: String, camera: bool) {
        // A late safety net if the up-front init at window map never ran:
        // ndk_context must be set before cpal touches it, and the mic must be
        // granted before the capture stream opens.
        #[cfg(target_os = "android")]
        if let Some(surface) = self.window.surface() {
            super::android_context::ensure(&surface);
            super::android_permissions::ensure_record_audio(&surface);
        }
        let audio = DEVICES.with_borrow(|d| {
            AudioIo::start(session.clone(), d.mic.as_deref(), d.speakers.as_deref())
        });
        let audio = match audio {
            Ok(audio) => audio,
            Err(e) => {
                tracing::warn!(error = %e, "audio failed to start; leaving the call");
                self.toast(&format!("Нет звука для звонка: {e}"));
                runtime::spawn(async move { session.leave().await }, |_| {});
                return;
            }
        };
        // A rejoin replaces the call; its pictures belong to the old room.
        self.close_videos();
        {
            let mut st = self.state.borrow_mut();
            st.call_ids
                .insert(channel_id.clone(), session.call_id().to_string());
            st.call = Some(ActiveCall {
                channel_id,
                audio,
                screen: None,
                camera: None,
                // We join muted, as the other clients do.
                muted: session.is_muted(),
                people: Vec::new(),
                speaking: Vec::new(),
                hands: Vec::new(),
                can: Default::default(),
                host: false,
                reconnecting: false,
                remote_video: Default::default(),
                playing: Default::default(),
                session: session.clone(),
            });
        }

        let updates = session.subscribe();
        runtime::spawn_stream(
            move |tx| async move {
                let mut rx = updates;
                loop {
                    match rx.recv().await {
                        Ok(update) => {
                            if tx.send(update).await.is_err() {
                                break;
                            }
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                        Err(_) => break,
                    }
                }
            },
            {
                let ui = self.clone();
                let session = session.clone();
                move |update| ui.apply_call_update(&session, update)
            },
        );

        // What happened before that subscription existed.
        for info in session.participants() {
            self.apply_call_update(&session, CallUpdate::ParticipantUpdated(Box::new(info)));
        }
        for t in session.remote_tracks() {
            self.apply_call_update(
                &session,
                CallUpdate::RemoteTrack {
                    identity: t.identity,
                    source: t.source,
                    track_sid: t.track_sid,
                    track: t.track,
                },
            );
        }
        if let Some(snapshot) = session.snapshot() {
            self.apply_call_update(&session, CallUpdate::Snapshot(Box::new(snapshot)));
        }
        self.gomon_started();
        self.refresh_call_ui();
        if camera {
            self.toggle_camera();
        }
        if let Some(flags) = AUTO.take() {
            if flags.contains("mic") {
                self.toggle_mute();
            }
            if flags.contains("camera") && !camera {
                self.toggle_camera();
            }
            if flags.contains("screen") {
                self.toggle_screen();
            }
            if flags.contains("hand") {
                self.toggle_hand();
            }
            if flags.contains("stage") {
                self.set_stage_open(true);
            }
            if flags.contains("menu") {
                self.stage.popup_menu();
            }
        }
    }

    /// Gives the seat back when the app quits mid-call, or everyone else
    /// sees a ghost until the server times it out. Bounded: quitting must not
    /// hang on a dead network.
    pub(super) fn leave_on_shutdown(self: &Rc<Self>) {
        let Some(app) = self.window.application() else {
            return;
        };
        let ui = Rc::downgrade(self);
        app.connect_shutdown(move |_| {
            let Some(session) = ui.upgrade().and_then(|ui| ui.session()) else {
                return;
            };
            // The timer needs the runtime's context, hence inside the block.
            let _ = runtime::runtime().block_on(async {
                tokio::time::timeout(std::time::Duration::from_secs(2), session.leave()).await
            });
        });
    }

    /// Development: `MATRAS_AUTOCALL=<channel id>[:mic,camera,screen,hand,stage,menu]`
    /// joins (or starts) that channel's call at startup and switches those
    /// on — how a live call is exercised and screenshotted with no one at
    /// the keyboard.
    pub(super) fn autocall(self: &Rc<Self>) {
        let Ok(spec) = std::env::var("MATRAS_AUTOCALL") else {
            return;
        };
        let (channel, flags) = spec.split_once(':').unwrap_or((&spec, ""));
        AUTO.set(Some(flags.to_string()));
        self.select_channel(channel.to_string());
        self.join_call(channel.to_string(), String::new());
    }

    /// Drops the call on our side: devices, pictures, the dock.
    fn end_locally(self: &Rc<Self>, message: Option<&str>) {
        self.close_videos();
        let channel = self.state.borrow_mut().call.take().map(|c| c.channel_id);
        if channel.is_some() {
            self.gomon_ended();
        }
        self.refresh_call_ui();
        if let Some(channel) = channel {
            self.fetch_channel_call(&channel);
        }
        if let Some(message) = message {
            self.toast(message);
        }
    }

    fn session(&self) -> Option<Arc<CallSession>> {
        self.state.borrow().call.as_ref().map(|c| c.session.clone())
    }

    pub(super) fn leave_call(self: &Rc<Self>) {
        let Some(session) = self.session() else {
            return;
        };
        self.end_locally(None);
        runtime::spawn(async move { session.leave().await }, |_| {});
    }

    // ------------------------------------------------------------ controls

    pub(super) fn toggle_mute(self: &Rc<Self>) {
        let Some((session, muted)) = self
            .state
            .borrow()
            .call
            .as_ref()
            .map(|c| (c.session.clone(), c.muted))
        else {
            return;
        };
        let ui = self.clone();
        if muted {
            runtime::spawn(
                async move { session.unmute().await },
                move |result| match result {
                    // The capture loop discards frames until it has this track.
                    Ok(track) => {
                        if let Some(call) = ui.state.borrow().call.as_ref() {
                            call.audio.set_track(track);
                        }
                    }
                    Err(e) => ui.toast(&format!(
                        "Не удалось включить микрофон: {}",
                        human_error(&e)
                    )),
                },
            );
        } else {
            runtime::spawn(async move { session.mute().await }, move |result| {
                if let Err(e) = result {
                    ui.toast(&format!(
                        "Не удалось выключить микрофон: {}",
                        human_error(&e)
                    ));
                }
            });
        }
    }

    pub(super) fn toggle_screen(self: &Rc<Self>) {
        let Some((session, sharing)) = self
            .state
            .borrow()
            .call
            .as_ref()
            .map(|c| (c.session.clone(), c.screen.is_some()))
        else {
            return;
        };
        if sharing {
            if let Some(call) = self.state.borrow_mut().call.as_mut() {
                // Dropping the sender stops the encoder and the portal capture.
                call.screen = None;
            }
            self.local_views.borrow_mut().remove("screen");
            self.refresh_call_ui();
            runtime::spawn(async move { session.stop_screen_share().await }, |_| {});
            return;
        }

        // `MATRAS_SCREEN=<gst source>` stands in for the portal, which a
        // headless session does not have.
        let fake = std::env::var("MATRAS_SCREEN").ok();
        let ui = self.clone();
        let keyframes = session.clone();
        runtime::spawn(
            async move {
                // The portal picker comes first: there is no point announcing a
                // share the user is about to cancel.
                let picked = match fake {
                    Some(_) => None,
                    None => Some(video::pick_screen().await?),
                };
                let track = session
                    .start_screen_share(1280, 720)
                    .await
                    .map_err(|e| e.to_string())?;
                Ok::<_, String>((track, picked))
            },
            move |result| {
                let sender = result.and_then(|(track, picked)| {
                    let sender = match picked {
                        Some((node_id, fd)) => {
                            video::VideoSender::screen(track.clone(), node_id, fd)
                        }
                        None => video::VideoSender::from_source(
                            track.clone(),
                            &std::env::var("MATRAS_SCREEN").unwrap_or_default(),
                        ),
                    }?;
                    sender.answer_keyframe_requests(keyframes.keyframe_requests(&track));
                    Ok(sender)
                });
                match sender {
                    Ok(mut sender) => {
                        ui.show_local("screen", &mut sender);
                        if let Some(call) = ui.state.borrow_mut().call.as_mut() {
                            call.screen = Some(sender);
                        }
                        ui.refresh_call_ui();
                    }
                    Err(e) => ui.toast(&format!("Не удалось показать экран: {e}")),
                }
            },
        );
    }

    pub(super) fn toggle_camera(self: &Rc<Self>) {
        let Some((session, on)) = self
            .state
            .borrow()
            .call
            .as_ref()
            .map(|c| (c.session.clone(), c.camera.is_some()))
        else {
            return;
        };
        if on {
            if let Some(call) = self.state.borrow_mut().call.as_mut() {
                call.camera = None;
            }
            self.local_views.borrow_mut().remove("camera");
            self.refresh_call_ui();
            runtime::spawn(async move { session.stop_video().await }, |_| {});
            return;
        }
        let ui = self.clone();
        let keyframes = session.clone();
        runtime::spawn(
            async move { session.start_video(640, 480).await },
            move |result| {
                let chosen = DEVICES.with_borrow(|d| d.camera.clone());
                let sender = result.map_err(|e| e.to_string()).and_then(|track| {
                    let sender = match &chosen {
                        Some(source) => video::VideoSender::from_source(track.clone(), source),
                        None => video::VideoSender::camera(track.clone()),
                    }?;
                    sender.answer_keyframe_requests(keyframes.keyframe_requests(&track));
                    Ok(sender)
                });
                match sender {
                    Ok(mut sender) => {
                        ui.show_local("camera", &mut sender);
                        if let Some(call) = ui.state.borrow_mut().call.as_mut() {
                            call.camera = Some(sender);
                        }
                        ui.refresh_call_ui();
                    }
                    Err(e) => ui.toast(&format!("Не удалось включить камеру: {e}")),
                }
            },
        );
    }

    /// Raises or lowers our hand. The snapshot that follows is the truth;
    /// the local flip only makes the button answer at once.
    pub(super) fn toggle_hand(self: &Rc<Self>) {
        let (session, raise) = {
            let mut st = self.state.borrow_mut();
            let Some(call) = st.call.as_mut() else { return };
            let me = call.session.connection_id().to_string();
            let raise = !call.hands.contains(&me);
            if raise {
                call.hands.push(me);
            } else {
                call.hands.retain(|id| id != &me);
            }
            (call.session.clone(), raise)
        };
        self.refresh_call_ui();
        let ui = self.clone();
        runtime::spawn(
            async move { session.raise_hand(raise).await },
            move |result| {
                if let Err(e) = result {
                    ui.toast(&format!("Не получилось: {}", human_error(&e)));
                }
            },
        );
    }

    pub(super) fn call_react(self: &Rc<Self>, reaction: String) {
        let Some(session) = self.session() else {
            return;
        };
        let ui = self.clone();
        runtime::spawn(
            async move { session.react(&reaction).await },
            move |result| {
                if let Err(e) = result {
                    ui.toast(&format!(
                        "Не удалось отправить реакцию: {}",
                        human_error(&e)
                    ));
                }
            },
        );
    }

    /// Moderation: the server decides what we may (`Conf::can`), these are
    /// plain media API commands addressed by connection id.
    pub(super) fn host_control(self: &Rc<Self>, connection_id: String, what: HostAction) {
        let Some(session) = self.session() else {
            return;
        };
        if matches!(what, HostAction::EndCall) {
            self.end_locally(None);
        }
        let ui = self.clone();
        runtime::spawn(
            async move {
                let (api, call) = (session.api(), session.call_id());
                match what {
                    HostAction::MuteOthers => api.mute_all(call).await.map(|_| ()),
                    HostAction::EndCall => session.end_for_all().await,
                    HostAction::Mute => api.mute(call, &connection_id).await,
                    HostAction::RequestUnmute => api.request_unmute(call, &connection_id).await,
                    HostAction::LowerHand => api.lower_hand(call, Some(&connection_id)).await,
                    HostAction::Remove => api.remove(call, &connection_id).await,
                }
            },
            move |result| {
                if let Err(e) = result {
                    ui.toast(&format!("Не получилось: {}", human_error(&e)));
                }
            },
        );
    }

    // --------------------------------------------------------------- video

    /// Removes one remote picture, if it is on screen.
    fn drop_video(&self, key: &str) {
        self.video_views.borrow_mut().remove(key);
        self.videos.set_visible(self.videos.first_child().is_some());
    }

    pub(super) fn close_videos(&self) {
        self.video_views.borrow_mut().clear();
        self.local_views.borrow_mut().clear();
        self.videos.set_visible(false);
    }

    /// Our own camera or screen, as a corner thumbnail and a stage tile.
    fn show_local(&self, kind: &'static str, sender: &mut video::VideoSender) {
        let Some(feed) = video::preview(sender) else {
            return;
        };
        let title = if kind == "screen" {
            "Вы — экран"
        } else {
            "Вы"
        };
        // Our own screen is not worth a corner of the window — we are
        // looking at it — but it is a tile on the stage.
        let pip = (kind == "camera").then(|| video::pip(&self.videos, title, &feed));
        if let Some(pip) = &pip {
            pip.mark_self();
        }
        self.local_views.borrow_mut().insert(kind, (feed, pip));
        // The corner stays empty while the big view is up.
        if self.stage.is_open() {
            self.videos.set_visible(false);
        }
    }

    // --------------------------------------------------------------- stage

    /// The "more" menu's devices: microphone, speakers, camera. Listed each
    /// time the stage opens, since devices come and go.
    fn refresh_device_menu(self: &Rc<Self>) {
        let section = DEVICE_MENU.with_borrow_mut(|slot| {
            if let Some(menu) = slot {
                return menu.clone();
            }
            let menu = gtk::gio::Menu::new();
            self.stage.menu().append_section(Some("Устройства"), &menu);
            for name in ["mic", "speakers", "camera-device"] {
                let action = gtk::gio::SimpleAction::new_stateful(
                    name,
                    Some(&String::static_variant_type()),
                    &String::new().to_variant(),
                );
                action.connect_activate({
                    let ui = Rc::downgrade(self);
                    move |action, value| {
                        let (Some(ui), Some(value)) =
                            (ui.upgrade(), value.and_then(|v| v.get::<String>()))
                        else {
                            return;
                        };
                        action.set_state(&value.to_variant());
                        ui.choose_device(action.name().as_str(), value);
                    }
                });
                self.stage.actions().add_action(&action);
            }
            *slot = Some(menu.clone());
            menu
        });
        section.remove_all();
        let list = |title: &str, action: &str, items: Vec<(String, String)>| {
            let sub = gtk::gio::Menu::new();
            sub.append(Some("По умолчанию"), Some(&format!("call.{action}::")));
            for (label, value) in items {
                let item = gtk::gio::MenuItem::new(Some(&label), None);
                item.set_action_and_target_value(
                    Some(&format!("call.{action}")),
                    Some(&value.to_variant()),
                );
                sub.append_item(&item);
            }
            section.append_submenu(Some(title), &sub);
        };
        let names = |input| -> Vec<(String, String)> {
            crate::audio::device_names(input)
                .into_iter()
                .map(|n| (n.clone(), n))
                .collect()
        };
        let (mics, speakers, cameras) = (names(true), names(false), video::cameras());
        tracing::debug!(
            mics = mics.len(),
            speakers = speakers.len(),
            cameras = cameras.len(),
            "devices"
        );
        list("Микрофон", "mic", mics);
        list("Динамик", "speakers", speakers);
        if cfg!(feature = "video") {
            list("Камера", "camera-device", cameras);
        }
    }

    /// A device was picked: remember it, and move the running call to it.
    fn choose_device(self: &Rc<Self>, which: &str, value: String) {
        let value = (!value.is_empty()).then_some(value);
        DEVICES.with_borrow_mut(|d| match which {
            "mic" => d.mic = value,
            "speakers" => d.speakers = value,
            _ => d.camera = value,
        });
        if which == "camera-device" {
            // A running camera restarts on the new one; the track, and so
            // what everyone else subscribed to, stays the same.
            let on = self
                .state
                .borrow()
                .call
                .as_ref()
                .is_some_and(|c| c.camera.is_some());
            if on {
                if let Some(call) = self.state.borrow_mut().call.as_mut() {
                    call.camera = None;
                }
                self.local_views.borrow_mut().remove("camera");
                self.toggle_camera();
            }
            return;
        }
        let result = DEVICES.with_borrow(|d| {
            self.state
                .borrow_mut()
                .call
                .as_mut()
                .map(|c| c.audio.switch(d.mic.as_deref(), d.speakers.as_deref()))
        });
        if let Some(Err(e)) = result {
            self.toast(&format!("Не удалось переключить устройство: {e}"));
        }
    }

    pub(super) fn set_stage_open(self: &Rc<Self>, open: bool) {
        let open = open && self.state.borrow().call.is_some();
        if open {
            self.refresh_device_menu();
        }
        self.stage.set_open(open);
        // The stage shows every video itself; the corner would be a repeat.
        self.videos
            .set_visible(!open && self.videos.first_child().is_some());
        self.refresh_stage();
    }

    pub(super) fn stage_action(self: &Rc<Self>, action: StageAction) {
        match action {
            StageAction::Minimize => self.set_stage_open(false),
            StageAction::LinkCopied => self.toast("Ссылка на встречу скопирована"),
            StageAction::Mute => self.toggle_mute(),
            StageAction::Camera => self.toggle_camera(),
            StageAction::Screen => self.toggle_screen(),
            StageAction::Hand => self.toggle_hand(),
            StageAction::React(key) => self.call_react(key),
            StageAction::Leave => self.hang_up(),
            StageAction::EndForAll => self.confirm_end_for_all(),
        }
    }

    /// A phone has room for one corner picture: someone else's, before our
    /// own. The rest are a tap away, on the stage.
    fn arrange_pips(&self) {
        let narrow = self.narrow.get();
        let children: Vec<gtk::Widget> =
            std::iter::successors(self.videos.first_child(), |c| c.next_sibling()).collect();
        let keep = children
            .iter()
            .position(|c| !c.has_css_class("self-view"))
            .unwrap_or(0);
        for (i, child) in children.iter().enumerate() {
            child.set_visible(!narrow || i == keep);
        }
    }

    /// Redraws the big view from the call; closes it when there is none.
    pub(super) fn refresh_stage(&self) {
        self.arrange_pips();
        self.stage.set_compact(self.narrow.get());
        if !self.stage.is_open() {
            return;
        }
        let view = {
            let st = self.state.borrow();
            let Some(call) = st.call.as_ref() else {
                drop(st);
                self.stage.set_open(false);
                self.videos.set_visible(self.videos.first_child().is_some());
                return;
            };
            let mine = call.session.connection_id().to_string();
            let hand = |id: &str| call.hands.iter().position(|h| h == id).map(|p| p + 1);
            let feeds = self.video_views.borrow();
            let locals = self.local_views.borrow();
            let me = st.display_name(&st.me);
            let mut tiles = vec![Tile {
                key: "local:camera".into(),
                name: format!("{me} (вы)"),
                user_id: Some(st.me.id.clone()),
                feed: locals.get("camera").map(|(f, _)| f.clone()),
                screen: false,
                me: true,
                muted: call.muted,
                speaking: call.speaking.contains(&mine),
                hand: hand(&mine),
            }];
            if let Some((feed, _)) = locals.get("screen") {
                tiles.push(Tile {
                    key: "local:screen".into(),
                    name: "Ваш экран".into(),
                    user_id: None,
                    feed: Some(feed.clone()),
                    screen: true,
                    me: true,
                    muted: false,
                    speaking: false,
                    hand: None,
                });
            }
            for peer in &call.people {
                let camera = video_key(&peer.connection_id, false);
                tiles.push(Tile {
                    feed: peer
                        .camera
                        .then(|| feeds.get(&camera).map(|v| v.feed()))
                        .flatten(),
                    key: camera,
                    name: peer.name.clone(),
                    user_id: peer.picture(),
                    screen: false,
                    me: false,
                    muted: peer.muted,
                    speaking: call.speaking.contains(&peer.connection_id),
                    hand: hand(&peer.connection_id),
                });
                let screen = video_key(&peer.connection_id, true);
                if let Some(view) = feeds.get(&screen).filter(|_| peer.screen) {
                    tiles.push(Tile {
                        key: screen,
                        name: format!("{} — экран", peer.name),
                        user_id: peer.picture(),
                        feed: Some(view.feed()),
                        screen: true,
                        me: false,
                        muted: false,
                        speaking: false,
                        hand: None,
                    });
                }
            }
            let channel = st
                .channel(&call.channel_id)
                .map(|c| st.channel_title(c))
                .unwrap_or_else(|| "Звонок".to_string());
            let snapshot = call.session.snapshot();
            let people = match call.people.len() + 1 {
                1 => "Только вы".to_string(),
                n => format!(
                    "{n} {}",
                    super::plural_ru(n, "участник", "участника", "участников")
                ),
            };
            StageView {
                title: channel,
                subtitle: match snapshot.as_ref().and_then(|c| c.pin.as_deref()) {
                    Some(pin) => format!("{people} · PIN {pin}"),
                    None => people,
                },
                link: snapshot.and_then(|c| Some((c.code?, c.meet_url?))),
                tiles,
                muted: call.muted,
                camera: call.camera.is_some(),
                screen: call.screen.is_some(),
                hand: call.hands.contains(&mine),
                can_hand: call.can.raise_hand,
                can_end: call.host,
                reconnecting: call.reconnecting,
            }
        };
        self.stage.update(view, &self.avatars);
    }

    /// Shows or hides a participant's camera / screen to match whether they
    /// are sending it. A camera turned off is a *muted* publication, so the
    /// track stays and comes back on unmute.
    fn sync_video(self: &Rc<Self>, identity: &str, screen: bool) {
        let key = video_key(identity, screen);
        let (want, track, name) = {
            let st = self.state.borrow();
            let Some(call) = st.call.as_ref() else { return };
            let Some(peer) = call.peer(identity) else {
                return;
            };
            (
                if screen { peer.screen } else { peer.camera },
                call.remote_video.get(&key).map(|(_, t)| t.clone()),
                peer.name.clone(),
            )
        };
        let shown = self.video_views.borrow().contains_key(&key);
        match (want, track, shown) {
            (false, _, true) => self.drop_video(&key),
            (true, Some(track), false) => {
                let title = if screen {
                    format!("{name} — экран")
                } else {
                    name
                };
                let Some(session) = self.session() else {
                    return;
                };
                match video::show_remote(&self.videos, &title, track, session) {
                    Ok(view) => {
                        self.video_views.borrow_mut().insert(key, view);
                    }
                    Err(e) => {
                        tracing::warn!(error = %e, "could not show a remote video");
                        self.toast(&format!("Не удалось показать видео: {e}"));
                    }
                }
            }
            _ => {}
        }
    }

    // ------------------------------------------------------------- updates

    fn apply_call_update(self: &Rc<Self>, from: &Arc<CallSession>, update: CallUpdate) {
        let mine = {
            let st = self.state.borrow();
            match st.call.as_ref() {
                // A rejoin replaced the session; the old one's tail is noise.
                Some(call) if Arc::ptr_eq(&call.session, from) => {
                    call.session.connection_id().to_string()
                }
                _ => return,
            }
        };
        match update {
            CallUpdate::Connected(up) => {
                if let Some(call) = self.state.borrow_mut().call.as_mut() {
                    call.reconnecting = !up;
                }
                self.refresh_call_ui();
            }
            CallUpdate::ParticipantUpdated(info) => {
                if info.identity == mine {
                    return;
                }
                if let Some(call) = self.state.borrow_mut().call.as_mut() {
                    let peer = call.peer_mut(&info.identity);
                    if !info.name.is_empty() {
                        peer.name = info.name.clone();
                    }
                    if let Some(url) = metadata_avatar(&info.metadata, from.api().origin()) {
                        peer.avatar = Some(crate::avatars::peer_key(&url));
                    }
                    peer.muted = !sending(&info, TrackSource::Microphone);
                    peer.camera = sending(&info, TrackSource::Camera);
                    peer.screen = sending(&info, TrackSource::ScreenShare);
                }
                self.sync_video(&info.identity, false);
                self.sync_video(&info.identity, true);
                self.refresh_call_ui();
            }
            CallUpdate::ParticipantLeft { identity } => {
                if let Some(call) = self.state.borrow_mut().call.as_mut() {
                    call.people.retain(|p| p.connection_id != identity);
                    call.hands.retain(|h| h != &identity);
                    call.remote_video
                        .retain(|k, _| !k.starts_with(&format!("{identity}:")));
                }
                self.drop_video(&video_key(&identity, false));
                self.drop_video(&video_key(&identity, true));
                self.refresh_call_ui();
            }
            CallUpdate::Speakers(speaking) => {
                if let Some(call) = self.state.borrow_mut().call.as_mut() {
                    call.speaking = speaking;
                }
                self.refresh_call_ui();
            }
            CallUpdate::RemoteTrack {
                identity,
                source,
                track,
                track_sid,
            } => match source {
                TrackSource::Camera | TrackSource::ScreenShare => {
                    let screen = source == TrackSource::ScreenShare;
                    tracing::info!(%identity, screen, "a remote video arrived");
                    let key = video_key(&identity, screen);
                    // The same track twice (seeded from remote_tracks() and
                    // then broadcast) must not restart its decoder: the stage
                    // would hold the first one's feed, which nothing paints.
                    let known = self.state.borrow().call.as_ref().is_some_and(|c| {
                        c.remote_video
                            .get(&key)
                            .is_some_and(|(sid, _)| sid == &track_sid)
                    }) && self.video_views.borrow().contains_key(&key);
                    if known {
                        return;
                    }
                    // A new track for the same tile: the old picture goes —
                    // outside the state borrow, since taking a widget out of
                    // the window is not something to do while holding it.
                    self.video_views.borrow_mut().remove(&key);
                    if let Some(call) = self.state.borrow_mut().call.as_mut() {
                        call.remote_video
                            .insert(video_key(&identity, screen), (track_sid, track));
                        // The track itself says it is being sent, whatever
                        // participant update is still on its way.
                        let peer = call.peer_mut(&identity);
                        if screen {
                            peer.screen = true;
                        } else {
                            peer.camera = true;
                        }
                    }
                    self.sync_video(&identity, screen);
                    self.refresh_call_ui();
                }
                // Screen audio is audio like any other.
                _ => {
                    if let Some(call) = self.state.borrow_mut().call.as_mut() {
                        // Once per track: two readers would split its
                        // packets between them, and both would stutter.
                        if call.playing.insert(track_sid) {
                            call.audio
                                .play(format!("{identity}:{}", source.as_str_name()), track);
                        }
                    }
                }
            },
            CallUpdate::TrackEnded {
                identity,
                source,
                track_sid,
            } => {
                if matches!(source, TrackSource::Camera | TrackSource::ScreenShare) {
                    let key = video_key(&identity, source == TrackSource::ScreenShare);
                    // Only if it is still that track: after a rejoin the new
                    // one can arrive before the old one is said to end.
                    let current = self.state.borrow_mut().call.as_mut().is_some_and(|call| {
                        let same = call
                            .remote_video
                            .get(&key)
                            .is_some_and(|(sid, _)| sid == &track_sid);
                        if same {
                            call.remote_video.remove(&key);
                        }
                        same
                    });
                    if current {
                        self.drop_video(&key);
                        self.refresh_call_ui();
                    }
                }
            }
            CallUpdate::MuteChanged { muted } => {
                if let Some(call) = self.state.borrow_mut().call.as_mut() {
                    call.muted = muted;
                }
                self.refresh_call_ui();
            }
            CallUpdate::Server(msg) => {
                // The dock's one-line echo of a reaction; the stage's overlay
                // and the moderation notices are the panels' business.
                if let ServerMsg::Reaction { reaction, name, .. } = &msg {
                    let glyph = gomon::conf::emoji_of(reaction).unwrap_or("👍");
                    self.dock.set_caption(name, glyph);
                    let ui = self.clone();
                    glib::timeout_add_local_once(std::time::Duration::from_secs(4), move || {
                        ui.dock.set_caption("", "");
                    });
                }
                self.gomon_server(msg);
            }
            CallUpdate::Snapshot(call) => self.apply_snapshot(&mine, *call),
            CallUpdate::Error(e) => self.toast(&format!("Ошибка звонка: {e}")),
            CallUpdate::Ended(reason) => match reason {
                // Our own leave; the state is already gone.
                DisconnectReason::ClientInitiated => {}
                // The session retried for 90 s before giving up.
                DisconnectReason::SignalClose
                | DisconnectReason::ConnectionTimeout
                | DisconnectReason::MediaFailure => {
                    self.end_locally(Some("Связь со звонком потеряна."))
                }
                DisconnectReason::ParticipantRemoved => {
                    self.end_locally(Some("Вас удалили из звонка."))
                }
                DisconnectReason::DuplicateIdentity => {
                    self.end_locally(Some("Вы подключились к этому звонку с другого устройства."))
                }
                _ => self.end_locally(Some("Звонок завершён.")),
            },
        }
    }

    /// The media API's view: roles, permissions, hands, and who everyone is
    /// in Mattermost terms (for avatars). Also how we learn we were removed.
    fn apply_snapshot(self: &Rc<Self>, mine: &str, snapshot: gomon::media::Call) {
        self.gomon_snapshot(&snapshot);
        if let Some(reason) = snapshot.exit_reason(mine) {
            let message = super::gomon_panels::ended_text(reason);
            self.end_locally(Some(message));
            return;
        }
        {
            let mut st = self.state.borrow_mut();
            let me = st.me.id.clone();
            let Some(call) = st.call.as_mut() else { return };
            call.host = matches!(snapshot.my_role.as_str(), "host" | "cohost");
            let conf = snapshot.conf.unwrap_or_default();
            let mut hands = conf.hands;
            hands.sort_by_key(|h| h.position.unwrap_or(u32::MAX));
            call.hands = hands.into_iter().flat_map(|h| h.connection_ids).collect();
            call.can = conf.can;
            // Names and accounts for the people LiveKit has; a seat with no
            // one in the room behind it (a client that died) is not a person.
            for c in &snapshot.connections {
                let Some(peer) = call
                    .people
                    .iter_mut()
                    .find(|p| p.connection_id == c.connection_id)
                else {
                    continue;
                };
                if peer.name.is_empty() {
                    peer.name = c.display_name.clone();
                }
                if c.kind == "employee" {
                    peer.user_id = c.principal_id.clone();
                }
            }
            // The sidebar's faces for this channel, ourselves included.
            let mut people = vec![me];
            for c in &snapshot.connections {
                if let Some(id) = c.principal_id.as_ref().filter(|_| c.kind == "employee") {
                    if !people.contains(id) {
                        people.push(id.clone());
                    }
                }
            }
            let channel = call.channel_id.clone();
            st.active_calls.insert(channel, people);
        }
        self.channels.refresh(&self.state, &self.avatars);
        self.refresh_call_ui();
    }

    // --------------------------------------------------------- the plugin

    /// Asks the plugin whether `channel_id` has a live call, for the header
    /// button and the banner (mobile: `fetchGomonChannelCall`).
    pub(super) fn fetch_channel_call(self: &Rc<Self>, channel_id: &str) {
        let (gomon, client) = {
            let st = self.state.borrow();
            (st.gomon, st.client.clone())
        };
        if !gomon {
            return;
        }
        let ui = self.clone();
        let channel_id = channel_id.to_string();
        runtime::spawn(
            {
                let channel_id = channel_id.clone();
                async move { gomon::plugin::channel_call(&client, &channel_id).await }
            },
            move |result| match result {
                Ok(view) => ui.set_channel_call(&channel_id, view.filter(CallView::is_live)),
                Err(e) => tracing::debug!(error = %e, "channel call lookup failed"),
            },
        );
    }

    fn set_channel_call(self: &Rc<Self>, channel_id: &str, view: Option<CallView>) {
        {
            let mut st = self.state.borrow_mut();
            // Our own call keeps the roster it got from the snapshot.
            let ours = st.call.as_ref().is_some_and(|c| c.channel_id == channel_id);
            match view {
                Some(view) => {
                    st.call_ids.insert(channel_id.to_string(), view.call_id);
                    if !ours {
                        let people = view
                            .participant_ids
                            .unwrap_or_default()
                            .split(',')
                            .map(str::trim)
                            .filter(|id| !id.is_empty())
                            .map(str::to_string)
                            .collect();
                        st.active_calls.insert(channel_id.to_string(), people);
                    }
                }
                None if !ours => {
                    st.call_ids.remove(channel_id);
                    st.active_calls.remove(channel_id);
                }
                None => {}
            }
        }
        self.channels.refresh(&self.state, &self.avatars);
        self.refresh_call_ui();
    }

    pub(super) fn apply_gomon_event(self: &Rc<Self>, event: PluginEvent) {
        match event {
            PluginEvent::Incoming {
                invitation_id,
                call_id,
                inviter_name,
                channel_id,
                state,
            } => {
                {
                    let mut st = self.state.borrow_mut();
                    // Busy: the caller sees us not answer, as on mobile.
                    if invitation_id.is_empty()
                        || st.call.is_some()
                        || !st.seen_invitations.insert(invitation_id.clone())
                    {
                        return;
                    }
                }
                // "It rang here" — without it the caller sees "not delivered".
                if state == "DISPATCHING" {
                    let client = self.state.borrow().client.clone();
                    let id = invitation_id.clone();
                    runtime::spawn(
                        async move {
                            gomon::plugin::invitation(&client, &id, InvitationAction::Ack).await
                        },
                        |result| {
                            if let Err(e) = result {
                                tracing::debug!(error = %e, "gomon ack failed");
                            }
                        },
                    );
                }
                // The plugin names the caller but not the channel, so the
                // DM with them is found here — it is where answering lands,
                // and whose face goes on the notification.
                let (channel_id, inviter_id) = {
                    let st = self.state.borrow();
                    match inviter_dm(&st, &inviter_name) {
                        Some((dm, user)) if channel_id.is_empty() => (dm, Some(user)),
                        Some((_, user)) => (channel_id, Some(user)),
                        None => (channel_id, None),
                    }
                };
                if !channel_id.is_empty() {
                    self.state
                        .borrow_mut()
                        .call_ids
                        .insert(channel_id.clone(), call_id);
                }
                self.show_incoming(invitation_id, channel_id, inviter_name, inviter_id);
            }
            PluginEvent::IncomingClosed {
                invitation_id,
                state,
            } => self.close_incoming(&invitation_id, missed_state(&state)),
            PluginEvent::CallState {
                call_id,
                channel_id,
                state,
            }
            | PluginEvent::MyCall {
                call_id,
                channel_id,
                state,
            } => {
                if gomon::plugin::is_live_state(&state) {
                    self.state
                        .borrow_mut()
                        .call_ids
                        .insert(channel_id.clone(), call_id);
                    // Who is in it is not in the event; ask.
                    self.fetch_channel_call(&channel_id);
                } else {
                    self.set_channel_call(&channel_id, None);
                }
            }
        }
    }

    // ------------------------------------------------------------- ringing

    /// The incoming-call dialog, plus a desktop notification for when the
    /// window is not in front.
    pub(super) fn show_incoming(
        self: &Rc<Self>,
        invitation_id: String,
        channel_id: String,
        inviter: String,
        inviter_id: Option<String>,
    ) {
        // Bound first: closing a dialog can answer it, and the answer takes
        // `incoming` again.
        let old = self.incoming.borrow_mut().take();
        if let Some(old) = old {
            old.dialog.force_close();
        }
        let inviter = if inviter.is_empty() {
            "Кто-то".to_string()
        } else {
            inviter
        };
        let dialog = adw::AlertDialog::builder()
            .heading("Входящий звонок")
            .body(format!("{inviter} звонит вам"))
            .close_response("decline")
            .default_response("accept")
            .build();
        dialog.add_responses(&[
            ("decline", "Отклонить"),
            ("audio", "Только звук"),
            ("accept", "Принять"),
        ]);
        dialog.set_response_appearance("decline", adw::ResponseAppearance::Destructive);
        dialog.set_response_appearance("accept", adw::ResponseAppearance::Suggested);
        dialog.connect_response(None, {
            let ui = self.clone();
            let invitation_id = invitation_id.clone();
            move |_, response| {
                let answer = match response {
                    "accept" => Some(true),
                    "audio" => Some(false),
                    _ => None,
                };
                ui.answer_incoming(&invitation_id, answer);
            }
        });

        if let Some(app) = self.window.application() {
            let notification = gtk::gio::Notification::new(&format!("{inviter} звонит"));
            notification.set_body(Some("Входящий звонок"));
            // Urgent stays on screen until answered; the category is the
            // standard one for a ringing call, as GNOME Calls and phosh use.
            notification.set_priority(gtk::gio::NotificationPriority::Urgent);
            notification.set_category(Some("call.incoming"));
            notification.add_button_with_target_value(
                "Принять",
                "app.join-call",
                Some(&invitation_id.to_variant()),
            );
            notification.add_button_with_target_value(
                "Отклонить",
                "app.dismiss-call",
                Some(&invitation_id.to_variant()),
            );
            let id = format!("call-{invitation_id}");
            let face = inviter_id
                .as_deref()
                .and_then(|user| super::notify::avatar_icon(&self.avatars, user));
            match (face, inviter_id) {
                (Some(face), _) => notification.set_icon(&face),
                // Not fetched yet; asking started the fetch. Sent again with
                // the face once it is here, if it is still ringing.
                (None, Some(user)) => {
                    let ui = self.clone();
                    let (app, notification, id, invitation) = (
                        app.clone(),
                        notification.clone(),
                        id.clone(),
                        invitation_id.clone(),
                    );
                    glib::timeout_add_local_once(
                        std::time::Duration::from_millis(1500),
                        move || {
                            let ringing = ui
                                .incoming
                                .borrow()
                                .as_ref()
                                .is_some_and(|i| i.invitation_id == invitation);
                            if let Some(face) = super::notify::avatar_icon(&ui.avatars, &user) {
                                if ringing {
                                    notification.set_icon(&face);
                                    app.send_notification(Some(&id), &notification);
                                }
                            }
                        },
                    );
                }
                (None, None) => {}
            }
            app.send_notification(Some(&id), &notification);
        }

        dialog.present(Some(&self.window));
        *self.incoming.borrow_mut() = Some(Incoming {
            invitation_id: invitation_id.clone(),
            channel_id,
            dialog,
            inviter: inviter.clone(),
            _ring: crate::sounds::RINGTONE.play_looping(),
        });
        let ui = self.clone();
        glib::timeout_add_local_once(RING_TIMEOUT, move || {
            ui.close_incoming(&invitation_id, true)
        });
    }

    /// Takes the dialog and the notification down; the invitation is over.
    fn take_incoming(&self, invitation_id: &str) -> Option<Incoming> {
        let incoming = {
            let mut slot = self.incoming.borrow_mut();
            if slot.as_ref()?.invitation_id != invitation_id {
                return None;
            }
            slot.take()?
        };
        incoming.dialog.force_close();
        if let Some(app) = self.window.application() {
            app.withdraw_notification(&format!("call-{invitation_id}"));
        }
        Some(incoming)
    }

    /// Stops the ringing. When nobody picked up — it timed out or the
    /// caller gave up — it is left behind as a missed call, the way GNOME
    /// Calls does; answered or declined on another device, it just goes.
    pub(super) fn close_incoming(&self, invitation_id: &str, missed: bool) {
        let Some(incoming) = self.take_incoming(invitation_id) else {
            return;
        };
        if !missed {
            return;
        }
        let missed = incoming;
        if let Some(app) = self.window.application() {
            let notification = gtk::gio::Notification::new("Пропущенный звонок");
            notification.set_body(Some(&missed.inviter));
            notification.set_category(Some("call.unanswered"));
            if !missed.channel_id.is_empty() {
                notification.set_default_action_and_target_value(
                    "app.open-channel",
                    Some(&missed.channel_id.to_variant()),
                );
            }
            app.send_notification(Some(&format!("missed-{invitation_id}")), &notification);
        }
    }

    /// Accepts (`Some(camera)`) or declines (`None`) the invitation.
    pub(super) fn answer_incoming(self: &Rc<Self>, invitation_id: &str, answer: Option<bool>) {
        let Some(incoming) = self.take_incoming(invitation_id) else {
            return;
        };
        let client = self.state.borrow().client.clone();
        let id = invitation_id.to_string();
        let Some(camera) = answer else {
            runtime::spawn(
                async move { gomon::plugin::invitation(&client, &id, InvitationAction::Decline).await },
                |result| {
                    if let Err(e) = result {
                        tracing::debug!(error = %e, "gomon decline failed");
                    }
                },
            );
            return;
        };
        if JOINING.replace(true) {
            return;
        }
        let channel_id = incoming.channel_id;
        self.select_channel(channel_id.clone());
        let ui = self.clone();
        runtime::spawn(
            async move {
                let reply =
                    gomon::plugin::invitation(&client, &id, InvitationAction::Accept).await?;
                let join_url = reply
                    .join_url
                    .ok_or_else(|| gomon::GomonError::Protocol("приглашение уже закрыто".into()))?;
                CallSession::join(&client, &join_url, device_id()).await
            },
            move |result| {
                JOINING.set(false);
                match result {
                    Ok(session) => ui.call_joined(session, channel_id, camera),
                    Err(e) => ui.toast(&format!(
                        "Не удалось подключиться к звонку: {}",
                        human_error(&e)
                    )),
                }
            },
        );
    }
}

/// The DM with whoever is calling, and their user id, found by the name the
/// plugin gives (their display name, as the server shows it, or username).
fn inviter_dm(st: &crate::state::AppState, name: &str) -> Option<(String, String)> {
    st.channels.values().find_map(|channel| {
        let user = st.users.get(channel.dm_teammate_id(&st.me.id)?)?;
        let named = st.display_name(user) == name
            || user.username == name
            || format!("{} {}", user.first_name, user.last_name).trim() == name;
        named.then(|| (channel.id.clone(), user.id.clone()))
    })
}

/// Whether an invitation closed in this state went unanswered by anyone.
fn missed_state(state: &str) -> bool {
    matches!(state, "EXPIRED" | "CANCELLED")
}

#[cfg(test)]
mod tests {

    #[test]
    fn a_participant_picture_comes_from_the_call_metadata() {
        let origin = "https://gomon.example/";
        assert_eq!(
            metadata_avatar(r#"{"avatar_url":"/v1/avatars/u1/h2"}"#, origin).as_deref(),
            Some("https://gomon.example/v1/avatars/u1/h2")
        );
        assert_eq!(metadata_avatar("", origin), None);
        assert_eq!(
            metadata_avatar(r#"{"avatar_url":"https://evil.example/x"}"#, origin),
            None
        );
    }
    use super::*;

    #[test]
    fn the_caller_is_found_by_the_name_the_plugin_sends() {
        let state = crate::demo::state();
        let st = state.borrow();
        let lena = st.users.get("u-lena").unwrap();
        let by_display = st.display_name(lena);
        for name in [by_display.as_str(), "lena", "Lena Petrova"] {
            assert_eq!(
                inviter_dm(&st, name),
                Some(("c-dm-lena".to_string(), "u-lena".to_string())),
                "{name}"
            );
        }
        assert_eq!(inviter_dm(&st, "Nobody Here"), None);
    }

    #[test]
    fn only_an_unanswered_call_is_missed() {
        assert!(missed_state("EXPIRED") && missed_state("CANCELLED"));
        assert!(!missed_state("ACCEPTED") && !missed_state("DECLINED"));
    }
}
