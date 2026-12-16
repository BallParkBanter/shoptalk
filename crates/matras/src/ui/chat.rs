//! Pane 3: the conversation — header, call banner, message list, composer.

use std::cell::{Cell, RefCell};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::Write;
use std::rc::Rc;
use std::sync::OnceLock;

use adw::prelude::*;
use gtk::glib;
use mattermost_api::models::{Millis, Post};

use super::adaptive_menu;
use crate::avatars::Avatars;
use crate::state::SharedState;
use crate::ui::message::{self, MessageActions, RowOptions};

// One line of 16 px text plus the field's 6 px margins, and five more lines
// before it scrolls (shoptalk #8: the Mattermost field's text size).
pub(super) const COMPOSER_MIN_CONTENT_HEIGHT: i32 = 34;
pub(super) const COMPOSER_MAX_CONTENT_HEIGHT: i32 = 144;
const COMPOSER_OPTIONS_BUTTON_WIDTH: i32 = 36;
pub(super) const COMPOSER_SEND_ICON: &str = "paper-plane-symbolic";

pub(super) fn scroll_trace_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| {
        std::env::var("MATRAS_SCROLL_TRACE")
            .is_ok_and(|value| matches!(value.as_str(), "1" | "true" | "yes" | "on"))
    })
}

/// "12 members, 3 online", or just the members while presence is unknown.
fn people_line(members: i64, online: Option<usize>) -> String {
    let members = format!(
        "{members} {}",
        super::message::plural(members, "member", "members")
    );
    match online {
        Some(online) => format!("{members}, {online} online"),
        None => members,
    }
}

/// A DM partner's presence as the header says it: online, or when they were
/// last here — the way a messenger's chat header does.
fn presence_line(
    presence: mattermost_api::models::Presence,
    last_seen: Option<mattermost_api::models::Millis>,
) -> String {
    use mattermost_api::models::Presence;
    match presence {
        Presence::Online => "online".to_string(),
        Presence::Dnd => "do not disturb".to_string(),
        _ => match last_seen {
            Some(at) => last_seen_phrase(at, glib::real_time() / 1000),
            None if presence == Presence::Away => "away".to_string(),
            None => "offline".to_string(),
        },
    }
}

/// "last seen 5 min ago", "… at 12:42", "… yesterday at 12:42", "… 26 Aug".
fn last_seen_phrase(
    at: mattermost_api::models::Millis,
    now: mattermost_api::models::Millis,
) -> String {
    let minutes = (now - at).max(0) / 60_000;
    if minutes < 1 {
        return "last seen just now".to_string();
    }
    if minutes < 60 {
        return format!("last seen {minutes} min ago");
    }
    let (Ok(then), Ok(today)) = (
        glib::DateTime::from_unix_local(at / 1000),
        glib::DateTime::from_unix_local(now / 1000),
    ) else {
        return String::new();
    };
    let time = super::clock::time_text(&then);
    let day = |d: &glib::DateTime| (d.year(), d.day_of_year());
    let yesterday = today.add_days(-1).ok();
    if day(&then) == day(&today) {
        format!("last seen at {time}")
    } else if yesterday.as_ref().is_some_and(|y| day(y) == day(&then)) {
        format!("last seen yesterday at {time}")
    } else {
        let date = then
            .format("%e %b")
            .map(|s| s.trim().to_string())
            .unwrap_or_default();
        format!("last seen {date}")
    }
}

const COMPOSER_LINE_HEIGHT: i32 = 22;

pub(super) fn composer_content_height(lines: i32) -> i32 {
    (COMPOSER_MIN_CONTENT_HEIGHT + lines.saturating_sub(1) * COMPOSER_LINE_HEIGHT)
        .clamp(COMPOSER_MIN_CONTENT_HEIGHT, COMPOSER_MAX_CONTENT_HEIGHT)
}

/// Everything the conversation pane reports back to the action loop. A struct
/// rather than nine positional closures: at that count the compiler stops
/// catching a swapped pair, and the caller cannot see which is which.
pub struct ChatCallbacks {
    pub on_send: Box<dyn Fn(String)>,
    pub on_typing: Box<dyn Fn(bool)>,
    pub on_attach: Box<dyn Fn()>,
    pub on_files: Box<dyn Fn(Vec<std::path::PathBuf>)>,
    pub on_complete: Box<dyn Fn(Option<super::autocomplete::Query>)>,
    pub on_schedule: Box<dyn Fn()>,
    pub on_scrollback: Box<dyn Fn()>,
    /// The bottom was reached; a feed short of the newest post fetches more.
    pub on_scrollforward: Box<dyn Fn()>,
    pub on_agent: Box<dyn Fn()>,
    pub on_call: Box<dyn Fn()>,
    pub on_inbox: Box<dyn Fn()>,
    /// The header's name was clicked: the person in a DM, the members of a
    /// channel. The anchor is the header.
    pub on_header: Box<dyn Fn(gtk::Widget)>,
}

/// Post id paired with the widget drawing it, weakly held.
type VisiblePosts = Rc<RefCell<Vec<(String, glib::WeakRef<gtk::Widget>)>>>;

/// Record a row bound in the factory. Entries whose widget no longer exists
/// are dropped, and a rebind for the same post updates its existing entry
/// instead of appending a duplicate: the scroll-restore scan walks this list
/// every frame, so it must stay bounded as the list is scrolled (job 41,
/// finding 3).
fn remember_visible<T: glib::object::IsA<glib::Object>>(
    list: &mut Vec<(String, glib::WeakRef<T>)>,
    id: String,
    weak: glib::WeakRef<T>,
) {
    list.retain(|(_, entry_weak)| entry_weak.upgrade().is_some());
    match list.iter_mut().find(|(post_id, _)| *post_id == id) {
        Some(slot) => slot.1 = weak,
        None => list.push((id, weak)),
    }
}

pub struct ChatView {
    pub widget: adw::ToolbarView,
    title: gtk::Label,
    /// The channel tile or the person's face beside the title.
    header_icon: gtk::Box,
    subtitle: gtk::Label,
    /// What the subtitle is made of: the channel's topic, a DM partner's
    /// presence, and (channel id, members, online) once counted.
    topic: RefCell<String>,
    presence_line: RefCell<Option<String>>,
    people: RefCell<Option<(String, i64, Option<usize>)>>,
    header_channel: RefCell<String>,
    /// The conversation on screen.
    feed: Rc<RefCell<Option<Rc<FeedView>>>>,
    /// It and the few opened before it, newest first. Going back to one of
    /// these shows its list as it was left instead of building it again.
    feeds: RefCell<Vec<Rc<FeedView>>>,
    feed_stack: gtk::Stack,
    feed_parts: FeedParts,
    render_context: Rc<RefCell<Option<RenderContext>>>,
    entry: gtk::TextView,
    call_button: gtk::Button,
    inbox_button: gtk::Button,
    /// Set below the phone breakpoint: the inbox and call buttons leave the
    /// header for the channel menu, so the channel name keeps its room.
    compact_header: Cell<bool>,
    /// Whether the inbox entry belongs in this header at all (see
    /// `set_inbox_button_visible`), independent of where it is drawn.
    inbox_wanted: Cell<bool>,
    /// The channel menu's first section: the header buttons, while compact.
    header_section: gtk::gio::Menu,
    complete: Rc<super::autocomplete::Autocomplete>,
    /// The priority chosen for the next message, as a stateful action.
    priority_action: gtk::gio::SimpleAction,
    channel_button: gtk::MenuButton,
    /// The agent entries of the channel menu; empty when there are no agents.
    agent_section: gtk::gio::Menu,
    /// Kept so the menu can be rebuilt without losing the fixed entries.
    agent_actions: Rc<RefCell<Vec<gtk::gio::SimpleAction>>>,
    inbox_badge: gtk::Label,
    call_banner: adw::Banner,
    stack: gtk::Stack,
    /// Runs only while the first page is visibly loading. A permanently
    /// spinning child keeps GTK's frame clock alive even after Stack hides it.
    loading_spinner: gtk::Spinner,
    /// Bumped whenever loading starts or ends, so a delayed spinner start
    /// that belongs to an earlier wait does nothing.
    spinner_epoch: Rc<Cell<u64>>,
    /// Which channel the feed currently holds, so a redraw can tell itself
    /// apart from a channel switch.
    showing: RefCell<Option<String>>,
    /// Shown instead of an empty feed while the first page is in flight, so a
    /// slow channel reads as loading rather than as empty.
    loading: Rc<RefCell<bool>>,
    /// Overlay shown while the page before this one is fetched. It must not be
    /// a model row: inserting/removing a loading row would itself move the
    /// scroll coordinate the reader is asking us to preserve.
    older_spinner: gtk::Spinner,
    connection: adw::Banner,
    typing: gtk::Label,
    field: super::composer::ComposerField,
    /// "Editing message" above the text, inside the input card.
    edit_preview: gtk::Box,
    edit_text: gtk::Label,
    /// The hint in the empty field, which names the channel.
    placeholder: gtk::Label,
    /// What was in the composer when an edit began; it comes back after.
    draft_before_edit: Rc<RefCell<Option<String>>>,
    /// Watches the composer's height for the feeds' padding.
    _bottom_size: gtk::WidgetPaintable,
    /// The post being edited, when the composer is in edit mode.
    editing: Rc<RefCell<Option<String>>>,
    /// Set while a draft is being put back, so the change it causes is not
    /// mistaken for the user typing.
    restoring: Rc<RefCell<bool>>,
}

/// Everything needed to turn a data item into a message row. Shared with the
/// thread panel, which draws the same rows out of the same three things.
#[derive(Clone)]
pub(super) struct RenderContext {
    pub(super) state: SharedState,
    pub(super) avatars: Avatars,
    pub(super) actions: MessageActions,
}

/// A cheap data item in the feed. `GtkListView` turns only the visible
/// screenful into widgets and recycles those widgets while scrolling.
#[derive(Clone)]
enum FeedItem {
    Start(String),
    Empty,
    Day(String),
    Unread,
    System(Rc<Vec<Post>>),
    Post {
        post: Rc<Post>,
        grouped: bool,
        highlight: bool,
        /// Computed once while the data item is built. Diffing the common
        /// suffix then compares integers instead of serialising every old and
        /// new Post again for every comparison.
        revision: u64,
    },
}

impl FeedItem {
    fn post_id(&self) -> Option<&str> {
        match self {
            FeedItem::Post { post, .. } => Some(&post.id),
            _ => None,
        }
    }

    fn uses_resource(&self, key: &str) -> bool {
        let matches =
            |post: &Post| {
                if let Some(file_id) = key
                    .strip_prefix("file:")
                    .or_else(|| key.strip_prefix("preview:"))
                    .or_else(|| key.strip_prefix("video-head:"))
                    .or_else(|| key.strip_prefix("gif-original:"))
                {
                    return post.file_ids.iter().any(|id| id == file_id)
                        || post.files().iter().any(|file| file.id == file_id);
                }
                if let Some(url) = key.strip_prefix("link-image:") {
                    return post.embeds().iter().any(|embed| {
                        super::message::link_image_url(embed).as_deref() == Some(url)
                    }) || super::message::inline_image_urls(post)
                        .iter()
                        .chain(super::message::attachment_image_urls(post).iter())
                        .any(|u| u == url);
                }
                if let Some(name) = key.strip_prefix("emoji:") {
                    return post.message.contains(&format!(":{name}:"));
                }
                false
            };
        match self {
            FeedItem::Post { post, .. } => matches(post),
            FeedItem::System(posts) => posts.iter().any(matches),
            _ => false,
        }
    }

    /// Reactions are part of the serialised post, so they invalidate a row
    /// even when Mattermost leaves `update_at` untouched.
    fn fingerprint(&self) -> u64 {
        let mut hash = DefaultHasher::new();
        match self {
            FeedItem::Start(title) => {
                0u8.hash(&mut hash);
                title.hash(&mut hash);
            }
            FeedItem::Empty => 1u8.hash(&mut hash),
            FeedItem::Day(day) => {
                3u8.hash(&mut hash);
                day.hash(&mut hash);
            }
            FeedItem::Unread => 4u8.hash(&mut hash),
            FeedItem::System(posts) => {
                5u8.hash(&mut hash);
                serde_json::to_vec(posts.as_ref())
                    .unwrap_or_default()
                    .hash(&mut hash);
            }
            FeedItem::Post {
                post,
                grouped,
                highlight,
                revision,
            } => {
                6u8.hash(&mut hash);
                grouped.hash(&mut hash);
                highlight.hash(&mut hash);
                post.id.hash(&mut hash);
                revision.hash(&mut hash);
            }
        }
        hash.finish()
    }
}

/// How many conversations keep their list alive: going back and forth between
/// a few channels then swaps lists instead of building rows again.
const FEED_VIEWS: usize = 4;

/// One conversation's list: its rows, scroll position and scroll state.
struct FeedView {
    /// The channel it shows; empty for the blank list the pane starts with.
    channel: RefCell<String>,
    messages: gtk::gio::ListStore,
    list: gtk::ListView,
    scroller: gtk::ScrolledWindow,
    /// Realized message widgets, weakly held so GtkListView remains free to
    /// recycle them. Used to save a stable post id at 30% of the viewport.
    visible_posts: VisiblePosts,
    /// False while the reader is scrolled up in history, so live messages do
    /// not yank them back to the bottom.
    pinned_to_bottom: Rc<RefCell<bool>>,
    /// Edge-trigger for history pagination. A physical approach to the top
    /// produces one request, not one request per high-resolution scroll tick.
    pagination_armed: Rc<Cell<bool>>,
    /// A programmatic scroll asked for before GtkListView had been measured.
    /// The list drops such a request — there is no allocation to scroll
    /// within — and on a cold start every scroll is one of these. Re-applied
    /// the moment the adjustment gains bounds.
    pending_scroll: Rc<Cell<Option<(u64, u32)>>>,
    /// Bumped by every programmatic scroll; the later request wins.
    scroll_epoch: Rc<Cell<u64>>,
    /// Set while only the newest items are in the list: the fingerprint of
    /// the first one shown (see [`TRIM_KEEP`]).
    trim: Rc<Cell<Option<u64>>>,
    /// Everything the list would show untrimmed, as last drawn.
    all_items: Rc<RefCell<Vec<FeedItem>>>,
    /// Set until the list's first fill that runs to the newest message, the
    /// one fill that may be trimmed.
    fresh: Cell<bool>,
}

/// A conversation opened for the first time shows its newest items only,
/// when it has more than [`TRIM_FROM`]: GtkListView keeps up to 200 rows
/// alive, so a 60-message channel otherwise builds and measures every one of
/// them before it is on screen. The rest are added from memory the moment the
/// reader scrolls toward them, before any request goes to the server.
const TRIM_KEEP: usize = 25;
const TRIM_FROM: usize = 35;

/// Puts back the items a trimmed list left out, above what it shows. Returns
/// whether there were any.
fn untrim(
    trim: &Cell<Option<u64>>,
    all_items: &RefCell<Vec<FeedItem>>,
    messages: &gtk::gio::ListStore,
) -> bool {
    let Some(first) = trim.take() else {
        return false;
    };
    let items = all_items.borrow();
    let Some(k) = items.iter().position(|item| item.fingerprint() == first) else {
        return false;
    };
    let hidden: Vec<glib::BoxedAnyObject> = items[..k]
        .iter()
        .cloned()
        .map(glib::BoxedAnyObject::new)
        .collect();
    messages.splice(0, 0, &hidden);
    !hidden.is_empty()
}

/// What every feed list shares, to build another one.
struct FeedParts {
    render_context: Rc<RefCell<Option<RenderContext>>>,
    on_scrollback: Rc<dyn Fn()>,
    on_scrollforward: Rc<dyn Fn()>,
    /// The composer that floats over every list's end.
    bottom: gtk::Box,
    /// The padding class that keeps a list's end clear of it.
    pad_class: String,
    /// Phone width: lists scroll without the overlay scrollbar (see
    /// [`list_scrollbar_policy`]).
    phone: Rc<Cell<bool>>,
}

