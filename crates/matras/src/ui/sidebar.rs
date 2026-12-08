//! The channel sidebar: an account/team switcher in the header, the list below.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::rc::Rc;

use adw::prelude::*;
use mattermost_api::models::{CategoryType, Channel, ChannelType, Presence, User};

use crate::avatars::Avatars;
use crate::state::SharedState;

/// The channel list, pane one.
/// What the channel row's own menu can ask for.
#[derive(Debug, Clone)]
pub enum RowAction {
    MarkRead,
    MarkUnread,
    SetMuted(bool),
    MoveTo(String),
    RenameCategory,
    DeleteCategory,
}

/// Which row a widget is, so a refresh can tell "this row moved" apart from
/// "a different row landed in that position".
#[derive(PartialEq, Eq, Hash)]
enum RowKey {
    Category(String),
    Channel(String),
}

pub struct ChannelSidebar {
    pub widget: adw::ToolbarView,
    categories: Rc<dyn Fn(String, RowAction)>,
    search_entry: gtk::SearchEntry,
    inbox_button: gtk::Button,
    inbox_badge: gtk::Label,
    list: gtk::ListBox,
    /// The list's scroller (see `set_phone`).
    scroller: gtk::ScrolledWindow,
    title: gtk::Label,
    switcher: Switcher,
    updating: Rc<RefCell<bool>>,
    signature: std::cell::Cell<Option<u64>>,
    /// What the list currently shows, in order: each row, the state it was
    /// drawn from, and the widget drawn for it. Kept beside the `ListBox`
    /// because the box itself remembers only widgets, and a refresh has to
    /// answer "is this still the right picture of this channel" without
    /// asking the widget.
    rows: RefCell<Vec<(RowKey, u64, gtk::ListBoxRow)>>,
}

impl ChannelSidebar {
    pub fn new(
        on_select: impl Fn(String) + 'static,
        on_select_team: impl Fn(String) + 'static,
        on_search: impl Fn(String) + 'static,
        on_inbox: impl Fn() + 'static,
        on_status: impl Fn(String) + 'static,
        on_row_action: impl Fn(String, RowAction) + 'static,
        dock: &gtk::Widget,
    ) -> Self {
        let list = gtk::ListBox::builder()
            .selection_mode(gtk::SelectionMode::Single)
            .build();
        list.add_css_class("navigation-sidebar");
        list.add_css_class("channel-list");

        // Category headers are non-selectable rows, so skip them when the user
        // arrows through the list.
        list.set_header_func(|_row, _before| {});

        let scroller = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vexpand(true)
            .child(&list)
            .build();
        super::framelog::watch_scroll("list", &scroller.vadjustment());

        let title = gtk::Label::builder()
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .build();
        title.add_css_class("team-title-label");

        let switcher = Switcher::new(on_select_team, on_status);

        // Shoptalk (Homefront look): your face on the left, the team in the
        // middle (tap it for the same popover: teams and account), a green +
        // on the right. Search and the main menu sit at the bottom.
        let title_content = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(4)
            .build();
        title_content.append(&title);
        let caret = gtk::Label::new(Some("▾"));
        caret.add_css_class("team-title-caret");
        title_content.append(&caret);
        let title_button = gtk::Button::builder()
            .child(&title_content)
            .tooltip_text("Teams and Account")
            .build();
        title_button.add_css_class("flat");
        title_button.add_css_class("team-title");
        title_button.connect_clicked({
            let menu = switcher.button.downgrade();
            move |_| {
                if let Some(menu) = menu.upgrade() {
                    menu.popup();
                }
            }
        });

        let header = adw::HeaderBar::builder()
            .title_widget(&title_button)
            .show_end_title_buttons(false)
            .build();
        header.add_css_class("channel-list-header");
        header.pack_start(&switcher.button);

        let new_menu = gtk::gio::Menu::new();
        new_menu.append(Some("New Message…"), Some("win.quick-switch"));
        new_menu.append(Some("New Channel…"), Some("win.new-channel"));
        new_menu.append(Some("Browse Channels…"), Some("win.browse-channels"));
        let new_button = gtk::MenuButton::builder()
            .icon_name("list-add-symbolic")
            .tooltip_text("New")
            .menu_model(&new_menu)
            .valign(gtk::Align::Center)
            .build();
        new_button.add_css_class("new-button");
        header.pack_end(&new_button);

        // The main menu holds actions for the *list*, not any one channel;
        // the account and its teams are in the avatar's popover (Switcher).
        let menu = gtk::gio::Menu::new();
        let channels_section = gtk::gio::Menu::new();
        channels_section.append(Some("Mentions and Threads"), Some("win.inbox"));
        channels_section.append(Some("Jump to…"), Some("win.quick-switch"));
        channels_section.append(Some("New Category…"), Some("win.new-category"));
        channels_section.append(Some("Scheduled Messages"), Some("win.scheduled-posts"));
        menu.append_section(None, &channels_section);

        // Quit stays: with background mode on, closing the window does not.
        let app_section = gtk::gio::Menu::new();
        app_section.append(Some("Preferences"), Some("win.preferences"));
        app_section.append(Some("Keyboard Shortcuts"), Some("win.show-help-overlay"));
        app_section.append(
            Some(concat!("About ", env!("NURA_APP_NAME"))),
            Some("app.about"),
        );
        app_section.append(Some("Quit"), Some("app.quit"));
        menu.append_section(None, &app_section);

        let menu_button = gtk::MenuButton::builder()
            .icon_name("open-menu-symbolic")
            .tooltip_text("Main Menu")
            .menu_model(&menu)
            .primary(true)
            .valign(gtk::Align::End)
            .build();
        menu_button.add_css_class("glass-round");

        // --- chips: All, Unread, Favorites filter the list; Threads is the
        // mentions and threads inbox, with its count.
        let filter: Rc<Cell<ListFilter>> = Rc::new(Cell::new(ListFilter::All));
        let chips = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(8)
            .build();
        chips.add_css_class("list-chips");
        // Scrolls sideways when the counts make it wider than a phone,
        // instead of making the whole window wider than the screen.
        let chips_scroller = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::External)
            .vscrollbar_policy(gtk::PolicyType::Never)
            .propagate_natural_height(true)
            .child(&chips)
            .build();
        let mut group: Option<gtk::ToggleButton> = None;
        for (label, which) in [
            ("All", ListFilter::All),
            ("Unread", ListFilter::Unread),
            ("Favorites", ListFilter::Favorites),
        ] {
            let chip = gtk::ToggleButton::builder()
                .label(label)
                .active(which == ListFilter::All)
                .build();
            chip.add_css_class("chip");
            if let Some(first) = &group {
                chip.set_group(Some(first));
            } else {
                group = Some(chip.clone());
            }
            chip.connect_toggled({
                let filter = filter.clone();
                let list = list.downgrade();
                move |chip| {
                    if chip.is_active() {
                        filter.set(which);
                        if let Some(list) = list.upgrade() {
                            list.invalidate_filter();
                        }
                    }
                }
            });
            chips.append(&chip);
        }

        let inbox_badge = gtk::Label::builder().visible(false).build();
        inbox_badge.add_css_class("chip-badge");
        let inbox_content = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(6)
            .build();
        // No count on the chip: the approved sheet has none, and with one the
        // four chips no longer fit a phone. Rows carry their own counts.
        inbox_content.append(&gtk::Label::new(Some("Threads")));
        let inbox_button = gtk::Button::builder()
            .child(&inbox_content)
            .tooltip_text("Mentions and Threads")
            .build();
        inbox_button.add_css_class("chip");
        inbox_button.connect_clicked(move |_| on_inbox());
        chips.append(&inbox_button);

