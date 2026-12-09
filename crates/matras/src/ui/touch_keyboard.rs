//! The on-screen keyboard on the Nura phone (Phosh's OSK), for the message field (shoptalk #11).
//!
//! Ported from Bo's `nura-ui` crate (`~/projects/nura-design/crates/nura-ui/src/keyboard.rs`, the
//! same code Huddle uses), only the parts the composer needs:
//!
//! * On Phosh (text-input-v3 version 2), focus set by code never opens the keyboard; only a touch
//!   on the text itself does, or an explicit `sm.puri.OSK0.SetVisible(true)`. The field around the
//!   text (its padding, its rounded edges) is most of what a finger hits, and a tap there did
//!   nothing at all: no cursor, no keyboard.
//! * A first tap straight on the text while the field is not focused lets GTK show its cursor
//!   handle, and while that handle is up GTK 4.22 stops taking the window's new size, so the
//!   keyboard can cover the field (seen in Huddle on the phone, 2026-11-27). The first tap is
//!   taken here instead and opens the keyboard the same way.
//!
//! The Flatpak needs `--talk-name=sm.puri.OSK0`.

use gtk::prelude::*;
use gtk::{gdk, gio, glib};

/// Asks the on-screen keyboard to show (or hide), on a device with a touch screen.
pub fn osk_set_visible(visible: bool) {
    super::touch_debug::log(&format!("osk visible={visible}"));
    if !super::has_touchscreen() {
        return;
    }
    gio::bus_get(gio::BusType::Session, gio::Cancellable::NONE, move |bus| {
        let Ok(bus) = bus else { return };
        bus.call(
            Some("sm.puri.OSK0"),
            "/sm/puri/OSK0",
            "sm.puri.OSK0",
            "SetVisible",
            Some(&(visible,).to_variant()),
            None,
            gio::DBusCallFlags::NO_AUTO_START,
            1000,
            gio::Cancellable::NONE,
            |_| {},
        );
    });
}

/// Asks the on-screen keyboard to finish the word being typed (autocorrect
/// it and commit it), then calls `done`, whether or not a keyboard answered
/// (homefront #11: the last word of a message was never corrected). The
/// keyboard gets 150 ms; an absent or older keyboard is not an error here.
pub fn finish_word(done: impl FnOnce() + 'static) {
    finish_word_on(Some("sm.puri.OSK0"), gio::BusType::Session, done)
}

/// [`finish_word`] against any bus and name (the tests use a private one).
pub(crate) fn finish_word_on(
    name: Option<&str>,
    bus_type: gio::BusType,
    done: impl FnOnce() + 'static,
) {
    let done = std::rc::Rc::new(std::cell::RefCell::new(Some(
        Box::new(done) as Box<dyn FnOnce()>
    )));
    let finish = {
        let done = done.clone();
        move |what: &str| {
            if let Some(f) = done.borrow_mut().take() {
                super::touch_debug::log(&format!("finish-word: {what}"));
                f();
            }
        }
    };
    let name = name.map(str::to_string);
    gio::bus_get(bus_type, gio::Cancellable::NONE, move |bus| {
        let Ok(bus) = bus else {
            finish("no session bus");
            return;
        };
        bus.call(
            name.as_deref(),
            "/sm/puri/OSK0",
            "sm.puri.OSK0",
            "FinishWord",
            None,
            None,
            gio::DBusCallFlags::NO_AUTO_START,
            150,
            gio::Cancellable::NONE,
            move |reply| {
                finish(if reply.is_ok() {
                    "done"
                } else {
                    "no keyboard answer"
                })
            },
        );
    });
}