fn build_feed_view(parts: &FeedParts, stack: &gtk::Stack) -> Rc<FeedView> {
    let messages = gtk::gio::ListStore::new::<glib::BoxedAnyObject>();
    let render_context = parts.render_context.clone();
    let visible_posts = Rc::new(RefCell::new(Vec::new()));
    let factory = gtk::SignalListItemFactory::new();
    factory.connect_bind({
        let render_context = render_context.clone();
        let visible_posts = visible_posts.clone();
        move |_, object| {
            let list_item = object
                .downcast_ref::<gtk::ListItem>()
                .expect("factory must receive GtkListItem");
            let Some(item) = list_item.item().and_downcast::<glib::BoxedAnyObject>() else {
                return;
            };
            let Some(context) = render_context.borrow().clone() else {
                return;
            };
            list_item.set_selectable(false);
            list_item.set_activatable(false);
            let item = item.borrow::<FeedItem>();
            let post_id = item.post_id().map(str::to_owned);
            let built = std::time::Instant::now();
            let child = render_item(&item, &context);
            super::bench::row_built(built.elapsed());
            super::framelog::row_built(built.elapsed().as_micros() as i64);
            // A row slow enough to show up in a frame, named (shoptalk #16).
            if super::framelog::enabled() && built.elapsed().as_micros() > 4000 {
                super::framelog::mark(&format!(
                    "slow-row:{}us:{}",
                    built.elapsed().as_micros(),
                    post_id.as_deref().unwrap_or("-")
                ));
            }
            child.set_hexpand(true);
            if let Some(post_id) = post_id {
                remember_visible(&mut visible_posts.borrow_mut(), post_id, child.downgrade());
            }
            list_item.set_child(Some(&child));
        }
    });
    factory.connect_unbind(|_, object| {
        object
            .downcast_ref::<gtk::ListItem>()
            .expect("factory must receive GtkListItem")
            .set_child(gtk::Widget::NONE)
    });

    let selection = gtk::NoSelection::new(Some(messages.clone()));
    let message_list = gtk::ListView::new(Some(selection), Some(factory));
    message_list.add_css_class("message-list");
    message_list.set_single_click_activate(false);
    message_list.set_tab_behavior(gtk::ListTabBehavior::Item);
    // A virtual list needs the full viewport to decide what is visible.
    // Align::End constrains it to a small natural allocation, clipping
    // both rows and long lines instead of merely bottom-aligning content.
    message_list.set_valign(gtk::Align::Fill);
    message_list.set_vexpand(true);
    message_list.set_hexpand(true);
    message_list.set_show_separators(false);
    // No vertical margin: a margin shrinks the list inside the scroller
    // and it clips rows there, short of the window's bottom edge. The
    // gaps are padding (style.css and `pad_under`), which rows scroll in.
    message_list.set_margin_start(4);
    message_list.set_margin_end(4);

    let scroller = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .vexpand(true)
        // It must be the direct child or it cannot tell which rows are
        // off-screen and therefore recyclable.
        .child(&message_list)
        .build();
    scroller.set_vscrollbar_policy(list_scrollbar_policy(parts.phone.get()));
    super::framelog::watch_scroll("feed", &scroller);

    {
        let adjustment = scroller.vadjustment();
        messages.connect_items_changed(move |model, position, removed, added| {
            super::framelog::mark(&format!(
                "feed-items-changed:{position}:-{removed}:+{added}:of{}",
                model.n_items()
            ));
            if scroll_trace_enabled() {
                tracing::info!(
                    target: "matras::scroll",
                    event = "model-items-changed",
                    position,
                    removed,
                    added,
                    items = model.n_items(),
                    value = adjustment.value(),
                    upper = adjustment.upper(),
                    page_size = adjustment.page_size(),
                    "scroll trace"
                );
            }
        });
    }

    {
        let traced = Rc::new(Cell::new(false));
        message_list.connect_map(move |widget| {
            if !scroll_trace_enabled() || traced.replace(true) {
                return;
            }
            let Some(clock) = widget.frame_clock() else {
                return;
            };
            let previous_time = Rc::new(Cell::new(0i64));
            clock.connect_after_paint(move |clock| {
                let frame_time = clock.frame_time();
                let previous = previous_time.replace(frame_time);
                let delta_us = if previous == 0 {
                    0
                } else {
                    frame_time.saturating_sub(previous)
                };
                let timings = clock.current_timings();
                tracing::trace!(
                    target: "matras::scroll",
                    event = "frame-after-paint",
                    frame = clock.frame_counter(),
                    frame_time_us = frame_time,
                    delta_us,
                    refresh_interval_us = timings
                        .as_ref()
                        .map(|timings| timings.refresh_interval())
                        .unwrap_or_default(),
                    presentation_time_us = timings
                        .as_ref()
                        .map(|timings| timings.presentation_time())
                        .unwrap_or_default(),
                    predicted_presentation_time_us = timings
                        .as_ref()
                        .map(|timings| timings.predicted_presentation_time())
                        .unwrap_or_default(),
                    "scroll trace"
                );
            });
        });
    }

    let trim: Rc<Cell<Option<u64>>> = Rc::default();
    let all_items: Rc<RefCell<Vec<FeedItem>>> = Rc::default();
    let pinned_to_bottom = Rc::new(RefCell::new(true));
    let pagination_armed = Rc::new(Cell::new(true));
    {
        let pinned = pinned_to_bottom.clone();
        let pin_candidate = Rc::new(Cell::new(false));
        let pagination_armed = pagination_armed.clone();
        let forward_armed = Cell::new(true);
        let on_scrollback = parts.on_scrollback.clone();
        let on_scrollforward = parts.on_scrollforward.clone();
        let trim = trim.clone();
        let all_items = all_items.clone();
        let messages = messages.clone();
        scroller.vadjustment().connect_value_changed(move |adj| {
            let was_pinned = *pinned.borrow();
            let at_bottom = at_live_edge(adj);
            update_live_edge_pin(adj, &pinned, &pin_candidate);

            if scroll_trace_enabled() {
                tracing::info!(
                    target: "matras::scroll",
                    event = "adjustment-value-changed",
                    value = adj.value(),
                    upper = adj.upper(),
                    page_size = adj.page_size(),
                    was_pinned,
                    at_bottom,
                    near_history_start = adj.value() < adj.page_size() * 2.0,
                    "scroll trace"
                );
            }

            if at_bottom || adj.value() > adj.page_size() * 3.0 {
                pagination_armed.set(true);
            }
            // This deliberately mirrors Fractal: observe GTK's scroll
            // state without installing a competing gesture controller or
            // writing Adjustment.value. The latch makes the threshold
            // edge-triggered while preserving GTK's kinetic scrolling.
            if !at_bottom
                && pagination_armed.get()
                && adj.value() < adj.page_size() * 2.0
                && adj.upper() > adj.page_size()
            {
                pagination_armed.set(false);
                // Items left out of a trimmed list come first, from memory;
                // only a list that holds all it has asks the server.
                if trim.get().is_some() {
                    let (trim, all_items, messages) =
                        (trim.clone(), all_items.clone(), messages.clone());
                    glib::idle_add_local_once(move || {
                        untrim(&trim, &all_items, &messages);
                    });
                } else {
                    on_scrollback();
                }
            }
            // Edge-triggered the same way: once per arrival at the bottom.
            if !at_bottom {
                forward_armed.set(true);
            } else if forward_armed.replace(false) {
                on_scrollforward();
            }
        });
    }
    let pending_scroll: Rc<Cell<Option<(u64, u32)>>> = Rc::new(Cell::new(None));
    let scroll_epoch = Rc::new(Cell::new(0u64));
    scroller.vadjustment().connect_changed({
        let pending_scroll = pending_scroll.clone();
        let scroll_epoch = scroll_epoch.clone();
        let list = message_list.clone();
        let (trim, all_items, messages) = (trim.clone(), all_items.clone(), messages.clone());
        let pinned = pinned_to_bottom.clone();
        move |adj| {
            // shoptalk #36: the view got shorter (keyboard opened) or longer while the reader
            // was at the newest message: stay there, so the last message sits right above the
            // message box, like the iPhone. Not pinned (reading history) = leave it alone.
            if *pinned.borrow() && adj.page_size() > 0.0 {
                let bottom = (adj.upper() - adj.page_size()).max(0.0);
                if (adj.value() - bottom).abs() > 0.5 {
                    adj.set_value(bottom);
                }
            }
            // A trimmed list too short to scroll toward the rest gets it now.
            if trim.get().is_some() && adj.page_size() > 0.0 && adj.upper() < adj.page_size() * 2.0
            {
                let (trim, all_items, messages) =
                    (trim.clone(), all_items.clone(), messages.clone());
                glib::idle_add_local_once(move || {
                    untrim(&trim, &all_items, &messages);
                });
            }
            if scroll_trace_enabled() {
                tracing::info!(
                    target: "matras::scroll",
                    event = "adjustment-bounds-changed",
                    value = adj.value(),
                    upper = adj.upper(),
                    page_size = adj.page_size(),
                    "scroll trace"
                );
            }
            // The list has just been measured, so a request it dropped
            // for want of an allocation can be made again — but not from
            // inside the measure itself, where it is dropped a second
            // time. On the idle right after it, the list is allocated and
            // takes it.
            if let Some(position) = pending_scroll
                .take()
                .filter(|(epoch, _)| *epoch == scroll_epoch.get())
                .map(|(_, position)| position)
            {
                let list = list.clone();
                glib::idle_add_local_once(move || {
                    if scroll_trace_enabled() {
                        tracing::warn!(
                            target: "matras::scroll",
                            event = "programmatic-scroll-to",
                            reason = "deferred-until-measured",
                            position,
                            "scroll trace"
                        );
                    }
                    list.scroll_to(position, gtk::ListScrollFlags::NONE, None);
                });
            }
        }
    });
    attach_pad(&parts.pad_class, &parts.bottom, &message_list, &scroller);
    stack.add_child(&scroller);
    Rc::new(FeedView {
        channel: RefCell::default(),
        messages,
        list: message_list,
        scroller,
        visible_posts,
        pinned_to_bottom,
        pagination_armed,
        pending_scroll,
        scroll_epoch,
        trim,
        all_items,
        fresh: Cell::new(true),
    })
}

fn model_item(store: &gtk::gio::ListStore, position: u32) -> Option<FeedItem> {
    store
        .item(position)?
        .downcast::<glib::BoxedAnyObject>()
        .ok()
        .map(|boxed| boxed.borrow::<FeedItem>().clone())
}

fn render_item(item: &FeedItem, context: &RenderContext) -> gtk::Widget {
    match item {
        FeedItem::Start(title) => start_label(title),
        // Nothing known yet (the first page has not answered): nothing drawn.
        FeedItem::Empty => gtk::Box::new(gtk::Orientation::Vertical, 0).upcast(),
        FeedItem::Day(day) => message::day_separator(day),
        FeedItem::Unread => message::unread_line(),
        FeedItem::System(posts) => {
            let refs: Vec<&Post> = posts.iter().collect();
            let block = gtk::Box::builder()
                .orientation(gtk::Orientation::Vertical)
                .spacing(2)
                .build();
            for row in message::system_block(&refs, &context.state, &context.actions) {
                block.append(&row);
            }
            block.upcast()
        }
        FeedItem::Post {
            post,
            grouped,
            highlight,
            ..
        } => {
            let row = message::build(
                post,
                &context.state,
                &context.avatars,
                &context.actions,
                RowOptions {
                    grouped: *grouped,
                    show_thread_footer: true,
                },
            );
            if *highlight {
                row.add_css_class("message-highlight");
            }
            row
        }
    }
}

