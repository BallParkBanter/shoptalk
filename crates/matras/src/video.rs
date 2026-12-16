//! Video for a call: what we send (screen, camera) and what we show.
//!
//! GStreamer does the codec work at both ends, which is why the pipelines are
//! written as launch strings rather than assembled element by element:
//!
//! * **out** — `pipewiresrc`/`v4l2src` → VP8 → `appsink` → the call's track;
//! * **in** — the call's RTP → `appsrc` → VP8 → `appsink` → a `GdkTexture`.
//!
//! Feeding raw RTP straight into `rtpvp8depay` is why there is no hand-written
//! depacketiser here: reassembly, reordering and frame boundaries are all
//! things `rtpjitterbuffer` already does correctly.
//!
//! GTK and GStreamer are bound to *different* versions of the `glib` crate, so
//! nothing GObject-shaped crosses between them: the [`pipe`] module owns every
//! GStreamer type and hands out plain [`Frame`]s, and only this outer module
//! touches widgets.

#[cfg(feature = "video")]
use std::sync::Arc;

#[cfg(feature = "video")]
use gomon::TrackRemote;
#[cfg(feature = "video")]
use gtk::prelude::*;
#[cfg(feature = "video")]
use gtk::{gdk, glib};

/// One decoded picture, in the only form both halves agree on.
#[cfg(feature = "video")]
pub struct Frame {
    pub pixels: Vec<u8>,
    pub width: u32,
    pub height: u32,
    pub stride: usize,
}

#[cfg(feature = "video")]
pub use pipe::{cameras, pick_screen, still, VideoSender};

#[cfg(not(feature = "video"))]
pub use stub::{
    cameras, labelled, pick_screen, pip, preview, show_remote, size_pip, still, Feed, Pip,
    RemoteView, VideoSender,
};

/// The first picture of a video file, upright, as RGBA.
pub struct Still {
    pub pixels: Vec<u8>,
    pub width: u32,
    pub height: u32,
    pub stride: usize,
    /// Microseconds; 0 when the container did not say.
    pub duration: i64,
}

/// One decoded video, shown in as many pictures as want it — the corner
/// thumbnail and a tile of the call view show the same feed, decoded once.
///
/// Pictures are held weakly: a tile that is thrown away simply stops being
/// painted. The last frame is kept, so a picture attached between frames is
/// not blank until the next one.
#[cfg(feature = "video")]
#[derive(Clone)]
pub struct Feed(std::rc::Rc<FeedInner>);

#[cfg(feature = "video")]
struct FeedInner {
    pictures: std::cell::RefCell<Vec<glib::WeakRef<gtk::Picture>>>,
    last: std::cell::RefCell<Option<gdk::Texture>>,
}

#[cfg(feature = "video")]
impl Feed {
    /// Paints `frames` into every attached picture until the channel closes.
    fn from_frames(frames: async_channel::Receiver<Frame>) -> Feed {
        let feed = Feed(std::rc::Rc::new(FeedInner {
            pictures: Default::default(),
            last: Default::default(),
        }));
        let weak = std::rc::Rc::downgrade(&feed.0);
        glib::spawn_future_local(async move {
            let mut first = true;
            while let Ok(frame) = frames.recv().await {
                let Some(inner) = weak.upgrade() else { return };
                if std::mem::take(&mut first) {
                    tracing::info!(
                        width = frame.width,
                        height = frame.height,
                        "the first frame of a video decoded"
                    );
                }
                let texture: gdk::Texture = gdk::MemoryTexture::new(
                    frame.width as i32,
                    frame.height as i32,
                    gdk::MemoryFormat::R8g8b8a8,
                    &glib::Bytes::from_owned(frame.pixels),
                    frame.stride,
                )
                .upcast();
                inner.pictures.borrow_mut().retain(|p| match p.upgrade() {
                    Some(picture) => {
                        picture.set_paintable(Some(&texture));
                        true
                    }
                    None => false,
                });
                *inner.last.borrow_mut() = Some(texture);
            }
        });
        feed
    }

    /// Tells feeds apart: a tile showing an old feed of the same person
    /// stays blank, because nothing paints that feed any more.
    pub fn id(&self) -> usize {
        std::rc::Rc::as_ptr(&self.0) as usize
    }

    pub fn attach(&self, picture: &gtk::Picture) {
        if let Some(texture) = self.0.last.borrow().as_ref() {
            picture.set_paintable(Some(texture));
        }
        self.0.pictures.borrow_mut().push(picture.downgrade());
    }
}

