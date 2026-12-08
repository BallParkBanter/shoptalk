//! `SHOPTALK_FRAMELOG=1` (shoptalk #16): a log of every frame, every touch and
//! key, and named marks where the app reacts, so `scripts/speed-gate.sh` can
//! measure what a person feels with real touch input: tap to the frame that
//! answers it, how long each frame took, and whether a swipe moved the list.
//!
//! One line per event on stderr, all times on the monotonic clock in
//! microseconds (GDK's event times are the same clock in milliseconds):
//!
//! * `FL frame <start_us> <end_us> <work_us> <app_us> <draw_us> <rows> <rows_us>`:
//!   a frame from its start to the end of painting: all of it, the app's part
//!   (up to the end of layout), the drawing (snapshot and render), and the
//!   message rows built for it with the time they took.
//! * `FL input <kind> <time_us> <x> <y>`: touch-begin, touch-end, press, key.
//! * `FL mark <time_us> <name>`: the app did something a person waits for.
//! * `FL scroll <time_us> <name> <value>`: a list moved.
//!
//! Costs nothing when the variable is not set: every entry point checks a
//! cached flag first.

use std::cell::Cell;
use std::sync::OnceLock;

use gtk::glib;
use gtk::prelude::*;

pub fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("SHOPTALK_FRAMELOG").is_some())
}

fn now_us() -> i64 {
    glib::monotonic_time()
}

thread_local! {
    /// Message rows built since the last frame ended, and the time spent.
    static ROWS: Cell<(u32, i64)> = const { Cell::new((0, 0)) };
}

/// A message row was built (counted into the next frame's line).
pub fn row_built(us: i64) {
    if enabled() {
        ROWS.with(|r| {
            let (n, t) = r.get();
            r.set((n + 1, t + us));
        });
    }
}

/// Something the app did that a person is waiting to see.
pub fn mark(name: &str) {
    if enabled() {
        eprintln!("FL mark {} {name}", now_us());
    }
}

thread_local! {
    /// The watched lists, so each touch can say where they stood.
    static WATCHED: std::cell::RefCell<Vec<(&'static str, glib::WeakRef<gtk::ScrolledWindow>)>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// Logs a list's scroll position as it moves (one line per change).
pub fn watch_scroll(name: &'static str, scroller: &gtk::ScrolledWindow) {
    super::touch_debug::watch_scroll(name, scroller);
    if !enabled() {
        return;
    }
    WATCHED.with(|w| w.borrow_mut().push((name, scroller.downgrade())));
    let adjustment = scroller.vadjustment();
    let on_screen = scroller.downgrade();
    adjustment.connect_value_changed(move |adj| {
        if !on_screen.upgrade().is_some_and(|s| s.is_mapped()) {
            return;
        }
        eprintln!("FL scroll {} {name} {:.0}", now_us(), adj.value());
    });
}

/// Frames and input for the whole window.
pub fn attach(window: &impl IsA<gtk::Window>) {
    if !enabled() {
        return;
    }
    // When this process started, on the same clock (USER_HZ is 100).
    let start_ticks: f64 = std::fs::read_to_string("/proc/self/stat")
        .ok()
        .and_then(|s| {
            s.rsplit_once(')')?
                .1
                .split_whitespace()
                .nth(19)?
                .parse()
                .ok()
        })
        .unwrap_or(0.0);
    let uptime: f64 = std::fs::read_to_string("/proc/uptime")
        .ok()
        .and_then(|s| s.split_whitespace().next()?.parse().ok())
        .unwrap_or(0.0);
    let age_us = ((uptime - start_ticks / 100.0) * 1e6) as i64;
    eprintln!("FL mark {} process-start", now_us() - age_us);
    mark("window-built");
    let window = window.as_ref().clone();

    // Input, seen before any widget handles it.
    let input = gtk::EventControllerLegacy::new();
    input.set_propagation_phase(gtk::PropagationPhase::Capture);
    let picker = window.downgrade();
    input.connect_event(move |_, event| {
        let kind = match event.event_type() {
            gtk::gdk::EventType::TouchBegin => Some("touch-begin"),
            gtk::gdk::EventType::TouchEnd => Some("touch-end"),
            gtk::gdk::EventType::ButtonPress => Some("press"),
            gtk::gdk::EventType::KeyPress => Some("key"),
            _ => None,
        };
        if let Some(kind) = kind {
            let (x, y) = event.position().unwrap_or((-1.0, -1.0));
            eprintln!(
                "FL input {kind} {} {x:.0} {y:.0}",
                i64::from(event.time()) * 1000
            );
            // What a touch lands on, innermost first: when a swipe does not
            // scroll, this says which widget had it.
            if kind == "touch-begin" {
                // Where each mapped list stood: at an end, a swipe has
                // nothing to move.
                WATCHED.with(|w| {
                    for (name, scroller) in w.borrow().iter() {
                        if let Some(scroller) = scroller.upgrade().filter(|s| s.is_mapped()) {
                            let adj = scroller.vadjustment();
                            if adj.page_size() > 0.0 {
                                eprintln!(
                                    "FL scrollpos {name} {:.0} {:.0} {:.0} {:.0}",
                                    adj.value(),
                                    adj.lower(),
                                    adj.upper(),
                                    adj.page_size()
                                );
                            }
                        }
                    }
                });
                if let Some(w) = picker.upgrade() {
                    let mut chain = Vec::new();
                    let mut at = w.pick(x, y, gtk::PickFlags::DEFAULT);
                    while let Some(widget) = at {
                        let classes = widget.css_classes().join(".");
                        chain.push(format!(
                            "{}{}{}",
                            widget.type_().name(),
                            if classes.is_empty() { "" } else { "." },
                            classes
                        ));
                        if chain.len() >= 8 {
                            break;
                        }
                        at = widget.parent();
                    }
                    eprintln!("FL pick {}", chain.join(" < "));
                }
            }
        }
        glib::Propagation::Proceed
    });
    window.add_controller(input);

    // Frames. GDK's own handlers for each phase were connected before ours,
    // so ours run after its work in that phase: "before-paint" is the frame's
    // start, our "layout" handler marks the end of layout (the app's work:
    // animations, kinetic scrolling, CSS, sizes), and "after-paint" the end of
    // drawing (snapshot and render, which a VM does in software).
    let attach_clock = move |clock: gtk::gdk::FrameClock| {
        let start = std::rc::Rc::new(Cell::new(0i64));
        let laid = std::rc::Rc::new(Cell::new(0i64));
        clock.connect_before_paint({
            let start = start.clone();
            move |_| start.set(now_us())
        });
        clock.connect_layout({
            let laid = laid.clone();
            move |_| laid.set(now_us())
        });
        clock.connect_after_paint(move |_| {
            let end = now_us();
            let began = start.replace(0);
            let began = if began == 0 { end } else { began };
            let laid = laid.replace(0).clamp(began, end);
            let (rows, rows_us) = ROWS.with(|r| r.replace((0, 0)));
            eprintln!(
                "FL frame {began} {end} {} {} {} {rows} {rows_us}",
                end - began,
                laid - began,
                end - laid
            );
        });
    };
    if let Some(clock) = window.frame_clock() {
        attach_clock(clock);
    } else {
        let done = std::rc::Rc::new(Cell::new(false));
        window.connect_map(move |w| {
            if done.replace(true) {
                return;
            }
            if let Some(clock) = w.frame_clock() {
                attach_clock(clock);
            }
        });
    }
}