impl ChatView {
    pub fn new(callbacks: ChatCallbacks) -> Self {
        let ChatCallbacks {
            on_send,
            on_typing,
            on_attach,
            on_files,
            on_complete,
            on_schedule,
            on_scrollback,
            on_scrollforward,
            on_agent,
            on_call,
            on_inbox,
            on_header,
        } = callbacks;
        let title = gtk::Label::builder()
            .wrap(true)
            .wrap_mode(gtk::pango::WrapMode::WordChar)
            .build();
        title.add_css_class("heading");
        let subtitle = gtk::Label::builder()
            .wrap(true)
            .wrap_mode(gtk::pango::WrapMode::WordChar)
            .visible(false)
            .build();
        subtitle.add_css_class("channel-header-subtitle");
        subtitle.add_css_class("dim-label");

        let name_box = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .valign(gtk::Align::Center)
            .build();
        title.set_xalign(0.0);
        subtitle.set_xalign(0.0);
        name_box.append(&title);
        name_box.append(&subtitle);
        // Shoptalk (Homefront look): the channel's tile or the person's face
        // beside the name, left-aligned after the back button.
        let header_icon = gtk::Box::builder().valign(gtk::Align::Center).build();
        let title_box = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(8)
            .hexpand(true)
            .halign(gtk::Align::Fill)
            .valign(gtk::Align::Center)
            .build();
        title_box.add_css_class("chat-title");
        title_box.append(&header_icon);
        title_box.append(&name_box);
        // The header is the way to whoever this conversation is with.
        let header_click = gtk::GestureClick::new();
        header_click.connect_released(move |gesture, _, _, _| {
            if let Some(widget) = gesture.widget() {
                on_header(widget);
            }
        });
        title_box.add_controller(header_click);
        title_box.set_cursor_from_name(Some("pointer"));

        let call_button = gtk::Button::builder()
            .icon_name("call-start-symbolic")
            .tooltip_text("Start or Join Call")
            .sensitive(false)
            .build();
        call_button.add_css_class("header-round");
        call_button.set_valign(gtk::Align::Center);
        let on_call = std::rc::Rc::new(on_call);
        call_button.connect_clicked({
            let on_call = on_call.clone();
            move |_| on_call()
        });

        // The inbox button carries its own count, the way a mail client's does:
        // the number is the reason to click it.
        let inbox_badge = gtk::Label::builder().visible(false).build();
        inbox_badge.add_css_class("mention-badge");
        inbox_badge.add_css_class("button-badge");
        let inbox_icon = gtk::Image::from_icon_name("mail-unread-symbolic");
        let inbox_content = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(4)
            .build();
        inbox_content.append(&inbox_icon);
        inbox_content.append(&inbox_badge);
        let inbox_button = gtk::Button::builder()
            .child(&inbox_content)
            .tooltip_text("Mentions and Threads")
            .build();
        inbox_button.add_css_class("flat");
        inbox_button.set_visible(false);
        inbox_button.connect_clicked(move |_| on_inbox());

        // Packed at the start, not as the (centered) title: the approved sheet
        // has the tile and name left-aligned right after the back button.
        let header = adw::HeaderBar::builder()
            .title_widget(&gtk::Box::new(gtk::Orientation::Horizontal, 0))
            .build();
        header.pack_start(&title_box);
        header.add_css_class("chat-header");
        // Agents live in the channel menu, in a section that stays empty
        // unless the server actually has one to ask: a summary of here, or a
        // conversation with it. The header keeps room for the title on a phone.
        let agent_actions = gtk::gio::SimpleActionGroup::new();
        let catch_up = gtk::gio::SimpleAction::new("catch-up", None);
        catch_up.connect_activate(move |_, _| on_agent());
        agent_actions.add_action(&catch_up);

        // What you do to *this* channel, as opposed to the message under the
        // pointer or the list in the sidebar.
        let channel_menu = gtk::gio::Menu::new();
        channel_menu.append(Some("Channel Details…"), Some("win.edit-channel"));
        channel_menu.append(Some("Members…"), Some("win.channel-members"));
        channel_menu.append(Some("Bookmarks…"), Some("win.channel-bookmarks"));
        channel_menu.append(Some("Pinned Messages"), Some("win.pinned-posts"));
        channel_menu.append(Some("Notifications…"), Some("win.channel-notifications"));
        let agent_section = gtk::gio::Menu::new();
        channel_menu.append_section(None, &agent_section);
        let danger = gtk::gio::Menu::new();
        danger.append(Some("Leave Channel…"), Some("win.leave-channel"));
        danger.append(Some("Archive Channel…"), Some("win.archive-channel"));
        channel_menu.append_section(None, &danger);
        let channel_button = gtk::MenuButton::builder()
            .icon_name("view-more-symbolic")
            .tooltip_text("Channel Menu")
            .menu_model(&channel_menu)
            .build();
        channel_button.add_css_class("header-round");
        channel_button.set_valign(gtk::Align::Center);
        channel_button.insert_action_group("agent", Some(&agent_actions));

        // On a phone the header buttons move into the channel menu (see
        // `set_compact_header`). Their menu entries just click the buttons,
        // so both places run the same code, and the call entry is enabled
        // exactly when the button is.
        let header_actions = gtk::gio::SimpleActionGroup::new();
        let inbox_action = gtk::gio::SimpleAction::new("inbox", None);
        inbox_action.connect_activate({
            let button = inbox_button.downgrade();
            move |_, _| {
                if let Some(button) = button.upgrade() {
                    button.emit_clicked();
                }
            }
        });
        header_actions.add_action(&inbox_action);
        let call_action = gtk::gio::SimpleAction::new("call", None);
        call_action.connect_activate({
            let button = call_button.downgrade();
            move |_, _| {
                if let Some(button) = button.upgrade() {
                    button.emit_clicked();
                }
            }
        });
        call_button
            .bind_property("sensitive", &call_action, "enabled")
            .sync_create()
            .build();
        header_actions.add_action(&call_action);
        channel_button.insert_action_group("header", Some(&header_actions));
        let header_section = gtk::gio::Menu::new();
        channel_menu.insert_section(0, None, &header_section);

        header.pack_end(&channel_button);
        header.pack_end(&call_button);
        header.pack_end(&inbox_button);

        // --- call banner
        // The banner is where you notice a call, so it is where joining it
        // belongs — the header button is for starting one.
        let call_banner = adw::Banner::builder()
            .use_markup(false)
            .button_label("Join")
            .revealed(false)
            .css_classes(["call-banner"])
            .build();
        call_banner.connect_button_clicked(move |_| on_call());

        // --- messages
        // Each conversation gets its own list (see `FeedView`); they share
        // one place in the pane and one floating composer.
        let render_context: Rc<RefCell<Option<RenderContext>>> = Rc::new(RefCell::new(None));
        let feed_stack = gtk::Stack::builder()
            .vexpand(true)
            .hhomogeneous(false)
            .vhomogeneous(false)
            .build();
        let older_spinner = gtk::Spinner::builder()
            .halign(gtk::Align::Center)
            .valign(gtk::Align::Start)
            .margin_top(8)
            .visible(false)
            .build();
        let scroll_overlay = gtk::Overlay::new();
        scroll_overlay.set_vexpand(true);
        scroll_overlay.set_child(Some(&feed_stack));
        scroll_overlay.add_overlay(&older_spinner);

        // --- composer
        let on_files = Rc::new(on_files);
        let field = super::composer::ComposerField::new(
            "Message",
            "Send",
            &render_context,
            super::composer::ComposerHooks {
                on_send,
                on_complete,
                on_files: Some(Box::new({
                    let on_files = on_files.clone();
                    move |paths| on_files(paths)
                })),
                on_up_when_empty: Box::new({
                    let render_context = render_context.clone();
                    move || {
                        let Some(context) = render_context.borrow().clone() else {
                            return false;
                        };
                        let Some(post_id) = last_own_post(&context.state) else {
                            return false;
                        };
                        (context.actions.post_action)(post_id, super::message::PostAction::Edit);
                        true
                    }
                }),
                on_changed: on_typing,
            },
        );
        let entry = field.entry.clone();
        let composer = field.row.clone();
        let complete = field.complete.clone();
        let restoring = field.restoring.clone();
        let composer_hint = field.hint.clone();
        let attachments = field.attachments.clone();

        let priority_action = gtk::gio::SimpleAction::new_stateful(
            "priority",
            Some(&String::static_variant_type()),
            &"standard".to_variant(),
        );
        priority_action.connect_activate(|action, target| {
            let Some(value) = target.and_then(|t| t.get::<String>()) else {
                return;
            };
            action.set_state(&value.to_variant());
        });
        let composer_actions = gtk::gio::SimpleActionGroup::new();
        composer_actions.add_action(&priority_action);

        // Keep the high-frequency composer controls reachable without
        // reserving three icon buttons at every viewport width. On a
        // PinePhone those controls used more than 100px beside the text box;
        // group them behind the familiar four-square action button instead.
        let attach_action = gtk::gio::SimpleAction::new("attach", None);
        attach_action.connect_activate(move |_, _| on_attach());
        composer_actions.add_action(&attach_action);
        let schedule_action = gtk::gio::SimpleAction::new("schedule", None);
        schedule_action.connect_activate(move |_, _| on_schedule());
        composer_actions.add_action(&schedule_action);

        let options = composer_options_button(composer_options_menu());
        // A priority you set and cannot see is one you send by accident, so the
        // button that hides it takes its colour while it is not standard.
        priority_action.connect_state_notify({
            let options = options.clone();
            move |action| {
                let value = action.state().and_then(|s| s.get::<String>());
                options.remove_css_class("accent");
                options.remove_css_class("error");
                let (class, tooltip) = match value.as_deref() {
                    Some("important") => (Some("accent"), "More Message Options (Important)"),
                    Some("urgent") => (Some("error"), "More Message Options (Urgent)"),
                    _ => (None, "More Message Options"),
                };
                if let Some(class) = class {
                    options.add_css_class(class);
                }
                options.set_tooltip_text(Some(tooltip));
            }
        });

        // Editing shows as a quote at the top of the card, not as a bar
        // across the window: the mode sits where the text being changed is.
        let edit_title = gtk::Label::builder()
            .label("Editing Message")
            .xalign(0.0)
            .build();
        edit_title.add_css_class("caption");
        edit_title.add_css_class("dim-label");
        // A preview of the message being edited (its full text is in the
        // field below): up to two lines (homefront#223).
        let edit_text = gtk::Label::builder()
            .xalign(0.0)
            .wrap(true)
            .wrap_mode(gtk::pango::WrapMode::WordChar)
            .lines(2)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .build();
        let edit_lines = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .hexpand(true)
            .valign(gtk::Align::Center)
            .build();
        edit_lines.append(&edit_title);
        edit_lines.append(&edit_text);
        let edit_cancel = gtk::Button::builder()
            .icon_name("window-close-symbolic")
            .tooltip_text("Cancel Editing")
            .valign(gtk::Align::Center)
            .build();
        edit_cancel.add_css_class("flat");
        edit_cancel.add_css_class("circular");
        let edit_preview = gtk::Box::builder().visible(false).build();
        edit_preview.add_css_class("reply-preview");
        edit_preview.append(&edit_lines);
        edit_preview.append(&edit_cancel);

        field.card.prepend(&edit_preview);
        composer.insert_action_group("composer", Some(&composer_actions));
        field.actions.prepend(&options);
        // "!" sets the message priority, as in the Mattermost app (shoptalk #8).
        let priority_menu = gtk::gio::Menu::new();
        priority_menu.append(Some("Standard"), Some("composer.priority::standard"));
        priority_menu.append(Some("Important"), Some("composer.priority::important"));
        priority_menu.append(Some("Urgent"), Some("composer.priority::urgent"));
        let priority_button = gtk::MenuButton::builder()
            .icon_name("mm-alert-circle-symbolic")
            .tooltip_text("Message priority")
            .menu_model(&priority_menu)
            .valign(gtk::Align::Center)
            .build();
        priority_button.add_css_class("flat");
        priority_button.add_css_class("composer-tool");
        field.tools.append(&priority_button);
        priority_action.connect_state_notify({
            let priority_button = priority_button.clone();
            move |action| {
                let value = action.state().and_then(|s| s.get::<String>());
                priority_button.remove_css_class("accent");
                priority_button.remove_css_class("error");
                match value.as_deref() {
                    Some("important") => priority_button.add_css_class("accent"),
                    Some("urgent") => priority_button.add_css_class("error"),
                    _ => {}
                }
            }
        });

        let editing: Rc<RefCell<Option<String>>> = Rc::new(RefCell::new(None));
        let draft_before_edit: Rc<RefCell<Option<String>>> = Rc::new(RefCell::new(None));
        edit_cancel.connect_clicked({
            let editing = editing.clone();
            let draft = draft_before_edit.clone();
            let preview = edit_preview.clone();
            let entry = entry.clone();
            move |_| {
                *editing.borrow_mut() = None;
                preview.set_visible(false);
                let draft = draft.borrow_mut().take().unwrap_or_default();
                entry.buffer().set_text(&draft);
            }
        });

        // Sits between the feed and the composer, reserving no space when
        // empty: a line that appears and disappears must not shove the
        // conversation up and down.
        let typing = gtk::Label::builder()
            .xalign(0.0)
            .margin_start(14)
            .wrap(true)
            .wrap_mode(gtk::pango::WrapMode::WordChar)
            .visible(false)
            .build();
        typing.add_css_class("typing-line");
        typing.add_css_class("dim-label");

        // Losing the socket is a state of the whole window, not an event, so
        // it gets a banner that stays up rather than a toast that scrolls by.
        // The text is a socket error, not markup.
        let connection = adw::Banner::builder()
            .use_markup(false)
            .revealed(false)
            .build();

        let conversation = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .build();
        conversation.append(&connection);
        conversation.append(&call_banner);
        conversation.append(&scroll_overlay);

        // The feed runs on under the composer: the bottom is an overlay, and
        // the list is padded by its height so the newest message can still
        // scroll clear of it (Shiza's content page does the same).
        let bottom = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .valign(gtk::Align::End)
            .build();
        bottom.add_css_class("chat-input-backdrop");
        bottom.append(&typing);
        bottom.append(&attachments);
        bottom.append(&composer);
        scroll_overlay.add_overlay(&bottom);
        let on_scrollforward: Rc<dyn Fn()> = Rc::new(on_scrollforward);
        add_jump_to_latest(
            &scroll_overlay,
            &feed_stack,
            &bottom,
            on_scrollforward.clone(),
        );
        let feed: Rc<RefCell<Option<Rc<FeedView>>>> = Rc::default();
        let feed_pad = feed_pad(&bottom, {
            let feed = feed.clone();
            Rc::new(move || {
                let view = feed.borrow().clone()?;
                let pinned = *view.pinned_to_bottom.borrow();
                Some((view.list.clone(), pinned))
            })
        });
        let feed_parts = FeedParts {
            render_context: render_context.clone(),
            on_scrollback: Rc::new(on_scrollback),
            on_scrollforward,
            bottom: bottom.clone(),
            pad_class: feed_pad.class.clone(),
            phone: Rc::new(Cell::new(false)),
        };
        // Blank until the first channel claims it, so the pane always has a
        // list to answer for.
        let first = build_feed_view(&feed_parts, &feed_stack);
        feed_stack.set_visible_child(&first.scroller);
        *feed.borrow_mut() = Some(first.clone());

        let placeholder = adw::StatusPage::builder()
            .icon_name("chat-message-new-symbolic")
            .title("No Channel Selected")
            .description("Pick a channel from the sidebar to start reading")
            .build();

        let spinner = gtk::Spinner::builder()
            .halign(gtk::Align::Center)
            .valign(gtk::Align::Center)
            .width_request(32)
            .height_request(32)
            .build();
        let stack = gtk::Stack::new();
        stack.add_named(&placeholder, Some("empty"));
        stack.add_named(&spinner, Some("loading"));
        stack.add_named(&conversation, Some("conversation"));
        stack.set_visible_child_name("empty");

        // Dropping files anywhere over the conversation attaches them. The
        // target is the whole pane rather than the composer: aiming at a
        // one-line text box is a needlessly precise thing to ask of a drag.
        let drop = gtk::DropTarget::new(
            gtk::gdk::FileList::static_type(),
            gtk::gdk::DragAction::COPY,
        );
        drop.connect_drop({
            let on_files = on_files.clone();
            move |_, value, _, _| {
                let Ok(files) = value.get::<gtk::gdk::FileList>() else {
                    return false;
                };
                let paths: Vec<std::path::PathBuf> =
                    files.files().iter().filter_map(|f| f.path()).collect();
                if paths.is_empty() {
                    return false;
                }
                on_files(paths);
                true
            }
        });
        conversation.add_controller(drop);

        // A toolbar view rather than a plain box: on a narrow window the call
        // dock moves in here as a bottom bar, since the sidebar it normally
        // lives in is off-screen.
        let widget = adw::ToolbarView::builder()
            .bottom_bar_style(adw::ToolbarStyle::RaisedBorder)
            .reveal_bottom_bars(false)
            .build();
        widget.add_top_bar(&header);
        widget.set_content(Some(&stack));

        ChatView {
            widget,
            title,
            header_icon,
            subtitle,
            topic: RefCell::default(),
            presence_line: RefCell::default(),
            people: RefCell::default(),
            header_channel: RefCell::default(),
            feed,
            feeds: RefCell::new(vec![first]),
            feed_stack,
            feed_parts,
            render_context,
            entry,
            call_button,
            inbox_button,
            compact_header: Cell::new(false),
            inbox_wanted: Cell::new(false),
            header_section,
            inbox_badge,
            call_banner,
            stack,
            loading_spinner: spinner,
            spinner_epoch: Rc::new(Cell::new(0)),
            complete,
            priority_action,
            channel_button,
            agent_section,
            agent_actions: Rc::new(RefCell::new(vec![catch_up.clone()])),
            typing,
            field,
            edit_preview,
            edit_text,
            placeholder: composer_hint,
            draft_before_edit,
            _bottom_size: feed_pad.paintable,
            editing,
            restoring,
            showing: RefCell::new(None),
            older_spinner,
            loading: Rc::new(RefCell::new(false)),
            connection,
        }
    }

    /// Asks the list for a position, remembering the request when the list is
    /// not in a state to act on it.
    /// The conversation list on screen.
    fn feed(&self) -> Rc<FeedView> {
        self.feed
            .borrow()
            .clone()
            .expect("the pane always has a feed list")
    }

    /// Puts `channel_id`'s list on screen, building one if none of the kept
    /// ones shows it. Returns whether it was kept, i.e. already drawn.
    fn show_feed_for(&self, channel_id: &str) -> bool {
        let mut feeds = self.feeds.borrow_mut();
        let (view, kept) = match feeds.iter().position(|v| *v.channel.borrow() == channel_id) {
            Some(i) => (feeds.remove(i), true),
            None => {
                // The blank starting list is claimed rather than left empty.
                let view = match feeds.iter().position(|v| v.channel.borrow().is_empty()) {
                    Some(i) => feeds.remove(i),
                    None => build_feed_view(&self.feed_parts, &self.feed_stack),
                };
                *view.channel.borrow_mut() = channel_id.to_string();
                view.fresh.set(true);
                (view, false)
            }
        };
        // The lists kept for later are hidden, not just off the stack's
        // page: a hidden widget's style is never recomputed, while a page that
        // is merely not shown is restyled with the rest of the window (the
        // composer padding is a window-wide style, rewritten as it grows).
        // Kept lists cost each layout about as much as the one on screen.
        view.scroller.set_visible(true);
        self.feed_stack.set_visible_child(&view.scroller);
        for other in feeds.iter() {
            other.scroller.set_visible(false);
        }
        set_scrolled_up(&self.feed_parts.bottom, &view.scroller.vadjustment());
        feeds.insert(0, view.clone());
        while feeds.len() > FEED_VIEWS {
            if let Some(old) = feeds.pop() {
                // Tearing down a list of sixty rows takes a few frames' worth
                // of time; the channel being opened goes on screen first.
                let stack = self.feed_stack.clone();
                glib::idle_add_local_once(move || stack.remove(&old.scroller));
            }
        }
        *self.feed.borrow_mut() = Some(view);
        kept
    }

    fn request_scroll(&self, position: u32) {
        self.feed()
            .list
            .scroll_to(position, gtk::ListScrollFlags::NONE, None);
        // Held only while the list has no allocation to scroll within, and
        // stamped with the request it belongs to: by the time the list is
        // measured this may have been superseded by a saved anchor, and
        // re-issuing it then would drag the reader to the bottom the anchor
        // had just moved them away from.
        self.feed().pending_scroll.set(
            (self.feed().list.height() == 0).then(|| (self.feed().scroll_epoch.get(), position)),
        );
    }

    /// Claims the feed for a new programmatic scroll, invalidating the one
    /// before it.
    fn begin_scroll(&self) -> (u64, Rc<Cell<u64>>) {
        let epoch = self.feed().scroll_epoch.get().wrapping_add(1);
        self.feed().scroll_epoch.set(epoch);
        (epoch, self.feed().scroll_epoch.clone())
    }

    /// Marks the first page of a channel as in flight. Only matters while
    /// there is nothing to show: a reload over existing messages should leave
    /// them on screen rather than blank the pane.
    pub fn set_loading(&self, loading: bool) {
        *self.loading.borrow_mut() = loading;
    }

    pub fn set_typing(&self, names: &[String]) {
        let text = match names {
            [] => String::new(),
            [one] => format!("{one} is typing…"),
            [one, two] => format!("{one} and {two} are typing…"),
            [one, two, ..] => format!("{one}, {two} and others are typing…"),
        };
        self.typing.set_visible(!text.is_empty());
        self.typing.set_text(&text);
    }

    /// `None` means connected. Anything else is shown until it is cleared.
    pub fn set_connection_problem(&self, problem: Option<&str>) {
        match problem {
            Some(text) => {
                self.connection.set_title(text);
                self.connection.set_revealed(true);
            }
            None => self.connection.set_revealed(false),
        }
    }

    /// Rebuilds the agent menu: one entry to summarise this channel, and one
    /// per bot to go and talk to it.
    /// How many people are in the channel, shown beside the topic. It answers
    /// "who can see this" without opening the member list.
    pub fn set_people(&self, channel_id: &str, members: i64, online: Option<usize>) {
        *self.people.borrow_mut() = Some((channel_id.to_string(), members, online));
        self.redraw_subtitle();
    }

    /// The line under the name: a person's presence in a DM, otherwise the
    /// topic, and without a topic how many are here and how many online.
    fn redraw_subtitle(&self) {
        let channel = self.header_channel.borrow();
        let people = self
            .people
            .borrow()
            .as_ref()
            .filter(|(id, _, _)| *id == *channel)
            .map(|(_, n, online)| people_line(*n, *online));
        let topic = self.topic.borrow();
        let line = match (self.presence_line.borrow().clone(), people) {
            (Some(presence), _) => presence,
            // The approved sheet's header says "12 members" (shoptalk #2); the
            // topic shows until the count has arrived.
            (None, Some(people)) => people,
            _ => topic.clone(),
        };
        self.subtitle.set_visible(!line.is_empty());
        self.subtitle.set_text(&line);
    }

