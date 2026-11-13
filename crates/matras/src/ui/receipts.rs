//! Read receipts from the `ru.toxblh.read-receipts` plugin
//! (~/git/mattermost-read-receipts-plugin), as the webapp and Matras mobile
//! show them: on your own posts, one grey tick once sent, two in the accent
//! once anyone has read it.
//!
//! The plugin pushes nothing, so read positions are polled — per channel, or
//! per thread when collapsed threads are on — and only while one of our own
//! posts on screen is still unread by someone. A channel counts as read by
//! the ordinary `view` call every client already makes; thread replies only
//! by the `seen` beacon, which this client sends for the thread it shows.
//!
//! The ticks live in a registry keyed by scope and are repainted where they
//! stand, so a poll every five seconds never rebuilds the feed.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use adw::prelude::*;
use mattermost_api::models::Post;
use mattermost_api::Client;
use serde::Deserialize;

const PLUGIN_ID: &str = "ru.toxblh.read-receipts";

/// Who has read how far: user id → the `create_at` they have read up to.
/// `None`: receipts are off here (a channel too big, or no plugin).
type Readers = Option<HashMap<String, i64>>;

thread_local! {
    static READERS: RefCell<HashMap<String, Readers>> = RefCell::new(HashMap::new());
    static TICKS: RefCell<Vec<(String, i64, gtk::glib::WeakRef<gtk::Label>)>> =
        const { RefCell::new(Vec::new()) };
    /// The newest reply each thread has been reported seen up to.
    static SEEN: RefCell<HashMap<String, i64>> = RefCell::new(HashMap::new());
}

/// Where a post's readers are counted: its thread under collapsed threads,
/// its channel otherwise. Also the tail of the request path.
pub fn scope(post: &Post, crt: bool) -> String {
    if crt && post.is_reply() {
        format!("{}?root_id={}", post.channel_id, post.root_id)
    } else {
        post.channel_id.clone()
    }
}

/// A post whose readers are worth showing: ours, real, and on the server.
fn tracked(post: &Post, me: &str) -> bool {
    post.user_id == me && !post.is_system() && !post.is_deleted() && post.id != post.pending_post_id
}

/// The tick for one of our own posts, or `None` for anyone else's. Pointing
/// at it, or tapping it, lists who has read the post and when.
///
/// The label sits in a plain box and the list hangs off the box: a popover
/// inherits its parent's style, and the tick's tight lettering would squash
/// every name in it.
pub fn tick(post: &Post, state: &crate::state::SharedState) -> Option<gtk::Box> {
    let (me, crt) = {
        let st = state.borrow();
        (st.me.id.clone(), st.crt_enabled)
    };
    if !tracked(post, &me) {
        return None;
    }
    let label = gtk::Label::builder()
        .valign(gtk::Align::End)
        .css_classes(["read-receipt", "caption"])
        .build();
    let scope = scope(post, crt);
    paint(&label, &scope, post.create_at);
    let holder = gtk::Box::builder().valign(gtk::Align::End).build();
    holder.append(&label);
    holder.set_cursor_from_name(Some("pointer"));

    let open: Rc<RefCell<Option<gtk::Popover>>> = Rc::default();
    let pending: Rc<RefCell<Option<gtk::glib::SourceId>>> = Rc::default();
    let show = {
        let (holder, state, scope, open) =
            (holder.clone(), state.clone(), scope.clone(), open.clone());
        let at = post.create_at;
        move |hover: bool| {
            if let Some(old) = open.take() {
                old.popdown();
            }
            *open.borrow_mut() = show_readers(holder.upcast_ref(), &state, &scope, at, hover);
        }
    };
    let cancel = {
        let pending = pending.clone();
        move || {
            if let Some(source) = pending.take() {
                source.remove();
            }
        }
    };

    let motion = gtk::EventControllerMotion::new();
    motion.connect_enter({
        let (show, cancel, pending) = (show.clone(), cancel.clone(), pending.clone());
        move |_, _, _| {
            cancel();
            let show = show.clone();
            let slot = pending.clone();
            *pending.borrow_mut() =
                Some(gtk::glib::timeout_add_local_once(HOVER_DELAY, move || {
                    slot.take();
                    show(true);
                }));
        }
    });
    motion.connect_leave({
        let (cancel, open) = (cancel.clone(), open.clone());
        move |_| {
            cancel();
            // A list opened by pointing goes with the pointer; one opened by
            // a tap stays until dismissed.
            if let Some(popover) = open.borrow().as_ref().filter(|p| !p.is_autohide()) {
                popover.popdown();
            }
        }
    });
    holder.add_controller(motion);

    let click = gtk::GestureClick::new();
    click.connect_released(move |_, _, _, _| {
        cancel();
        show(false);
    });
    holder.add_controller(click);

    TICKS.with_borrow_mut(|ticks| ticks.push((scope, post.create_at, label.downgrade())));
    Some(holder)
}