        // --- search at the bottom, where a thumb is: typing narrows the list
        // by name at once; Enter searches messages (the results panel).
        let search_entry = gtk::SearchEntry::builder()
            .placeholder_text("Search")
            .hexpand(true)
            .search_delay(0)
            .valign(gtk::Align::End)
            .build();
        search_entry.add_css_class("glass-search");
        let on_search = Rc::new(on_search);
        search_entry.connect_activate({
            let on_search = on_search.clone();
            move |entry| {
                if let Some(terms) = submitted_search_terms(entry.text().as_str()) {
                    on_search(terms);
                }
            }
        });
        let name_query: Rc<RefCell<String>> = Rc::default();
        search_entry.connect_search_changed({
            let name_query = name_query.clone();
            let list = list.downgrade();
            move |entry| {
                name_query.replace(entry.text().trim().to_lowercase());
                if let Some(list) = list.upgrade() {
                    list.invalidate_filter();
                }
            }
        });
        let empty = gtk::Label::builder()
            .label("Nothing here")
            .margin_top(24)
            .build();
        empty.add_css_class("dim-label");
        list.set_placeholder(Some(&empty));
        list.set_filter_func({
            let filter = filter.clone();
            let name_query = name_query.clone();
            move |row| row_passes(row, filter.get(), &name_query.borrow())
        });

        let bottom = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(10)
            .valign(gtk::Align::End)
            .build();
        bottom.add_css_class("list-bottom");
        bottom.append(&search_entry);
        bottom.append(&menu_button);
        list.add_css_class("list-under-bottom");
        let content = gtk::Overlay::builder().child(&scroller).build();
        content.add_overlay(&bottom);

        // The call dock is the toolbar view's bottom bar rather than another
        // child of a box: that reserves its space, draws the separator, and
        // animates the reveal, none of which a plain box would do.
        let widget = adw::ToolbarView::builder()
            .bottom_bar_style(adw::ToolbarStyle::RaisedBorder)
            .reveal_bottom_bars(false)
            .build();
        widget.add_css_class("channel-list-page");
        widget.add_top_bar(&header);
        widget.add_top_bar(&chips_scroller);
        widget.set_content(Some(&content));
        widget.add_bottom_bar(dock);

        let updating = Rc::new(RefCell::new(false));
        let on_select = Rc::new(on_select);
        // Selections the person made (not the sidebar's own redraws), counted
        // so the tap watch can tell whether a tap was handled.
        let selections = Rc::new(Cell::new(0u64));
        list.connect_row_selected({
            let updating = updating.clone();
            let on_select = on_select.clone();
            let selections = selections.clone();
            move |_, row| {
                tracing::info!(
                    target: "shoptalk::taps",
                    event = "row-selected",
                    channel = row.and_then(|r| unsafe { r.data::<String>("channel-id") })
                        .map(|id| unsafe { id.as_ref() }.clone()),
                    updating = *updating.borrow(),
                );
                if *updating.borrow() {
                    return;
                }
                selections.set(selections.get() + 1);
                if let Some(row) = row {
                    if let Some(id) = unsafe { row.data::<String>("channel-id") } {
                        on_select(unsafe { id.as_ref() }.clone());
                    }
                }
            }
        });
        list.add_controller(tap_watch(&updating, on_select, &selections));

        ChannelSidebar {
            widget,
            inbox_button,
            inbox_badge,
            search_entry: search_entry.clone(),
            categories: Rc::new(on_row_action),
            list,
            scroller: scroller.clone(),
            title,
            switcher,
            updating,
            signature: std::cell::Cell::new(None),
            rows: RefCell::new(Vec::new()),
        }
    }

    /// Opens the search bar and puts the cursor in it.
    pub fn focus_search(&self) {
        self.search_entry.grab_focus();
    }

    /// Update selection for a collapsed navigation view. Returning to the
    /// sidebar clears ListBox's retained selection so its current row can be
    /// activated with one click.
    pub fn navigation_state_changed(&self, collapsed: bool, showing_content: bool) {
        clear_selection_if_return(&self.list, collapsed, showing_content);
    }

    /// GtkListBox selects a row when keyboard focus moves into it, and
    /// showing the list page on a phone moves focus into its first row. With
    /// the category headings gone (one list), that row is a channel, so going
    /// back from the empty start page opened it. On a phone (collapsed) the
    /// list takes no keyboard focus; taps select without it, and the desktop
    /// keeps arrow-key navigation.
    ///
    /// Also no overlay scrollbar on a phone: GTK fades it in over a second on
    /// every change of the list's position, and coming back to the list page
    /// changes it, so every "back" drew a second of full-rate frames (the
    /// same reason as the conversations', see `chat::list_scrollbar_policy`).
    pub fn set_phone(&self, phone: bool) {
        self.list.set_can_focus(!phone);
        self.scroller.set_vscrollbar_policy(if phone {
            gtk::PolicyType::External
        } else {
            gtk::PolicyType::Automatic
        });
    }

    pub fn set_inbox_button_visible(&self, visible: bool) {
        self.inbox_button.set_visible(visible);
    }

    /// Emits the inbox control's real click signal for a deterministic demo.
    pub fn activate_inbox_button(&self) {
        self.inbox_button.emit_clicked();
    }

    pub fn set_inbox_count(&self, count: i64) {
        self.inbox_badge.set_visible(count > 0);
        self.inbox_badge.set_text(&count.to_string());
    }

    pub fn refresh(&self, state: &SharedState, avatars: &Avatars) {
        let (groups, signature) = {
            let st = state.borrow();
            let groups = st.sidebar_groups();
            let signature = sidebar_signature(&st, &groups);
            (groups, signature)
        };
        if self.signature.replace(Some(signature)) == Some(signature) {
            return;
        }
        self.switcher.refresh(state, avatars);

        let st = state.borrow();
        let team_name = st
            .current_team
            .as_ref()
            .and_then(|id| st.teams.iter().find(|t| &t.id == id))
            .map(|t| t.display_name.clone())
            .unwrap_or_else(|| crate::APP_NAME.to_string());
        self.title.set_text(&team_name);

        // What every row depends on but no row owns: the naming style decides
        // every title, and the category names are the "Move to …" items in
        // every row's menu.
        let shared = {
            let mut hash = DefaultHasher::new();
            st.teammate_name_display().hash(&mut hash);
            for category in &st.categories.categories {
                (&category.id, &category.display_name).hash(&mut hash);
            }
            hash.finish()
        };

        let mut old: HashMap<RowKey, (u64, gtk::ListBoxRow)> = self
            .rows
            .take()
            .into_iter()
            .map(|(key, revision, widget)| (key, (revision, widget)))
            .collect();
        // Removing, inserting and selecting rows all make the ListBox emit
        // `row-selected`, and none of it is the user picking a channel.
        *self.updating.borrow_mut() = true;

        let mut rows: Vec<(RowKey, u64, gtk::ListBoxRow)> = Vec::new();
        for (category, channels) in groups {
            let favorites = category.r#type == CategoryType::Favorites;
            let key = RowKey::Category(category.id.clone());
            // Custom categories can be renamed and deleted; the built-in ones
            // (Favourites, Channels, Direct Messages) cannot, and offering it
            // would only produce a server error.
            let custom = category.r#type == CategoryType::Custom;
            let revision = {
                let mut hash = DefaultHasher::new();
                (&category.display_name, custom).hash(&mut hash);
                hash.finish()
            };
            let widget = reuse_or_build(&self.list, &mut old, &key, revision, || {
                let header = category_header(&category.display_name);
                if custom {
                    attach_category_menu(&header, &category.id, &self.categories);
                }
                header
            });
            rows.push((key, revision, widget));

            for channel in channels {
                let key = RowKey::Channel(channel.id.clone());
                let revision = channel_revision(&channel, &st, shared);
                let widget = reuse_or_build(&self.list, &mut old, &key, revision, || {
                    let title = st.channel_title(&channel);
                    // A DM is a person, so it gets that person's face with the
                    // presence badge, exactly like a message row.
                    let icon = channel
                        .dm_teammate_id(&st.me.id)
                        .map(|user_id| dm_avatar(avatars, user_id, &title, st.presence(user_id)));
                    // A DM is a person, and their status says whether writing
                    // to them is worth doing now.
                    let status = channel
                        .dm_teammate_id(&st.me.id)
                        .and_then(|id| st.users.get(id))
                        .and_then(|user| user.custom_status())
                        .filter(|status| !status.emoji.is_empty());
                    let row = channel_row(&channel, &title, icon, status, avatars, &st);
                    unsafe { row.set_data("channel-id", channel.id.clone()) };
                    unsafe { row.set_data("row-favorite", favorites) };
                    attach_row_menu(&row, &channel.id, &st, &self.categories);
                    row
                });
                rows.push((key, revision, widget));
            }
        }

        // Whatever nothing claimed held a place that no longer exists.
        for (_, (_, widget)) in old {
            self.list.remove(&widget);
        }

        // The list now holds exactly the kept rows, in the order they were in
        // before. Walk the positions once and move the ones that are in the
        // wrong place: reordering is a channel changing category or a
        // recency sort turning over, which happens far less than a badge
        // changing, and an unparent/insert pair is still cheaper than
        // rebuilding the widget tree it moves.
        for (index, (_, _, widget)) in rows.iter().enumerate() {
            let index = index as i32;
            if self.list.row_at_index(index).as_ref() == Some(widget) {
                continue;
            }
            if widget.parent().is_some() {
                self.list.remove(widget);
            }
            self.list.insert(widget, index);
        }
        // Nothing should be left over — but a channel that the server briefly
        // reports in two categories would leave one widget unclaimed on every
        // refresh, and a sidebar that grows a row a second is worse than one
        // that shows a duplicate.
        while let Some(extra) = self.list.row_at_index(rows.len() as i32) {
            self.list.remove(&extra);
        }

        // Selection follows the current channel rather than being written
        // while the rows are built: a row that never moved keeps its
        // selection, so switching channels no longer touches any row but the
        // two whose highlight actually changes.
        let selected = st.current_channel.as_deref().and_then(|current| {
            rows.iter()
                .find(|(key, _, _)| matches!(key, RowKey::Channel(id) if id == current))
                .map(|(_, _, widget)| widget)
        });
        self.list.select_row(selected);

        super::framelog::mark(&format!("list-refresh:{}", rows.len()));
        *self.rows.borrow_mut() = rows;
        drop(st);
        *self.updating.borrow_mut() = false;
    }
}