    pub fn set_agents(&self, bots: &[(String, String)], on_open: impl Fn(String) + 'static) {
        self.agent_section.remove_all();
        if bots.is_empty() {
            return;
        }
        self.agent_section
            .append(Some("Catch Me Up"), Some("agent.catch-up"));

        let chats = gtk::gio::Menu::new();
        let on_open = Rc::new(on_open);
        let group = gtk::gio::SimpleActionGroup::new();
        for (index, (id, name)) in bots.iter().enumerate() {
            let action_name = format!("chat-{index}");
            let action = gtk::gio::SimpleAction::new(&action_name, None);
            action.connect_activate({
                let on_open = on_open.clone();
                let id = id.clone();
                move |_, _| on_open(id.clone())
            });
            group.add_action(&action);
            chats.append(Some(name), Some(&format!("agent.{action_name}")));
        }
        self.agent_section
            .append_submenu(Some("Chat With Agent"), &chats);

        // Rebuilding replaces the action group, so the fixed entries have to
        // be carried over or "Catch me up" stops working after the first
        // refresh.
        for action in self.agent_actions.borrow().iter() {
            group.add_action(action);
        }
        self.channel_button
            .insert_action_group("agent", Some(&group));
    }

    /// Redraws the row of files waiting to go out with the next message.
    pub fn set_attachments(
        &self,
        files: &[(String, String)],
        on_remove: impl Fn(String) + 'static,
    ) {
        self.field.set_attachments(files, on_remove);
    }

    /// A file being uploaded shows as a chip that is not yet removable.
    pub fn set_uploading(&self, count: usize) {
        self.field.set_uploading(count);
    }

    /// Puts the composer into edit mode for an existing post.
    ///
    /// Editing reuses the composer rather than opening a second one: there is
    /// only ever one message being written at a time, and a separate box would
    /// be a second place to lose text in.
    pub fn begin_edit(&self, post_id: &str, text: &str) {
        // Editing a second message keeps the draft from before the first.
        if self.editing.replace(Some(post_id.to_string())).is_none() {
            *self.draft_before_edit.borrow_mut() = Some(self.composer_text());
        }
        self.edit_text
            .set_label(text.lines().next().unwrap_or_default());
        self.edit_preview.set_visible(true);
        self.set_composer_text(text);
        self.entry.grab_focus();
    }

    /// Leaves edit mode and puts back what was being written before it.
    pub fn end_edit(&self) {
        *self.editing.borrow_mut() = None;
        self.edit_preview.set_visible(false);
        let draft = self.draft_before_edit.borrow_mut().take();
        self.set_composer_text(&draft.unwrap_or_default());
    }

    /// The post being edited, if any.
    pub fn editing(&self) -> Option<String> {
        self.editing.borrow().clone()
    }

    /// Answers an outstanding completion query.
    pub fn set_completions(&self, items: Vec<super::autocomplete::Candidate>) {
        self.complete.set_candidates(items);
    }

    /// The priority for the message being written: "", "important" or
    /// "urgent". Empty means standard, which is what the server expects.
    pub fn priority(&self) -> String {
        match self.priority_action.state().and_then(|s| s.get::<String>()) {
            Some(value) if value != "standard" => value,
            _ => String::new(),
        }
    }

    /// Back to standard once a message has gone out. Priority is per message,
    /// and a sticky "urgent" would quietly escalate everything after it.
    pub fn reset_priority(&self) {
        self.priority_action.set_state(&"standard".to_variant());
    }

    /// What is in the composer right now.
    pub fn composer_text(&self) -> String {
        composer_buffer_text(&self.entry.buffer())
    }

    /// Puts a draft back. Setting the buffer fires `changed`, which would
    /// otherwise be read as the user typing and save the draft straight back —
    /// hence the guard.
    pub fn set_composer_text(&self, text: &str) {
        if self.composer_text() == text {
            return;
        }
        *self.restoring.borrow_mut() = true;
        self.entry.buffer().set_text(text);
        // Put the cursor where they left off, not at the front.
        let buffer = self.entry.buffer();
        buffer.place_cursor(&buffer.end_iter());
        *self.restoring.borrow_mut() = false;
    }

    /// Bench (`MATRAS_BENCH`): the open conversation's scroll position.
    pub fn bench_adjustment(&self) -> Option<gtk::Adjustment> {
        Some(self.feed().scroller.vadjustment())
    }

    /// Demo: scroll `px` up from where the feed is, as a reader's wheel would.
    pub fn demo_scroll_up(&self, px: f64) {
        if let Some(adj) = self.feed().list.vadjustment() {
            adj.set_value((adj.value() - px).max(0.0));
        }
    }

    /// Demo: opens the composer's options menu, as a click on it does.
    pub fn demo_open_options(&self) {
        let options = self
            .entry
            .ancestor(gtk::Box::static_type())
            .into_iter()
            .flat_map(|w| std::iter::successors(Some(w), |w| w.parent()))
            .find(|w| w.has_css_class("composer-row"))
            // The "+" leads the actions row under the field (shoptalk #8).
            .and_then(|row| row.last_child())
            .and_then(|actions| actions.first_child())
            .and_then(|w| w.downcast::<gtk::ToggleButton>().ok());
        if let Some(options) = options {
            options.set_active(true);
        }
    }

    pub fn focus_composer(&self) {
        self.entry.grab_focus();
    }

    pub fn set_calls_available(&self, available: bool, reason: Option<&str>) {
        self.call_button.set_sensitive(available);
        if let Some(reason) = reason {
            self.call_button.set_tooltip_text(Some(reason));
        }
        self.sync_header_buttons();
    }

    /// Reflects our own membership. Everything you can *do* inside a call is
    /// in the dock now; the header only starts, joins or ends one.
    pub fn set_in_call(&self, in_call: bool, ongoing: bool) {
        self.call_button.set_icon_name(if in_call {
            "call-stop-symbolic"
        } else {
            "call-start-symbolic"
        });
        self.call_button
            .set_tooltip_text(Some(match (in_call, ongoing) {
                (true, _) => "Leave Call",
                // A call is running here and we are outside it: the button
                // joins, which is not something an icon alone ever says.
                (false, true) => "Join Call",
                (false, false) => "Start Call",
            }));
        set_active(&self.call_button, in_call, "destructive-action");
        if in_call {
            self.call_button.set_sensitive(true);
        } else {
            // Accent while a call is waiting for you, so the header agrees
            // with the banner instead of looking idle.
            set_active(&self.call_button, ongoing, "suggested-action");
        }
        self.call_banner
            .set_button_label((!in_call).then_some("Join"));
        self.sync_header_buttons();
    }

    pub fn set_call_in_progress(&self, participants: Option<usize>) {
        match participants {
            Some(n) => {
                self.call_banner.set_title(&match n {
                    0 => "Call starting".to_string(),
                    1 => "Call in progress · 1 person".to_string(),
                    n => format!("Call in progress · {n} people"),
                });
                self.call_banner.set_revealed(true);
            }
            None => self.call_banner.set_revealed(false),
        }
    }

    fn set_inbox_count(&self, count: i64) {
        self.inbox_badge.set_visible(count > 0);
        self.inbox_badge.set_text(&count.to_string());
        self.inbox_button.set_tooltip_text(Some(&if count > 0 {
            format!("{count} unread — mentions and threads")
        } else {
            "Mentions and Threads".to_string()
        }));
        self.sync_header_buttons();
    }

    pub fn set_inbox_button_visible(&self, visible: bool) {
        self.inbox_wanted.set(visible);
        self.sync_header_buttons();
    }

    /// Below the phone breakpoint the header has room for the back button,
    /// the channel name and one menu, so the inbox and call buttons become
    /// the first entries of the channel menu instead.
    pub fn set_compact_header(&self, compact: bool) {
        if self.compact_header.replace(compact) != compact {
            self.sync_header_buttons();
        }
        // The same width is the phone's: see [`list_scrollbar_policy`].
        if self.feed_parts.phone.replace(compact) != compact {
            for view in self.feeds.borrow().iter() {
                view.scroller
                    .set_vscrollbar_policy(list_scrollbar_policy(compact));
            }
        }
    }

    fn sync_header_buttons(&self) {
        let compact = self.compact_header.get();
        let inbox = self.inbox_wanted.get();
        self.inbox_button.set_visible(inbox && !compact);
        // The approved sheet keeps the call button in the phone's header
        // (back, channel, call, menu); only the inbox moves to the menu.
        self.call_button.set_visible(true);
        self.header_section.remove_all();
        if !compact {
            return;
        }
        if inbox {
            let label = match self.inbox_badge.get_visible() {
                true => format!("Mentions and Threads ({})", self.inbox_badge.text()),
                false => "Mentions and Threads".to_string(),
            };
            self.header_section
                .append(Some(&label), Some("header.inbox"));
        }
    }

    /// Scrolls the feed so a particular message is in view and briefly
    /// highlights it. Returns false when that message is not on screen — the
    /// caller then knows it has to fetch further back first.
    /// A jump to a post the trimmed list left out puts the rest back first.
    fn untrim_for(&self, post_id: &str) {
        let feed = self.feed();
        if feed.trim.get().is_none() {
            return;
        }
        let shown = (0..feed.messages.n_items())
            .filter_map(|position| model_item(&feed.messages, position))
            .any(|item| item.post_id() == Some(post_id));
        if !shown {
            untrim(&feed.trim, &feed.all_items, &feed.messages);
        }
    }

    pub fn scroll_to_post(&self, post_id: &str) -> bool {
        self.untrim_for(post_id);
        let Some(position) = (0..self.feed().messages.n_items()).find(|&position| {
            model_item(&self.feed().messages, position)
                .and_then(|i| i.post_id().map(str::to_owned))
                .as_deref()
                == Some(post_id)
        }) else {
            return false;
        };

        if let Some(FeedItem::Post {
            post,
            grouped,
            revision,
            ..
        }) = model_item(&self.feed().messages, position)
        {
            let replacement = glib::BoxedAnyObject::new(FeedItem::Post {
                post,
                grouped,
                highlight: true,
                revision,
            });
            self.feed().messages.splice(position, 1, &[replacement]);
        }
        if scroll_trace_enabled() {
            tracing::warn!(
                target: "matras::scroll",
                event = "programmatic-scroll-to",
                reason = "explicit-post-navigation",
                post_id,
                position,
                "scroll trace"
            );
        }
        self.feed()
            .list
            .scroll_to(position, gtk::ListScrollFlags::FOCUS, None);

        let model = self.feed().messages.clone();
        let id = post_id.to_string();
        glib::timeout_add_local_once(std::time::Duration::from_secs(2), move || {
            let Some(position) = (0..model.n_items()).find(|&position| {
                model_item(&model, position)
                    .and_then(|i| i.post_id().map(str::to_owned))
                    .as_deref()
                    == Some(id.as_str())
            }) else {
                return;
            };
            if let Some(FeedItem::Post {
                post,
                grouped,
                revision,
                ..
            }) = model_item(&model, position)
            {
                model.splice(
                    position,
                    1,
                    &[glib::BoxedAnyObject::new(FeedItem::Post {
                        post,
                        grouped,
                        highlight: false,
                        revision,
                    })],
                );
            }
        });
        true
    }

    /// The stable item currently crossing 30% of the viewport. Returning a
    /// post id rather than pixels makes the position survive fonts, window
    /// width and late media layout.
    pub fn current_anchor(&self) -> Option<(String, Option<String>)> {
        let channel_id = self.showing.borrow().clone()?;
        if *self.feed().pinned_to_bottom.borrow() {
            return Some((channel_id, None));
        }
        let target_y = self.feed().list.height() as f32 * 0.30;
        let mut best: Option<(String, f32)> = None;
        self.feed()
            .visible_posts
            .borrow_mut()
            .retain(|(post_id, weak)| {
                let Some(widget) = weak.upgrade() else {
                    return false;
                };
                if !widget.is_mapped() {
                    return true;
                }
                if let Some(bounds) = widget.compute_bounds(&self.feed().list) {
                    let distance = (bounds.y() - target_y).abs();
                    if best.as_ref().is_none_or(|(_, old)| distance < *old) {
                        best = Some((post_id.clone(), distance));
                    }
                }
                true
            });
        Some((channel_id, best.map(|(post_id, _)| post_id)))
    }

    /// Restores a saved post and then aligns its top to 30% of the viewport.
    /// This is an explicit navigation operation, not pagination compensation;
    /// normal kinetic scrolling never writes Adjustment.value.
    pub fn restore_anchor(&self, post_id: &str) -> bool {
        self.untrim_for(post_id);
        let Some(position) = (0..self.feed().messages.n_items()).find(|&position| {
            model_item(&self.feed().messages, position)
                .and_then(|item| item.post_id().map(str::to_owned))
                .as_deref()
                == Some(post_id)
        }) else {
            return false;
        };
        if scroll_trace_enabled() {
            tracing::warn!(
                target: "matras::scroll",
                event = "programmatic-scroll-to",
                reason = "restore-saved-anchor",
                post_id,
                position,
                "scroll trace"
            );
        }
        let wanted = post_id.to_string();
        let rows = self.feed().visible_posts.clone();
        let Some(adjustment) = self.feed().list.vadjustment() else {
            return false;
        };
        let (epoch, epochs) = self.begin_scroll();
        self.request_scroll(position);

        let attempts = Rc::new(Cell::new(0u8));
        let started = std::time::Instant::now();
        self.feed().list.add_tick_callback(move |list, _| {
            if epochs.get() != epoch {
                return glib::ControlFlow::Break;
            }
            // Nothing can be placed against a list that has not been measured:
            // every row reports y = 0, 30% of a zero height is the top, and
            // the restore "succeeds" by parking the feed at the beginning of
            // the block — the exact position it exists to avoid. Frames spent
            // waiting for the first allocation do not count against the
            // budget either; a cold window can tick a hundred times before it
            // has a size, which used to exhaust the budget before there was
            // anything to scroll within. Time-bounded rather than
            // frame-bounded, so a window that never gets one stops asking.
            if list.height() == 0 {
                return match started.elapsed() < std::time::Duration::from_secs(2) {
                    true => glib::ControlFlow::Continue,
                    false => glib::ControlFlow::Break,
                };
            }
            attempts.set(attempts.get() + 1);
            let widget = rows
                .borrow()
                .iter()
                .find_map(|(post_id, weak)| (post_id == &wanted).then(|| weak.upgrade()).flatten());
            if let Some(widget) = widget {
                if let Some(bounds) = widget.compute_bounds(list) {
                    let target = list.height() as f64 * 0.30;
                    let value = adjustment.value() + bounds.y() as f64 - target;
                    let maximum = (adjustment.upper() - adjustment.page_size()).max(0.0);
                    adjustment.set_value(value.clamp(0.0, maximum));
                    return glib::ControlFlow::Break;
                }
            }
            // The row is not realised, so the scroll has not happened: the
            // request was made in the same frame as the splice that brought
            // the posts in, and the list had no allocation to act on. Ask
            // again now that it has one.
            list.scroll_to(position, gtk::ListScrollFlags::NONE, None);
            if attempts.get() >= 8 {
                glib::ControlFlow::Break
            } else {
                glib::ControlFlow::Continue
            }
        });
        true
    }

    fn scroll_to_newest(&self, reason: &str) {
        let position = self.feed().messages.n_items().saturating_sub(1);
        if scroll_trace_enabled() {
            tracing::warn!(
                target: "matras::scroll",
                event = "programmatic-scroll-to",
                reason,
                position,
                "scroll trace"
            );
        }
        let Some(adjustment) = self.feed().list.vadjustment() else {
            return;
        };
        let (epoch, epochs) = self.begin_scroll();
        self.request_scroll(position);

        let attempts = Rc::new(Cell::new(0u8));
        let started = std::time::Instant::now();
        self.feed().list.add_tick_callback(move |list, _| {
            if epochs.get() != epoch {
                return glib::ControlFlow::Break;
            }
            // Same reason as the anchor restore: before the first allocation
            // the bottom is zero and every frame spent here is a frame of the
            // budget wasted on a list that cannot move yet.
            if list.height() == 0 {
                return match started.elapsed() < std::time::Duration::from_secs(2) {
                    true => glib::ControlFlow::Continue,
                    false => glib::ControlFlow::Break,
                };
            }
            attempts.set(attempts.get() + 1);
            let bottom = (adjustment.upper() - adjustment.page_size()).max(0.0);
            if adjustment.value() < bottom {
                adjustment.set_value(bottom);
            }
            // Four frames is about one re-measure pass and short enough that
            // it cannot fight a reader who starts scrolling away.
            if attempts.get() >= 4 {
                glib::ControlFlow::Break
            } else {
                glib::ControlFlow::Continue
            }
        });
    }