/// Our own camera or screen as we send it, for the self view.
#[cfg(feature = "video")]
pub fn preview(sender: &mut VideoSender) -> Option<Feed> {
    sender.take_preview().map(Feed::from_frames)
}

/// A thumbnail in the corner of the window. Dropping it takes it out.
#[cfg(feature = "video")]
pub struct Pip {
    container: gtk::Box,
    widget: gtk::Widget,
}

#[cfg(feature = "video")]
impl Pip {
    /// Marks our own picture, which gives way to others where there is room
    /// for only one.
    pub fn mark_self(&self) {
        self.widget.add_css_class("self-view");
    }
}

#[cfg(feature = "video")]
impl Drop for Pip {
    fn drop(&mut self) {
        self.container.remove(&self.widget);
        self.container
            .set_visible(self.container.first_child().is_some());
    }
}

/// A remote video: its decoder, its feed and its corner thumbnail.
///
/// Dropping it takes the picture out of the overlay and stops the decoder,
/// which is what should happen when the sharer stops or the call ends.
#[cfg(feature = "video")]
pub struct RemoteView {
    _pip: Pip,
    feed: Feed,
    pipeline: pipe::Receiver,
}

#[cfg(feature = "video")]
impl RemoteView {
    pub fn feed(&self) -> Feed {
        self.feed.clone()
    }
}

#[cfg(feature = "video")]
impl Drop for RemoteView {
    fn drop(&mut self) {
        self.pipeline.stop();
    }
}

/// Picture-in-picture size. Expanded is a size request rather than a fill so
/// that several shares can be open at once without fighting over the overlay.
#[cfg(feature = "video")]
const PIP_WIDTH: i32 = 260;
#[cfg(feature = "video")]
const PIP_HEIGHT: i32 = 146;
#[cfg(feature = "video")]
const BIG_WIDTH: i32 = 960;
#[cfg(feature = "video")]
const BIG_HEIGHT: i32 = 540;

/// Decodes a remote track and shows it as a thumbnail in `container`.
#[cfg(feature = "video")]
pub fn show_remote(
    container: &gtk::Box,
    title: &str,
    track: Arc<TrackRemote>,
    session: Arc<gomon::CallSession>,
) -> Result<RemoteView, String> {
    let (pipeline, frames) = pipe::receive(track, session)?;
    let feed = Feed::from_frames(frames);
    Ok(RemoteView {
        _pip: pip(container, title, &feed),
        feed,
        pipeline,
    })
}

/// A video thumbnail with a name on it, expanding on click.
#[cfg(feature = "video")]
pub fn pip(container: &gtk::Box, title: &str, feed: &Feed) -> Pip {
    let picture = gtk::Picture::builder()
        .content_fit(gtk::ContentFit::Contain)
        .build();
    feed.attach(&picture);
    let frame = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .height_request(PIP_HEIGHT)
        .overflow(gtk::Overflow::Hidden)
        .tooltip_text(format!("{title} — click to expand"))
        .build();
    frame.add_css_class("video-pip");
    frame.append(&labelled(&picture, title));
    size_pip(&frame, container.has_css_class("docked"));

    let click = gtk::GestureClick::new();
    click.connect_released({
        let frame = frame.clone();
        let title = title.to_string();
        let container = container.clone();
        move |_, _, _, _| {
            // Docked in the sidebar there is no room to grow: open the stage.
            if container.has_css_class("docked") {
                let _ = frame.activate_action("win.call-stage", None);
                return;
            }
            let expanded = frame.width_request() == PIP_WIDTH;
            frame.set_width_request(if expanded { BIG_WIDTH } else { PIP_WIDTH });
            frame.set_height_request(if expanded { BIG_HEIGHT } else { PIP_HEIGHT });
            frame.set_tooltip_text(Some(&if expanded {
                format!("{title} — click to shrink")
            } else {
                format!("{title} — click to expand")
            }));
        }
    });
    frame.add_controller(click);

    container.append(&frame);
    container.set_visible(true);
    Pip {
        container: container.clone(),
        widget: frame.upcast(),
    }
}

/// Docked thumbnails fill the sidebar's width; floating ones keep their own.
#[cfg(feature = "video")]
pub fn size_pip(frame: &impl IsA<gtk::Widget>, docked: bool) {
    frame.set_width_request(if docked { -1 } else { PIP_WIDTH });
    frame.set_height_request(PIP_HEIGHT);
}

