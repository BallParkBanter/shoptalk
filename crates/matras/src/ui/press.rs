//! Copy of nura-ui's `press` module (nura-design crates/nura-ui/src/press.rs; Shoptalk does not
//! depend on nura-ui), plus a propagation phase. Keep the two in step.
//!
//! Press and hold that gives way to scrolling (backroom #20), the way an iPhone list behaves:
//!
//! * The finger has to **rest** for the hold to count. Once the hold time is up, the menu opens
//!   only if the finger has been still for the last [`STILL_MS`] (moved less than [`STILL_PX`]).
//!   A finger that is already on its way (press, pause about 0.4 s, then drag) keeps waiting.
//! * Moving more than GTK's drag threshold (`gtk-dnd-drag-threshold`, about 8 px, clamped to
//!   4..10) before the hold fires cancels it. The gesture never claims the finger before that,
//!   so the scrolled window takes the drag and the list scrolls with the finger.
//! * When the hold fires, the gesture claims the finger: the list under it stops following
//!   (the menu owns the touch) and the row's tap does not also fire on release.
//! * When a scroll takes the finger, the row loses its hover and pressed look (it would
//!   otherwise stay lit while the list moves under the finger).
//!
//! GTK's own `GtkGestureLongPress` only had the second rule. Its timer fired at 0.42 s even
//! when the finger had just started to move, so "press, pause, drag" opened the menu.
//!
//! ```ignore
//! press::LongPress::new().on_fire(move |x, y| open_menu(x, y)).attach(&row);
//! ```
//!
//! [`Hold`] is the timing logic alone (no GTK), so it is unit tested.

#![allow(dead_code)]

use gtk::glib;
use gtk::prelude::*;
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::Rc;

/// Hold time: 0.42 s (DESIGN-SYSTEM.md, Gestures).
pub const DELAY_MS: u64 = 420;
/// The finger counts as resting when it moved less than this (logical px) ...
pub const STILL_PX: f64 = 2.0;
/// ... over this long.
pub const STILL_MS: u64 = 100;
/// How often a hold that is due but still moving checks again.
const RECHECK_MS: u64 = 16;

/// What the hold logic wants done.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Step {
    /// Nothing yet; check again at this time (ms).
    WaitUntil(u64),
    /// Open the menu now.
    Fire,
    /// The finger moved too far: give the touch to the list.
    Cancel,
    /// Already fired or cancelled.
    Done,
}

/// The timing logic of one press, fed with times in ms and positions in logical px.
#[derive(Debug, Clone)]
pub struct Hold {
    delay: u64,
    slop: f64,
    start: (f64, f64),
    down_at: u64,
    /// Recent positions, oldest first; the oldest one is at or before `now - STILL_MS`.
    trail: VecDeque<(u64, f64, f64)>,
    over: bool,
}

impl Hold {
    /// A finger went down at `(x, y)` at time `t`. `slop` is the drag threshold in px.
    pub fn down(t: u64, x: f64, y: f64, delay: u64, slop: f64) -> Hold {
        let mut trail = VecDeque::new();
        trail.push_back((t, x, y));
        Hold {
            delay,
            slop,
            start: (x, y),
            down_at: t,
            trail,
            over: false,
        }
    }

    /// The finger moved to `(x, y)` (widget coordinates, same as `down`).
    pub fn motion(&mut self, t: u64, x: f64, y: f64) -> Step {
        if self.over {
            return Step::Done;
        }
        self.trail.push_back((t, x, y));
        self.prune(t);
        if (x - self.start.0).hypot(y - self.start.1) > self.slop {
            self.over = true;
            return Step::Cancel;
        }
        Step::WaitUntil(self.due())
    }

    /// The timer went off at `t`.
    pub fn tick(&mut self, t: u64) -> Step {
        if self.over {
            return Step::Done;
        }
        if t < self.due() {
            return Step::WaitUntil(self.due());
        }
        self.prune(t);
        if self.resting() {
            self.over = true;
            Step::Fire
        } else {
            Step::WaitUntil(t + RECHECK_MS)
        }
    }

    /// The finger lifted or the touch went elsewhere.
    pub fn end(&mut self) {
        self.over = true;
    }

