//! The buttons and menus under a bot's card: Stop on a working card, the
//! answers on a question card (shoptalk #42).
//!
//! A bot edits its working card every few seconds, and each edit rebuilds the
//! message row. So what a tap started is kept here, by post, and not in the
//! widgets: a rebuilt row shows the same button still busy.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::time::{Duration, Instant};

use adw::prelude::*;
use gtk::glib;
use mattermost_api::models::{AttachmentAction, MessageAttachment, Post};

use crate::emoji;

/// How long a card stays busy when the bot never changes it.
const BUSY_FOR: Duration = Duration::from_secs(10);
/// A finger that never came up (its button went away some other way).
const FINGER_FOR: Duration = Duration::from_secs(3);
/// An open menu holds its card still, but not forever.
const MENU_FOR: Duration = Duration::from_secs(60);

/// A menu is a field, not a button: nearly as wide as a phone's card.
const MENU_WIDTH: i32 = 260;

/// What was tapped.
#[derive(Debug, Clone)]
pub struct CardTap {
    pub post_id: String,
    pub action_id: String,
    /// The chosen option's value; empty for a button.
    pub option: String,
    pub cookie: String,
}

struct Waiting {
    action_id: String,
    /// The buttons the card had when tapped. Other buttons mean the bot has
    /// answered, even if one of them has the same id.
    buttons: String,
    until: Instant,
}

/// Cards with a tap on its way, by post id.
#[derive(Default)]
struct Busy(HashMap<String, Waiting>);

impl Busy {
    /// False when the card already has a tap on its way.
    fn start(&mut self, post: &str, action: &str, buttons: &str, now: Instant) -> bool {
        if self.on(post, buttons, now).is_some() {
            return false;
        }
        self.0.insert(
            post.to_string(),
            Waiting {
                action_id: action.to_string(),
                buttons: buttons.to_string(),
                until: now + BUSY_FOR,
            },
        );
        true
    }

    /// The action this card is waiting for.
    fn on(&mut self, post: &str, buttons: &str, now: Instant) -> Option<String> {
        let w = self.0.get(post)?;
        if w.until <= now || w.buttons != buttons {
            self.0.remove(post);
            return None;
        }
        Some(w.action_id.clone())
    }
}

/// A drawn row of buttons, so a finished tap can give them back in place.
struct Drawn {
    post_id: String,
    buttons: String,
    row: glib::WeakRef<adw::WrapBox>,
    /// Action id, its button, its spinner.
    each: Vec<(String, glib::WeakRef<gtk::Widget>, glib::WeakRef<gtk::Spinner>)>,
}

thread_local! {
    static BUSY: RefCell<Busy> = RefCell::default();
    static DRAWN: RefCell<Vec<Drawn>> = RefCell::default();
    static FINGER: RefCell<Option<(String, Instant)>> = const { RefCell::new(None) };
}

/// The post's buttons as one string, to tell whether the bot changed them.
fn buttons_of(post: &Post) -> String {
    post.attachments()
        .iter()
        .flat_map(|card| card.actions.iter())
        .map(|a| format!("{}\u{1}{}\u{2}", a.id, a.name))
        .collect()
}

/// Marks the card busy. False when a tap is already on its way.
pub fn start(post: &Post, action_id: &str) -> bool {
    let now = Instant::now();
    if !BUSY.with_borrow_mut(|b| b.start(&post.id, action_id, &buttons_of(post), now)) {
        return false;
    }
    show(&post.id);
    let id = post.id.clone();
    glib::timeout_add_local_once(BUSY_FOR + Duration::from_millis(50), move || show(&id));
    true
}

/// The tap failed: the card's buttons work again.
pub fn finish(post_id: &str) {
    BUSY.with_borrow_mut(|b| b.0.remove(post_id));
    show(post_id);
}

/// Brings every drawn copy of this card (channel, thread) up to date.
fn show(post_id: &str) {
    DRAWN.with_borrow_mut(|drawn| {
        drawn.retain(|d| d.row.upgrade().is_some());
        for d in drawn.iter().filter(|d| d.post_id == post_id) {
            let busy = BUSY.with_borrow_mut(|b| b.on(post_id, &d.buttons, Instant::now()));
            for (id, button, spinner) in &d.each {
                if let (Some(button), Some(spinner)) = (button.upgrade(), spinner.upgrade()) {
                    button.set_sensitive(busy.is_none());
                    let mine = busy.as_deref() == Some(id);
                    spinner.set_visible(mine);
                    spinner.set_spinning(mine);
                    // Over the name, which keeps its room: no button moves.
                    if let Some(name) = spinner.prev_sibling() {
                        name.set_opacity(if mine { 0.3 } else { 1.0 });
                    }
                }
            }
        }
    });
}

/// Whether a finger is down on one of this post's buttons, or its menu is open.
pub fn finger_on(post_id: &str) -> bool {
    FINGER.with_borrow(|f| {
        f.as_ref()
            .is_some_and(|(id, until)| id == post_id && *until > Instant::now())
    })
}