/// `picture` sized by its parent rather than by the video, with `title` in
/// its lower-left corner.
#[cfg(feature = "video")]
pub fn labelled(picture: &gtk::Picture, title: &str) -> gtk::Widget {
    // A scrolled window that never scrolls, because it reports no natural
    // size of its own: without it the picture's natural size (the video's
    // resolution) wins over the size request, and a 640x480 camera covers
    // the dock instead of sitting in the corner.
    let viewport = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::External)
        .vscrollbar_policy(gtk::PolicyType::External)
        .child(picture)
        .build();
    let overlay = gtk::Overlay::builder()
        .child(&viewport)
        .vexpand(true)
        .hexpand(true)
        .build();
    // The tile says whose it is: with several cameras up, a face alone is
    // not always enough.
    let name = gtk::Label::builder()
        .label(title)
        .xalign(0.0)
        .valign(gtk::Align::End)
        .halign(gtk::Align::Start)
        .wrap(true)
        .wrap_mode(gtk::pango::WrapMode::WordChar)
        .build();
    name.add_css_class("caption");
    name.add_css_class("video-pip-name");
    overlay.add_overlay(&name);
    overlay.upcast()
}

/// What the rest of the client sees when video is compiled out: the same
/// types and signatures, every constructor answering with an error. Callers
/// already treat "could not start" as a toast, so a platform without video is
/// just a platform where starting it never succeeds.
#[cfg(not(feature = "video"))]
mod stub {
    use std::sync::Arc;

    use gomon::{TrackLocalStaticSample, TrackRemote};

    const UNAVAILABLE: &str = "video is not available in this build";

    pub struct VideoSender(());

    impl VideoSender {
        pub fn camera(_track: Arc<TrackLocalStaticSample>) -> Result<VideoSender, String> {
            Err(UNAVAILABLE.into())
        }

        pub fn screen(
            _track: Arc<TrackLocalStaticSample>,
            _node_id: u32,
            _fd: std::os::fd::OwnedFd,
        ) -> Result<VideoSender, String> {
            Err(UNAVAILABLE.into())
        }

        pub fn from_source(
            _track: Arc<TrackLocalStaticSample>,
            _source: &str,
        ) -> Result<VideoSender, String> {
            Err(UNAVAILABLE.into())
        }

        pub fn answer_keyframe_requests(&self, _requests: Arc<tokio::sync::Notify>) {}
    }

    pub async fn pick_screen() -> Result<(u32, std::os::fd::OwnedFd), String> {
        Err(UNAVAILABLE.into())
    }

    pub fn cameras() -> Vec<(String, String)> {
        Vec::new()
    }

    pub fn still(
        _path: &std::path::Path,
        _size: Option<(u32, u32)>,
    ) -> Result<super::Still, String> {
        Err(UNAVAILABLE.into())
    }

    pub struct RemoteView(());

    impl RemoteView {
        pub fn feed(&self) -> Feed {
            Feed(())
        }
    }

    #[derive(Clone)]
    pub struct Feed(());

    impl Feed {
        pub fn id(&self) -> usize {
            0
        }

        pub fn attach(&self, _picture: &gtk::Picture) {}
    }

    pub struct Pip(());

    impl Pip {
        pub fn mark_self(&self) {}
    }

    pub fn pip(_container: &gtk::Box, _title: &str, _feed: &Feed) -> Pip {
        Pip(())
    }

    pub fn size_pip(_frame: &impl gtk::prelude::IsA<gtk::Widget>, _docked: bool) {}

    pub fn preview(_sender: &mut VideoSender) -> Option<Feed> {
        None
    }

    pub fn labelled(picture: &gtk::Picture, _title: &str) -> gtk::Widget {
        use gtk::prelude::*;
        picture.clone().upcast()
    }

    pub fn show_remote(
        _container: &gtk::Box,
        _title: &str,
        _track: Arc<TrackRemote>,
        _session: Arc<gomon::CallSession>,
    ) -> Result<RemoteView, String> {
        Err(UNAVAILABLE.into())
    }
}

/// Everything that speaks GStreamer.
#[cfg(feature = "video")]
mod pipe {
    use std::sync::Arc;
    use std::time::Duration;

    use gomon::{Marshal, Sample, TrackLocalStaticSample, TrackRemote};
    use gstreamer as gst;
    use gstreamer::prelude::*;
    use gstreamer_app as gst_app;
    use gstreamer_video as gst_video;