/// The widget for one row: the one already on screen when nothing it draws
/// has moved, a fresh one otherwise. A stale widget leaves the list here, so
/// that by the time positions are assigned the list holds only survivors.
fn reuse_or_build(
    list: &gtk::ListBox,
    old: &mut HashMap<RowKey, (u64, gtk::ListBoxRow)>,
    key: &RowKey,
    revision: u64,
    build: impl FnOnce() -> gtk::ListBoxRow,
) -> gtk::ListBoxRow {
    match old.remove(key) {
        Some((drawn_from, widget)) if drawn_from == revision => widget,
        Some((_, stale)) => {
            list.remove(&stale);
            build()
        }
        None => build(),
    }
}

/// Everything that changes how one channel row is drawn, or what its context
/// menu offers, reduced to one value — the sidebar's equivalent of
/// `chat::post_revision`.
///
/// Deliberately *not* the current channel: which row is selected is the
/// ListBox's own business, and folding it in here would rebuild two rows on
/// every switch for the sake of a CSS class. Nor the raw unread message
/// count, only `is_unread()`: a second unread message draws the same dot as
/// the first.
fn channel_revision(channel: &Channel, state: &crate::state::AppState, shared: u64) -> u64 {
    let mut hash = DefaultHasher::new();
    shared.hash(&mut hash);
    channel.id.hash(&mut hash);
    channel.r#type.hash(&mut hash);
    state.channel_title(channel).hash(&mut hash);

    let unread = state.unread(&channel.id);
    (
        unread.mentions,
        unread.urgent,
        unread.muted,
        unread.is_unread(),
    )
        .hash(&mut hash);
    state.drafts.contains_key(&channel.id).hash(&mut hash);
    // The time and the last-message line (shoptalk #2).
    channel.last_post_at.hash(&mut hash);
    channel.purpose.hash(&mut hash);
    state
        .preview(&channel.id)
        .map(|p| (&p.id, &p.message, p.update_at, &p.user_id))
        .hash(&mut hash);

    if let Some(people) = state.active_calls.get(&channel.id) {
        people.hash(&mut hash);
        // The faces carry names, and a name can arrive after the call does.
        for user_id in people {
            state
                .users
                .get(user_id)
                .map(|user| user.display_name(state.teammate_name_display()))
                .hash(&mut hash);
        }
    }

    if let Some(user_id) = channel.dm_teammate_id(&state.me.id) {
        state.presence(user_id).hash(&mut hash);
        if let Some(status) = state
            .users
            .get(user_id)
            .and_then(|user| user.custom_status())
        {
            (
                status.emoji,
                status.text,
                status.duration,
                status.expires_at,
            )
                .hash(&mut hash);
        }
    }

    // Which category the channel is in decides which "Move to …" items its
    // menu leaves out.
    state
        .categories
        .categories
        .iter()
        .find(|c| c.channel_ids.contains(&channel.id))
        .map(|c| &c.id)
        .hash(&mut hash);

    hash.finish()
}

fn sidebar_signature(
    state: &crate::state::AppState,
    groups: &[(mattermost_api::models::SidebarCategory, Vec<Channel>)],
) -> u64 {
    let mut hash = DefaultHasher::new();
    state.current_team.hash(&mut hash);
    state.current_channel.hash(&mut hash);
    state.teammate_name_display().hash(&mut hash);
    serde_json::to_vec(&(&state.me, &state.teams, &state.team_unreads, groups))
        .unwrap_or_default()
        .hash(&mut hash);
    for (_, channels) in groups {
        for channel in channels {
            serde_json::to_vec(&state.memberships.get(&channel.id))
                .unwrap_or_default()
                .hash(&mut hash);
            state.active_calls.get(&channel.id).hash(&mut hash);
            // The pencil is drawn from this and nothing else, so without it
            // here the refresh that saving a draft asks for returns early:
            // emptying a composer left the pencil on the row until some
            // unrelated event happened to move the signature.
            state.drafts.contains_key(&channel.id).hash(&mut hash);
            state.channel_title(channel).hash(&mut hash);
            state
                .preview(&channel.id)
                .map(|p| (&p.id, &p.message, p.update_at, &p.user_id))
                .hash(&mut hash);
            if let Some(user_id) = channel.dm_teammate_id(&state.me.id) {
                serde_json::to_vec(&state.users.get(user_id))
                    .unwrap_or_default()
                    .hash(&mut hash);
                state.presence(user_id).hash(&mut hash);
            }
        }
    }
    state.presence(&state.me.id).hash(&mut hash);
    hash.finish()
}

pub(crate) fn should_clear_selection_on_return(collapsed: bool, showing_content: bool) -> bool {
    collapsed && !showing_content
}

pub(crate) fn inbox_button_visibility(collapsed: bool, showing_content: bool) -> (bool, bool) {
    let in_chat = collapsed && showing_content;
    (!in_chat, in_chat)
}

/// The inbox panel lives in the conversation page, so a phone must navigate
/// there before showing it when the channel list is currently on screen.
pub(crate) fn inbox_requires_chat_navigation(collapsed: bool, showing_content: bool) -> bool {
    collapsed && !showing_content
}