    pub fn is_over(&self) -> bool {
        self.over
    }

    fn due(&self) -> u64 {
        self.down_at + self.delay
    }

    /// Keep one point at or before `t - STILL_MS` (where the finger was then) and all after it.
    fn prune(&mut self, t: u64) {
        let edge = t.saturating_sub(STILL_MS);
        while self.trail.len() > 1 && self.trail[1].0 <= edge {
            self.trail.pop_front();
        }
    }

    /// Every point of the last STILL_MS is within STILL_PX of where the finger is now.
    fn resting(&self) -> bool {
        let Some(&(_, x, y)) = self.trail.back() else {
            return true;
        };
        self.trail
            .iter()
            .all(|&(_, px, py)| (px - x).hypot(py - y) < STILL_PX)
    }
}

/// GTK's drag threshold in logical px, clamped to 4..10 (the scroller claims the finger there).
pub fn drag_threshold(w: &impl IsA<gtk::Widget>) -> f64 {
    f64::from(w.as_ref().settings().gtk_dnd_drag_threshold()).clamp(4.0, 10.0)
}

fn now_ms() -> u64 {
    (glib::monotonic_time() / 1000).max(0) as u64
}

type XY = Box<dyn Fn(f64, f64)>;

#[derive(Default)]
struct Hooks {
    accept: Option<Box<dyn Fn(f64, f64) -> bool>>,
    fire: Option<XY>,
    begin: Option<XY>,
    release: Option<Box<dyn Fn(bool)>>,
}

/// A press and hold on one widget. Build it, then [`attach`](LongPress::attach).
pub struct LongPress {
    delay: u64,
    touch_only: bool,
    phase: gtk::PropagationPhase,
    hooks: Hooks,
}

impl Default for LongPress {
    fn default() -> Self {
        LongPress::new()
    }
}

impl LongPress {
    /// Touch only, 0.42 s.
    pub fn new() -> LongPress {
        LongPress {
            delay: DELAY_MS,
            touch_only: true,
            phase: gtk::PropagationPhase::Bubble,
            hooks: Hooks::default(),
        }
    }

    /// Hold time in ms (default [`DELAY_MS`]).
    pub fn delay_ms(mut self, ms: u64) -> Self {
        self.delay = ms;
        self
    }

    /// Also answer a held mouse button (default: touch only).
    pub fn touch_only(mut self, on: bool) -> Self {
        self.touch_only = on;
        self
    }

    /// Propagation phase of the gesture (default bubble).
    pub fn phase(mut self, phase: gtk::PropagationPhase) -> Self {
        self.phase = phase;
        self
    }

    /// The hold fired at `(x, y)` (widget coordinates). The finger is claimed first.
    pub fn on_fire(mut self, f: impl Fn(f64, f64) + 'static) -> Self {
        self.hooks.fire = Some(Box::new(f));
        self
    }

    /// Asked when the hold is due: `false` lets it go without claiming the finger (nothing
    /// under it, for example). Default: always yes.
    pub fn accept(mut self, f: impl Fn(f64, f64) -> bool + 'static) -> Self {
        self.hooks.accept = Some(Box::new(f));
        self
    }

    /// The finger went down (for a "being held" look).
    pub fn on_begin(mut self, f: impl Fn(f64, f64) + 'static) -> Self {
        self.hooks.begin = Some(Box::new(f));
        self
    }

    /// The press is over: `true` after the hold fired, `false` when it was a tap, a scroll or
    /// cancelled (undo the "being held" look).
    pub fn on_release(mut self, f: impl Fn(bool) + 'static) -> Self {
        self.hooks.release = Some(Box::new(f));
        self
    }