    use super::Frame;
    use crate::runtime;

    /// Video we send is capped here. A screen share at native resolution and
    /// 60 fps is mostly wasted on a viewer's window, and the encoder is the one
    /// thing in this pipeline that can saturate a core.
    const MAX_FPS: u32 = 30;
    const SCREEN_BITRATE: u32 = 1_500_000;
    const CAMERA_BITRATE: u32 = 600_000;

    fn init() -> Result<(), String> {
        static ONCE: std::sync::OnceLock<Result<(), String>> = std::sync::OnceLock::new();
        ONCE.get_or_init(|| gst::init().map_err(|e| e.to_string()))
            .clone()
    }

    /// Decodes the first picture of a (possibly partial) video file — on the
    /// calling thread, which should not be the GTK one.
    ///
    /// A pipeline of our own rather than a `GtkMediaFile` read back: GTK's sink
    /// takes only the frame formats it can show, and a 10-bit HEVC clip off a
    /// phone's hardware decoder was not one of them, so every such clip came
    /// out with no still. `videoflip` honours the rotation a phone writes in
    /// the container, which GTK's sink ignores. `size` is the picture's
    /// upright size to scale to, when known.
    pub fn still(path: &std::path::Path, size: Option<(u32, u32)>) -> Result<super::Still, String> {
        init()?;
        let caps = match size {
            Some((w, h)) => {
                format!("video/x-raw,format=RGBA,width={w},height={h},pixel-aspect-ratio=1/1")
            }
            None => "video/x-raw,format=RGBA,pixel-aspect-ratio=1/1".to_string(),
        };
        let pipeline = gst::parse::launch(&format!(
            "filesrc name=src ! decodebin ! videoflip video-direction=auto ! videoconvert \
             ! videoscale ! {caps} ! appsink name=sink sync=false max-buffers=1"
        ))
        .map_err(|e| e.to_string())?
        .downcast::<gst::Pipeline>()
        .map_err(|_| "not a pipeline".to_string())?;
        let stop = |p: &gst::Pipeline| {
            let _ = p.set_state(gst::State::Null);
        };
        pipeline
            .by_name("src")
            .ok_or("no source")?
            .set_property("location", path.to_string_lossy().as_ref());
        let sink = pipeline
            .by_name("sink")
            .and_then(|s| s.downcast::<gst_app::AppSink>().ok())
            .ok_or("no sink")?;
        if pipeline.set_state(gst::State::Paused).is_err() {
            stop(&pipeline);
            return Err("the file would not open".into());
        }
        let sample = sink.try_pull_preroll(gst::ClockTime::from_seconds(10));
        let duration = pipeline
            .query_duration::<gst::ClockTime>()
            .map(|d| d.useconds() as i64)
            .unwrap_or(0);
        stop(&pipeline);
        let sample = sample.ok_or("no picture in the file")?;
        let info = sample
            .caps()
            .and_then(|caps| gst_video::VideoInfo::from_caps(caps).ok())
            .ok_or("no picture format")?;
        let buffer = sample.buffer().ok_or("no picture")?;
        let map = buffer.map_readable().map_err(|e| e.to_string())?;
        Ok(super::Still {
            pixels: map.as_slice().to_vec(),
            width: info.width(),
            height: info.height(),
            stride: info.stride()[0] as usize,
            duration,
        })
    }

    /// A pipeline someone else's window is responsible for stopping.
    pub struct Receiver(gst::Pipeline);

    impl Receiver {
        pub fn stop(&self) {
            let _ = self.0.set_state(gst::State::Null);
        }
    }

    /// A running outbound pipeline. Drop it to stop sending.
    pub struct VideoSender {
        pipeline: gst::Pipeline,
        /// What we send, small and decoded, for the self view.
        preview: Option<async_channel::Receiver<Frame>>,
        /// The portal's PipeWire connection, which `pipewiresrc` reads through.
        /// Closing it would kill the capture, so it lives as long as the sender.
        _portal_fd: Option<std::os::fd::OwnedFd>,
    }

    impl Drop for VideoSender {
        fn drop(&mut self) {
            let _ = self.pipeline.set_state(gst::State::Null);
        }
    }

    impl VideoSender {
        /// Encodes the camera into `track`.
        pub fn camera(track: Arc<TrackLocalStaticSample>) -> Result<VideoSender, String> {
            Self::spawn(&camera_launch(&camera_source()?), track, None)
        }