/// The pause in typing before a live search goes out. Upstream's search bar
/// searched messages as you typed; Shoptalk's bottom field narrows the list
/// by name instead and searches messages on Enter, so these are unused here
/// but kept for upstream merges and their tests.
#[allow(dead_code)]
const LIVE_SEARCH_DELAY_MS: u32 = 300;
/// Shorter queries wait for Enter: they match too much to be worth a request.
const LIVE_SEARCH_MIN_CHARS: usize = 3;

/// The query to search for while typing, if it is long enough. A `file:`
/// prefix does not count towards the length.
#[allow(dead_code)]
fn live_search_terms(input: &str) -> Option<String> {
    let terms = submitted_search_terms(input)?;
    let query = terms.strip_prefix("file:").unwrap_or(&terms).trim();
    (query.chars().count() >= LIVE_SEARCH_MIN_CHARS).then_some(terms)
}

fn submitted_search_terms(input: &str) -> Option<String> {
    let terms = input.trim();
    (!terms.is_empty()).then(|| terms.to_string())
}

pub(crate) fn should_close_inbox_on_return(
    collapsed: bool,
    showing_content: bool,
    inbox_open: bool,
) -> bool {
    collapsed && !showing_content && inbox_open
}

fn clear_selection_if_return(list: &gtk::ListBox, collapsed: bool, showing_content: bool) {
    if should_clear_selection_on_return(collapsed, showing_content) {
        list.unselect_all();
    }
}

/// Makes sure a tap on a channel row opens it, whatever GtkListBox made of it.
///
/// GtkListBox opens a row only if the release lands on the same row widget as
/// the press, and only on a single press. Three ways a real tap did nothing:
/// the sidebar rebuilt that row between press and release (its unread badge
/// changed, which is likeliest for the row that just lit up); a second tap
/// within the double-click time, which on a touchscreen toggles the row's
/// selection off instead of opening it; and a tap on the row that is already
/// selected, which changes no selection. Right after the list has handled a
/// release, this checks that the row under the finger is the selected one and
/// that it was opened, and opens it if not. It never takes the tap from the
/// list, and a drag (a scroll) has no release here, so it changes nothing.
///
/// `RUST_LOG=shoptalk::taps=info` logs every press, release and selection with
/// its time and row, to find taps that go missing on a real phone
/// (shoptalk #4).
fn tap_watch(
    updating: &Rc<RefCell<bool>>,
    on_select: Rc<impl Fn(String) + 'static>,
    selections: &Rc<Cell<u64>>,
) -> gtk::GestureClick {
    let click = gtk::GestureClick::new();
    click.set_button(gtk::gdk::BUTTON_PRIMARY);
    let row_id = |gesture: &gtk::GestureClick, y: f64| -> Option<String> {
        let list = gesture.widget().and_downcast::<gtk::ListBox>()?;
        let row = list.row_at_y(y as i32)?;
        unsafe { row.data::<String>("channel-id") }.map(|id| unsafe { id.as_ref() }.clone())
    };
    let pressed: Rc<Cell<Option<(u64, u32)>>> = Rc::default();
    let pressed_row: Rc<RefCell<Option<String>>> = Rc::default();
    click.connect_pressed({
        let pressed = pressed.clone();
        let pressed_row = pressed_row.clone();
        let selections = selections.clone();
        move |gesture, n_press, x, y| {
            let row = row_id(gesture, y);
            tracing::info!(target: "shoptalk::taps", event = "pressed", n_press, x, y,
                touch = gesture.current_event_device().is_some_and(|d| d.source() == gtk::gdk::InputSource::Touchscreen),
                row = row.clone());
            pressed.set(Some((selections.get(), n_press as u32)));
            pressed_row.replace(row);
        }
    });
    click.connect_released({
        let updating = updating.clone();
        let selections = selections.clone();
        move |gesture, n_press, x, y| {
            let row = row_id(gesture, y);
            tracing::info!(target: "shoptalk::taps", event = "released", n_press, x, y, row = row.clone());
            let (Some((before, _)), Some(id)) = (pressed.take(), row) else {
                return;
            };
            // The finger moved to another row: not a tap on either.
            if pressed_row.take().as_deref() != Some(id.as_str()) {
                return;
            }
            let Some(list) = gesture.widget().and_downcast::<gtk::ListBox>() else {
                return;
            };
            let updating = updating.clone();
            let selections = selections.clone();
            let on_select = on_select.clone();
            // After the list's own release handling, which runs after this.
            gtk::glib::idle_add_local_once(move || {
                let selected = list
                    .selected_row()
                    .and_then(|r| unsafe { r.data::<String>("channel-id") }.map(|v| unsafe { v.as_ref() }.clone()));
                if selections.get() != before && selected.as_deref() == Some(id.as_str()) {
                    return;
                }
                tracing::info!(target: "shoptalk::taps", event = "tap-rescued", row = id.clone(),
                    selected = selected, selection_changed = selections.get() != before);
                let mut i = 0;
                while let Some(row) = list.row_at_index(i) {
                    if unsafe { row.data::<String>("channel-id") }.is_some_and(|v| unsafe { v.as_ref() } == &id) {
                        *updating.borrow_mut() = true;
                        list.select_row(Some(&row));
                        *updating.borrow_mut() = false;
                        break;
                    }
                    i += 1;
                }
                on_select(id);
            });
        }
    });
    click.connect_cancel(|_, sequence| {
        tracing::info!(target: "shoptalk::taps", event = "cancelled", touch = sequence.is_some());
    });
    click
}

/// The status dot drawn over your own avatar.
fn presence_dot(avatar_size: i32) -> gtk::Box {
    let size = super::profile::presence_badge_size(avatar_size);
    let dot = gtk::Box::builder()
        .width_request(size)
        .height_request(size)
        .halign(gtk::Align::End)
        .valign(gtk::Align::End)
        .build();
    dot.add_css_class("presence-badge");
    dot
}

/// The right-click menu on a category heading.
fn attach_category_menu(
    row: &gtk::ListBoxRow,
    category_id: &str,
    on_action: &Rc<dyn Fn(String, RowAction)>,
) {
    let menu = gtk::gio::Menu::new();
    let group = gtk::gio::SimpleActionGroup::new();

    for (label, name, action) in [
        ("Rename…", "rename", RowAction::RenameCategory),
        ("Delete", "delete", RowAction::DeleteCategory),
    ] {
        let item = gtk::gio::SimpleAction::new(name, None);
        item.connect_activate({
            let on_action = on_action.clone();
            let category_id = category_id.to_string();
            let action = action.clone();
            move |_, _| on_action(category_id.clone(), action.clone())
        });
        group.add_action(&item);
        menu.append(Some(label), Some(&format!("category.{name}")));
    }

    let popover = gtk::PopoverMenu::from_model(Some(&menu));
    popover.set_parent(row);
    popover.set_has_arrow(false);
    row.connect_destroy({
        let popover = popover.clone();
        move |_| popover.unparent()
    });
    row.insert_action_group("category", Some(&group));

    attach_context_triggers(
        row,
        Rc::new(move |_: &gtk::ListBoxRow, x: f64, y: f64| {
            popover.set_pointing_to(Some(&gtk::gdk::Rectangle::new(x as i32, y as i32, 1, 1)));
            popover.popup();
        }),
    );
}

/// Opens a row's context menu at a point in the row.
type OpenMenu = Rc<dyn Fn(&gtk::ListBoxRow, f64, f64)>;