/// Makes a tap anywhere on `area` (the field drawn around `text`) put the cursor in `text` and
/// open the keyboard. Once the keyboard is up and the field focused, taps go to the text as
/// usual (moving the cursor, selecting).
pub fn tap_to_type(area: &impl IsA<gtk::Widget>, text: &gtk::TextView) {
    let tap = gtk::GestureClick::new();
    tap.set_propagation_phase(gtk::PropagationPhase::Capture);
    let view = text.downgrade();
    tap.connect_pressed(move |gesture, _, x, y| {
        let Some(view) = view.upgrade() else { return };
        // Buttons inside the field (the emoji button) keep their own taps.
        let on_button = gesture
            .widget()
            .and_then(|w| w.pick(x, y, gtk::PickFlags::DEFAULT))
            .is_some_and(|hit| {
                hit.is::<gtk::Button>() || hit.ancestor(gtk::Button::static_type()).is_some()
            });
        if on_button {
            super::touch_debug::log("tap-to-type: on a button, left alone");
            return;
        }
        // Keyboard really up: the window is short (about 546 of 753 px on the phone). Focus
        // alone is not enough, a field can keep focus with the keyboard down.
        let short = view
            .root()
            .and_downcast::<gtk::Window>()
            .is_some_and(|w| w.height() > 0 && w.height() < 640);
        if view.has_focus() && short {
            super::touch_debug::log("tap-to-type: focused and keyboard up, tap goes to the text");
            return;
        }
        // On the phone every tap counts as a finger, whatever GTK reports
        // the device as: a tap misread as a pointer, on a field that already
        // had focus, used to return here with no keyboard (shoptalk #11).
        let touch = super::has_touchscreen()
            || gesture
                .current_event_device()
                .is_some_and(|d| d.source() == gdk::InputSource::Touchscreen);
        if !touch && view.has_focus() {
            return;
        }
        super::touch_debug::log(&format!(
            "tap-to-type: taking it (touch={touch} focused={} window_h={} mapped={} sensitive={} can_focus={} focusable={})",
            view.has_focus(),
            view.root().and_downcast::<gtk::Window>().map(|w| w.height()).unwrap_or(-1),
            view.is_mapped(),
            view.is_sensitive(),
            view.can_focus(),
            view.is_focusable(),
        ));
        if touch {
            // The keyboard starts its slide at once, in parallel with the focus move.
            gesture.set_state(gtk::EventSequenceState::Claimed);
            osk_set_visible(true);
        }
        // Focus moved away and back makes the input method (text-input-v3)
        // start afresh for this field, even if it thought it had it already.
        if view.has_focus() {
            if let Some(root) = view.root() {
                gtk::prelude::RootExt::set_focus(&root, None::<&gtk::Widget>);
            }
        }
        let grabbed = view.grab_focus();
        view.reset_im_context();
        super::touch_debug::log(&format!("tap-to-type: grab_focus={grabbed} has_focus={}", view.has_focus()));
        // At the end of the text, where people continue typing.
        let buffer = view.buffer();
        if !touch || buffer.char_count() == 0 {
            buffer.place_cursor(&buffer.end_iter());
        }
        let v = view.downgrade();
        glib::idle_add_local_once(move || {
            if let Some(v) = v.upgrade() {
                if touch {
                    osk_set_visible(true);
                }
                if !v.has_focus() {
                    v.grab_focus();
                }
            }
        });
        // Check the keyboard really came up (the window gets shorter); ask
        // once more if it did not.
        if touch {
            let v = view.downgrade();
            glib::timeout_add_local_once(std::time::Duration::from_millis(600), move || {
                let Some(v) = v.upgrade() else { return };
                let h = v.root().and_downcast::<gtk::Window>().map(|w| w.height()).unwrap_or(-1);
                let up = h > 0 && h < 640;
                super::touch_debug::log(&format!(
                    "tap-to-type: after 600 ms keyboard_up={up} window_h={h} has_focus={}",
                    v.has_focus()
                ));
                if !up {
                    if !v.has_focus() {
                        v.grab_focus();
                    }
                    osk_set_visible(true);
                }
            });
        }
    });
    area.add_controller(tap);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use std::rc::Rc;

    const XML: &str =
        r#"<node><interface name="sm.puri.OSK0"><method name="FinishWord"/></interface></node>"#;

    /// Runs the default main context until `done` is set or 3 s pass.
    fn wait(done: &Rc<Cell<bool>>) {
        let ctx = glib::MainContext::default();
        let start = std::time::Instant::now();
        while !done.get() && start.elapsed() < std::time::Duration::from_secs(3) {
            ctx.iteration(false);
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
    }

    /// One test, so the private bus and its environment are not shared
    /// between threads.
    #[test]
    fn finish_word_reaches_the_keyboard_and_carries_on_without_one() {
        let ctx = glib::MainContext::default();
        let _guard = ctx.acquire().unwrap();
        let bus = gio::TestDBus::new(gio::TestDBusFlags::NONE);
        bus.up();
        // The same connection the app code gets from `bus_get`.
        let conn = gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE).unwrap();

        // No keyboard on the bus: done still comes, quickly.
        let done = Rc::new(Cell::new(false));
        let d = done.clone();
        let t0 = std::time::Instant::now();
        finish_word_on(Some("sm.puri.OSK0"), gio::BusType::Session, move || {
            d.set(true)
        });
        wait(&done);
        assert!(done.get(), "no keyboard must not stop the send");
        assert!(t0.elapsed() < std::time::Duration::from_millis(1500));

        // A keyboard that answers: FinishWord is called, then done.
        let node = gio::DBusNodeInfo::for_xml(XML).unwrap();
        let called = Rc::new(Cell::new(0));
        let c = called.clone();
        let _reg = conn
            .register_object("/sm/puri/OSK0", &node.interfaces()[0])
            .method_call(move |_, _, _, _, method, _, invocation| {
                if method == "FinishWord" {
                    c.set(c.get() + 1);
                }
                invocation.return_value(None);
            })
            .build()
            .unwrap();
        let me = conn.unique_name().unwrap().to_string();
        let done = Rc::new(Cell::new(false));
        let d = done.clone();
        finish_word_on(Some(&me), gio::BusType::Session, move || d.set(true));
        wait(&done);
        assert!(done.get());
        assert_eq!(called.get(), 1, "the keyboard got FinishWord");
        bus.down();
    }
}