        /// Encodes any GStreamer source element — what `MATRAS_SCREEN` puts in
        /// place of the portal, so a share can run with no desktop session.
        pub fn from_source(
            track: Arc<TrackLocalStaticSample>,
            source: &str,
        ) -> Result<VideoSender, String> {
            Self::spawn(&camera_launch(source), track, None)
        }

        /// Encodes a PipeWire node — the screen or window the portal handed us.
        pub fn screen(
            track: Arc<TrackLocalStaticSample>,
            node_id: u32,
            fd: std::os::fd::OwnedFd,
        ) -> Result<VideoSender, String> {
            use std::os::fd::AsRawFd;
            let launch = screen_launch(fd.as_raw_fd(), node_id);
            Self::spawn(&launch, track, Some(fd))
        }

        fn spawn(
            launch: &str,
            track: Arc<TrackLocalStaticSample>,
            portal_fd: Option<std::os::fd::OwnedFd>,
        ) -> Result<VideoSender, String> {
            let pipeline = build(launch)?;
            let sink = element::<gst_app::AppSink>(&pipeline, "out")?;
            let preview = element::<gst_app::AppSink>(&pipeline, "preview")
                .ok()
                .map(|sink| frames_from(&sink));

            // The encoder runs on a GStreamer thread and the track is written
            // from Tokio, so the handover is a channel rather than a blocking
            // call.
            // Two frames are enough to overlap encoding and WebRTC. An
            // unbounded queue turns temporary network backpressure into both
            // growing memory and seconds of stale video.
            let (tx, mut rx) = tokio::sync::mpsc::channel::<(Vec<u8>, Duration)>(2);
            sink.set_callbacks(
                gst_app::AppSinkCallbacks::builder()
                    .new_sample(move |sink| {
                        let sample = sink.pull_sample().map_err(|_| gst::FlowError::Eos)?;
                        if tx.capacity() == 0 {
                            return Ok(gst::FlowSuccess::Ok);
                        }
                        let buffer = sample.buffer().ok_or(gst::FlowError::Error)?;
                        let map = buffer.map_readable().map_err(|_| gst::FlowError::Error)?;
                        let duration = buffer
                            .duration()
                            .map(|d| Duration::from_nanos(d.nseconds()))
                            .unwrap_or(Duration::from_millis(1000 / MAX_FPS as u64));
                        let _ = tx.try_send((map.to_vec(), duration));
                        Ok(gst::FlowSuccess::Ok)
                    })
                    .build(),
            );

            runtime::runtime().spawn(async move {
                let mut frames = 0u64;
                while let Some((data, duration)) = rx.recv().await {
                    frames += 1;
                    if frames % 30 == 0 {
                        tracing::debug!(frames, bytes = data.len(), "sending video");
                    }
                    let sample = Sample {
                        data: data.into(),
                        duration,
                        ..Default::default()
                    };
                    if let Err(e) = track.write_sample(&sample).await {
                        tracing::warn!(error = %e, "could not send video");
                        break;
                    }
                }
            });

            play(&pipeline)?;
            Ok(VideoSender {
                pipeline,
                preview,
                _portal_fd: portal_fd,
            })
        }

        /// Answers the SFU's keyframe requests (a new subscriber's PLI) with
        /// a keyframe from the encoder, instead of leaving that subscriber
        /// grey until the next scheduled one.
        pub fn answer_keyframe_requests(&self, requests: Arc<tokio::sync::Notify>) {
            let Ok(sink) = element::<gst_app::AppSink>(&self.pipeline, "out") else {
                return;
            };
            let sink = sink.downgrade();
            runtime::runtime().spawn(async move {
                loop {
                    requests.notified().await;
                    let Some(sink) = sink.upgrade() else { return };
                    tracing::debug!("keyframe requested");
                    sink.send_event(
                        gst_video::UpstreamForceKeyUnitEvent::builder()
                            .all_headers(true)
                            .build(),
                    );
                }
            });
        }

        /// The self-view frames; there is one taker.
        pub fn take_preview(&mut self) -> Option<async_channel::Receiver<Frame>> {
            self.preview.take()
        }
    }

