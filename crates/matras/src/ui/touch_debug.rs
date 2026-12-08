//! `SHOPTALK_DEBUG_TOUCH=1`: a plain log of what a finger does, for problems
//! that show on the phone but not in the VM (shoptalk #11, #16).
//!
//! Written to `touch-debug.log` in the app's data folder (in the Flatpak,
//! `~/.var/app/<app id>/data/touch-debug.log`) and to stderr. One line each:
//!
//! * `touch begin|end|cancel <ms> <x> <y> seq=<n> on=<widget chain>`: where the
//!   finger went down or up, and the widgets under it, innermost first.
//! * `moved <list> <from> -> <to>` after each touch: which lists the touch
//!   scrolled. A drag with no `moved` line is one something else took.
//! * `focus <widget chain>`: keyboard focus moved.
//! * `window <w>x<h>`: the window changed size (the keyboard opening or
//!   closing shrinks or grows it).
//! * `osk visible=<bool>`: the app asked the on-screen keyboard to show/hide.
//! * `tap-to-type <decision>`: what the message field did with a tap.
//! * `text +<n> chars in <field>`: text reached a field (typed or committed by
//!   the keyboard), counted, never logged.
//! * `preedit <field> <len>`: the keyboard is composing in a field.
//!
//! Costs nothing when the variable is not set.

use std::cell::RefCell;
use std::io::Write;
use std::sync::OnceLock;

use gtk::glib;
use gtk::prelude::*;

pub fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("SHOPTALK_DEBUG_TOUCH").is_some())
}

thread_local! {
    static FILE: RefCell<Option<std::fs::File>> = RefCell::new({
        if enabled() {
            let path = glib::user_data_dir().join("touch-debug.log");
            std::fs::OpenOptions::new().create(true).append(true).open(path).ok()
        } else {
            None
        }
    });
    static LISTS: RefCell<Vec<(&'static str, glib::WeakRef<gtk::ScrolledWindow>, f64)>> =
        const { RefCell::new(Vec::new()) };
}

pub fn log(line: &str) {
    if !enabled() {
        return;
    }
    let ms = glib::monotonic_time() / 1000;
    let line = format!("TD {ms} {line}");
    eprintln!("{line}");
    FILE.with(|f| {
        if let Some(f) = f.borrow_mut().as_mut() {
            let _ = writeln!(f, "{line}");
        }
    });
}

/// The widget and its ancestors up to the window, innermost first, as
/// `Type.css-class` (at most 10, so a line stays readable).
pub fn chain(widget: Option<gtk::Widget>) -> String {
    let mut out = Vec::new();
    let mut w = widget;
    while let Some(widget) = w {
        if widget.is::<gtk::Window>() || out.len() >= 10 {
            break;
        }
        let mut name = widget.type_().name().to_string();
        let classes = widget.css_classes();
        if let Some(c) = classes.iter().find(|c| !c.is_empty()) {
            name.push('.');
            name.push_str(c);
        }
        out.push(name);
        w = widget.parent();
    }
    if out.is_empty() {
        "-".into()
    } else {
        out.join("<")
    }
}

/// Lists whose movement each touch reports.
pub fn watch_scroll(name: &'static str, scroller: &gtk::ScrolledWindow) {
    if enabled() {
        LISTS.with(|l| l.borrow_mut().push((name, scroller.downgrade(), 0.0)));
    }
}

/// Logs a text field's input: text arriving and keyboard composition.
pub fn watch_text(name: &'static str, view: &gtk::TextView) {
    if !enabled() {
        return;
    }
    view.buffer().connect_insert_text(move |_, _, text| {
        log(&format!("text +{} chars in {name}", text.chars().count()));
    });
    view.connect_preedit_changed(move |_, preedit| {
        log(&format!("preedit {name} {}", preedit.chars().count()));
    });
    view.connect_has_focus_notify(move |v| {
        log(&format!("has-focus {name} {}", v.has_focus()));
    });
}

/// Touches, focus and size for the whole window.
pub fn attach(window: &impl IsA<gtk::Window>) {
    if !enabled() {
        return;
    }
    let window = window.as_ref().clone();
    log(&format!(
        "start touchscreen={} version={}",
        super::has_touchscreen(),
        env!("CARGO_PKG_VERSION")
    ));

    let input = gtk::EventControllerLegacy::new();
    input.set_propagation_phase(gtk::PropagationPhase::Capture);
    let picker = window.downgrade();
    input.connect_event(move |_, event| {
        use gtk::gdk::EventType as T;
        let kind = match event.event_type() {
            T::TouchBegin => "touch begin",
            T::TouchEnd => "touch end",
            T::TouchCancel => "touch cancel",
            T::ButtonPress => "press",
            T::ButtonRelease => "release",
            _ => return glib::Propagation::Proceed,
        };
        let (x, y) = event.position().unwrap_or((-1.0, -1.0));
        // Touches carry a sequence (one per finger); a mouse does not.
        let seq = {
            use glib::translate::ToGlibPtr;
            let s = event.event_sequence();
            let ptr: *mut gtk::gdk::ffi::GdkEventSequence = s.to_glib_none().0;
            if ptr.is_null() {
                "-".to_string()
            } else {
                format!("{:x}", ptr as usize & 0xffff)
            }
        };
        let on = picker
            .upgrade()
            .and_then(|w| w.pick(x, y, gtk::PickFlags::DEFAULT));
        let source = event
            .device()
            .map(|d| format!("{:?}", d.source()))
            .unwrap_or_default();
        log(&format!(
            "{kind} {} {x:.0} {y:.0} seq={seq} src={source} on={}",
            event.time(),
            chain(on)
        ));
        if matches!(event.event_type(), T::TouchBegin | T::ButtonPress) {
            LISTS.with(|l| {
                for (_, w, start) in l.borrow_mut().iter_mut() {
                    if let Some(s) = w.upgrade() {
                        *start = s.vadjustment().value();
                    }
                }
            });
        }
        if matches!(
            event.event_type(),
            T::TouchEnd | T::TouchCancel | T::ButtonRelease
        ) {
            // Kinetic scrolling goes on after the finger lifts; look once it
            // has had a moment, so a fling counts as moving.
            glib::timeout_add_local_once(std::time::Duration::from_millis(400), || {
                let mut any = false;
                LISTS.with(|l| {
                    for (name, w, start) in l.borrow().iter() {
                        let Some(s) = w.upgrade() else { continue };
                        if !s.is_mapped() {
                            continue;
                        }
                        let now = s.vadjustment().value();
                        if (now - start).abs() >= 1.0 {
                            any = true;
                            log(&format!("moved {name} {start:.0} -> {now:.0}"));
                        }
                    }
                });
                if !any {
                    log("moved none");
                }
            });
        }
        glib::Propagation::Proceed
    });
    window.add_controller(input);

    window.connect_focus_widget_notify(|w| {
        log(&format!(
            "focus {}",
            chain(gtk::prelude::GtkWindowExt::focus(w))
        ));
    });
    window.connect_realize(|w| {
        if let Some(surface) = w.surface() {
            surface.connect_layout(|_, width, height| {
                log(&format!("window {width}x{height}"));
            });
        }
    });
}