/// How long the pointer rests on a tick before its readers show.
const HOVER_DELAY: std::time::Duration = std::time::Duration::from_millis(300);

/// What the tick says: nothing until readers are known, ✓ sent, ✓✓ read.
fn mark(readers: &HashMap<String, i64>, at: i64) -> Option<(&'static str, bool, String)> {
    let total = readers.len();
    if total == 0 {
        return None;
    }
    let read = readers.values().filter(|&&pos| pos >= at).count();
    let tooltip = match (total, read) {
        (1, 0) => "Отправлено, не прочитано".to_string(),
        (1, _) => "Прочитано".to_string(),
        (_, 0) => "Отправлено, пока никто не прочитал".to_string(),
        _ => "Кто прочитал — нажмите".to_string(),
    };
    Some(if read == 0 {
        ("✓", false, tooltip)
    } else {
        ("✓✓", true, tooltip)
    })
}

fn paint(label: &gtk::Label, scope: &str, at: i64) {
    let shown = READERS.with_borrow(|all| {
        all.get(scope)
            .and_then(|r| r.as_ref())
            .and_then(|readers| mark(readers, at))
    });
    match shown {
        Some((text, read, tooltip)) => {
            label.set_label(text);
            label.set_tooltip_text(Some(&tooltip));
            if read {
                label.add_css_class("accent");
                label.remove_css_class("dim-label");
            } else {
                label.add_css_class("dim-label");
                label.remove_css_class("accent");
            }
            label.set_visible(true);
        }
        None => label.set_visible(false),
    }
}

/// The popover under a tick: who has read the post, then who has not. No
/// times — the plugin keeps only how far each person has read (a channel's
/// last visit, a thread's last reply), never when they read this post. Names come from the users we hold; any missing are fetched and the
/// list is redrawn.
fn show_readers(
    anchor: &gtk::Widget,
    state: &crate::state::SharedState,
    scope: &str,
    at: i64,
    hover: bool,
) -> Option<gtk::Popover> {
    let readers = READERS.with_borrow(|all| all.get(scope).cloned().flatten())?;
    let list = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(6)
        .margin_top(6)
        .margin_bottom(6)
        .margin_start(6)
        .margin_end(6)
        .build();
    // Opened by pointing, it must not grab the keyboard or close on the
    // next click elsewhere — it closes when the pointer leaves the tick.
    let popover = gtk::Popover::builder()
        .child(&list)
        .autohide(!hover)
        .can_target(!hover)
        .build();
    popover.set_parent(anchor);
    popover.connect_closed(|p| p.unparent());

    let fill = {
        let list = list.clone();
        let state = state.clone();
        move || {
            while let Some(child) = list.first_child() {
                list.remove(&child);
            }
            let st = state.borrow();
            let name = |id: &str| {
                st.users
                    .get(id)
                    .map(|u| st.display_name(u))
                    .unwrap_or_else(|| "…".to_string())
            };
            let mut read: Vec<String> = Vec::new();
            let mut unread: Vec<String> = Vec::new();
            for (id, &pos) in &readers {
                if pos >= at { &mut read } else { &mut unread }.push(name(id));
            }
            read.sort();
            unread.sort();
            let line = |who: &str, dim: bool| {
                let label = gtk::Label::builder().label(who).xalign(0.0).build();
                if dim {
                    label.add_css_class("dim-label");
                }
                label
            };
            let heading = |text: &str| {
                let label = gtk::Label::builder().label(text).xalign(0.0).build();
                label.add_css_class("heading");
                label
            };
            if !read.is_empty() {
                list.append(&heading("Прочитали"));
                for who in &read {
                    list.append(&line(who, false));
                }
            }
            if !unread.is_empty() {
                list.append(&heading("Не прочитали"));
                for who in &unread {
                    list.append(&line(who, true));
                }
            }
        }
    };
    fill();
    popover.popup();
    let shown = popover.clone();

    let missing: Vec<String> = {
        let st = state.borrow();
        READERS.with_borrow(|all| {
            all.get(scope)
                .and_then(|r| r.as_ref())
                .map(|r| {
                    r.keys()
                        .filter(|id| !st.users.contains_key(*id))
                        .cloned()
                        .collect()
                })
                .unwrap_or_default()
        })
    };
    if !missing.is_empty() {
        let client = state.borrow().client.clone();
        let state = state.clone();
        crate::runtime::spawn(
            async move { client.users_by_ids(&missing).await },
            move |result| {
                if let Ok(users) = result {
                    let mut st = state.borrow_mut();
                    for user in users {
                        st.users.insert(user.id.clone(), user);
                    }
                }
                fill();
            },
        );
    }
    Some(shown)
}