/// The ways to ask for a row's menu: right click, a long press on a
/// touchscreen, and Shift+F10 or the Menu key while the row has focus.
fn attach_context_triggers(row: &gtk::ListBoxRow, open: OpenMenu) {
    // The row comes from the controller rather than being captured: a
    // controller belongs to its widget, so a closure holding that widget is
    // a cycle and the row would never be freed.
    let click = gtk::GestureClick::new();
    click.set_button(gtk::gdk::BUTTON_SECONDARY);
    click.connect_pressed({
        let open = open.clone();
        move |gesture, _, x, y| {
            if let Some(row) = gesture.widget().and_downcast::<gtk::ListBoxRow>() {
                open(&row, x, y);
            }
        }
    });
    row.add_controller(click);

    // A press that turns into the menu must not also select the channel, so
    // the gesture claims the sequence and the list's own click is cancelled.
    let long_press = gtk::GestureLongPress::new();
    long_press.set_touch_only(true);
    long_press.connect_pressed({
        let open = open.clone();
        move |gesture, x, y| {
            if let Some(row) = gesture.widget().and_downcast::<gtk::ListBoxRow>() {
                gesture.set_state(gtk::EventSequenceState::Claimed);
                open(&row, x, y);
            }
        }
    });
    row.add_controller(long_press);

    let keys = gtk::EventControllerKey::new();
    keys.connect_key_pressed(move |controller, key, _, modifier| {
        let shift_f10 =
            key == gtk::gdk::Key::F10 && modifier.contains(gtk::gdk::ModifierType::SHIFT_MASK);
        if !(shift_f10 || key == gtk::gdk::Key::Menu) {
            return gtk::glib::Propagation::Proceed;
        }
        let Some(row) = controller.widget().and_downcast::<gtk::ListBoxRow>() else {
            return gtk::glib::Propagation::Proceed;
        };
        open(&row, 24.0, f64::from(row.height()) / 2.0);
        gtk::glib::Propagation::Stop
    });
    row.add_controller(keys);
}

/// The right-click menu on a channel: mute it, favourite it, or file it under
/// a different category. All three are things people expect to reach from the
/// row itself rather than from a settings screen.
fn attach_row_menu(
    row: &gtk::ListBoxRow,
    channel_id: &str,
    state: &crate::state::AppState,
    categories: &Rc<dyn Fn(String, RowAction)>,
) {
    let muted = state
        .memberships
        .get(channel_id)
        .is_some_and(|m| m.is_muted());
    let mut entries: Vec<(String, String, RowAction)> = Vec::new();
    if state.unread(channel_id).is_unread() {
        entries.push((
            "Mark as Read".to_string(),
            "read".to_string(),
            RowAction::MarkRead,
        ));
    } else {
        entries.push((
            "Mark as Unread".to_string(),
            "unread".to_string(),
            RowAction::MarkUnread,
        ));
    }
    entries.push((
        if muted { "Unmute" } else { "Mute" }.to_string(),
        "mute".to_string(),
        RowAction::SetMuted(!muted),
    ));

    // Where it is now is not somewhere to move it to.
    let current = state
        .categories
        .categories
        .iter()
        .find(|c| c.channel_ids.iter().any(|id| id == channel_id))
        .map(|c| c.id.clone())
        .unwrap_or_default();
    for category in &state.categories.categories {
        if category.id == current {
            continue;
        }
        entries.push((
            format!("Move to {}", category.display_name),
            format!("move-{}", category.id),
            RowAction::MoveTo(category.id.clone()),
        ));
    }

    // Nothing above this line is a GTK object: `entries` is a handful of
    // strings. Everything below is, and none of it is built until somebody
    // actually right-clicks — a menu, an action group and an action per item
    // for every channel in the sidebar, rebuilt on every sidebar refresh, was
    // twenty thousand allocations for menus that are almost never opened.
    let built: Rc<RefCell<Option<gtk::PopoverMenu>>> = Rc::new(RefCell::new(None));
    let open: OpenMenu = Rc::new({
        let categories = categories.clone();
        let channel_id = channel_id.to_string();
        move |row, x, y| {
            let mut slot = built.borrow_mut();
            let popover = slot.get_or_insert_with(|| {
                let menu = gtk::gio::Menu::new();
                let group = gtk::gio::SimpleActionGroup::new();
                for (label, name, action) in &entries {
                    let item = gtk::gio::SimpleAction::new(name, None);
                    item.connect_activate({
                        let categories = categories.clone();
                        let channel_id = channel_id.clone();
                        let action = action.clone();
                        move |_, _| categories(channel_id.clone(), action.clone())
                    });
                    group.add_action(&item);
                    menu.append(Some(label), Some(&format!("row.{name}")));
                }

                let popover = gtk::PopoverMenu::from_model(Some(&menu));
                popover.set_parent(row);
                popover.set_has_arrow(false);
                popover.set_halign(gtk::Align::Start);
                // A parented popover is a child of the row, and the sidebar
                // rebuilds its rows constantly — without this, every rebuild
                // finalises a row that still owns a popover and GTK says so,
                // once per row, forever.
                row.connect_destroy({
                    let popover = popover.clone();
                    move |_| popover.unparent()
                });
                row.insert_action_group("row", Some(&group));
                popover
            });
            popover.set_pointing_to(Some(&gtk::gdk::Rectangle::new(x as i32, y as i32, 1, 1)));
            popover.popup();
        }
    });
    attach_context_triggers(row, open);
}

fn category_header(name: &str) -> gtk::ListBoxRow {
    let label = gtk::Label::builder()
        .label(name)
        .xalign(0.0)
        .hexpand(true)
        .build();
    label.add_css_class("dim-label");

    // A box, not a bare label: every row in this list is styled through its
    // child, so a header without one would miss the shared indentation.
    let row_box = gtk::Box::builder()
        .orientation(gtk::Orientation::Horizontal)
        .build();
    row_box.add_css_class("channel-category");
    row_box.append(&label);

    gtk::ListBoxRow::builder()
        .child(&row_box)
        .selectable(false)
        .activatable(false)
        .build()
}

fn dm_avatar(
    avatars: &Avatars,
    user_id: &str,
    display_name: &str,
    presence: Presence,
) -> gtk::Widget {
    let avatar = adw::Avatar::builder().size(44).build();
    avatars.apply(&avatar, user_id, display_name);
    super::profile::with_presence(&avatar, presence).upcast()
}