    /// Put it on `w`. Returns the gesture so it can be grouped with a click.
    pub fn attach(self, w: &impl IsA<gtk::Widget>) -> gtk::GestureDrag {
        let g = gtk::GestureDrag::new();
        g.set_touch_only(self.touch_only);
        g.set_propagation_phase(self.phase);
        let st = Rc::new(State {
            hold: RefCell::new(None),
            timer: RefCell::new(None),
            fired: Cell::new(false),
            delay: self.delay,
            hooks: self.hooks,
        });
        let gw = g.downgrade();
        let s = st.clone();
        g.connect_drag_begin(move |g, x, y| {
            s.stop_timer();
            let slop = g.widget().map(|w| drag_threshold(&w)).unwrap_or(8.0);
            let t = now_ms();
            s.hold.replace(Some(Hold::down(t, x, y, s.delay, slop)));
            s.fired.set(false);
            if let Some(f) = &s.hooks.begin {
                f(x, y);
            }
            s.arm(&gw, t + s.delay);
        });
        let s = st.clone();
        g.connect_drag_update(move |g, dx, dy| {
            let Some((x0, y0)) = g.start_point() else {
                return;
            };
            let step = s
                .hold
                .borrow_mut()
                .as_mut()
                .map(|h| h.motion(now_ms(), x0 + dx, y0 + dy));
            if step == Some(Step::Cancel) {
                s.stop_timer();
                // Not ours: let the scroller (which claims at the same threshold) have it.
                g.set_state(gtk::EventSequenceState::Denied);
                if let Some(w) = g.widget() {
                    unlight(&w);
                }
                s.finish(false);
            }
        });
        let s = st.clone();
        g.connect_drag_end(move |_, _, _| {
            s.stop_timer();
            let fired = s.fired.get();
            s.finish(fired);
        });
        let s = st.clone();
        g.connect_cancel(move |g, _| {
            s.stop_timer();
            // A scroll took the finger: the row must not stay lit while the list moves.
            if !s.fired.get() {
                if let Some(w) = g.widget() {
                    unlight(&w);
                }
            }
            let fired = s.fired.get();
            s.finish(fired);
        });
        w.as_ref().add_controller(g.clone());
        g
    }
}

struct State {
    hold: RefCell<Option<Hold>>,
    timer: RefCell<Option<glib::SourceId>>,
    fired: Cell<bool>,
    delay: u64,
    hooks: Hooks,
}

impl State {
    fn stop_timer(&self) {
        if let Some(id) = self.timer.take() {
            id.remove();
        }
    }

    /// Run the release hook once per press.
    fn finish(&self, fired: bool) {
        if self.hold.borrow_mut().take().is_some() {
            if let Some(f) = &self.hooks.release {
                f(fired);
            }
        }
    }

    fn arm(self: &Rc<Self>, g: &glib::WeakRef<gtk::GestureDrag>, at: u64) {
        let wait = at.saturating_sub(now_ms());
        let (s, g) = (Rc::downgrade(self), g.clone());
        let id = glib::timeout_add_local_once(std::time::Duration::from_millis(wait), move || {
            let (Some(s), Some(g)) = (s.upgrade(), g.upgrade()) else {
                return;
            };
            s.timer.take();
            let step = s.hold.borrow_mut().as_mut().map(|h| h.tick(now_ms()));
            match step {
                Some(Step::WaitUntil(t)) => s.arm(&g.downgrade(), t),
                Some(Step::Fire) => {
                    let Some((x, y)) = g.start_point() else {
                        return;
                    };
                    if s.hooks.accept.as_ref().is_some_and(|f| !f(x, y)) {
                        return;
                    }
                    s.fired.set(true);
                    g.set_state(gtk::EventSequenceState::Claimed);
                    if let Some(f) = &s.hooks.fire {
                        f(x, y);
                    }
                }
                _ => {}
            }
        });
        self.timer.replace(Some(id));
    }
}