    /// Decoded RGBA frames out of an appsink. Frames are dropped rather than
    /// queued when the UI falls behind: a stale frame is worth less than the
    /// latency of catching up on it.
    fn frames_from(sink: &gst_app::AppSink) -> async_channel::Receiver<Frame> {
        let (tx, rx) = async_channel::bounded::<Frame>(1);
        sink.set_callbacks(
            gst_app::AppSinkCallbacks::builder()
                .new_sample(move |sink| {
                    let sample = sink.pull_sample().map_err(|_| gst::FlowError::Eos)?;
                    if tx.is_full() {
                        return Ok(gst::FlowSuccess::Ok);
                    }
                    let buffer = sample.buffer().ok_or(gst::FlowError::Error)?;
                    let caps = sample.caps().ok_or(gst::FlowError::Error)?;
                    let info =
                        gst_video::VideoInfo::from_caps(caps).map_err(|_| gst::FlowError::Error)?;
                    let map = buffer.map_readable().map_err(|_| gst::FlowError::Error)?;
                    let _ = tx.try_send(Frame {
                        pixels: map.to_vec(),
                        width: info.width(),
                        height: info.height(),
                        stride: info.stride()[0] as usize,
                    });
                    Ok(gst::FlowSuccess::Ok)
                })
                .build(),
        );
        rx
    }

    /// Decodes a remote track into a stream of frames.
    pub fn receive(
        track: Arc<TrackRemote>,
        session: Arc<gomon::CallSession>,
    ) -> Result<(Receiver, async_channel::Receiver<Frame>), String> {
        let codec = track.codec();
        let mime = codec.capability.mime_type.to_lowercase();
        // The SFU registers exactly these two video codecs.
        let (encoding, decode) = match mime.as_str() {
            // After a loss: drop frames until a keyframe rather than show
            // smeared ones, and ask for that keyframe (see below).
            "video/vp8" => (
                "VP8",
                "rtpvp8depay wait-for-keyframe=true request-keyframe=true ! vp8dec",
            ),
            "video/av1" => ("AV1", "rtpav1depay ! av1dec"),
            other => return Err(format!("no decoder for {other}")),
        };

        let pipeline = build(&receive_launch(encoding, decode, codec.payload_type))?;
        let src = element::<gst_app::AppSrc>(&pipeline, "in")?;
        let sink = element::<gst_app::AppSink>(&pipeline, "out")?;

        let rx = frames_from(&sink);
        forward_keyframe_requests(&src, track.ssrc(), session);

        // The RTP the SFU sends us, byte for byte, is what the depayloader wants.
        runtime::runtime().spawn({
            let src = src.clone();
            async move {
                while let Ok((packet, _)) = track.read_rtp().await {
                    let Ok(raw) = packet.marshal() else { continue };
                    if src.push_buffer(gst::Buffer::from_slice(raw)).is_err() {
                        break;
                    }
                }
                let _ = src.end_of_stream();
            }
        });

        play(&pipeline)?;
        Ok((Receiver(pipeline), rx))
    }

    /// The depayloader asks upstream for a keyframe (`GstForceKeyUnit`) when
    /// it sees a loss or starts mid-stream; upstream of `appsrc` is the SFU,
    /// so that becomes a PLI. At most one per half second: a burst of losses
    /// needs one keyframe, not one each.
    fn forward_keyframe_requests(
        src: &gst_app::AppSrc,
        ssrc: u32,
        session: Arc<gomon::CallSession>,
    ) {
        let Some(pad) = src.static_pad("src") else {
            return;
        };
        let last = std::sync::Mutex::new(None::<std::time::Instant>);
        pad.add_probe(gst::PadProbeType::EVENT_UPSTREAM, move |_, info| {
            let is_request = info
                .event()
                .is_some_and(|e| gst_video::UpstreamForceKeyUnitEvent::parse(e).is_ok());
            if is_request {
                let mut last = last.lock().unwrap();
                if last.is_none_or(|t| t.elapsed() >= Duration::from_millis(500)) {
                    *last = Some(std::time::Instant::now());
                    let session = session.clone();
                    runtime::runtime().spawn(async move { session.request_keyframe(ssrc).await });
                }
            }
            gst::PadProbeReturn::Ok
        });
    }