fn channel_row(
    channel: &Channel,
    title: &str,
    icon: Option<gtk::Widget>,
    status: Option<mattermost_api::models::CustomStatus>,
    avatars: &Avatars,
    state: &crate::state::AppState,
) -> gtk::ListBoxRow {
    let unread = state.unread(&channel.id);
    let in_call = state.active_calls.get(&channel.id);
    let has_draft = state.drafts.contains_key(&channel.id);

    // Shoptalk (Homefront look, shoptalk #2): a 44 px face or colour tile, the
    // name and the time on the first line, the last message and the count on
    // the second, as Huddle lists conversations.
    let icon: gtk::Widget = match icon {
        Some(widget) => widget,
        None => channel_tile(channel, 44).upcast(),
    };

    let label = channel_name_label(title);
    label.set_hexpand(true);
    label.add_css_class("row-name");

    let first = gtk::Box::builder()
        .orientation(gtk::Orientation::Horizontal)
        .spacing(6)
        .build();
    first.append(&label);
    if let Some(status) = status {
        let chip = gtk::Label::new(Some(&crate::emoji::label(&status.emoji)));
        chip.add_css_class("custom-status");
        chip.set_tooltip_text(Some(&super::message::custom_status_tooltip(&status)));
        first.append(&chip);
    }
    // A call in this channel matters more than an unread badge, so it goes
    // first and is always shown.
    if let Some(people) = in_call {
        first.append(&call_badge(people, avatars, state));
    }
    // Something unsent here. Shown even on a muted channel: it is your own
    // text waiting, not someone else's noise.
    if has_draft {
        let pencil = gtk::Image::from_icon_name("document-edit-symbolic");
        pencil.set_pixel_size(12);
        pencil.add_css_class("dim-label");
        pencil.set_tooltip_text(Some("You have an unsent message here"));
        first.append(&pencil);
    }
    let preview = state.preview(&channel.id);
    let at = preview
        .map(|p| p.create_at)
        .unwrap_or(0)
        .max(channel.last_post_at);
    if at > 0 {
        let time = gtk::Label::new(Some(&row_time(at)));
        time.add_css_class("row-time");
        time.add_css_class("numeric");
        first.append(&time);
    }

    let second = gtk::Box::builder()
        .orientation(gtk::Orientation::Horizontal)
        .spacing(8)
        .build();
    let line = gtk::Label::builder()
        .label(preview_line(channel, preview, state))
        .xalign(0.0)
        .hexpand(true)
        .single_line_mode(true)
        .ellipsize(gtk::pango::EllipsizeMode::End)
        .build();
    line.add_css_class("row-preview");
    second.append(&line);
    if unread.mentions > 0 {
        let badge = gtk::Label::new(Some(&unread.mentions.to_string()));
        badge.add_css_class("row-badge");
        badge.set_tooltip_text(Some(&mention_count(unread.mentions)));
        if unread.urgent {
            badge.add_css_class("urgent");
        }
        second.append(&badge);
    } else if unread.is_unread() && !unread.muted {
        // Unread without a mention is a dot, the way Fractal marks a room:
        // enough to notice, not enough to demand a number be read.
        let dot = gtk::Box::builder().valign(gtk::Align::Center).build();
        dot.add_css_class("unread-dot");
        dot.set_tooltip_text(Some("Unread"));
        second.append(&dot);
    }

    let text = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(1)
        .valign(gtk::Align::Center)
        .hexpand(true)
        .build();
    text.append(&first);
    text.append(&second);

    let row_box = gtk::Box::builder()
        .orientation(gtk::Orientation::Horizontal)
        .spacing(12)
        .build();
    row_box.add_css_class("channel-row-content");
    icon.set_valign(gtk::Align::Center);
    row_box.append(&icon);
    row_box.append(&text);

    // Muted channels still show mentions, but not bold-for-messages: that is
    // exactly the rule the official clients use.
    if unread.is_unread() {
        label.add_css_class("channel-row-unread");
    }
    if unread.muted {
        row_box.add_css_class("channel-row-muted");
        row_box.add_css_class("dim-label");
    }

    let background = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    background.add_css_class("channel-row-background");
    background.append(&row_box);

    let row = gtk::ListBoxRow::builder().child(&background).build();
    unsafe {
        row.set_data("row-unread", unread.is_unread() || unread.mentions > 0);
        row.set_data("row-name", title.to_lowercase());
    }
    // The badge, the dot, the weight and the dimming are all visual; a
    // screen reader gets the same facts as words.
    let status = row_status(unread.mentions, unread.is_unread(), unread.muted, has_draft);
    if !status.is_empty() {
        row.update_property(&[gtk::accessible::Property::Description(&status)]);
    }
    row
}

/// A channel's square: a colour of its own (from its id, so it never
/// changes) with "#", or a lock on grey for a private one.
pub(super) fn channel_tile(channel: &Channel, size: i32) -> gtk::Box {
    let tile = gtk::Box::builder()
        .width_request(size)
        .height_request(size)
        .halign(gtk::Align::Center)
        .valign(gtk::Align::Center)
        .build();
    tile.add_css_class("channel-tile");
    tile.add_css_class(if size >= 40 {
        "tile-large"
    } else {
        "tile-small"
    });
    let glyph: gtk::Widget = match channel.r#type {
        ChannelType::Open => {
            tile.add_css_class(TILE_COLOURS[tile_colour(&channel.id)]);
            gtk::Label::new(Some("#")).upcast()
        }
        ChannelType::Private => {
            tile.add_css_class("tile-private");
            gtk::Image::from_icon_name("changes-prevent-symbolic").upcast()
        }
        ref kind => {
            tile.add_css_class(TILE_COLOURS[tile_colour(&channel.id)]);
            gtk::Image::from_icon_name(channel_icon(kind)).upcast()
        }
    };
    glyph.set_hexpand(true);
    glyph.set_halign(gtk::Align::Center);
    glyph.set_valign(gtk::Align::Center);
    tile.append(&glyph);
    // The glyph expands to centre itself; that must not make the tile take
    // a share of the row's spare width.
    tile.set_hexpand(false);
    tile
}

/// The tile colours of the approved sheet, in its order.
const TILE_COLOURS: [&str; 6] = ["tile-0", "tile-1", "tile-2", "tile-3", "tile-4", "tile-5"];

fn tile_colour(channel_id: &str) -> usize {
    channel_id
        .bytes()
        .fold(0u32, |h, b| h.wrapping_mul(31).wrapping_add(u32::from(b))) as usize
        % TILE_COLOURS.len()
}

/// The row's time: the clock today, "Yesterday", the weekday this week,
/// else the date ("Nov 13").
fn row_time(millis: i64) -> String {
    let Ok(then) = gtk::glib::DateTime::from_unix_local(millis / 1000) else {
        return String::new();
    };
    let Ok(now) = gtk::glib::DateTime::now_local() else {
        return String::new();
    };
    if then.ymd() == now.ymd() {
        return super::message::format_time(millis);
    }
    if now.add_days(-1).is_ok_and(|y| y.ymd() == then.ymd()) {
        return "Yesterday".to_string();
    }
    let format = if now.difference(&then).as_seconds() < 6 * 86_400 {
        "%a"
    } else {
        "%b %e"
    };
    then.format(format)
        .map(|s| s.split_whitespace().collect::<Vec<_>>().join(" "))
        .unwrap_or_default()
}

/// The second line: who said what last ("Lena: …" in a channel, "You: …"
/// for your own), or the channel's purpose before anyone has.
fn preview_line(
    channel: &Channel,
    post: Option<&mattermost_api::models::Post>,
    state: &crate::state::AppState,
) -> String {
    let Some(post) = post else {
        return channel.purpose.lines().next().unwrap_or("").to_string();
    };
    let mut text: String = post
        .message
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if text.is_empty() {
        text = if post.r#type == gomon::plugin::POST_TYPE {
            "Call".to_string()
        } else if !post.file_ids.is_empty() {
            "Sent a file".to_string()
        } else {
            "Sent a message".to_string()
        };
    }
    let who = if post.user_id == state.me.id {
        Some("You".to_string())
    } else if channel.dm_teammate_id(&state.me.id).is_some() {
        None
    } else {
        state
            .author_name(post)
            .split_whitespace()
            .next()
            .map(str::to_string)
    };
    match who {
        Some(who) => format!("{who}: {text}"),
        None => text,
    }
}

/// Which rows the chips leave in the list.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum ListFilter {
    All,
    Unread,
    Favorites,
}

/// Category headings are not shown (one list, as the approved sheet draws
/// it); channel rows pass the chip and the name typed in the search field.
fn row_passes(row: &gtk::ListBoxRow, filter: ListFilter, name_query: &str) -> bool {
    let Some(name) = (unsafe { row.data::<String>("row-name") }) else {
        return false;
    };
    let name = unsafe { name.as_ref() };
    let flag = |key: &str| unsafe { row.data::<bool>(key) }.is_some_and(|v| unsafe { *v.as_ref() });
    let chip = match filter {
        ListFilter::All => true,
        ListFilter::Unread => flag("row-unread"),
        ListFilter::Favorites => flag("row-favorite"),
    };
    chip && (name_query.is_empty() || name.contains(name_query))
}

fn mention_count(n: i64) -> String {
    format!("{n} {}", super::message::plural(n, "mention", "mentions"))
}

/// What a channel row's indicators say, e.g. "3 mentions, muted".
fn row_status(mentions: i64, unread: bool, muted: bool, draft: bool) -> String {
    let mut parts = Vec::new();
    if mentions > 0 {
        parts.push(mention_count(mentions));
    } else if unread {
        parts.push("unread".to_string());
    }
    if muted {
        parts.push("muted".to_string());
    }
    if draft {
        parts.push("draft".to_string());
    }
    parts.join(", ")
}