/// Clear the hover and pressed look from `w` and its parents up to the scrolled window.
fn unlight(w: &gtk::Widget) {
    let mut c = Some(w.clone());
    while let Some(x) = c {
        if x.is::<gtk::ScrolledWindow>() {
            break;
        }
        x.unset_state_flags(gtk::StateFlags::PRELIGHT | gtk::StateFlags::ACTIVE);
        c = x.parent();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SLOP: f64 = 8.0;

    /// Feed a finger path: hold still for `hold` ms, then move `speed` px/ms straight up, in
    /// 8 ms steps (like holddrag.py), ticking the timer as the app would. What happened first?
    fn run(hold: u64, speed: f64, total: u64) -> Step {
        let mut h = Hold::down(0, 100.0, 500.0, DELAY_MS, SLOP);
        let mut next = DELAY_MS;
        let mut t = 0;
        while t <= total {
            if t >= next {
                match h.tick(t) {
                    Step::WaitUntil(n) => next = n,
                    s => return s,
                }
            }
            if t > hold && t % 8 == 0 {
                let y = 500.0 - speed * (t - hold) as f64;
                if let s @ (Step::Cancel | Step::Fire) = h.motion(t, 100.0, y) {
                    return s;
                }
            }
            t += 1;
        }
        Step::Done
    }

    #[test]
    fn still_hold_fires_at_the_delay() {
        let mut h = Hold::down(1000, 10.0, 10.0, DELAY_MS, SLOP);
        assert_eq!(
            h.tick(1000 + DELAY_MS - 1),
            Step::WaitUntil(1000 + DELAY_MS)
        );
        assert_eq!(h.tick(1000 + DELAY_MS), Step::Fire);
        assert_eq!(h.tick(1000 + DELAY_MS + 50), Step::Done);
    }

    #[test]
    fn hold_then_drag_scrolls() {
        // backroom #20: press, rest 0.4 s, drag 1000 phone px (333 logical) over 2 s.
        assert_eq!(run(400, 333.0 / 2000.0, 3000), Step::Cancel);
        // A slow drag (50 px a second, about 1 cm on the phone) after a 0.35 s rest.
        assert_eq!(run(350, 0.05, 3000), Step::Cancel);
    }

    #[test]
    fn quick_drag_scrolls() {
        assert_eq!(run(30, 1.0, 1000), Step::Cancel);
    }

    #[test]
    fn still_long_enough_then_drag_fires() {
        // Resting well past the delay is a real hold: the menu, even if the finger moves later.
        assert_eq!(run(600, 0.2, 2000), Step::Fire);
        // Resting for (nearly) the whole delay is a hold too: under 2 px moved at 0.42 s.
        assert_eq!(run(415, 333.0 / 2000.0, 3000), Step::Fire);
    }

    #[test]
    fn tremor_still_fires() {
        let mut h = Hold::down(0, 50.0, 50.0, DELAY_MS, SLOP);
        for (i, t) in (20..DELAY_MS).step_by(20).enumerate() {
            let j = if i % 2 == 0 { 0.6 } else { -0.6 };
            assert!(matches!(
                h.motion(t, 50.0 + j, 50.0 - j),
                Step::WaitUntil(_)
            ));
        }
        assert_eq!(h.tick(DELAY_MS), Step::Fire);
    }

    #[test]
    fn moving_finger_waits_then_fires_once_it_rests() {
        // Drifts 6 px (under the threshold) from 380 to 440 ms, then rests at y 6.
        let mut h = Hold::down(0, 0.0, 0.0, DELAY_MS, SLOP);
        for t in (380..=420).step_by(10) {
            h.motion(t, 0.0, (t - 380) as f64 / 10.0);
        }
        assert!(matches!(h.tick(DELAY_MS), Step::WaitUntil(_)));
        h.motion(430, 0.0, 5.0);
        h.motion(440, 0.0, 6.0);
        // At 529 ms the finger was at y 4 (420 ms) within the last 100 ms: 2 px, still moving.
        assert!(matches!(h.tick(529), Step::WaitUntil(_)));
        // From 530 ms the last 100 ms start at y 5: resting.
        assert_eq!(h.tick(530), Step::Fire);
    }

    #[test]
    fn past_threshold_cancels_once() {
        let mut h = Hold::down(0, 0.0, 0.0, DELAY_MS, SLOP);
        assert!(matches!(h.motion(50, 0.0, 5.0), Step::WaitUntil(_)));
        assert_eq!(h.motion(60, 0.0, 8.5), Step::Cancel);
        assert_eq!(h.motion(70, 0.0, 20.0), Step::Done);
        assert_eq!(h.tick(DELAY_MS), Step::Done);
    }

    #[test]
    fn lift_ends_it() {
        let mut h = Hold::down(0, 0.0, 0.0, DELAY_MS, SLOP);
        h.end();
        assert!(h.is_over());
        assert_eq!(h.tick(DELAY_MS), Step::Done);
    }
}