    /// Asks the desktop portal for a screen or window to share.
    ///
    /// Wayland has no other way in: an app cannot read the screen itself, it
    /// can only be handed a PipeWire node by the compositor after the user
    /// picks one.
    pub async fn pick_screen() -> Result<(u32, std::os::fd::OwnedFd), String> {
        use ashpd::desktop::screencast::{CursorMode, Screencast, SourceType};
        use ashpd::desktop::PersistMode;

        let proxy = Screencast::new().await.map_err(|e| e.to_string())?;
        let session = proxy.create_session().await.map_err(|e| e.to_string())?;
        proxy
            .select_sources(
                &session,
                CursorMode::Embedded,
                SourceType::Monitor | SourceType::Window,
                false,
                None,
                PersistMode::DoNot,
            )
            .await
            .map_err(|e| e.to_string())?;
        let response = proxy
            .start(&session, None)
            .await
            .map_err(|e| e.to_string())?
            .response()
            .map_err(|e| e.to_string())?;
        let stream = response
            .streams()
            .first()
            .ok_or("the portal returned no stream")?;
        let node_id = stream.pipe_wire_node_id();
        let fd = proxy
            .open_pipe_wire_remote(&session)
            .await
            .map_err(|e| e.to_string())?;
        Ok((node_id, fd))
    }

    /// The first camera GStreamer can really open.
    fn camera_source() -> Result<String, String> {
        // `MATRAS_CAMERA=videotestsrc is-live=true` for a machine with none.
        if let Ok(source) = std::env::var("MATRAS_CAMERA") {
            return Ok(source);
        }
        cameras()
            .into_iter()
            .next()
            .map(|(_, source)| source)
            .ok_or_else(|| "no camera is available".to_string())
    }

    /// The cameras GStreamer can really open: a name to show, and the source
    /// element to put in a pipeline.
    ///
    /// `v4l2src` on its own takes `/dev/video0`, which on a phone is as likely
    /// to be an ISP node as a camera — the PinePhone Pro answers there with
    /// "not a capture device". The device monitor asks the v4l2, libcamera and
    /// PipeWire providers what is actually attached instead of guessing.
    pub fn cameras() -> Vec<(String, String)> {
        if init().is_err() {
            return Vec::new();
        }
        let monitor = gst::DeviceMonitor::new();
        if monitor.add_filter(Some("Video/Source"), None).is_none() || monitor.start().is_err() {
            return Vec::new();
        }
        let devices = monitor.devices();
        monitor.stop();
        devices
            .into_iter()
            .filter_map(|device| {
                let factory = device
                    .create_element(None)
                    .ok()?
                    .factory()?
                    .name()
                    .to_string();
                // Only v4l2 needs the node spelled out; libcamera and
                // PipeWire sources address the camera themselves.
                let source = match device
                    .properties()
                    .and_then(|p| p.get::<String>("device.path").ok())
                {
                    Some(path) => format!("{factory} device={path}"),
                    None => factory,
                };
                Some((device.display_name().to_string(), source))
            })
            .collect()
    }

    /// The second branch of an outgoing pipeline's `tee`: a small RGBA copy
    /// for the self view, a few frames a second being plenty.
    const PREVIEW: &str = "t. ! queue leaky=downstream max-size-buffers=1 \
        ! videorate ! videoscale ! videoconvert \
        ! video/x-raw,format=RGBA,width=320,height=180,framerate=10/1,pixel-aspect-ratio=1/1 \
        ! appsink name=preview sync=false max-buffers=1 drop=true";

    fn camera_launch(source: &str) -> String {
        format!(
            "{source} ! videorate ! videoscale ! videoconvert \
             ! video/x-raw,width=640,height=480,framerate={MAX_FPS}/1 \
             ! tee name=t \
             ! queue leaky=downstream max-size-buffers=2 \
             ! vp8enc deadline=1 error-resilient=default keyframe-max-dist=60 \
               target-bitrate={CAMERA_BITRATE} \
             ! appsink name=out sync=false max-buffers=2 drop=true {PREVIEW}"
        )
    }

    fn screen_launch(fd: std::os::fd::RawFd, node_id: u32) -> String {
        format!(
            "pipewiresrc fd={fd} path={node_id} do-timestamp=true \
             ! videorate ! videoconvert ! video/x-raw,framerate={MAX_FPS}/1 \
             ! tee name=t \
             ! queue leaky=downstream max-size-buffers=2 \
             ! vp8enc deadline=1 error-resilient=default keyframe-max-dist=60 \
               target-bitrate={SCREEN_BITRATE} \
             ! appsink name=out sync=false max-buffers=2 drop=true {PREVIEW}"
        )
    }

