//! `MATRAS_BENCH=1` (matras-nura #2): after sign-in, drive the app through the
//! same steps a person takes on the phone and time each one, then quit.
//!
//! Each step prints one line to stderr, `BENCH {json}`:
//!
//! * `startup`: process start to the first frame after the server answered.
//! * `back` / `open`: leave a conversation for the channel list, open the next
//!   one (the same `SelectChannel` a tap on a sidebar row sends). The first round
//!   opens channels never seen this session (fetch included), the second opens
//!   them again once more than the kept views have passed (rows built again,
//!   no fetch), the third goes back and forth between two kept ones.
//! * `scroll`: a 2 s fling up through the open conversation.
//! * `type`: thirty keystrokes into the composer, one every 120 ms.
//! * `send`: one message, until the row is on screen.
//!
//! Per step: `cpu_ms` is main-thread CPU time (from `/proc/thread-self/schedstat`,
//! nanosecond exact), `first_ms` is when the first frame after the action was
//! on screen, `settle_ms` the end of the last frame before 400 ms of quiet,
//! `frames`, `worst_ms` (longest frame), `layout_ms` / `paint_ms` (summed over
//! the frames), `rows` / `rows_ms` (message rows built and the time spent
//! building them).
//!
//! `MATRAS_BENCH_CHANNELS=id,id,...` picks the channels (default: the team's
//! open channels by name, six of them). Run it against the fake server
//! (`matras-testserver`) with a fake account, never a real one.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::{Duration, Instant};

use adw::prelude::*;
use gtk::glib;
use serde_json::{json, Value};

use super::{Action, Ui};

pub fn enabled() -> bool {
    std::env::var_os("MATRAS_BENCH").is_some()
}

thread_local! {
    static ROWS: Cell<(u64, Duration)> = const { Cell::new((0, Duration::ZERO)) };
}

/// Called by the feed for every message row it builds.
pub fn row_built(took: Duration) {
    ROWS.with(|r| {
        let (n, t) = r.get();
        r.set((n + 1, t + took));
    });
}

fn rows() -> (u64, Duration) {
    ROWS.with(Cell::get)
}

/// Main-thread CPU time so far, in nanoseconds.
fn cpu_ns() -> u64 {
    std::fs::read_to_string("/proc/thread-self/schedstat")
        .ok()
        .and_then(|s| s.split_whitespace().next()?.parse().ok())
        .unwrap_or(0)
}

/// Seconds since boot, as `/proc/uptime` and the process start time count them.
fn uptime_s() -> f64 {
    std::fs::read_to_string("/proc/uptime")
        .ok()
        .and_then(|s| s.split_whitespace().next()?.parse().ok())
        .unwrap_or(0.0)
}

fn process_age_ms() -> f64 {
    // Field 22 of /proc/self/stat, after the parenthesised command name.
    let start_ticks: f64 = std::fs::read_to_string("/proc/self/stat")
        .ok()
        .and_then(|s| {
            let rest = s.rsplit_once(')')?.1.to_string();
            rest.split_whitespace().nth(19)?.parse().ok()
        })
        .unwrap_or(0.0);
    // USER_HZ is 100 on every Linux we build for.
    (uptime_s() - start_ticks / 100.0) * 1000.0
}

#[derive(Clone, Copy)]
struct Frame {
    start: Instant,
    layout: Instant,
    paint: Instant,
    end: Instant,
}

#[derive(Default)]
struct Recorder {
    frames: RefCell<Vec<Frame>>,
    current: Cell<Option<(Instant, Option<Instant>, Option<Instant>)>>,
}

fn record(window: &adw::ApplicationWindow) -> Rc<Recorder> {
    let rec = Rc::new(Recorder::default());
    let clock = window
        .frame_clock()
        .expect("a presented window has a frame clock");
    clock.connect_before_paint({
        let rec = rec.clone();
        move |_| rec.current.set(Some((Instant::now(), None, None)))
    });
    // Connected after GTK's own handlers, so these mark the end of each phase.
    clock.connect_layout({
        let rec = rec.clone();
        move |_| {
            if let Some((s, _, p)) = rec.current.get() {
                rec.current.set(Some((s, Some(Instant::now()), p)));
            }
        }
    });
    clock.connect_paint({
        let rec = rec.clone();
        move |_| {
            if let Some((s, l, _)) = rec.current.get() {
                rec.current.set(Some((s, l, Some(Instant::now()))));
            }
        }
    });
    clock.connect_after_paint({
        let rec = rec.clone();
        move |_| {
            if let Some((start, layout, paint)) = rec.current.take() {
                let end = Instant::now();
                let layout = layout.unwrap_or(start);
                let paint = paint.unwrap_or(layout);
                rec.frames.borrow_mut().push(Frame {
                    start,
                    layout,
                    paint,
                    end,
                });
            }
        }
    });
    rec
}

async fn sleep(ms: u64) {
    glib::timeout_future(Duration::from_millis(ms)).await;
}

fn ms(d: Duration) -> f64 {
    (d.as_secs_f64() * 10_000.0).round() / 10.0
}