    /// Whether a post belongs in the feed on screen at all — the question
    /// both "should this row be appended" and "should sending it move the
    /// reader" turn on.
    fn feed_shows(showing: Option<&str>, post: &Post, crt: bool) -> bool {
        showing == Some(post.channel_id.as_str())
            && !post.is_deleted()
            && !post.is_system()
            && !(crt && post.is_reply())
    }

    /// Puts the feed at the bottom because *you* posted. Following only when
    /// the reader was already at the live edge is the right rule for someone
    /// else's message and the wrong one for your own: every other client
    /// shows you what you just sent, wherever you had been reading. It
    /// deliberately ignores `at_latest` too — the post is appended to the
    /// block on screen, so the end of that block is where it is.
    ///
    /// Does nothing when the post is not in this feed (a reply CRT keeps in
    /// its thread, or a thread whose root lives in another channel), so
    /// answering in the thread panel does not drag the channel behind it.
    pub fn follow_own_post(&self, post: &Post, state: &SharedState) {
        if !Self::feed_shows(
            self.showing.borrow().as_deref(),
            post,
            state.borrow().crt_enabled,
        ) {
            return;
        }
        *self.feed().pinned_to_bottom.borrow_mut() = true;
        self.scroll_to_newest("own-message-sent");
    }

    /// Says, at the top of the feed, that the page before this one is on its
    /// way. Without it a scrollback that takes a moment looks like the start
    /// of the channel.
    pub fn set_loading_older(&self, loading: bool) {
        if scroll_trace_enabled() {
            tracing::info!(
                target: "matras::scroll",
                event = "older-loading-indicator",
                loading,
                "scroll trace"
            );
        }
        if loading {
            self.older_spinner.set_visible(true);
            self.older_spinner.start();
        } else {
            self.older_spinner.stop();
            self.older_spinner.set_visible(false);
        }
    }

    /// A network error should be retryable on the next adjustment change even
    /// if the reader is still close to the history edge.
    pub fn retry_older_on_next_edge_change(&self) {
        self.feed().pagination_armed.set(true);
    }

    fn replace_feed(
        &self,
        items: Vec<FeedItem>,
        state: &SharedState,
        avatars: &Avatars,
        actions: &MessageActions,
    ) {
        *self.render_context.borrow_mut() = Some(RenderContext {
            state: state.clone(),
            avatars: avatars.clone(),
            actions: actions.clone(),
        });

        let feed = self.feed();
        let items = {
            *feed.all_items.borrow_mut() = items.clone();
            match feed
                .trim
                .get()
                .and_then(|first| items.iter().position(|item| item.fingerprint() == first))
            {
                Some(k) => items[k..].to_vec(),
                None => {
                    feed.trim.set(None);
                    items
                }
            }
        };
        let old: Vec<u64> = (0..self.feed().messages.n_items())
            .filter_map(|position| model_item(&self.feed().messages, position))
            .map(|item| item.fingerprint())
            .collect();
        let new: Vec<u64> = items.iter().map(FeedItem::fingerprint).collect();
        let (prefix, removed, end) = splice_window(&old, &new);
        if removed == 0 && prefix == end {
            return;
        }
        // Same number of items in the changed span: replace only the ones
        // that changed. One span from the first change to the last rebuilt
        // every row in between (shoptalk #16: 14 rows in one frame).
        super::touch_debug::log(&format!(
            "feed-rows-changed at {prefix}: -{removed} +{}",
            end - prefix
        ));
        if removed == end - prefix {
            for i in prefix..end {
                if old[i] != new[i] {
                    self.feed().messages.splice(
                        i as u32,
                        1,
                        &[glib::BoxedAnyObject::new(items[i].clone())],
                    );
                }
            }
            return;
        }
        let additions: Vec<glib::BoxedAnyObject> = items[prefix..end]
            .iter()
            .cloned()
            .map(glib::BoxedAnyObject::new)
            .collect();
        if scroll_trace_enabled() {
            let adjustment = self.feed().list.vadjustment();
            tracing::info!(
                target: "matras::scroll",
                event = "feed-splice",
                old_items = old.len(),
                new_items = new.len(),
                prefix,
                removed,
                added = additions.len(),
                value = adjustment.as_ref().map(gtk::Adjustment::value),
                upper = adjustment.as_ref().map(gtk::Adjustment::upper),
                page_size = adjustment.as_ref().map(gtk::Adjustment::page_size),
                "scroll trace"
            );
        }
        self.feed()
            .messages
            .splice(prefix as u32, removed as u32, &additions);
    }

    /// Rebinds only rows that use a newly-arrived non-avatar resource.
    /// Avatars update their weakly registered widgets directly; file previews,
    /// video heads and custom emoji need their containing row rebuilt because
    /// they can change the row's widget shape.
    pub fn refresh_resource(
        &self,
        key: &str,
        state: &SharedState,
        avatars: &Avatars,
        actions: &MessageActions,
    ) {
        if !key.contains(':') {
            return;
        }
        *self.render_context.borrow_mut() = Some(RenderContext {
            state: state.clone(),
            avatars: avatars.clone(),
            actions: actions.clone(),
        });
        let affected: Vec<(u32, FeedItem)> = (0..self.feed().messages.n_items())
            .filter_map(|position| {
                let item = model_item(&self.feed().messages, position)?;
                item.uses_resource(key).then_some((position, item))
            })
            .collect();
        if scroll_trace_enabled() && !affected.is_empty() {
            tracing::info!(
                target: "matras::scroll",
                event = "resource-rows-refresh",
                key,
                rows = affected.len(),
                "scroll trace"
            );
        }
        for (position, item) in affected {
            self.feed()
                .messages
                .splice(position, 1, &[glib::BoxedAnyObject::new(item)]);
        }
    }

    /// Adds the just-fetched older page to the top of the feed without
    /// touching a single row that was already on screen.
    ///
    /// `refresh` used to be the only way in: a scrollback page landing called
    /// it same as everything else, which meant tearing down and rebuilding
    /// every row already read — avatars, rich text, reaction strips, the
    /// works — for the sake of showing `posts.len()` new ones above them.
    /// Scroll to the top of a busy channel a few times and that rebuild grows
    /// with everything ever paged in, which is exactly the kind of
    /// main-thread stall GNOME calls "not responding". Nothing about an
    /// already-rendered row changes when older history arrives, so this only
    /// builds the new rows and splices them in.
    ///
    /// `merged` is the channel's full post list (oldest first) *after* the
    /// new page was folded in — the same shape `refresh` itself already works
    /// from, so a caller that already has the feed does not have to reshape it
    /// to use this.
    ///
    /// `at_oldest_title` carries both the "did this page reach the very
    /// start of the channel" flag and the name that goes on the label if so
    /// — folded into one `Option` rather than two parameters, since the name
    /// is never wanted without the flag.
    pub fn prepend_older(
        &self,
        merged: &[Post],
        at_oldest_title: Option<&str>,
        state: &SharedState,
        avatars: &Avatars,
        actions: &MessageActions,
        restored: impl FnOnce() + 'static,
    ) {
        // Keep the existing ListStore objects and let GtkListView retain its
        // own scroll anchor across the prefix splice. Do not intercept smooth
        // scrolling or write Adjustment.value here: both fight GTK's kinetic
        // scrolling and can turn one gesture into a jump through the new page.
        let crt = state.borrow().crt_enabled;
        let items = build_feed_items(merged, state, crt, None, at_oldest_title);
        self.replace_feed(items, state, avatars, actions);
        restored();
    }

    /// Appends a just-arrived post as one row, instead of rebuilding the
    /// whole feed for it — the live-event counterpart of `prepend_older`.
    /// Only sound when it lands at the very end of the channel already on
    /// screen and there is a real message row to append after; anything else
    /// (a different channel, CRT hiding a reply, an empty or still-loading
    /// feed) returns false so the caller falls back to `refresh`.
    pub fn append_post(
        &self,
        post: &Post,
        state: &SharedState,
        avatars: &Avatars,
        actions: &MessageActions,
    ) -> bool {
        if !Self::feed_shows(
            self.showing.borrow().as_deref(),
            post,
            state.borrow().crt_enabled,
        ) {
            return false;
        }

        let Some((
            _,
            FeedItem::Post {
                post: prev_post, ..
            },
        )) = (0..self.feed().messages.n_items())
            .rev()
            .find_map(|position| {
                model_item(&self.feed().messages, position).and_then(|item| {
                    matches!(item, FeedItem::Post { .. }).then_some((position, item))
                })
            })
        else {
            return false;
        };

        let day = message::format_day(post.create_at);
        let same_day = message::format_day(prev_post.create_at) == day;
        if !same_day {
            self.feed()
                .messages
                .append(&glib::BoxedAnyObject::new(FeedItem::Day(day)));
        }

        *self.render_context.borrow_mut() = Some(RenderContext {
            state: state.clone(),
            avatars: avatars.clone(),
            actions: actions.clone(),
        });
        self.feed()
            .messages
            .append(&glib::BoxedAnyObject::new(FeedItem::Post {
                post: Rc::new(post.clone()),
                grouped: groups_with(Some(prev_post.as_ref()), post, state),
                highlight: false,
                revision: post_revision(post, state),
            }));

        if *self.feed().pinned_to_bottom.borrow() {
            self.scroll_to_newest("live-append-while-pinned");
        }
        true
    }

    /// Rebuilds exactly the row for `post`, in place — used for an edit, a
    /// reaction, or an acknowledgement, none of which move a post or change
    /// its neighbours. Returns false when the row is not on screen (a
    /// different channel, or history not paged in this far), so the caller
    /// falls back to `refresh`.
    pub fn replace_post(
        &self,
        post: &Post,
        state: &SharedState,
        avatars: &Avatars,
        actions: &MessageActions,
    ) -> bool {
        let Some(position) = (0..self.feed().messages.n_items()).find(|&position| {
            model_item(&self.feed().messages, position)
                .and_then(|item| item.post_id().map(str::to_owned))
                .as_deref()
                == Some(post.id.as_str())
        }) else {
            return false;
        };
        let prev_post = (0..position)
            .rev()
            .filter_map(|at| model_item(&self.feed().messages, at))
            .find_map(|item| match item {
                FeedItem::Post { post, .. } => Some(post),
                _ => None,
            });
        *self.render_context.borrow_mut() = Some(RenderContext {
            state: state.clone(),
            avatars: avatars.clone(),
            actions: actions.clone(),
        });
        self.feed().messages.splice(
            position,
            1,
            &[glib::BoxedAnyObject::new(FeedItem::Post {
                post: Rc::new(post.clone()),
                grouped: groups_with(prev_post.as_deref(), post, state),
                highlight: false,
                revision: post_revision(post, state),
            })],
        );
        true
    }

    /// Drops the row for a deleted post, if it is on screen. The post itself
    /// already left the feed with the delete event, so there is nothing to
    /// rebuild it into. A day separator or system block that turns out to
    /// have nothing left under it after this is a small cosmetic leftover,
    /// gone on the next full `refresh` (a channel switch, for instance).
    pub fn remove_post(&self, post_id: &str) {
        if let Some(position) = (0..self.feed().messages.n_items()).find(|&position| {
            model_item(&self.feed().messages, position)
                .and_then(|item| item.post_id().map(str::to_owned))
                .as_deref()
                == Some(post_id)
        }) {
            self.feed().messages.remove(position);
        }
    }

    fn stop_loading_spinner(&self) {
        self.spinner_epoch
            .set(self.spinner_epoch.get().wrapping_add(1));
        self.loading_spinner.stop();
    }

    /// Redraws the whole feed for the current channel.
    pub fn refresh(&self, state: &SharedState, avatars: &Avatars, actions: &MessageActions) {
        let st = state.borrow();
        let inbox_count = st.inbox_badge_count();
        let Some(channel_id) = st.current_channel.clone() else {
            drop(st);
            self.set_inbox_count(inbox_count);
            self.stop_loading_spinner();
            self.stack.set_visible_child_name("empty");
            return;
        };
        let Some(channel) = st.channel(&channel_id).cloned() else {
            drop(st);
            self.set_inbox_count(inbox_count);
            self.stop_loading_spinner();
            self.stack.set_visible_child_name("empty");
            return;
        };
        // A list that already shows this channel (the one on screen, or one
        // kept from a recent visit) is a redraw: its rows and scroll position
        // stay, and only what changed meanwhile is spliced in.
        let kept = self.show_feed_for(&channel_id);

        // A channel with no posts *yet* and a fetch in flight is loading; one
        // with no posts and nothing in flight is genuinely empty.
        let waiting =
            *self.loading.borrow() && st.feeds.get(&channel_id).is_none_or(|f| f.posts.is_empty());
        if !waiting {
            self.stop_loading_spinner();
        } else if self.stack.visible_child_name().as_deref() != Some("loading") {
            let epoch = self.spinner_epoch.get().wrapping_add(1);
            self.spinner_epoch.set(epoch);
            start_spinner_later(&self.loading_spinner, {
                let current = self.spinner_epoch.clone();
                move || current.get() == epoch
            });
        }
        self.stack
            .set_visible_child_name(if waiting { "loading" } else { "conversation" });
        let title = st.channel_title(&channel);
        // As the approved sheet writes it (shoptalk #2).
        // As the Mattermost app writes it (shoptalk #8).
        self.placeholder.set_label(&format!("Write to {title}"));
        self.title.set_text(&title);
        if *self.header_channel.borrow() != channel_id || self.header_icon.first_child().is_none() {
            while let Some(child) = self.header_icon.first_child() {
                self.header_icon.remove(&child);
            }
            let icon: gtk::Widget = match channel.dm_teammate_id(&st.me.id) {
                Some(mate) => {
                    let face = adw::Avatar::builder().size(32).build();
                    avatars.apply(&face, mate, &title);
                    face.upcast()
                }
                None => super::sidebar::channel_tile(&channel, 32).upcast(),
            };
            self.header_icon.append(&icon);
        }
        *self.topic.borrow_mut() = channel.header.lines().next().unwrap_or("").to_string();
        *self.presence_line.borrow_mut() = channel
            .dm_teammate_id(&st.me.id)
            .map(|mate| presence_line(st.presence(mate), st.last_seen.get(mate).copied()));
        *self.header_channel.borrow_mut() = channel_id.clone();
        self.redraw_subtitle();

        // Only when something is actually unread: the line is a landmark, not
        // a permanent divider, and it must not sit under every channel you
        // have already read.
        let unread_since = st
            .memberships
            .get(&channel_id)
            .filter(|_| st.unread(&channel_id).is_unread())
            .and_then(|m| m.last_viewed_at)
            .filter(|at| *at > 0);
        // Whether this is a redraw of what is already on screen, as opposed
        // to arriving in a different channel — the scroll position is only
        // worth keeping in the first case.
        let same_channel = kept;
        if !same_channel {
            *self.feed().pinned_to_bottom.borrow_mut() = true;
            self.feed().pagination_armed.set(true);
        }
        *self.showing.borrow_mut() = Some(channel_id.clone());

        let empty = crate::state::ChannelFeed::default();
        let feed = st.feeds.get(&channel_id).unwrap_or(&empty);
        let posts = feed.posts.clone();
        let at_latest = feed.at_latest || posts.is_empty();
        let at_oldest = feed.at_oldest;
        let channel_title = st.channel_title(&channel);
        let crt = st.crt_enabled;
        drop(st);

        self.set_inbox_count(inbox_count);
        let has_anchor = state.borrow().scroll_anchors.contains_key(&channel_id);
        let items = build_feed_items(
            &posts,
            state,
            crt,
            unread_since,
            at_oldest.then_some(channel_title.as_str()),
        );
        if scroll_trace_enabled() {
            tracing::info!(
                target: "matras::scroll",
                event = "feed-refresh",
                channel_id,
                same_channel,
                at_latest,
                pinned = *self.feed().pinned_to_bottom.borrow(),
                posts = posts.len(),
                model_items = self.feed().messages.n_items(),
                "scroll trace"
            );
        }
        // A list being filled for the first time starts with the newest
        // items only, unless it has to show something further up: an unread
        // line older than those, or where the reader left off.
        let unread_kept = items
            .iter()
            .position(|item| matches!(item, FeedItem::Unread))
            .is_none_or(|at| at + TRIM_KEEP >= items.len());
        // Once per list, on its first fill that runs to the newest message: a
        // channel seen for the first time is built while its posts load
        // (with a "loading" line, or a post or two from the local store) and
        // filled when the server answers.
        let full = at_latest && !posts.is_empty();
        if self.feed().fresh.get() && full {
            self.feed().fresh.set(false);
            if unread_kept && !has_anchor && items.len() > TRIM_FROM {
                let first = items[items.len() - TRIM_KEEP].fingerprint();
                self.feed().trim.set(Some(first));
            }
        }
        self.replace_feed(items, state, avatars, actions);

        // Two different questions, which used to share one answer. *Following*
        // the feed as messages arrive is only right when the block runs to the
        // newest message, or a reader parked in history would be dragged
        // forward. *Arriving* in a channel is not following: the reader has
        // asked for it, and the end of what is loaded is the closest thing to
        // now that exists, whereas the top of the block is 60 messages of last
        // session's cache ago. A saved anchor overrides this — the caller
        // restores it right after this returns, and the later scroll wins.
        if (at_latest || !same_channel) && *self.feed().pinned_to_bottom.borrow() {
            // GtkListView owns deferred measurement of its virtual rows. Its
            // position API can target an item before layout; adjustment.upper
            // cannot and left a freshly-opened channel at its oldest message.
            self.scroll_to_newest(match (same_channel, at_latest) {
                (true, _) => "same-channel-refresh-while-pinned",
                (false, true) => "channel-open-at-latest",
                (false, false) => "channel-open-at-end-of-block",
            });
        }
    }
}