    fn receive_launch(encoding: &str, decode: &str, payload_type: u8) -> String {
        format!(
            "appsrc name=in is-live=true format=time do-timestamp=true \
               caps=application/x-rtp,media=video,clock-rate=90000,\
encoding-name={encoding},payload={payload_type} \
             ! rtpjitterbuffer latency=150 do-lost=true ! {decode} ! videoconvert \
             ! appsink name=out caps=video/x-raw,format=RGBA \
               sync=false max-buffers=2 drop=true"
        )
    }

    fn build(launch: &str) -> Result<gst::Pipeline, String> {
        init()?;
        let pipeline = gst::parse::launch(launch)
            .map_err(|e| e.to_string())?
            .downcast::<gst::Pipeline>()
            .map_err(|_| "not a pipeline".to_string())?;
        // A pipeline that gives up reports it on its bus and nowhere else:
        // `set_state` returned Ok long before, so without this watch a decoder
        // that died is indistinguishable from a peer who sends nothing.
        if let Some(bus) = pipeline.bus() {
            let _ = bus.add_watch_local(|_, msg| {
                if let gst::MessageView::Error(err) = msg.view() {
                    tracing::warn!(
                        source = %msg.src().map(|s| s.path_string()).unwrap_or_default(),
                        error = %err.error(),
                        debug = %err.debug().unwrap_or_default(),
                        "a video pipeline failed",
                    );
                }
                gst::glib::ControlFlow::Continue
            });
        }
        Ok(pipeline)
    }

    fn play(pipeline: &gst::Pipeline) -> Result<(), String> {
        pipeline
            .set_state(gst::State::Playing)
            .map(|_| ())
            .map_err(|e| e.to_string())
    }

    fn element<T: IsA<gst::Element>>(pipeline: &gst::Pipeline, name: &str) -> Result<T, String> {
        pipeline
            .by_name(name)
            .ok_or_else(|| format!("no element named {name}"))?
            .downcast::<T>()
            .map_err(|_| format!("{name} is not the expected element type"))
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        /// Every pipeline here is a string, so a typo in an element name or a
        /// property value is only caught when someone starts a call. Parsing
        /// them is that check, minus the hardware.
        #[test]
        fn every_pipeline_parses() {
            init().expect("gstreamer failed to initialise");
            for launch in [
                camera_launch("v4l2src"),
                screen_launch(3, 42),
                receive_launch("VP8", "rtpvp8depay ! vp8dec", 96),
            ] {
                gst::parse::launch(&launch)
                    .unwrap_or_else(|e| panic!("{launch}\n\nfailed to parse: {e}"));
            }
        }
    }
}

#[cfg(all(test, feature = "video"))]
mod dock_tests {
    use super::*;

    /// A video docked in the sidebar fills its width and a click on it opens
    /// the stage; a floating one keeps its size and grows in place.
    #[test]
    fn docked_pip_click_opens_the_stage() {
        let ran = crate::gtk_test::run(|| {
            let opened = std::rc::Rc::new(std::cell::Cell::new(0));
            let group = gtk::gio::SimpleActionGroup::new();
            let action = gtk::gio::SimpleAction::new("call-stage", None);
            action.connect_activate({
                let opened = opened.clone();
                move |_, _| opened.set(opened.get() + 1)
            });
            group.add_action(&action);

            let container = gtk::Box::new(gtk::Orientation::Vertical, 0);
            container.insert_action_group("win", Some(&group));
            let (_tx, rx) = async_channel::unbounded();
            let feed = Feed::from_frames(rx);
            let click = |w: &gtk::Widget| {
                let gesture = w
                    .observe_controllers()
                    .into_iter()
                    .find_map(|c| c.ok()?.downcast::<gtk::GestureClick>().ok())
                    .expect("a click gesture");
                gesture.emit_by_name::<()>("released", &[&1i32, &0f64, &0f64]);
            };

            let floating = pip(&container, "Lena", &feed);
            assert_eq!(floating.widget.width_request(), PIP_WIDTH);
            click(&floating.widget);
            assert_eq!(floating.widget.width_request(), BIG_WIDTH, "grows in place");
            assert_eq!(opened.get(), 0);
            drop(floating);

            container.add_css_class("docked");
            let docked = pip(&container, "Lena", &feed);
            assert_eq!(docked.widget.width_request(), -1, "fills the sidebar");
            click(&docked.widget);
            assert_eq!(docked.widget.width_request(), -1, "does not grow");
            assert_eq!(opened.get(), 1, "opens the stage");
        });
        if !ran {
            eprintln!("no display: docked pip test skipped");
        }
    }
}
