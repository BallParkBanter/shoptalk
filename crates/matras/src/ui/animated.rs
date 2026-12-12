//! Animated image playback for pictures: advance frames while mapped.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, SystemTime};

use gtk::gdk;
use gtk::gdk_pixbuf::{Pixbuf, PixbufAnimation, PixbufAnimationIter, PixbufLoader};
use gtk::glib;
use gtk::prelude::*;

/// Larger payloads show only the first frame.
const MAX_BYTES: usize = 8 * 1024 * 1024;
/// Frames wider or taller than this show only the first frame.
const MAX_DIMENSION: i32 = 1024;
/// Delays below this are replaced with `FALLBACK_DELAY`.
const MIN_DELAY: Duration = Duration::from_millis(20);
const FALLBACK_DELAY: Duration = Duration::from_millis(100);

/// Data key holding the animation [`animate`] attached to a picture.
const ATTACHED: &str = "animated-helper-attached";

#[derive(Default)]
struct AnimationState {
    active: bool,
    source_id: Option<glib::SourceId>,
    map_handler: Option<glib::SignalHandlerId>,
    unmap_handler: Option<glib::SignalHandlerId>,
    destroy_handler: Option<glib::SignalHandlerId>,
}

/// Play `bytes` (an animated image, e.g. GIF) on `picture`.
///
/// First-frame-only when the image is static, oversized (> 8 MB), larger than
/// 1024 px in either dimension, or `gtk-enable-animations` is false; static
/// formats (PNG, JPEG) show their single frame.
///
/// Calling `animate` again on the same picture stops the previous animation
/// and runs the new bytes.
///
/// The frame timer holds only a weak reference to `picture` and is cancelled
/// on unmap or destroy.
pub fn animate(picture: &gtk::Picture, bytes: &[u8]) {
    animate_keyed(picture, "", bytes)
}

/// The same, keeping the decoded animation for `key` (the file id): a chat row is rebuilt when
/// it scrolls back into view, and decoding a GIF again each time would cost CPU and battery.
/// The last few are kept; an empty key never caches.
pub fn animate_keyed(picture: &gtk::Picture, key: &str, bytes: &[u8]) {
    replace_previous(picture);

    // Oversized payloads show only the first frame, decoded on its own
    // instead of building the full multi-frame animation.
    if bytes.len() > MAX_BYTES {
        if let Some(frame) = first_frame_of(bytes) {
            picture.set_paintable(Some(&gdk::Texture::for_pixbuf(&frame)));
        }
        return;
    }

    let Some(animation) = decode(key, bytes) else {
        return;
    };

    let first_frame_only = first_frame_only_policy(
        animation.is_static_image(),
        bytes.len(),
        animation.width(),
        animation.height(),
        animations_enabled(),
    );
    if first_frame_only {
        let first_frame = animation.iter(None).pixbuf();
        picture.set_paintable(Some(&gdk::Texture::for_pixbuf(&first_frame)));
        return;
    }

    let state = Rc::new(RefCell::new(AnimationState::default()));

    let map_handler = picture.connect_map({
        let animation = animation.clone();
        let state = Rc::clone(&state);
        move |picture| start(picture, &animation, &state)
    });
    let unmap_handler = picture.connect_unmap({
        let state = Rc::clone(&state);
        move |_picture| stop(&state)
    });
    let destroy_handler = picture.connect_destroy({
        let state = Rc::clone(&state);
        move |_picture| stop(&state)
    });

    state.borrow_mut().map_handler = Some(map_handler);
    state.borrow_mut().unmap_handler = Some(unmap_handler);
    state.borrow_mut().destroy_handler = Some(destroy_handler);

    // Keep the state reachable from the picture so a later `animate` call can
    // tear this animation down. `set_data` does not store type information;
    // only this module reads and writes the key, always with this type.
    unsafe {
        picture.set_data(ATTACHED, Rc::clone(&state));
    }

    if picture.is_mapped() {
        start(picture, &animation, &state);
    }
}

/// Stop the animation previously attached to `picture`, if any, so a second
/// `animate` call re-runs with the new bytes instead of being ignored.
fn replace_previous(picture: &gtk::Picture) {
    // `steal_data` does not store type information; only this module reads
    // and writes the key, always with the same type.
    let Some(state) = (unsafe { picture.steal_data::<Rc<RefCell<AnimationState>>>(ATTACHED) })
    else {
        return;
    };

    let source_id;
    let map_handler;
    let unmap_handler;
    let destroy_handler;
    {
        let mut state = state.borrow_mut();
        state.active = false;
        source_id = state.source_id.take();
        map_handler = state.map_handler.take();
        unmap_handler = state.unmap_handler.take();
        destroy_handler = state.destroy_handler.take();
    }

    if let Some(source_id) = source_id {
        source_id.remove();
    }
    for handler in [map_handler, unmap_handler, destroy_handler].into_iter().flatten() {
        picture.disconnect(handler);
    }
}

/// Decode only the first frame of `bytes` (e.g. of an oversized GIF) without
/// retaining the rest of the animation.
fn first_frame_of(bytes: &[u8]) -> Option<Pixbuf> {
    let data = glib::Bytes::from(bytes);
    let stream = gtk::gio::MemoryInputStream::from_bytes(&data);
    Pixbuf::from_stream(&stream, None::<&gtk::gio::Cancellable>).ok()
}