fn channel_name_label(title: &str) -> gtk::Label {
    gtk::Label::builder()
        .label(title)
        .xalign(0.0)
        .hexpand(channel_name_expands())
        .max_width_chars(CHANNEL_NAME_MAX_WIDTH_CHARS)
        .ellipsize(gtk::pango::EllipsizeMode::End)
        .build()
}

const CHANNEL_NAME_MAX_WIDTH_CHARS: i32 = 24;

fn channel_name_expands() -> bool {
    false
}

/// Who is in the call, the way Slack marks a channel: a few faces and the
/// count. Faces beat an icon here — the reason to join is usually who is there.
fn call_badge(people: &[String], avatars: &Avatars, state: &crate::state::AppState) -> gtk::Widget {
    /// Beyond this the faces are unreadable at 16px and the count carries it.
    const FACES: usize = 3;
    const FACE: i32 = 20;

    let badge = gtk::Box::builder()
        .orientation(gtk::Orientation::Horizontal)
        .spacing(2)
        .valign(gtk::Align::Center)
        .build();
    badge.add_css_class("call-badge");

    let headset = gtk::Image::from_icon_name("audio-headphones-symbolic");
    headset.set_pixel_size(12);
    badge.append(&headset);

    // Faces overlap by a third, each over the one before, parted by a ring
    // of the sidebar's colour — the stack the web client draws.
    let faces = gtk::Box::builder()
        .valign(gtk::Align::Center)
        .margin_start(2)
        .build();
    faces.add_css_class("call-faces");
    for (i, user_id) in people.iter().take(FACES).enumerate() {
        let name = state
            .users
            .get(user_id)
            .map(|u| u.display_name(state.teammate_name_display()))
            .unwrap_or_default();
        let avatar = adw::Avatar::builder().size(FACE).build();
        if i > 0 {
            avatar.set_margin_start(-FACE / 3);
        }
        avatars.apply(&avatar, user_id, &name);
        faces.append(&avatar);
    }
    if faces.first_child().is_some() {
        badge.append(&faces);
    }

    // The count is only news once it exceeds the faces already shown.
    if people.len() > FACES {
        badge.append(&gtk::Label::new(Some(&format!(
            "+{}",
            people.len() - FACES
        ))));
    }

    badge.set_tooltip_text(Some(&match people.len() {
        0 => "A call is starting".to_string(),
        1 => "1 person is in a call".to_string(),
        n => format!("{n} people are in a call"),
    }));
    badge.upcast()
}

fn channel_icon(kind: &ChannelType) -> &'static str {
    match kind {
        // Open is handled with a "#" glyph by the caller.
        ChannelType::Open => "network-workgroup-symbolic",
        ChannelType::Private => "changes-prevent-symbolic",
        ChannelType::Direct => "avatar-default-symbolic",
        ChannelType::Group => "system-users-symbolic",
        _ => "user-available-symbolic",
    }
}

/// The round avatar in the sidebar header and what drops out of it: who you
/// are signed in as, and the teams to switch between. This is where the old
/// 68px team rail went — Fractal puts its account switcher in exactly this
/// spot, and a rail costs a permanent column to say what a popover says on
/// demand.
struct Switcher {
    button: gtk::MenuButton,
    avatar: adw::Avatar,
    avatar_dot: gtk::Box,
    account_avatar: adw::Avatar,
    account_dot: gtk::Box,
    name: gtk::Label,
    username: gtk::Label,
    teams: gtk::ListBox,
}

impl Switcher {
    fn new(
        on_select_team: impl Fn(String) + 'static,
        on_status: impl Fn(String) + 'static,
    ) -> Self {
        // 36 px: the approved sheet's own face in the top row.
        let avatar = adw::Avatar::builder().size(36).build();
        let avatar_dot = presence_dot(avatar.size());
        let header_dot = super::profile::header_presence_badge_size(avatar.size());
        avatar_dot.set_size_request(header_dot, header_dot);
        let avatar_stack = gtk::Overlay::builder().child(&avatar).build();
        avatar_stack.add_overlay(&avatar_dot);

        let button = gtk::MenuButton::builder()
            .child(&avatar_stack)
            .tooltip_text("Account and teams")
            .build();
        button.add_css_class("image-button");
        button.add_css_class("circular");
        button.add_css_class("flat");

        let account_avatar = adw::Avatar::builder().size(40).build();
        let account_dot = presence_dot(account_avatar.size());
        let account_stack = gtk::Overlay::builder().child(&account_avatar).build();
        account_stack.add_overlay(&account_dot);
        let name = gtk::Label::builder().xalign(0.0).build();
        name.add_css_class("heading");
        let username = gtk::Label::builder().xalign(0.0).build();
        username.add_css_class("caption");
        username.add_css_class("dim-label");

        let labels = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .valign(gtk::Align::Center)
            .build();
        labels.append(&name);
        labels.append(&username);

        let account = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(12)
            .margin_start(6)
            .margin_end(6)
            .margin_top(6)
            .build();
        account.append(&account_stack);
        account.append(&labels);

        // Setting your own status belongs with your own name, which is here.
        let statuses = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(4)
            .homogeneous(true)
            .margin_start(6)
            .margin_end(6)
            .build();
        let on_status = Rc::new(on_status);
        for (label, value, css) in [
            ("Online", "online", "presence-online"),
            ("Away", "away", "presence-away"),
            ("Do Not Disturb", "dnd", "presence-dnd"),
            ("Offline", "offline", "presence-offline"),
        ] {
            // The dot is decoration; the button says what it sets.
            let dot = gtk::Label::builder()
                .label("●")
                .accessible_role(gtk::AccessibleRole::Presentation)
                .build();
            dot.add_css_class("presence-dot");
            dot.add_css_class(css);
            let button = gtk::Button::builder()
                .child(&dot)
                .tooltip_text(label)
                .build();
            button.update_property(&[gtk::accessible::Property::Label(label)]);
            button.add_css_class("flat");
            button.connect_clicked({
                let on_status = on_status.clone();
                let button_parent = button.clone();
                move |_| {
                    on_status(value.to_string());
                    // Close the popover the button lives in, so the choice
                    // registers as made.
                    if let Some(popover) = button_parent
                        .ancestor(gtk::Popover::static_type())
                        .and_downcast::<gtk::Popover>()
                    {
                        popover.popdown();
                    }
                }
            });
            statuses.append(&button);
        }

        let teams = gtk::ListBox::builder()
            .selection_mode(gtk::SelectionMode::Single)
            .build();
        teams.add_css_class("navigation-sidebar");

        // Row *activation*, not selection: selection also fires while we
        // rebuild the list, and re-selecting the current team would reload it.
        teams.connect_row_activated({
            let button = button.clone();
            move |_, row| {
                if let Some(id) = unsafe { row.data::<String>("team-id") } {
                    button.popdown();
                    on_select_team(unsafe { id.as_ref() }.clone());
                }
            }
        });

        let teams_scroller = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .propagate_natural_height(true)
            .max_content_height(320)
            .child(&teams)
            .build();

        let content = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(6)
            .width_request(260)
            .build();
        content.append(&account);
        content.append(&statuses);

        // A menu around the two custom pieces: what you do to your account
        // and to your teams lives with them, not in the main menu.
        let custom = |id: &str| {
            let item = gtk::gio::MenuItem::new(None, None);
            item.set_attribute_value("custom", Some(&id.to_variant()));
            item
        };
        let menu = gtk::gio::Menu::new();
        let you = gtk::gio::Menu::new();
        you.append_item(&custom("account"));
        menu.append_section(None, &you);
        let account_items = gtk::gio::Menu::new();
        account_items.append(Some("Edit Profile…"), Some("win.edit-profile"));
        account_items.append(Some("Set a Status…"), Some("win.custom-status"));
        menu.append_section(None, &account_items);
        let team_items = gtk::gio::Menu::new();
        team_items.append_item(&custom("teams"));
        team_items.append(Some("Browse Teams…"), Some("win.browse-teams"));
        team_items.append(Some("Leave Team…"), Some("win.leave-team"));
        menu.append_section(Some("Teams"), &team_items);
        let session_items = gtk::gio::Menu::new();
        session_items.append(Some("Sign Out…"), Some("win.sign-out"));
        menu.append_section(None, &session_items);

        let popover = gtk::PopoverMenu::from_model(Some(&menu));
        popover.add_child(&content, "account");
        popover.add_child(&teams_scroller, "teams");
        button.set_popover(Some(&popover));

        Switcher {
            button,
            avatar,
            avatar_dot,
            account_avatar,
            account_dot,
            name,
            username,
            teams,
        }
    }