/// How close to the end still counts as being at the live edge.
const LIVE_EDGE_SLACK: f64 = 32.0;

pub(super) fn at_live_edge(adjustment: &gtk::Adjustment) -> bool {
    adjustment.value() + adjustment.page_size() >= adjustment.upper() - LIVE_EDGE_SLACK
}

/// Folds one adjustment change into `pinned`, the flag that decides whether an
/// arriving message may move the list.
///
/// Leaving the bottom drops the pin at once; arriving at it only counts if it
/// is still true 80 ms later. A virtual list reports the exact bottom briefly
/// while it re-estimates row heights, and taking that transient at face value
/// is what lets the next arriving post yank a reader out of what they were
/// reading.
pub(super) fn update_live_edge_pin(
    adjustment: &gtk::Adjustment,
    pinned: &Rc<RefCell<bool>>,
    candidate: &Rc<Cell<bool>>,
) {
    if !at_live_edge(adjustment) {
        *pinned.borrow_mut() = false;
        candidate.set(false);
        return;
    }
    if *pinned.borrow() || candidate.replace(true) {
        return;
    }
    let adjustment = adjustment.clone();
    let pinned = pinned.clone();
    let candidate = candidate.clone();
    glib::timeout_add_local_once(std::time::Duration::from_millis(80), move || {
        if candidate.replace(false) && at_live_edge(&adjustment) {
            *pinned.borrow_mut() = true;
        }
    });
}

/// The one window of a list that actually changed, as `(start, removed, end)`:
/// everything before `start`, and everything from `end` on, has the same
/// fingerprint in both. Splicing that window instead of replacing the model is
/// what keeps one appended message from rebuilding every row above it — and,
/// in a GtkListView, what keeps the scroll anchor alive across the update.
pub(super) fn splice_window(old: &[u64], new: &[u64]) -> (usize, usize, usize) {
    let mut prefix = 0usize;
    while prefix < old.len() && prefix < new.len() && old[prefix] == new[prefix] {
        prefix += 1;
    }
    let mut suffix = 0usize;
    while suffix < old.len().saturating_sub(prefix)
        && suffix < new.len().saturating_sub(prefix)
        && old[old.len() - 1 - suffix] == new[new.len() - 1 - suffix]
    {
        suffix += 1;
    }
    (
        prefix,
        old.len().saturating_sub(prefix + suffix),
        new.len().saturating_sub(suffix),
    )
}

/// Puts a virtual list on its last row and holds it there while GtkListView
/// finishes measuring.
///
/// `scroll_to` on its own is not enough for a row spliced in this frame: the
/// list has not measured it yet, so it places the target exactly on the bottom
/// edge of the viewport, concludes nothing has to move, and by the time the row
/// has a height the request is spent. `upper` grew, the value did not, and the
/// message sat just below the fold — which is what made a message you had only
/// just sent fail to show up. Nudging the adjustment over the following frames
/// is the same explicit-navigation escape hatch `restore_anchor` already uses;
/// it never moves the list upwards, so a re-measure that shrinks the estimate
/// cannot jump anyone into history.
/// How long the arrow keeps the list on its newest row: about a second, enough
/// for rows above to be measured and pictures to arrive, while the bottom
/// moves.
const JUMP_HOLD_FRAMES: u32 = 60;

/// Goes to the last row and keeps the list there for `frames` frames, as the
/// rows above are measured and the end moves. Stops early if the reader
/// touches the list.
fn hold_at_newest(list: &gtk::ListView, frames: u32) {
    let Some(adjustment) = list.vadjustment() else {
        return;
    };
    let count = Rc::new(Cell::new(0u32));
    let last_set = Rc::new(Cell::new(f64::NAN));
    list.add_tick_callback(move |list, _| {
        count.set(count.get() + 1);
        // The reader moved it: let go.
        let set = last_set.get();
        if !set.is_nan() && (adjustment.value() - set).abs() > 2.0 && adjustment.value() < set {
            return glib::ControlFlow::Break;
        }
        let n = list.model().map(|m| m.n_items()).unwrap_or(0);
        if n > 0 && count.get() % 6 == 1 {
            list.scroll_to(n - 1, gtk::ListScrollFlags::NONE, None);
        }
        let bottom = (adjustment.upper() - adjustment.page_size()).max(0.0);
        if adjustment.value() < bottom {
            adjustment.set_value(bottom);
        }
        last_set.set(adjustment.value());
        if count.get() >= frames {
            super::touch_debug::log(&format!(
                "jump to newest: held, at {:.0} of {bottom:.0}",
                adjustment.value()
            ));
            glib::ControlFlow::Break
        } else {
            glib::ControlFlow::Continue
        }
    });
}

pub(super) fn scroll_list_to_newest(list: &gtk::ListView, items: u32, reason: &str) {
    // An empty list has nothing to scroll to, and GTK warns if asked.
    let Some(position) = items.checked_sub(1) else {
        return;
    };
    if scroll_trace_enabled() {
        tracing::warn!(
            target: "matras::scroll",
            event = "programmatic-scroll-to",
            reason,
            position,
            "scroll trace"
        );
    }
    list.scroll_to(position, gtk::ListScrollFlags::NONE, None);

    let Some(adjustment) = list.vadjustment() else {
        return;
    };
    let attempts = Rc::new(Cell::new(0u8));
    list.add_tick_callback(move |_, _| {
        attempts.set(attempts.get() + 1);
        let bottom = (adjustment.upper() - adjustment.page_size()).max(0.0);
        if adjustment.value() < bottom {
            adjustment.set_value(bottom);
        }
        // Four frames is about one re-measure pass and short enough that it
        // cannot fight a reader who starts scrolling away.
        if attempts.get() >= 4 {
            glib::ControlFlow::Break
        } else {
            glib::ControlFlow::Continue
        }
    });
}

/// How long a first load may take before a spinner says so. A faster answer
/// shows no spinner at all instead of a flash of one.
pub(super) const SPINNER_DELAY: std::time::Duration = std::time::Duration::from_millis(300);

/// Starts `spinner` after [`SPINNER_DELAY`], if it still exists and
/// `still_waiting` says the wait is not over.
pub(super) fn start_spinner_later(
    spinner: &gtk::Spinner,
    still_waiting: impl Fn() -> bool + 'static,
) {
    let spinner = spinner.downgrade();
    glib::timeout_add_local_once(SPINNER_DELAY, move || {
        if let Some(spinner) = spinner.upgrade().filter(|_| still_waiting()) {
            spinner.start();
        }
    });
}

/// The frame draws the field; the scroller inside is what caps it. Without one
/// a TextView's minimum height is all of its text, so a pasted log pushed the
/// message list out of the window — `height_request` only sets a floor.
/// The field, with a dim hint over it while it is empty (a text view has no
/// placeholder of its own). The hint's text is the caller's to change.
pub(super) fn build_composer_frame(entry: &gtk::TextView) -> (gtk::Frame, gtk::Label) {
    let scroller = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .propagate_natural_height(true)
        .max_content_height(COMPOSER_MAX_CONTENT_HEIGHT)
        .vscrollbar_policy(gtk::PolicyType::External)
        .child(entry)
        .build();
    // A vertical scrollbar adds its own minimum length to the scroller's
    // minimum height, which made the empty field twice a line tall. It only
    // appears once the text actually overflows; External still scrolls.
    // The box is as tall as its text, up to six lines (shoptalk #20). GtkTextView
    // leaves its top and bottom margins out of the height it asks for, so the
    // scroller came up 12 px short and scrolled the first line half out of
    // sight to keep the cursor in view. The text's real extent, margins and
    // all, is measured here and given to the scroller as its height.
    let fit = {
        let scroller = scroller.downgrade();
        let entry = entry.downgrade();
        move || {
            let (Some(scroller), Some(entry)) = (scroller.upgrade(), entry.upgrade()) else {
                return;
            };
            let buffer = entry.buffer();
            let (y, h) = entry.line_yrange(&buffer.end_iter());
            let content = y + h + entry.top_margin() + entry.bottom_margin();
            let want = content.clamp(COMPOSER_MIN_CONTENT_HEIGHT, COMPOSER_MAX_CONTENT_HEIGHT);
            if scroller.min_content_height() != want {
                super::touch_debug::log(&format!("composer height {want} (text {content})"));
                scroller.set_min_content_height(want);
            }
            // Everything fits: nothing to scroll, the first line at the top.
            if content <= COMPOSER_MAX_CONTENT_HEIGHT {
                scroller.vadjustment().set_value(0.0);
            }
        }
    };
    // Run after the frame, never inside it: this fires during layout, and
    // resizing the box there made GTK lay the window out twice in the frame
    // where the text wrapped (a typing frame went from ~9 ms to ~18 ms).
    let fit = std::rc::Rc::new(fit);
    let fit_pending = std::rc::Rc::new(std::cell::Cell::new(false));
    let fit_later = {
        let fit = fit.clone();
        let pending = fit_pending.clone();
        std::rc::Rc::new(move || {
            if pending.replace(true) {
                return;
            }
            let fit = fit.clone();
            let pending = pending.clone();
            glib::idle_add_local_full(glib::Priority::LOW, move || {
                pending.set(false);
                fit();
                glib::ControlFlow::Break
            });
        })
    };
    scroller.vadjustment().connect_changed({
        let scroller = scroller.clone();
        let fit_later = fit_later.clone();
        move |adjustment| {
            fit_later();
            let overflows = adjustment.upper() > adjustment.page_size() + 1.0;
            scroller.set_vscrollbar_policy(if overflows {
                gtk::PolicyType::Automatic
            } else {
                gtk::PolicyType::External
            });
        }
    });
    entry.buffer().connect_changed({
        let fit_later = fit_later.clone();
        move |_| fit_later()
    });
    let hint = gtk::Label::builder()
        .xalign(0.0)
        .halign(gtk::Align::Fill)
        .valign(gtk::Align::Start)
        .wrap(true)
        .wrap_mode(gtk::pango::WrapMode::WordChar)
        .margin_start(entry.left_margin())
        .margin_end(entry.right_margin())
        .margin_top(entry.top_margin())
        .can_target(false)
        .build();
    hint.add_css_class("dim-label");
    hint.add_css_class("composer-placeholder");
    // Hidden from the first character, typed or still being composed by the
    // on-screen keyboard (shoptalk #25): predictive keyboards send the word
    // being typed as preedit, which never reaches the buffer until the word
    // is committed, so the hint sat over it. It comes back only when the
    // field is truly empty.
    let composing = Rc::new(Cell::new(false));
    let update = {
        let hint = hint.downgrade();
        let composing = composing.clone();
        move |b: &gtk::TextBuffer| {
            if let Some(hint) = hint.upgrade() {
                hint.set_visible(b.char_count() == 0 && !composing.get());
            }
        }
    };
    update(&entry.buffer());
    entry.buffer().connect_changed({
        let update = update.clone();
        move |b| update(b)
    });
    entry.connect_preedit_changed({
        let composing = composing.clone();
        move |view, preedit| {
            composing.set(!preedit.is_empty());
            update(&view.buffer());
        }
    });
    let overlay = gtk::Overlay::builder().child(&scroller).build();
    overlay.add_overlay(&hint);
    // A long "Write to <channel>" wraps instead of being cut (homefront#223):
    // the field grows to the hint's height while the hint shows.
    overlay.set_measure_overlay(&hint, true);
    let frame = gtk::Frame::builder().hexpand(true).child(&overlay).build();
    (frame, hint)
}

/// A button that opens the emoji table and types the pick into `entry`. A
/// pointer resting on it opens it, as in Telegram and Mattermost; a tap or
/// click does too.
pub(super) fn composer_emoji_button(
    entry: &gtk::TextView,
    context: &Rc<RefCell<Option<RenderContext>>>,
) -> gtk::MenuButton {
    let button = gtk::MenuButton::builder()
        .icon_name("face-smile-symbolic")
        .tooltip_text("Emoji")
        .valign(gtk::Align::End)
        .build();
    button.add_css_class("flat");
    button.add_css_class("circular");
    button.add_css_class("composer-emoji");
    button.set_create_popup_func({
        let entry = entry.downgrade();
        let context = context.clone();
        move |button| {
            if button.popover().is_some() {
                return;
            }
            // Not signed in yet: nothing to pick from.
            let Some(context) = context.borrow().clone() else {
                return;
            };
            let entry = entry.clone();
            let picker =
                super::message::emoji_picker(&context.state, &context.avatars, move |name| {
                    if let Some(entry) = entry.upgrade() {
                        entry.buffer().insert_at_cursor(&crate::emoji::label(&name));
                        entry.grab_focus();
                    }
                });
            button.set_popover(Some(&picker));
        }
    });
    // Opens after a short rest, so a pointer only passing over on its way to
    // Send does not throw a table over the feed.
    let pending: Rc<RefCell<Option<glib::SourceId>>> = Rc::default();
    let hover = gtk::EventControllerMotion::new();
    hover.connect_enter({
        let pending = pending.clone();
        let button = button.downgrade();
        move |_, _, _| {
            let button = button.clone();
            let id = glib::timeout_add_local_once(std::time::Duration::from_millis(250), {
                let pending = pending.clone();
                move || {
                    pending.borrow_mut().take();
                    if let Some(button) = button.upgrade() {
                        if !button.is_active() {
                            button.popup();
                        }
                    }
                }
            });
            if let Some(old) = pending.borrow_mut().replace(id) {
                old.remove();
            }
        }
    });
    hover.connect_leave(move |_| {
        if let Some(id) = pending.borrow_mut().take() {
            id.remove();
        }
    });
    button.add_controller(hover);
    button
}

/// Your newest editable message in the open channel, for Up to edit.
pub(super) fn last_own_post(state: &SharedState) -> Option<String> {
    let st = state.borrow();
    st.current_channel
        .as_ref()
        .and_then(|id| st.feeds.get(id))
        .and_then(|feed| {
            feed.posts
                .iter()
                .rev()
                .find(|p| p.user_id == st.me.id && !p.is_system())
        })
        .map(|p| p.id.clone())
}

/// A custom emoji's size in the composer, about a line of its text.
const COMPOSER_EMOJI_SIZE: i32 = 20;

/// Where a pictured custom emoji in the composer keeps its name.
const EMOJI_NAME: &str = "matras-emoji-name";

/// The composer's text, with each custom emoji drawn as a picture written
/// back as the `:name:` the server expects.
pub(super) fn composer_buffer_text(buffer: &gtk::TextBuffer) -> String {
    let mut out = String::new();
    let mut at = buffer.start_iter();
    while !at.is_end() {
        match at.child_anchor() {
            // SAFETY: only `picture_custom_emoji` sets this key, always to a String.
            Some(anchor) => {
                if let Some(name) = unsafe { anchor.data::<String>(EMOJI_NAME) } {
                    out.push(':');
                    out.push_str(unsafe { name.as_ref() });
                    out.push(':');
                }
            }
            None => out.push(at.char()),
        }
        at.forward_char();
    }
    out
}