/// Waits until no frame has been drawn for `quiet` (or `limit` passed), and
/// returns the frames drawn since `t0`.
async fn settle(rec: &Recorder, t0: Instant, quiet: Duration, limit: Duration) -> Vec<Frame> {
    loop {
        sleep(50).await;
        let now = Instant::now();
        let last = rec.frames.borrow().last().map(|f| f.end);
        let quiet_now = last.is_none_or(|end| end < t0 || now - end >= quiet);
        let any = last.is_some_and(|end| end >= t0);
        if (quiet_now && (any || now - t0 > quiet * 3)) || now - t0 > limit {
            break;
        }
    }
    rec.frames
        .borrow()
        .iter()
        .filter(|f| f.start >= t0)
        .copied()
        .collect()
}

fn report(step: &str, extra: Value) {
    eprintln!("BENCH {}", json!({ "step": step, "data": extra }));
}

/// Runs `action` and measures it until the window is quiet again.
async fn measure(rec: &Recorder, step: &str, detail: &str, action: impl FnOnce()) -> f64 {
    let (rows0, row_t0) = rows();
    let cpu0 = cpu_ns();
    let t0 = Instant::now();
    action();
    let sync = t0.elapsed();
    let frames = settle(rec, t0, Duration::from_millis(400), Duration::from_secs(10)).await;
    let cpu = cpu_ns().saturating_sub(cpu0) as f64 / 1e6;
    let (rows1, row_t1) = rows();
    let first = frames.first().map(|f| ms(f.end - t0));
    let settle_ms = frames.last().map(|f| ms(f.end - t0));
    let worst = frames
        .iter()
        .map(|f| f.end - f.start)
        .max()
        .unwrap_or_default();
    let layout: Duration = frames.iter().map(|f| f.layout - f.start).sum();
    let paint: Duration = frames.iter().map(|f| f.paint - f.layout).sum();
    report(
        step,
        json!({
            "detail": detail,
            "sync_ms": ms(sync),
            "first_ms": first,
            "settle_ms": settle_ms,
            "cpu_ms": (cpu * 10.0).round() / 10.0,
            "frames": frames.len(),
            "worst_ms": ms(worst),
            "layout_ms": ms(layout),
            "paint_ms": ms(paint),
            "rows": rows1 - rows0,
            "rows_ms": ms(row_t1 - row_t0),
            // When each frame started, from the action (ms).
            "at": frames.iter().map(|f| ms(f.start - t0).round()).collect::<Vec<_>>(),
        }),
    );
    cpu
}