/// Takes a fresh answer for `scope` and repaints its ticks. Positions only
/// move forward: someone marking a post unread does not take a tick away.
fn apply(scope: &str, fresh: Readers) {
    READERS.with_borrow_mut(|all| {
        let merged = match (all.remove(scope).flatten(), fresh) {
            (Some(mut old), Some(new)) => {
                for (user, pos) in new {
                    let held = old.entry(user).or_insert(pos);
                    *held = (*held).max(pos);
                }
                Some(old)
            }
            (_, fresh) => fresh,
        };
        all.insert(scope.to_string(), merged);
    });
    TICKS.with_borrow_mut(|ticks| {
        ticks.retain(|(_, _, weak)| weak.upgrade().is_some());
        for (tick_scope, at, weak) in ticks.iter() {
            if tick_scope == scope {
                if let Some(label) = weak.upgrade() {
                    paint(&label, scope, *at);
                }
            }
        }
    });
}

/// The scopes with one of our posts on screen that someone has yet to read
/// — the only ones worth asking about again.
pub fn pending_scopes() -> Vec<String> {
    let mut scopes = TICKS.with_borrow_mut(|ticks| {
        ticks.retain(|(_, _, weak)| weak.upgrade().is_some());
        ticks
            .iter()
            // On screen: a hidden tick (readers not known yet) is not mapped
            // itself, but its row is.
            .filter(|(_, _, weak)| {
                weak.upgrade()
                    .and_then(|l| l.parent())
                    .is_some_and(|p| p.is_mapped())
            })
            .filter(|(scope, at, _)| {
                READERS.with_borrow(|all| match all.get(scope) {
                    None => true,
                    Some(None) => false,
                    Some(Some(readers)) => readers.values().any(|&pos| pos < *at),
                })
            })
            .map(|(scope, _, _)| scope.clone())
            .collect::<Vec<_>>()
    });
    scopes.sort();
    scopes.dedup();
    scopes
}

#[derive(Deserialize)]
struct Reply {
    readers: Option<HashMap<String, i64>>,
}

fn url(client: &Client, path: &str) -> String {
    format!("{}/plugins/{PLUGIN_ID}/api/v1/{path}", client.site_url())
}

/// Asks for the readers of each scope and repaints. A refusal (no plugin, not
/// a member, a post gone) reads as receipts being off there.
pub fn poll(client: &Client, scopes: Vec<String>) {
    for scope in scopes {
        let client = client.clone();
        let path = format!("readers/{scope}");
        crate::runtime::spawn(
            async move {
                client
                    .get_url::<Reply>(&url(&client, &path), "read receipts")
                    .await
            },
            move |result| apply(&scope, result.ok().and_then(|r| r.readers)),
        );
    }
}

/// Tells the plugin we have read a thread up to `at` — the `create_at` of the
/// newest reply on screen. Only forward, and forgotten on failure so the next
/// call retries.
pub fn report_seen(client: &Client, channel_id: &str, root_id: &str, at: i64) {
    let ahead = SEEN.with_borrow_mut(|seen| {
        let last = seen.entry(root_id.to_string()).or_insert(0);
        (at > *last).then(|| std::mem::replace(last, at))
    });
    let Some(before) = ahead else { return };
    let client = client.clone();
    let path = format!("seen/{channel_id}?root_id={root_id}");
    let root = root_id.to_string();
    crate::runtime::spawn(
        async move {
            client
                .post_url::<Reply, _>(
                    &url(&client, &path),
                    Some(&serde_json::json!({ "at": at })),
                    "thread seen",
                )
                .await
        },
        move |result| {
            if result.is_err() {
                SEEN.with_borrow_mut(|seen| seen.insert(root, before));
            }
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn post(user: &str, root: &str, at: i64) -> Post {
        Post {
            id: format!("p{at}"),
            user_id: user.into(),
            channel_id: "ch".into(),
            root_id: root.into(),
            create_at: at,
            ..Default::default()
        }
    }

    #[test]
    fn replies_count_in_their_thread_only_under_collapsed_threads() {
        assert_eq!(scope(&post("me", "", 1), true), "ch");
        assert_eq!(scope(&post("me", "root", 1), true), "ch?root_id=root");
        assert_eq!(scope(&post("me", "root", 1), false), "ch");
    }

    #[test]
    fn one_tick_until_anyone_reads_then_two() {
        let mut readers = HashMap::from([("bob".to_string(), 100)]);
        assert_eq!(mark(&readers, 200).map(|m| (m.0, m.1)), Some(("✓", false)));
        readers.insert("bob".into(), 200);
        assert_eq!(mark(&readers, 200).map(|m| (m.0, m.1)), Some(("✓✓", true)));
        readers.insert("ann".into(), 0);
        assert_eq!(mark(&readers, 200).unwrap().2, "Кто прочитал — нажмите");
        assert_eq!(mark(&HashMap::new(), 200), None, "no one else here");
    }

    #[test]
    fn a_later_answer_never_takes_a_read_back() {
        apply(
            "merge-test",
            Some(HashMap::from([("bob".to_string(), 300)])),
        );
        apply(
            "merge-test",
            Some(HashMap::from([("bob".to_string(), 100)])),
        );
        let bob = READERS.with_borrow(|all| all["merge-test"].as_ref().unwrap()["bob"]);
        assert_eq!(bob, 300);
    }
}