/// Turns every `:name:` of a custom emoji whose picture is at hand into that
/// picture, as the message will show it once sent.
pub(super) fn picture_custom_emoji(entry: &gtk::TextView, avatars: &Avatars) {
    let buffer = entry.buffer();
    // A slice keeps one character per picture, so offsets match the buffer.
    let text: Vec<char> = buffer
        .slice(&buffer.start_iter(), &buffer.end_iter(), true)
        .chars()
        .collect();
    let mut found = Vec::new();
    let mut i = 0;
    while i < text.len() {
        let close = (text[i] == ':')
            .then(|| text[i + 1..].iter().position(|c| *c == ':'))
            .flatten();
        if let Some(len) = close.filter(|len| *len > 0) {
            let name: String = text[i + 1..i + 1 + len].iter().collect();
            let plausible = name
                .chars()
                .all(|c| c.is_alphanumeric() || "_-+".contains(c));
            if plausible && crate::emoji::resolve(&name) == crate::emoji::Rendered::Custom {
                if let Some(texture) = avatars.custom_emoji(&name) {
                    found.push((i, len + 2, name, texture));
                    i += len + 2;
                    continue;
                }
            }
        }
        i += 1;
    }
    for (start, len, name, texture) in found.into_iter().rev() {
        let mut from = buffer.iter_at_offset(start as i32);
        let mut to = buffer.iter_at_offset((start + len) as i32);
        buffer.delete(&mut from, &mut to);
        // A widget, not the texture itself: a paintable is drawn at its own
        // size, and uploads run to 128px.
        let anchor = buffer.create_child_anchor(&mut from);
        let image = gtk::Image::from_paintable(Some(&texture));
        image.set_pixel_size(COMPOSER_EMOJI_SIZE);
        image.set_tooltip_text(Some(&format!(":{name}:")));
        // SAFETY: read back only by `composer_buffer_text`, as a String.
        unsafe { anchor.set_data(EMOJI_NAME, name) };
        entry.add_child_at_anchor(&image, &anchor);
    }
}

/// Keeps `entry` drawing custom emoji as pictures as text arrives, typed,
/// picked or restored. After the change rather than inside it: a buffer must
/// not be edited from its own `changed`.
pub(super) fn picture_emoji_while_typing(
    entry: &gtk::TextView,
    context: &Rc<RefCell<Option<RenderContext>>>,
) {
    let queued = Rc::new(Cell::new(false));
    let view = entry.downgrade();
    entry.buffer().connect_changed({
        let context = context.clone();
        move |_| {
            if queued.replace(true) {
                return;
            }
            let view = view.clone();
            let context = context.clone();
            let queued = queued.clone();
            glib::idle_add_local_once(move || {
                queued.set(false);
                if let (Some(view), Some(context)) = (view.upgrade(), context.borrow().as_ref()) {
                    picture_custom_emoji(&view, &context.avatars);
                }
            });
        }
    });
}

/// On a phone the conversation scrolls without GTK's overlay scrollbar. GTK
/// fades that indicator in over a second on *every* change of the scroll
/// position, programmatic ones included, and out again over another second two
/// seconds later, redrawing the window each frame. Opening a conversation sets
/// the position, so every switch cost two seconds of full-rate frames (120 a
/// second on the phone) for an indicator a finger scroll hardly needs.
/// `External` still scrolls; it just draws no bar. The desktop keeps it.
fn list_scrollbar_policy(phone: bool) -> gtk::PolicyType {
    if phone {
        gtk::PolicyType::External
    } else {
        gtk::PolicyType::Automatic
    }
}

/// Room left under the newest message once it has scrolled clear.
const FEED_END_GAP: i32 = 12;

/// Pads the feed by the height of what floats over its end, and lifts the
/// card's shadow once the reader scrolls away from the newest message.
///
/// Padding, not a margin: the list keeps the whole viewport, so rows scroll on
/// under the composer, yet the last one can still be brought clear of it.
pub(super) fn pad_under(
    bottom: &gtk::Box,
    list: &gtk::ListView,
    scroller: &gtk::ScrolledWindow,
    pinned: &Rc<RefCell<bool>>,
) -> gtk::WidgetPaintable {
    let target = {
        let list = list.downgrade();
        let pinned = pinned.clone();
        Rc::new(move || Some((list.upgrade()?, *pinned.borrow())))
    };
    let pad = feed_pad(bottom, target);
    attach_pad(&pad.class, bottom, list, scroller);
    pad.paintable
}

/// A padding class kept equal to the height of `bottom`, which any number of
/// lists can carry (see [`attach_pad`]).
pub(super) struct FeedPad {
    pub(super) class: String,
    /// Watches `bottom`'s size; it reports only while somebody holds it.
    pub(super) paintable: gtk::WidgetPaintable,
}

/// `target` names the list on screen and whether it is pinned to its newest
/// message, which a growing composer must not cover.
pub(super) fn feed_pad(
    bottom: &gtk::Box,
    target: Rc<dyn Fn() -> Option<(gtk::ListView, bool)>>,
) -> FeedPad {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let class = format!("chat-pad-{}", NEXT.fetch_add(1, Ordering::Relaxed));

    let height = Rc::new(Cell::new(-1));
    let update = {
        let bottom = bottom.downgrade();
        let class = class.clone();
        move || {
            let Some(bottom) = bottom.upgrade() else {
                return;
            };
            let h = bottom.height();
            if height.replace(h) == h {
                return;
            }
            // Margins on the lists themselves (shoptalk #19): this used to
            // reload a stylesheet for the whole display, which restyled every
            // widget in the window each time the message box grew a line
            // (9 to 23 ms frames while typing, depending on what was on
            // screen).
            set_pad(&class, h + FEED_END_GAP);
            if let Some((list, true)) = target() {
                let items = list.model().map(|m| m.n_items()).unwrap_or(0);
                scroll_list_to_newest(&list, items, "composer-resized");
            }
        }
    };
    // A paintable of the bottom says when its size changes, which no
    // property of a box does.
    let paintable = gtk::WidgetPaintable::new(Some(bottom));
    paintable.connect_invalidate_size(move |_| update());
    FeedPad { class, paintable }
}

thread_local! {
    /// Each pad's current height and the lists (and their scrollbars) that
    /// carry it.
    static PADS: RefCell<std::collections::HashMap<String, (i32, Vec<(glib::WeakRef<gtk::Widget>, glib::WeakRef<gtk::Widget>)>)>> =
        RefCell::new(std::collections::HashMap::new());
}

fn set_pad(class: &str, px: i32) {
    PADS.with(|pads| {
        let mut pads = pads.borrow_mut();
        let entry = pads.entry(class.to_string()).or_insert((0, Vec::new()));
        entry.0 = px;
        entry.1.retain(|(l, _)| l.upgrade().is_some());
        for (list, bar) in &entry.1 {
            if let Some(list) = list.upgrade() {
                list.set_margin_bottom(px);
            }
            if let Some(bar) = bar.upgrade() {
                bar.set_margin_bottom(px);
            }
        }
    });
}

/// Gives a list the padding of a [`FeedPad`] and lets its scrolling lift the
/// shadow of what floats over it.
pub(super) fn attach_pad(
    class: &str,
    bottom: &gtk::Box,
    list: &gtk::ListView,
    scroller: &gtk::ScrolledWindow,
) {
    list.add_css_class(class);
    scroller.vscrollbar().add_css_class(class);
    let bar = scroller.vscrollbar();
    PADS.with(|pads| {
        let mut pads = pads.borrow_mut();
        let entry = pads.entry(class.to_string()).or_insert((0, Vec::new()));
        list.set_margin_bottom(entry.0);
        bar.set_margin_bottom(entry.0);
        entry.1.push((
            list.upcast_ref::<gtk::Widget>().downgrade(),
            bar.downgrade(),
        ));
    });
    scroller.vadjustment().connect_value_changed({
        let bottom = bottom.downgrade();
        let scroller = scroller.downgrade();
        move |adj| {
            // Only the list on screen speaks for the shadow.
            if !scroller.upgrade().is_some_and(|s| s.is_mapped()) {
                return;
            }
            if let Some(bottom) = bottom.upgrade() {
                set_scrolled_up(&bottom, adj);
            }
        }
    });
}

fn set_scrolled_up(bottom: &gtk::Box, adj: &gtk::Adjustment) {
    if at_live_edge(adj) {
        bottom.remove_css_class("scrolled-up");
    } else {
        bottom.add_css_class("scrolled-up");
    }
    // More than a screen above the newest message: the jump arrow shows.
    let far = adj.upper() - (adj.value() + adj.page_size()) > adj.page_size();
    if far != bottom.has_css_class("scrolled-far") {
        if far {
            bottom.add_css_class("scrolled-far");
        } else {
            bottom.remove_css_class("scrolled-far");
        }
    }
}

/// The round arrow just above the composer that takes you back to the newest
/// message once you have scrolled a screen or more up, as the official app
/// has it (shoptalk #15). It follows `bottom`'s "scrolled-far" class, so it
/// needs no plumbing of its own.
fn add_jump_to_latest(
    overlay: &gtk::Overlay,
    feed_stack: &gtk::Stack,
    bottom: &gtk::Box,
    load_newer: Rc<dyn Fn()>,
) {
    let jump = gtk::Button::builder()
        .icon_name("go-down-symbolic")
        .tooltip_text("Jump to newest")
        .halign(gtk::Align::Center)
        .valign(gtk::Align::End)
        .visible(false)
        .build();
    jump.add_css_class("circular");
    jump.add_css_class("jump-to-latest");
    // Leaves focus (and the keyboard) where it is (shoptalk #22): a press that
    // took focus closed the keyboard, the window grew, the arrow (placed
    // against the composer's top) moved out from under the finger, and the tap
    // never became a click.
    jump.set_focus_on_click(false);
    let glide: Rc<RefCell<Option<adw::TimedAnimation>>> = Rc::new(RefCell::new(None));
    jump.connect_clicked({
        let feed_stack = feed_stack.clone();
        let glide = glide.clone();
        move |_| {
            let Some(scroller) = feed_stack
                .visible_child()
                .and_downcast::<gtk::ScrolledWindow>()
            else {
                super::touch_debug::log("jump to newest: no feed");
                return;
            };
            let Some(list) = scroller.child().and_downcast::<gtk::ListView>() else {
                return;
            };
            let n = list.model().map(|m| m.n_items()).unwrap_or(0);
            let adj = scroller.vadjustment();
            super::touch_debug::log(&format!(
                "jump to newest: {n} rows, at {:.0} of {:.0}",
                adj.value(),
                (adj.upper() - adj.page_size()).max(0.0)
            ));
            // A feed that does not run to the newest message (after a jump to
            // an old post, or a gap after being away) fetches it; the list
            // is then followed to its end as it fills.
            load_newer();
            // A second tap while gliding skips the running animation first.
            let running = glide.borrow().as_ref().and_then(|a| {
                if a.state() == adw::AnimationState::Playing {
                    Some(a.clone())
                } else {
                    None
                }
            });
            if let Some(anim) = running {
                anim.skip();
                return;
            }
            glide_to_bottom(&scroller, &list, &glide);
        }
    });
    bottom.connect_css_classes_notify({
        let jump = jump.downgrade();
        move |bottom| {
            if let Some(jump) = jump.upgrade() {
                jump.set_visible(bottom.has_css_class("scrolled-far"));
            }
        }
    });
    // Placed just above the composer, wherever the composer's top is.
    overlay.connect_get_child_position({
        let jump = jump.downgrade();
        let bottom = bottom.downgrade();
        move |overlay, widget| {
            let (jump, bottom) = (jump.upgrade()?, bottom.upgrade()?);
            if widget != jump.upcast_ref::<gtk::Widget>() {
                return None;
            }
            let (_, natural, _, _) = jump.measure(gtk::Orientation::Vertical, -1);
            let (_, width, _, _) = jump.measure(gtk::Orientation::Horizontal, -1);
            let top = bottom
                .compute_bounds(overlay)
                .map(|b| b.y() as i32)
                .unwrap_or(overlay.height());
            Some(gtk::gdk::Rectangle::new(
                (overlay.width() - width) / 2,
                (top - natural - 12).max(0),
                width,
                natural,
            ))
        }
    });
    overlay.add_overlay(&jump);
}

/// Glides the feed down to the newest message like Huddle's jump arrow
/// (shoptalk #33). When the glide ends, `hold_at_newest` keeps the list on the
/// newest row while late-measured rows settle.
fn glide_to_bottom(
    scroller: &gtk::ScrolledWindow,
    list: &gtk::ListView,
    glide: &Rc<RefCell<Option<adw::TimedAnimation>>>,
) {
    let adj = scroller.vadjustment();
    let end = (adj.upper() - adj.page_size()).max(0.0);
    let distance = end - adj.value();
    if distance <= 0.0 {
        hold_at_newest(list, JUMP_HOLD_FRAMES);
        return;
    }

    // Reduced motion: go straight to the end (no nura-ui in Shoptalk).
    let animations_on = scroller.settings().is_gtk_enable_animations();
    if !animations_on {
        adj.set_value(end);
        hold_at_newest(list, JUMP_HOLD_FRAMES);
        return;
    }

    // More than two pages away: jump close first so the glide is not a long blur.
    if distance > adj.page_size() * 2.0 {
        let start_near = (end - adj.page_size() * 1.5).max(0.0);
        if start_near > adj.value() {
            adj.set_value(start_near);
        }
    }

    let start = adj.value();
    let target = adw::CallbackAnimationTarget::new({
        let adj = adj.clone();
        move |t| {
            let end = (adj.upper() - adj.page_size()).max(0.0);
            adj.set_value(start + (end - start) * t);
        }
    });
    let anim = adw::TimedAnimation::new(scroller, 0.0, 1.0, 380, target);
    anim.set_easing(adw::Easing::EaseOutCubic);
    anim.connect_done({
        let list = list.clone();
        let glide = glide.clone();
        move |_| {
            glide.borrow_mut().take();
            hold_at_newest(&list, JUMP_HOLD_FRAMES);
        }
    });
    *glide.borrow_mut() = Some(anim.clone());
    anim.play();
}

/// The compact composer menu keeps attachment, scheduling, and priority
/// available while letting the message field use almost all of a phone width.
/// Ctrl+V on whatever layout is active. A Russian layout reports the V key as
/// `Cyrillic_em`, so the key is also read as the first (Latin) layout gives it,
/// which is what the toolkit's own shortcuts do.
pub(super) fn is_paste(
    display: &gtk::gdk::Display,
    key: gtk::gdk::Key,
    keycode: u32,
    modifier: gtk::gdk::ModifierType,
) -> bool {
    use gtk::gdk::{Key, ModifierType};
    if !modifier.contains(ModifierType::CONTROL_MASK)
        || modifier.intersects(ModifierType::SHIFT_MASK | ModifierType::ALT_MASK)
    {
        return false;
    }
    let is_v = |k: Key| matches!(k, Key::v | Key::V);
    is_v(key)
        || display
            .translate_key(keycode, ModifierType::empty(), 0)
            .is_some_and(|(k, ..)| is_v(k))
}

/// The composer's options, as Shiza lays a menu out: icons beside the
/// labels, the priority one level down with a check on the current one.
fn composer_options_menu() -> adaptive_menu::Menu {
    use adaptive_menu::{Item, Menu, Section};
    let priority = Menu {
        sections: vec![Section {
            label: None,
            items: [
                ("Standard", "standard"),
                ("Important", "important"),
                ("Urgent", "urgent"),
            ]
            .into_iter()
            .map(|(label, value)| Item::radio(label, "composer.priority", value.to_variant()))
            .collect(),
        }],
    };
    Menu {
        sections: vec![
            Section {
                label: None,
                items: vec![
                    Item::action(
                        "Attach File…",
                        "mail-attachment-symbolic",
                        "composer.attach",
                    ),
                    Item::action("Send Later…", "alarm-symbolic", "composer.schedule"),
                ],
            },
            Section {
                label: None,
                items: vec![Item::submenu(
                    "Message Priority",
                    "emblem-important-symbolic",
                    priority,
                )],
            },
        ],
    }
}

fn composer_options_button(menu: adaptive_menu::Menu) -> gtk::ToggleButton {
    let (button, _) = adaptive_menu::menu_button(
        // The Mattermost app's thin "+" (shoptalk #8); upstream draws a grid.
        "mm-plus-symbolic",
        "More Message Options",
        menu,
        "Message Options",
    );
    button.set_valign(gtk::Align::End);
    button.set_width_request(COMPOSER_OPTIONS_BUTTON_WIDTH);
    button.add_css_class("flat");
    button.add_css_class("circular");
    button.add_css_class("composer-options");
    // Leaves the focus, and the keyboard, with the field (shoptalk #21).
    button.set_focus_on_click(false);
    button
}

struct HashWriter<'a>(&'a mut DefaultHasher);

impl Write for HashWriter<'_> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.write(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Everything that changes one rendered post, reduced to one value while the
/// item is built. JSON is streamed straight into the hasher, so even complex
/// Mattermost props and metadata allocate no intermediate Vec/String.
pub(super) fn post_revision(post: &Post, state: &SharedState) -> u64 {
    let mut hash = DefaultHasher::new();
    let _ = serde_json::to_writer(HashWriter(&mut hash), post);
    let st = state.borrow();
    st.author_name(post).hash(&mut hash);
    // Not the author's status: the dot on the row follows it in place
    // (`profile::sync_live_presence`), so a status change rebuilds nothing.
    st.saved_posts.contains(&post.id).hash(&mut hash);
    st.me.id.hash(&mut hash);
    if let Some(status) = st
        .users
        .get(&post.user_id)
        .and_then(|user| user.custom_status())
    {
        status.emoji.hash(&mut hash);
        status.text.hash(&mut hash);
        status.expires_at.hash(&mut hash);
    }
    hash.finish()
}