thread_local! {
    static DECODED: RefCell<Vec<(String, PixbufAnimation)>> = const { RefCell::new(Vec::new()) };
}
const KEEP_DECODED: usize = 4;

/// The animation for these bytes, from the small cache when `key` was decoded before.
/// Static formats come back as a one-frame animation (is_static_image), shown still.
fn decode(key: &str, bytes: &[u8]) -> Option<PixbufAnimation> {
    if !key.is_empty() {
        let hit = DECODED.with(|d| d.borrow().iter().find(|(k, _)| k == key).map(|(_, a)| a.clone()));
        if hit.is_some() {
            return hit;
        }
    }
    let animation = load_loader(bytes)?.animation()?;
    if !key.is_empty() {
        DECODED.with(|d| {
            let mut d = d.borrow_mut();
            d.retain(|(k, _)| k != key);
            d.push((key.to_string(), animation.clone()));
            while d.len() > KEEP_DECODED {
                d.remove(0);
            }
        });
    }
    Some(animation)
}

fn load_loader(bytes: &[u8]) -> Option<PixbufLoader> {
    let loader = PixbufLoader::new();
    loader.write(bytes).ok()?;
    loader.close().ok()?;
    Some(loader)
}

fn animations_enabled() -> bool {
    gtk::Settings::default()
        .map(|settings| settings.property::<bool>("gtk-enable-animations"))
        .unwrap_or(true)
}

/// First-frame-only policy, split out so it can be tested without a display.
fn first_frame_only_policy(
    static_image: bool,
    len: usize,
    width: i32,
    height: i32,
    animations_enabled: bool,
) -> bool {
    static_image
        || len > MAX_BYTES
        || width > MAX_DIMENSION
        || height > MAX_DIMENSION
        || !animations_enabled
}

fn start(
    picture: &gtk::Picture,
    animation: &PixbufAnimation,
    state: &Rc<RefCell<AnimationState>>,
) {
    if state.borrow().active {
        return;
    }
    state.borrow_mut().active = true;

    let iter = Rc::new(RefCell::new(animation.iter(None)));
    schedule(picture.downgrade(), iter, Rc::clone(state), Duration::ZERO);
}

fn stop(state: &Rc<RefCell<AnimationState>>) {
    let source_id = {
        let mut state = state.borrow_mut();
        state.active = false;
        state.source_id.take()
    };
    if let Some(source_id) = source_id {
        source_id.remove();
    }
}

fn schedule(
    picture_weak: glib::WeakRef<gtk::Picture>,
    iter: Rc<RefCell<PixbufAnimationIter>>,
    state: Rc<RefCell<AnimationState>>,
    delay: Duration,
) {
    if !state.borrow().active {
        return;
    }

    let state_cb = Rc::clone(&state);
    let id = glib::timeout_add_local_once(delay, move || {
        state_cb.borrow_mut().source_id = None;

        if !state_cb.borrow().active {
            return;
        }
        let Some(picture) = picture_weak.upgrade() else {
            state_cb.borrow_mut().active = false;
            return;
        };

        let delay = {
            let iter_guard = iter.borrow_mut();
            iter_guard.advance(SystemTime::now());
            set_frame(&picture, &iter_guard);
            iter_guard.delay_time()
        };
        // No delay = this frame stays forever (a GIF that plays once has ended): stop the
        // timer instead of redrawing the same frame every 100 ms (battery).
        let Some(delay) = delay else {
            state_cb.borrow_mut().active = false;
            return;
        };
        schedule(picture_weak.clone(), iter, state_cb, clamped_delay(Some(delay)));
    });

    state.borrow_mut().source_id = Some(id);
}

fn set_frame(picture: &gtk::Picture, iter: &PixbufAnimationIter) {
    picture.set_paintable(Some(&gdk::Texture::for_pixbuf(&iter.pixbuf())));
}

fn clamped_delay(delay: Option<Duration>) -> Duration {
    match delay {
        Some(delay) if delay >= MIN_DELAY => delay,
        _ => FALLBACK_DELAY,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delays_below_the_floor_fall_back_to_one_hundred_ms() {
        assert_eq!(clamped_delay(None), FALLBACK_DELAY);
        assert_eq!(clamped_delay(Some(Duration::from_millis(19))), FALLBACK_DELAY);
    }

    #[test]
    fn delays_at_or_above_the_floor_are_kept() {
        assert_eq!(
            clamped_delay(Some(Duration::from_millis(20))),
            Duration::from_millis(20)
        );
        assert_eq!(
            clamped_delay(Some(Duration::from_secs(1))),
            Duration::from_secs(1)
        );
    }

    #[test]
    fn first_frame_only_when_static_oversized_too_large_or_disabled() {
        assert!(first_frame_only_policy(true, 100, 100, 100, true));
        assert!(first_frame_only_policy(false, MAX_BYTES + 1, 100, 100, true));
        assert!(first_frame_only_policy(false, 100, MAX_DIMENSION + 1, 100, true));
        assert!(first_frame_only_policy(false, 100, 100, MAX_DIMENSION + 1, true));
        assert!(first_frame_only_policy(false, 100, 100, 100, false));
    }

    #[test]
    fn animates_when_small_and_enabled() {
        assert!(!first_frame_only_policy(false, 100, 100, 100, true));
        assert!(!first_frame_only_policy(false, MAX_BYTES, MAX_DIMENSION, MAX_DIMENSION, true));
    }
}