fn finger_down(post_id: &str, hold: Duration) {
    FINGER.set(Some((post_id.to_string(), Instant::now() + hold)));
}

fn finger_up() {
    FINGER.set(None);
}

/// `:rocket: Go` with the emoji drawn; what is not an emoji stays as written.
fn with_emoji(name: &str) -> String {
    let mut out = String::new();
    let mut rest = name;
    while let Some(start) = rest.find(':') {
        let after = &rest[start + 1..];
        let found = after.find(':').and_then(|end| match emoji::resolve(&after[..end]) {
            emoji::Rendered::Unicode(glyph) if !glyph.is_empty() => Some((glyph, end)),
            _ => None,
        });
        out.push_str(&rest[..start]);
        match found {
            Some((glyph, end)) => {
                out.push_str(glyph);
                rest = &after[end + 1..];
            }
            None => {
                out.push(':');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

fn style_class(style: &str) -> &'static str {
    match style {
        "primary" => "ca-primary",
        "danger" => "ca-danger",
        "good" | "success" => "ca-good",
        "warning" => "ca-warning",
        _ => "ca-default",
    }
}

/// A name in full: it wraps inside its button, never "…".
fn name_label(text: &str) -> gtk::Label {
    gtk::Label::builder()
        .label(with_emoji(text))
        .wrap(true)
        .wrap_mode(gtk::pango::WrapMode::WordChar)
        .build()
}

/// The buttons under `card`, or `None` when it has none.
pub fn row(post: &Post, card: &MessageAttachment, tap: &Rc<dyn Fn(CardTap)>) -> Option<gtk::Widget> {
    let actions: Vec<&AttachmentAction> = card.usable_actions().collect();
    if actions.is_empty() {
        return None;
    }
    let row = adw::WrapBox::builder()
        .child_spacing(8)
        .line_spacing(8)
        .margin_top(2)
        .build();
    let mut each = Vec::new();
    for action in actions {
        let (button, spinner) = draw(post, action, tap);
        each.push((action.id.clone(), button.downgrade(), spinner.downgrade()));
        row.append(&button);
    }
    DRAWN.with_borrow_mut(|drawn| {
        drawn.retain(|d| d.row.upgrade().is_some());
        drawn.push(Drawn {
            post_id: post.id.clone(),
            buttons: buttons_of(post),
            row: row.downgrade(),
            each,
        });
    });
    show(&post.id);
    Some(row.upcast())
}

/// One action: a holder (made insensitive while the card is busy), its spinner.
fn draw(
    post: &Post,
    action: &AttachmentAction,
    tap: &Rc<dyn Fn(CardTap)>,
) -> (gtk::Widget, gtk::Spinner) {
    let spinner = gtk::Spinner::builder()
        .visible(false)
        .halign(gtk::Align::Center)
        .valign(gtk::Align::Center)
        .width_request(20)
        .height_request(20)
        .build();
    let inside = gtk::Box::builder()
        .spacing(8)
        .halign(gtk::Align::Center)
        .build();
    let face = gtk::Overlay::builder().child(&inside).build();
    face.add_overlay(&spinner);
    let name = name_label(&action.name);
    inside.append(&name);
    let send = {
        let (tap, post_id) = (tap.clone(), post.id.clone());
        let (action_id, cookie) = (action.id.clone(), action.cookie.clone());
        move |option: &str| {
            tap(CardTap {
                post_id: post_id.clone(),
                action_id: action_id.clone(),
                option: option.to_string(),
                cookie: cookie.clone(),
            })
        }
    };
    let button: gtk::Widget = if action.r#type == "select" {
        inside.set_halign(gtk::Align::Fill);
        name.set_hexpand(true);
        name.set_xalign(0.0);
        inside.append(&gtk::Image::from_icon_name("pan-down-symbolic"));
        let m = menu(post, action, &face, send);
        m.add_css_class("card-menu");
        // As wide as the card, so it gets a line of its own.
        m.set_width_request(MENU_WIDTH);
        m.upcast()
    } else {
        let b = gtk::Button::builder().child(&face).build();
        b.connect_clicked(move |_| send(""));
        b.add_css_class("card-action");
        b.add_css_class(style_class(&action.style));
        hold_still(b.upcast_ref(), &post.id);
        b.upcast()
    };
    button.set_sensitive(!action.disabled);
    // Busy is shown on the holder, so an action the bot itself disabled stays so.
    let holder = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    holder.append(&button);
    (holder.upcast(), spinner)
}

/// While a finger is on the button, the card is not rebuilt under it.
fn hold_still(button: &gtk::Widget, post_id: &str) {
    let click = gtk::GestureClick::new();
    click.set_propagation_phase(gtk::PropagationPhase::Capture);
    let id = post_id.to_string();
    click.connect_pressed(move |_, _, _, _| finger_down(&id, FINGER_FOR));
    click.connect_released(|_, _, _, _| finger_up());
    click.connect_cancel(|_, _| finger_up());
    button.add_controller(click);
}

fn menu(
    post: &Post,
    action: &AttachmentAction,
    face: &gtk::Overlay,
    send: impl Fn(&str) + 'static,
) -> gtk::MenuButton {
    let list = gtk::Box::new(gtk::Orientation::Vertical, 0);
    let popover = gtk::Popover::builder()
        .child(
            &gtk::ScrolledWindow::builder()
                .hscrollbar_policy(gtk::PolicyType::Never)
                .propagate_natural_height(true)
                .propagate_natural_width(true)
                .max_content_height(320)
                .child(&list)
                .build(),
        )
        .build();
    let send = Rc::new(send);
    for option in &action.options {
        let label = name_label(&option.text);
        label.set_xalign(0.0);
        label.set_max_width_chars(30);
        let b = gtk::Button::builder().child(&label).build();
        b.add_css_class("flat");
        b.add_css_class("card-option");
        let (send, value, popover) = (send.clone(), option.value.clone(), popover.downgrade());
        b.connect_clicked(move |_| {
            if let Some(p) = popover.upgrade() {
                p.popdown();
            }
            send(&value);
        });
        list.append(&b);
    }
    let id = post.id.clone();
    popover.connect_map(move |_| finger_down(&id, MENU_FOR));
    popover.connect_unmap(|_| finger_up());
    gtk::MenuButton::builder()
        .child(face)
        .popover(&popover)
        .build()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_second_tap_waits_for_the_first() {
        let (mut b, t) = (Busy::default(), Instant::now());
        assert!(b.start("p", "stopbtn", "Stop", t));
        assert!(!b.start("p", "stopbtn", "Stop", t));
        // Another card is its own business.
        assert!(b.start("q", "stopbtn", "Stop", t));
    }

    #[test]
    fn a_ticking_card_stays_busy_until_its_buttons_change() {
        let (mut b, t) = (Busy::default(), Instant::now());
        b.start("p", "stopbtn", "Stop", t);
        let later = t + Duration::from_secs(4);
        assert_eq!(b.on("p", "Stop", later).as_deref(), Some("stopbtn"));
        assert!(!b.start("p", "stopbtn", "Stop", later));
        assert_eq!(b.on("p", "Next question", later), None);
        assert!(b.start("p", "a", "Next question", later));
    }

    #[test]
    fn a_failure_or_silence_gives_the_button_back() {
        let (mut b, t) = (Busy::default(), Instant::now());
        b.start("p", "stopbtn", "Stop", t);
        b.0.remove("p");
        assert!(b.start("p", "stopbtn", "Stop", t));
        assert!(b.start("p", "stopbtn", "Stop", t + BUSY_FOR));
    }

    #[test]
    fn names_show_their_emoji_and_nothing_else_changes() {
        assert_eq!(with_emoji(":rocket: Go"), "\u{1f680} Go");
        assert_eq!(with_emoji("At 10:30: yes"), "At 10:30: yes");
        assert_eq!(with_emoji(":no_such_thing: x"), ":no_such_thing: x");
    }

    fn post(actions: serde_json::Value) -> Post {
        serde_json::from_value(serde_json::json!({"id": "c42", "message": "",
            "props": {"attachments": [{"text": "Working", "actions": actions}]}}))
        .unwrap()
    }

    #[test]
    fn drawn_buttons_fit_a_phone_and_a_rebuilt_row_is_still_busy() {
        crate::gtk_test::run(|| {
            let long = "Use the same color as the Mattermost app, and ask me again later if it looks wrong";
            let p = post(serde_json::json!([
                {"id": "a", "name": "Stop", "type": "button"},
                {"id": "b", "name": long, "type": "button"},
                {"id": "c", "name": "Odd", "type": "slider"}
            ]));
            let tap: Rc<dyn Fn(CardTap)> = Rc::new(|_| {});
            let draw = || {
                let w = row(&p, &p.attachments()[0], &tap).unwrap();
                let mut holders = Vec::new();
                let mut c = w.first_child();
                while let Some(x) = c {
                    c = x.next_sibling();
                    holders.push(x);
                }
                (w, holders)
            };
            let (w, holders) = draw();
            assert_eq!(holders.len(), 2, "what we cannot do is not drawn");
            let (min, ..) = w.measure(gtk::Orientation::Horizontal, -1);
            assert!(min <= 260, "the buttons want {min}px");
            assert!(holders[0].is_sensitive());
            let width = |h: &gtk::Widget| h.measure(gtk::Orientation::Horizontal, -1).1;
            let before = width(&holders[0]);
            assert!(start(&p, "a"));
            assert_eq!(width(&holders[0]), before, "a busy button keeps its size");
            assert!(!holders[0].is_sensitive() && !holders[1].is_sensitive());
            let (_w2, again) = draw();
            assert!(!again[0].is_sensitive(), "a rebuilt row is still busy");
            finish("c42");
            assert!(again[0].is_sensitive() && holders[0].is_sensitive());
            let none = post(serde_json::Value::Null);
            assert!(row(&none, &none.attachments()[0], &tap).is_none());
        });
    }
}