fn flush_system(run: &mut Vec<&Post>, items: &mut Vec<FeedItem>) {
    if run.is_empty() {
        return;
    }
    items.push(FeedItem::System(Rc::new(
        run.iter().map(|post| (*post).clone()).collect(),
    )));
    run.clear();
}

fn build_feed_items(
    posts: &[Post],
    state: &SharedState,
    crt: bool,
    unread_since: Option<Millis>,
    at_oldest_title: Option<&str>,
) -> Vec<FeedItem> {
    let mut items = Vec::with_capacity(posts.len() + 4);
    // An empty conversation starts the same way as a full one (shoptalk
    // #24): "This is the beginning of ...". The status page it used to show
    // was squeezed into a list row and drew as a gray blob.
    if let Some(title) = at_oldest_title {
        items.push(FeedItem::Start(title.to_string()));
    }
    if posts.is_empty() {
        if items.is_empty() {
            items.push(FeedItem::Empty);
        }
        return items;
    }

    let mut unread_drawn = false;
    let mut last_author: Option<&Post> = None;
    let mut last_day: Option<String> = None;
    let mut system_run: Vec<&Post> = Vec::new();

    for post in posts {
        if post.is_deleted() || (crt && post.is_reply()) {
            continue;
        }
        if unread_since.is_some_and(|at| post.create_at > at) && !unread_drawn {
            flush_system(&mut system_run, &mut items);
            items.push(FeedItem::Unread);
            unread_drawn = true;
        }

        let day = message::format_day(post.create_at);
        if last_day.as_deref() != Some(day.as_str()) {
            flush_system(&mut system_run, &mut items);
            items.push(FeedItem::Day(day.clone()));
            last_day = Some(day);
            last_author = None;
        }

        if post.is_system() {
            system_run.push(post);
            last_author = None;
            continue;
        }

        flush_system(&mut system_run, &mut items);
        let grouped = last_author.is_some_and(|prev| message::continues(prev, post));
        items.push(FeedItem::Post {
            post: Rc::new(post.clone()),
            grouped,
            highlight: false,
            revision: post_revision(post, state),
        });
        last_author = Some(post);
    }
    flush_system(&mut system_run, &mut items);
    items
}

/// The label marking the true start of a channel's history. Shared by a full
/// `refresh` and by `prepend_older`, which only gets to show it once a
/// scrollback page turns out to be the last one.
fn start_label(channel_title: &str) -> gtk::Widget {
    let start = gtk::Label::builder()
        .label(format!("This is the beginning of {channel_title}"))
        .xalign(0.0)
        .wrap(true)
        .margin_start(16)
        .margin_end(16)
        .margin_top(12)
        .margin_bottom(8)
        .build();
    start.add_css_class("dim-label");
    start.upcast()
}

/// Whether `post` groups with the post drawn immediately before it: same
/// author, same day, close enough in time — the rule `refresh` and
/// `prepend_older` apply while walking the whole feed, answered here for one
/// row instead. Author is compared by name rather than user id because a
/// webhook can post under a different name per message with the same id.
fn groups_with(prev: Option<&Post>, post: &Post, state: &SharedState) -> bool {
    let Some(prev) = prev else {
        return false;
    };
    let _ = state;
    message::continues(prev, post)
}

/// Colours a header button while its feature is on.
///
/// `.flat` paints the background transparent and comes later in the Adwaita
/// stylesheet than `.suggested-action`, so a flat button given an accent class
/// stays stubbornly grey. Dropping `.flat` is what actually shows the state.
fn set_active(button: &gtk::Button, active: bool, class: &str) {
    if active {
        button.remove_css_class("flat");
        button.add_css_class(class);
    } else {
        button.remove_css_class(class);
        button.add_css_class("flat");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mattermost_api::models::{ClientConfig, User};
    use mattermost_api::Client;

    fn state_with(users: &[User]) -> SharedState {
        let client = Client::new("http://x.test").unwrap();
        let mut app =
            crate::state::AppState::new(client, User::default(), ClientConfig::default(), false);
        for user in users {
            app.users.insert(user.id.clone(), user.clone());
        }
        Rc::new(RefCell::new(app))
    }

    fn post(user_id: &str, at: Millis) -> Post {
        Post {
            id: format!("p{at}"),
            user_id: user_id.into(),
            create_at: at,
            ..Default::default()
        }
    }

    #[test]
    fn an_unchanged_list_splices_nothing() {
        assert_eq!(splice_window(&[1, 2, 3], &[1, 2, 3]), (3, 0, 3));
    }

    #[test]
    fn an_appended_row_splices_only_itself() {
        assert_eq!(splice_window(&[1, 2, 3], &[1, 2, 3, 4]), (3, 0, 4));
    }

    #[test]
    fn a_prepended_row_splices_only_itself() {
        assert_eq!(splice_window(&[1, 2, 3], &[0, 1, 2, 3]), (0, 0, 1));
    }

    #[test]
    fn a_changed_row_replaces_only_itself() {
        assert_eq!(splice_window(&[1, 2, 3], &[1, 9, 3]), (1, 1, 2));
    }

    #[test]
    fn a_removed_row_takes_only_itself_out() {
        assert_eq!(splice_window(&[1, 2, 3], &[1, 3]), (1, 1, 1));
    }

    #[test]
    fn an_emptied_list_removes_everything() {
        assert_eq!(splice_window(&[1, 2, 3], &[]), (0, 3, 0));
    }

    #[test]
    fn untrim_puts_the_left_out_items_back_above_in_order() {
        let day = |d: &str| FeedItem::Day(d.to_string());
        let all = vec![day("a"), day("b"), day("c"), day("d")];
        let store = gtk::gio::ListStore::new::<glib::BoxedAnyObject>();
        for item in &all[2..] {
            store.append(&glib::BoxedAnyObject::new(item.clone()));
        }
        let trim = Cell::new(Some(all[2].fingerprint()));
        let all_items = RefCell::new(all.clone());
        assert!(untrim(&trim, &all_items, &store));
        assert_eq!(trim.get(), None);
        let shown: Vec<u64> = (0..store.n_items())
            .filter_map(|p| model_item(&store, p))
            .map(|i| i.fingerprint())
            .collect();
        let want: Vec<u64> = all.iter().map(FeedItem::fingerprint).collect();
        assert_eq!(shown, want);
        // Nothing more to put back.
        assert!(!untrim(&trim, &all_items, &store));
    }

    #[test]
    fn a_phone_conversation_scrolls_without_the_fading_scrollbar() {
        assert_eq!(list_scrollbar_policy(true), gtk::PolicyType::External);
        assert_eq!(list_scrollbar_policy(false), gtk::PolicyType::Automatic);
    }

    #[test]
    fn same_author_within_the_window_groups() {
        let state = state_with(&[User {
            id: "u1".into(),
            username: "anna".into(),
            ..Default::default()
        }]);
        let prev = post("u1", 1_000);
        let next = post("u1", 1_000 + message::GROUPING_WINDOW_MS - 1);
        assert!(groups_with(Some(&prev), &next, &state));
    }

    #[test]
    fn a_gap_past_the_window_does_not_group() {
        let state = state_with(&[User {
            id: "u1".into(),
            username: "anna".into(),
            ..Default::default()
        }]);
        let prev = post("u1", 1_000);
        // Mattermost groups up to and including five minutes (`<=`).
        let next = post("u1", 1_000 + message::GROUPING_WINDOW_MS + 1);
        assert!(!groups_with(Some(&prev), &next, &state));
    }

    #[test]
    fn a_different_author_never_groups_even_seconds_apart() {
        let state = state_with(&[
            User {
                id: "u1".into(),
                username: "anna".into(),
                ..Default::default()
            },
            User {
                id: "u2".into(),
                username: "bob".into(),
                ..Default::default()
            },
        ]);
        let prev = post("u1", 1_000);
        let next = post("u2", 1_001);
        assert!(!groups_with(Some(&prev), &next, &state));
    }

    #[test]
    fn nothing_before_it_never_groups() {
        let state = state_with(&[]);
        let next = post("u1", 1_000);
        assert!(!groups_with(None, &next, &state));
    }

    #[test]
    fn the_feed_only_shows_posts_that_belong_in_it() {
        let mine = Post {
            channel_id: "c1".into(),
            ..post("u1", 1_000)
        };
        assert!(ChatView::feed_shows(Some("c1"), &mine, true));
        assert!(!ChatView::feed_shows(Some("c2"), &mine, true));
        assert!(!ChatView::feed_shows(None, &mine, true));

        // A reply is a thread's business while CRT is on, and the channel's
        // once it is off — sending one must move the reader in exactly the
        // second case.
        let reply = Post {
            root_id: "root".into(),
            ..mine.clone()
        };
        assert!(!ChatView::feed_shows(Some("c1"), &reply, true));
        assert!(ChatView::feed_shows(Some("c1"), &reply, false));
    }

    fn quiet_chat() -> ChatView {
        ChatView::new(ChatCallbacks {
            on_send: Box::new(|_| {}),
            on_typing: Box::new(|_| {}),
            on_attach: Box::new(|| {}),
            on_files: Box::new(|_| {}),
            on_complete: Box::new(|_| {}),
            on_schedule: Box::new(|| {}),
            on_scrollback: Box::new(|| {}),
            on_scrollforward: Box::new(|| {}),
            on_agent: Box::new(|| {}),
            on_call: Box::new(|| {}),
            on_inbox: Box::new(|| {}),
            on_header: Box::new(|_| {}),
        })
    }

    /// A custom emoji in the field is a picture, and goes out as `:name:`.
    #[test]
    fn composer_pictures_custom_emoji_and_sends_its_name() {
        let ran = crate::gtk_test::run(|| {
            let buffer = gtk::TextBuffer::new(None);
            buffer.set_text("hi :van-gogh: there :smile:");
            let mut at = buffer.iter_at_offset(3);
            let mut end = buffer.iter_at_offset(13);
            buffer.delete(&mut at, &mut end);
            let anchor = buffer.create_child_anchor(&mut at);
            unsafe { anchor.set_data(EMOJI_NAME, "van-gogh".to_string()) };
            assert_eq!(
                buffer.char_count(),
                "hi X there :smile:".chars().count() as i32
            );
            assert_eq!(composer_buffer_text(&buffer), "hi :van-gogh: there :smile:");
        });
        if !ran {
            eprintln!("skipping: no display");
        }
    }

    #[test]
    fn composer_options_carry_icons_and_a_priority_submenu() {
        let menu = composer_options_menu();
        let items: Vec<_> = menu.sections.iter().flat_map(|s| &s.items).collect();
        let icons: Vec<_> = items.iter().map(|i| i.icon.as_deref()).collect();
        assert_eq!(
            icons,
            [
                Some("mail-attachment-symbolic"),
                Some("alarm-symbolic"),
                Some("emblem-important-symbolic"),
            ]
        );
        let levels: Vec<_> = items[2]
            .submenu
            .as_ref()
            .expect("priority submenu")
            .sections
            .iter()
            .flat_map(|s| &s.items)
            .map(|i| i.label.as_str())
            .collect();
        assert_eq!(levels, ["Standard", "Important", "Urgent"]);
    }

    /// Edit shows as a quote in the composer card; its close button and a
    /// finished edit both put back the draft that was there before.
    #[test]
    fn editing_quotes_the_post_and_gives_the_draft_back() {
        let ran = crate::gtk_test::run(|| {
            let chat = quiet_chat();
            // The composer floats over the feed rather than below it.
            let scroller = chat.feed().list.parent().expect("scroller");
            assert_eq!(
                chat.edit_preview.ancestor(gtk::Overlay::static_type()),
                scroller.parent(),
                "the composer is an overlay on the feed"
            );
            assert_eq!(
                (
                    chat.feed().list.margin_top(),
                    chat.feed().list.margin_bottom()
                ),
                (0, 0),
                "a margin would clip the feed short of the window's bottom"
            );

            chat.set_composer_text("half a thought");
            chat.begin_edit("p1", "old text\nsecond line");
            assert!(chat.edit_preview.is_visible());
            assert_eq!(chat.edit_text.label(), "old text");
            assert_eq!(chat.composer_text(), "old text\nsecond line");
            assert_eq!(chat.editing().as_deref(), Some("p1"));

            let cancel = chat
                .edit_preview
                .last_child()
                .and_downcast::<gtk::Button>()
                .expect("the close button");
            cancel.emit_clicked();
            assert!(!chat.edit_preview.is_visible());
            assert_eq!(chat.editing(), None);
            assert_eq!(chat.composer_text(), "half a thought");

            chat.begin_edit("p2", "another");
            chat.begin_edit("p3", "and another");
            chat.end_edit();
            assert!(!chat.edit_preview.is_visible());
            assert_eq!(chat.composer_text(), "half a thought");
        });
        if !ran {
            eprintln!("no display: composer edit test skipped");
        }
    }

    #[test]
    fn the_header_says_when_someone_was_last_here() {
        let now = glib::DateTime::from_local(2026, 11, 13, 15, 0, 0.0)
            .unwrap()
            .to_unix()
            * 1000;
        let min = 60_000;
        assert_eq!(last_seen_phrase(now - 20_000, now), "last seen just now");
        assert_eq!(last_seen_phrase(now - 5 * min, now), "last seen 5 min ago");
        assert_eq!(last_seen_phrase(now - 138 * min, now), "last seen at 12:42");
        assert_eq!(
            last_seen_phrase(now - (24 * 60 + 138) * min, now),
            "last seen yesterday at 12:42"
        );
        assert!(last_seen_phrase(now - 9 * 24 * 60 * min, now).starts_with("last seen 4 "));
        assert_eq!(
            presence_line(mattermost_api::models::Presence::Online, Some(now)),
            "online"
        );
        assert_eq!(people_line(140, Some(2)), "140 members, 2 online");
        assert_eq!(people_line(1, None), "1 member");
    }

    #[test]
    fn composer_is_one_line_high_and_uses_a_clear_send_affordance() {
        assert_eq!(COMPOSER_MIN_CONTENT_HEIGHT, 34);
        assert_eq!(COMPOSER_MAX_CONTENT_HEIGHT, 144);
        assert_eq!(composer_content_height(1), 34);
        assert_eq!(composer_content_height(2), 56);
        assert_eq!(composer_content_height(99), 144);
        assert_eq!(COMPOSER_SEND_ICON, "paper-plane-symbolic");
    }

    #[test]
    fn compact_composer_menu_keeps_the_secondary_actions_available() {
        const { assert!(COMPOSER_OPTIONS_BUTTON_WIDTH <= 40) };
        let menu = composer_options_menu();
        let actions: Vec<_> = menu
            .sections
            .iter()
            .flat_map(|s| &s.items)
            .map(|i| (i.label.as_str(), i.action.as_deref()))
            .collect();
        assert_eq!(
            actions,
            [
                ("Attach File…", Some("composer.attach")),
                ("Send Later…", Some("composer.schedule")),
                ("Message Priority", None),
            ]
        );
    }

    #[test]
    fn remember_visible_drops_dead_entries_and_replaces_duplicates() {
        fn action(name: &str) -> gtk::gio::SimpleAction {
            gtk::gio::SimpleAction::new(name, None)
        }
        let a = action("a");
        let b = action("b");
        let e = action("e");
        let mut list: Vec<(String, glib::WeakRef<gtk::gio::SimpleAction>)> = vec![
            ("1".to_string(), a.downgrade()),
            ("2".to_string(), b.downgrade()),
            ("3".to_string(), e.downgrade()),
        ];

        // Rebinding a post that is already present must replace its entry in
        // place, not push a second one, and keep the other entries' positions.
        let c = action("c");
        remember_visible(&mut list, "2".to_string(), c.downgrade());
        assert_eq!(list.len(), 3, "rebind must not append a duplicate");
        assert_eq!(
            list.iter().map(|(id, _)| id.as_str()).collect::<Vec<_>>(),
            ["1", "2", "3"],
            "the replaced slot keeps its position"
        );
        // The old widget is gone but the slot upgrades: it now holds the new one.
        drop(b);
        assert!(
            list[1].1.upgrade().is_some(),
            "the replaced slot must hold the new weak reference"
        );

        // Entries whose widget died are dropped; a fresh post appends at the
        // end, existing order otherwise preserved.
        drop(a);
        let d = action("d");
        remember_visible(&mut list, "1".to_string(), d.downgrade());
        assert_eq!(list.len(), 3);
        assert_eq!(
            list.iter().map(|(id, _)| id.as_str()).collect::<Vec<_>>(),
            ["2", "3", "1"]
        );
        assert!(list[0].1.upgrade().is_some());
        assert!(list[1].1.upgrade().is_some());
        assert!(list[2].1.upgrade().is_some());
    }
}