    fn refresh(&self, state: &SharedState, avatars: &Avatars) {
        let st = state.borrow();
        let me: &User = &st.me;
        let display = me.display_name(st.teammate_name_display());
        avatars.apply(&self.avatar, &me.id, &display);
        avatars.apply(&self.account_avatar, &me.id, &display);
        // The dot on your own face is the only place the chosen status shows.
        let presence = st.presence(&me.id);
        for dot in [&self.avatar_dot, &self.account_dot] {
            for name in [
                "presence-online",
                "presence-away",
                "presence-dnd",
                "presence-offline",
            ] {
                dot.remove_css_class(name);
            }
            dot.add_css_class(super::profile::presence_class(presence));
        }
        self.name.set_text(&display);
        self.username.set_text(&format!("@{}", me.username));

        while let Some(child) = self.teams.first_child() {
            self.teams.remove(&child);
        }
        for team in st.teams.iter().filter(|t| t.delete_at == 0) {
            let avatar = adw::Avatar::builder()
                .size(24)
                .text(&team.display_name)
                .show_initials(true)
                .build();
            let label = gtk::Label::builder()
                .label(&team.display_name)
                .xalign(0.0)
                .hexpand(true)
                .ellipsize(gtk::pango::EllipsizeMode::End)
                .build();
            let row_box = gtk::Box::builder()
                .orientation(gtk::Orientation::Horizontal)
                .spacing(12)
                .build();
            row_box.append(&avatar);
            row_box.append(&label);

            // Where something is waiting, so switching teams is a decision
            // rather than a guess.
            if let Some((messages, mentions)) = st.team_unreads.get(&team.id) {
                if *mentions > 0 {
                    let badge = gtk::Label::new(Some(&mentions.to_string()));
                    badge.add_css_class("mention-badge");
                    row_box.append(&badge);
                } else if *messages > 0 {
                    let dot = gtk::Box::builder().valign(gtk::Align::Center).build();
                    dot.add_css_class("unread-dot");
                    dot.add_css_class("dim-label");
                    row_box.append(&dot);
                }
            }

            let row = gtk::ListBoxRow::builder().child(&row_box).build();
            unsafe { row.set_data("team-id", team.id.clone()) };
            self.teams.append(&row);

            if st.current_team.as_deref() == Some(team.id.as_str()) {
                self.teams.select_row(Some(&row));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn row_status_reads_the_indicators_out() {
        use super::row_status;
        assert_eq!(row_status(3, true, true, false), "3 mentions, muted");
        assert_eq!(row_status(1, true, false, false), "1 mention");
        assert_eq!(row_status(0, true, false, true), "unread, draft");
        assert_eq!(row_status(0, false, false, false), "");
    }

    use super::*;
    use mattermost_api::models::{ChannelMember, ClientConfig};
    use mattermost_api::Client;

    #[test]
    fn account_presence_badges_scale_like_chat_avatar_badges() {
        let small_width = super::super::profile::presence_badge_size(24);
        let large_width = super::super::profile::presence_badge_size(40);
        assert_eq!((small_width, large_width), (10, 13));
    }

    #[test]
    fn live_search_waits_for_three_characters() {
        use super::live_search_terms;
        assert_eq!(live_search_terms("ab"), None);
        assert_eq!(live_search_terms(" abc "), Some("abc".to_string()));
        assert_eq!(live_search_terms("file: ab"), None);
        assert_eq!(live_search_terms("file:abc"), Some("file:abc".to_string()));
        assert_eq!(live_search_terms("ёжик"), Some("ёжик".to_string()));
    }

    #[test]
    fn search_submission_trims_terms_and_ignores_an_empty_query() {
        assert_eq!(
            submitted_search_terms("  calls regression  "),
            Some("calls regression".into())
        );
        assert_eq!(submitted_search_terms(" \n\t "), None);
    }

    #[test]
    fn the_header_account_presence_badge_is_nearly_as_large_as_the_sidebar_badge() {
        assert_eq!(super::super::profile::header_presence_badge_size(24), 12);
        assert_eq!(super::super::profile::presence_badge_size(40), 13);
    }

    #[test]
    fn channel_name_does_not_expand_status_emoji_away_from_name() {
        assert!(!channel_name_expands());
        assert_eq!(CHANNEL_NAME_MAX_WIDTH_CHARS, 24);
    }

    #[test]
    fn returning_to_collapsed_sidebar_clears_the_selected_channel() {
        assert!(should_clear_selection_on_return(true, false));
        assert!(!should_clear_selection_on_return(false, false));
        assert!(!should_clear_selection_on_return(true, true));
    }

    #[test]
    fn inbox_button_moves_between_desktop_sidebar_and_mobile_content() {
        assert_eq!(inbox_button_visibility(false, true), (true, false));
        assert_eq!(inbox_button_visibility(true, true), (false, true));
        assert_eq!(inbox_button_visibility(true, false), (true, false));
    }

    #[test]
    fn opening_inbox_from_the_mobile_sidebar_returns_to_the_chat_page() {
        assert!(inbox_requires_chat_navigation(true, false));
        assert!(!inbox_requires_chat_navigation(true, true));
        assert!(!inbox_requires_chat_navigation(false, false));
    }

    #[test]
    fn returning_to_mobile_sidebar_closes_an_open_inbox_panel() {
        assert!(should_close_inbox_on_return(true, false, true));
        assert!(!should_close_inbox_on_return(true, true, true));
        assert!(!should_close_inbox_on_return(true, false, false));
        assert!(!should_close_inbox_on_return(false, false, true));
    }

    /// One channel with `total` posts in it, of which `read` have been seen.
    fn revision(total: i64, read: i64, mentions: i64) -> u64 {
        let client = Client::new("http://x.test").unwrap();
        let mut st =
            crate::state::AppState::new(client, User::default(), ClientConfig::default(), false);
        st.channels.insert(
            "c1".into(),
            Channel {
                id: "c1".into(),
                total_msg_count: total,
                ..Default::default()
            },
        );
        st.memberships.insert(
            "c1".into(),
            ChannelMember {
                channel_id: "c1".into(),
                msg_count: read,
                mention_count: mentions,
                ..Default::default()
            },
        );
        channel_revision(&st.channels["c1"], &st, 0)
    }

    /// The dot on an unread row says "something is here", not how much, so a
    /// second unread message must not cost a rebuilt row.
    #[test]
    fn more_of_the_same_unread_does_not_move_the_revision() {
        assert_eq!(revision(10, 9, 0), revision(11, 9, 0));
    }

    #[test]
    fn becoming_unread_moves_the_revision() {
        assert_ne!(revision(10, 10, 0), revision(11, 10, 0));
    }

    #[test]
    fn a_mention_moves_the_revision_because_the_badge_counts() {
        assert_ne!(revision(11, 9, 1), revision(11, 9, 2));
    }
}