fn pick_channels(ui: &Ui) -> Vec<(String, String)> {
    let st = ui.state.borrow();
    if let Ok(list) = std::env::var("MATRAS_BENCH_CHANNELS") {
        return list
            .split(',')
            .filter(|s| !s.is_empty())
            .map(|id| {
                let name = st
                    .channel(id)
                    .map(|c| c.display_name.clone())
                    .unwrap_or_default();
                (id.to_string(), name)
            })
            .collect();
    }
    let team = st.current_team.clone().unwrap_or_default();
    let mut list: Vec<(String, String)> = st
        .channels
        .values()
        .filter(|c| c.team_id == team && c.r#type == mattermost_api::models::ChannelType::Open)
        .map(|c| (c.id.clone(), c.display_name.clone()))
        .collect();
    list.sort_by(|a, b| a.1.to_lowercase().cmp(&b.1.to_lowercase()));
    let n = std::env::var("MATRAS_BENCH_N")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(6);
    list.truncate(n);
    list
}

/// Starts the routine once the session's first data is in. Called from
/// `bootstrap`, right after the first full redraw.
pub fn start(ui: Rc<Ui>) {
    let window = ui.window.clone();
    glib::MainContext::default().spawn_local(async move {
        // The window may not have a frame clock until it is mapped.
        while window.frame_clock().is_none() {
            sleep(20).await;
        }
        let rec = record(&window);
        // Startup: process start to the first frame that shows the server's data.
        let t0 = Instant::now();
        let first = settle(&rec, t0, Duration::from_millis(1), Duration::from_secs(5)).await;
        let age_now = process_age_ms();
        let first_end = first.first().map(|f| f.end).unwrap_or(t0);
        report(
            "startup",
            json!({
                "first_data_frame_ms": (age_now - ms(Instant::now() - first_end)).round(),
                // Main-thread CPU since the process started: work, as opposed
                // to waiting for a reason to draw.
                "cpu_ms": (cpu_ns() as f64 / 1e6).round(),
                "waited_for_frame_ms": ms(first_end - t0).round(),
            }),
        );
        // Let pictures, unread counts and the websocket land.
        sleep(3000).await;
        let _ = settle(
            &rec,
            Instant::now(),
            Duration::from_millis(600),
            Duration::from_secs(8),
        )
        .await;

        let channels = pick_channels(&ui);
        report(
            "channels",
            json!(channels.iter().map(|c| &c.1).collect::<Vec<_>>()),
        );
        let open = |id: &str| {
            let ui = ui.clone();
            let id = id.to_string();
            move || ui.dispatch(Action::SelectChannel(id))
        };
        let back = || {
            let ui = ui.clone();
            move || ui.split.set_show_content(false)
        };

        for (round, label) in [(0, "first"), (1, "again")] {
            let _ = round;
            for (id, name) in &channels {
                measure(&rec, "back", label, back()).await;
                measure(&rec, "open", &format!("{label}:{name}"), open(id)).await;
            }
        }
        if channels.len() >= 2 {
            let a = &channels[channels.len() - 2];
            let b = &channels[channels.len() - 1];
            for _ in 0..3 {
                for (id, name) in [a, b] {
                    measure(&rec, "back", "return", back()).await;
                    measure(&rec, "open", &format!("return:{name}"), open(id)).await;
                }
            }
        }

        // The slide alone (same conversation back on screen) and a switch
        // without the slide, to tell the page animation from the switch.
        if channels.len() >= 2 {
            let a = &channels[channels.len() - 2];
            let b = &channels[channels.len() - 1];
            for _ in 0..3 {
                measure(&rec, "back", "slide", back()).await;
                measure(&rec, "slide", "same conversation", {
                    let ui = ui.clone();
                    move || ui.split.set_show_content(true)
                })
                .await;
            }
            for _ in 0..3 {
                for (id, name) in [a, b] {
                    measure(&rec, "inplace", name, open(id)).await;
                }
            }
        }

        // Scroll: a fling up through the conversation, 3000 px in 2 s, easing out.
        if let Some(adj) = ui.chat.bench_adjustment() {
            let from = adj.value();
            let to = (from - 3000.0).max(0.0);
            let done = Rc::new(Cell::new(false));
            let (rows0, row_t0) = rows();
            let cpu0 = cpu_ns();
            let t0 = Instant::now();
            ui.window.add_tick_callback({
                let done = done.clone();
                move |_, _| {
                    let p = (t0.elapsed().as_secs_f64() / 2.0).min(1.0);
                    let eased = 1.0 - (1.0 - p).powi(3);
                    adj.set_value(from + (to - from) * eased);
                    if p >= 1.0 {
                        done.set(true);
                        glib::ControlFlow::Break
                    } else {
                        glib::ControlFlow::Continue
                    }
                }
            });
            while !done.get() {
                sleep(50).await;
            }
            let frames = settle(&rec, t0, Duration::from_millis(400), Duration::from_secs(5)).await;
            let cpu = cpu_ns().saturating_sub(cpu0) as f64 / 1e6;
            let (rows1, row_t1) = rows();
            let mut gaps: Vec<f64> = frames
                .windows(2)
                .map(|w| ms(w[1].start - w[0].start))
                .collect();
            gaps.sort_by(f64::total_cmp);
            let pct = |p: f64| gaps.get(((gaps.len() as f64 - 1.0) * p) as usize).copied();
            let worst = frames
                .iter()
                .map(|f| f.end - f.start)
                .max()
                .unwrap_or_default();
            report(
                "scroll",
                json!({
                    "px": from - to,
                    "frames": frames.len(),
                    "cpu_ms": (cpu * 10.0).round() / 10.0,
                    "gap_p50_ms": pct(0.5),
                    "gap_p95_ms": pct(0.95),
                    "gap_max_ms": gaps.last(),
                    "worst_ms": ms(worst),
                    "over_33ms": gaps.iter().filter(|g| **g > 33.4).count(),
                    "rows": rows1 - rows0,
                    "rows_ms": ms(row_t1 - row_t0),
                }),
            );
        }

        // Typing: thirty keystrokes, 120 ms apart; latency is keystroke to the
        // end of the next frame.
        {
            ui.chat.focus_composer();
            sleep(800).await;
            let text = "the quick brown fox jumps over";
            let mut lat = Vec::new();
            let cpu0 = cpu_ns();
            for i in 1..=text.len() {
                let n0 = rec.frames.borrow().len();
                let t0 = Instant::now();
                ui.chat.set_composer_text(&text[..i]);
                let mut waited = 0;
                while rec.frames.borrow().len() == n0 && waited < 1000 {
                    sleep(2).await;
                    waited += 2;
                }
                if let Some(f) = rec.frames.borrow().get(n0) {
                    lat.push(ms(f.end - t0));
                }
                sleep(120).await;
            }
            let cpu = cpu_ns().saturating_sub(cpu0) as f64 / 1e6;
            lat.sort_by(f64::total_cmp);
            report(
                "type",
                json!({
                    "keys": text.len(),
                    "cpu_ms": (cpu * 10.0).round() / 10.0,
                    "lat_p50_ms": lat.get(lat.len() / 2),
                    "lat_max_ms": lat.last(),
                }),
            );
            ui.chat.set_composer_text("");
            gtk::prelude::GtkWindowExt::set_focus(&ui.window, None::<&gtk::Widget>);
            sleep(500).await;
        }

        // Send: one message, until the window is quiet.
        measure(&rec, "send", "one line", || {
            ui.send_message("Bench message, please ignore".into(), None)
        })
        .await;

        eprintln!("BENCH done");
        sleep(300).await;
        std::process::exit(0);
    });
}
