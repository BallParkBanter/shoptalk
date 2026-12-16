//! The channel sidebar: an account/team switcher in the header, the list below.

use std::cell::{Cell, RefCell};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::rc::Rc;

use adw::prelude::*;
use mattermost_api::models::{CategoryType, Channel, ChannelType, Presence, User};

use crate::avatars::Avatars;
use crate::state::SharedState;
use gtk::glib;
use std::collections::HashSet;

use super::channel_list::{
    Activated, ChannelList, Folded, Item, MenuHook, Mode, Row, RowIcon, TopKind,
};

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

pub struct ChannelSidebar {
    pub widget: adw::ToolbarView,
    inner: Rc<Inner>,
}

/// Everything the list redraws from, shared with the callbacks that redraw it
/// (a fold, the filter, a coalesced refresh).
struct Inner {
    list: ChannelList,
    title: gtk::Label,
    server: gtk::Label,
    switcher: Switcher,
    filter: gtk::ToggleButton,
    mode: Cell<Mode>,
    folded: Folded,
    phone: Cell<bool>,
    inbox_count: Cell<i64>,
    search_popover: gtk::Popover,
    search_entry: gtk::SearchEntry,
    row_actions: Rc<dyn Fn(String, RowAction)>,
    /// Set by the first refresh; the list redraws itself from these.
    source: RefCell<Option<(SharedState, Avatars)>>,
    /// A redraw is already queued: bursts of websocket events coalesce into
    /// one, drawn before the next frame (shoptalk #16).
    queued: Cell<bool>,
    signature: Cell<Option<u64>>,
    /// Something changed while the list was off screen; it redraws when it
    /// is shown again, before that frame (shoptalk #16: typing in a
    /// conversation on a phone must not redraw a list nobody can see).
    stale: Cell<bool>,
}

impl ChannelSidebar {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        on_select: impl Fn(String) + 'static,
        on_select_team: impl Fn(String) + 'static,
        on_search: impl Fn(String) + 'static,
        on_inbox: impl Fn(&'static str) + 'static,
        on_agents: impl Fn() + 'static,
        on_status: impl Fn(String) + 'static,
        on_row_action: impl Fn(String, RowAction) + 'static,
        dock: &gtk::Widget,
        avatars: &Avatars,
    ) -> Self {
        let row_actions: Rc<dyn Fn(String, RowAction)> = Rc::new(on_row_action);
        let on_select = Rc::new(on_select);
        let on_inbox = Rc::new(on_inbox);
        let on_agents = Rc::new(on_agents);
        let switcher = Switcher::new(on_select_team, on_status);

        // The weak self the list's callbacks reach the rest through.
        let weak: Rc<RefCell<std::rc::Weak<Inner>>> = Rc::default();

        let menu: MenuHook = Rc::new({
            let weak = weak.clone();
            move |widget, item, x, y| {
                if let Some(inner) = weak.borrow().upgrade() {
                    inner.open_menu(widget, item, x, y);
                }
            }
        });
        let list = ChannelList::new(
            avatars.clone(),
            {
                let weak = weak.clone();
                let on_select = on_select.clone();
                let on_inbox = on_inbox.clone();
                let on_agents = on_agents.clone();
                move |activated| {
                    let Some(inner) = weak.borrow().upgrade() else {
                        return;
                    };
                    match activated {
                        Activated::Channel(id) => on_select(id),
                        Activated::Fold(id) => {
                            inner.folded.toggle(&id);
                            inner.redraw_now();
                        }
                        Activated::Top(TopKind::Threads) => on_inbox("threads"),
                        Activated::Top(TopKind::Agents) => on_agents(),
                        Activated::Top(TopKind::Drafts) => {
                            let next = if inner.mode.get() == Mode::Drafts {
                                Mode::All
                            } else {
                                Mode::Drafts
                            };
                            inner.set_mode(next);
                        }
                    }
                }
            },
            menu,
        );
        super::framelog::watch_scroll("list", &list.scroller);

        // --- header: servers, the team name with the server under it, +.
        let title = gtk::Label::builder()
            .xalign(0.0)
            .wrap(true)
            .wrap_mode(gtk::pango::WrapMode::WordChar)
            .build();
        title.add_css_class("cl-team");
        let server = gtk::Label::builder()
            .xalign(0.0)
            .wrap(true)
            .wrap_mode(gtk::pango::WrapMode::WordChar)
            .build();
        server.add_css_class("cl-server");
        let names = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .hexpand(true)
            .build();
        names.append(&title);
        names.append(&server);
        let names_button = gtk::Button::builder()
            .child(&names)
            .tooltip_text("Teams and Account")
            .hexpand(true)
            .build();
        names_button.add_css_class("flat");
        names_button.add_css_class("cl-team-button");
        let servers_button = gtk::Button::builder()
            .icon_name("mm-servers-symbolic")
            .tooltip_text("Servers and Account")
            .valign(gtk::Align::Center)
            .build();
        servers_button.add_css_class("flat");
        servers_button.add_css_class("cl-servers");
        for button in [&names_button, &servers_button] {
            button.connect_clicked({
                let menu = switcher.button.downgrade();
                move |_| {
                    if let Some(menu) = menu.upgrade() {
                        menu.popup();
                    }
                }
            });
        }
        let new_menu = gtk::gio::Menu::new();
        new_menu.append(Some("Browse Channels…"), Some("win.browse-channels"));
        new_menu.append(Some("Create a Channel…"), Some("win.new-channel"));
        new_menu.append(Some("Open a Direct Message…"), Some("win.quick-switch"));
        new_menu.append(Some("New Category…"), Some("win.new-category"));
        let new_button = gtk::MenuButton::builder()
            .icon_name("mm-plus-symbolic")
            .tooltip_text("New")
            .menu_model(&new_menu)
            .valign(gtk::Align::Center)
            .build();
        new_button.add_css_class("cl-add");
        let header = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(6)
            .build();
        header.add_css_class("cl-headerbar");
        header.append(&servers_button);
        header.append(&names_button);
        header.append(&new_button);

        // --- filter and Find channels.
        let filter = gtk::ToggleButton::builder()
            .icon_name("mm-filter-symbolic")
            .tooltip_text("Show unread channels only")
            .valign(gtk::Align::Center)
            .build();
        filter.add_css_class("cl-filter");
        let find_content = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(10)
            .build();
        find_content.append(&gtk::Image::from_icon_name("mm-search-symbolic"));
        find_content.append(&gtk::Label::new(Some("Find channels...")));
        let find = gtk::Button::builder()
            .child(&find_content)
            .hexpand(true)
            .action_name("win.quick-switch")
            .build();
        find.add_css_class("cl-find");
        let subheader = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(8)
            .build();
        subheader.add_css_class("cl-subheader");
        subheader.append(&filter);
        subheader.append(&find);

        // --- the tabs: Home, Search, Mentions, Saved, you.
        let tab = |icon: &str, tip: &str| {
            let b = gtk::Button::builder()
                .icon_name(icon)
                .tooltip_text(tip)
                .hexpand(true)
                .build();
            b.add_css_class("flat");
            b.add_css_class("cl-tab");
            b
        };
        let home = tab("mm-home-symbolic", "Home");
        home.add_css_class("cl-tab-on");
        let search_tab = tab("mm-search-symbolic", "Search");
        let mentions = tab("mm-at-symbolic", "Recent Mentions");
        let saved = tab("mm-bookmark-symbolic", "Saved Messages");
        mentions.connect_clicked({
            let on_inbox = on_inbox.clone();
            move |_| on_inbox("mentions")
        });
        saved.connect_clicked({
            let on_inbox = on_inbox.clone();
            move |_| on_inbox("saved")
        });
        home.connect_clicked({
            let scroller = list.scroller.downgrade();
            move |_| {
                if let Some(s) = scroller.upgrade() {
                    s.vadjustment().set_value(0.0);
                }
            }
        });
        let search_entry = gtk::SearchEntry::builder()
            .placeholder_text("Search messages")
            .width_request(260)
            .build();
        let on_search = Rc::new(on_search);
        search_entry.connect_activate({
            let on_search = on_search.clone();
            move |entry| {
                if let Some(terms) = submitted_search_terms(entry.text().as_str()) {
                    if let Some(p) = entry
                        .ancestor(gtk::Popover::static_type())
                        .and_downcast::<gtk::Popover>()
                    {
                        p.popdown();
                    }
                    on_search(terms);
                }
            }
        });
        let search_popover = gtk::Popover::builder()
            .child(&search_entry)
            .position(gtk::PositionType::Top)
            .build();
        search_popover.set_parent(&search_tab);
        search_tab.connect_destroy({
            let p = search_popover.clone();
            move |_| p.unparent()
        });
        search_tab.connect_clicked({
            let p = search_popover.clone();
            let e = search_entry.clone();
            move |_| {
                p.popup();
                e.grab_focus();
            }
        });
        switcher.button.add_css_class("cl-tab");
        switcher.button.set_hexpand(true);
        switcher.button.set_direction(gtk::ArrowType::Up);
        let tabs = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .valign(gtk::Align::End)
            .build();
        tabs.add_css_class("cl-tabs");
        for b in [&home, &search_tab, &mentions, &saved] {
            tabs.append(b);
        }
        tabs.append(&switcher.button);

        list.view.add_css_class("cl-under-tabs");
        let content = gtk::Overlay::builder().child(&list.scroller).build();
        // The list fades to black above the tab bar (the approved #14
        // mockup), so no row shows around the floating bar. Touches pass
        // through it to the rows.
        let fade = gtk::Box::builder()
            .valign(gtk::Align::End)
            .height_request(110)
            .can_target(false)
            .build();
        fade.add_css_class("cl-fade");
        content.add_overlay(&fade);
        content.add_overlay(&tabs);

        let widget = adw::ToolbarView::builder()
            .bottom_bar_style(adw::ToolbarStyle::RaisedBorder)
            .reveal_bottom_bars(false)
            .build();
        widget.add_css_class("channel-list-page");
        widget.add_css_class("cl-page");
        widget.add_top_bar(&header);
        widget.add_top_bar(&subheader);
        widget.set_content(Some(&content));
        widget.add_bottom_bar(dock);

        let inner = Rc::new(Inner {
            list,
            title,
            server,
            switcher,
            filter: filter.clone(),
            mode: Cell::new(Mode::All),
            folded: Folded::load(),
            phone: Cell::new(false),
            inbox_count: Cell::new(0),
            search_popover,
            search_entry,
            row_actions,
            source: RefCell::new(None),
            queued: Cell::new(false),
            signature: Cell::new(None),
            stale: Cell::new(false),
        });
        inner.list.view.connect_map({
            let weak = Rc::downgrade(&inner);
            move |_| {
                if let Some(inner) = weak.upgrade() {
                    if inner.stale.replace(false) {
                        inner.redraw();
                    }
                }
            }
        });
        *weak.borrow_mut() = Rc::downgrade(&inner);
        filter.connect_toggled({
            let weak = Rc::downgrade(&inner);
            move |f| {
                if let Some(inner) = weak.upgrade() {
                    let mode = if f.is_active() {
                        Mode::Unreads
                    } else {
                        Mode::All
                    };
                    if inner.mode.get() != mode {
                        inner.set_mode(mode);
                    }
                }
            }
        });

        ChannelSidebar { widget, inner }
    }

    /// Opens message search and puts the cursor in it.
    pub fn focus_search(&self) {
        self.inner.search_popover.popup();
        self.inner.search_entry.grab_focus();
    }

    /// The highlighted row is the open conversation; on a phone the list is a
    /// page of its own and nothing is highlighted (as in the Mattermost app).
    pub fn navigation_state_changed(&self, collapsed: bool, _showing_content: bool) {
        if self.inner.phone.get() != collapsed {
            self.set_phone(collapsed);
        }
    }

    /// No overlay scrollbar on a phone: GTK fades it in over a second on every
    /// change of the list's position (see `chat::list_scrollbar_policy`).
    pub fn set_phone(&self, phone: bool) {
        self.inner.phone.set(phone);
        self.inner.list.view.set_can_focus(!phone);
        self.inner.list.scroller.set_vscrollbar_policy(if phone {
            gtk::PolicyType::External
        } else {
            gtk::PolicyType::Automatic
        });
        self.inner.signature.set(None);
        self.inner.queue();
    }

    /// The Threads row is the inbox's way in now; kept for the callers.
    pub fn set_inbox_button_visible(&self, _visible: bool) {}

    /// Opens the threads inbox, as a tap on the Threads row does (demo mode).
    pub fn activate_inbox_button(&self) {
        let threads = self
            .inner
            .list
            .view
            .model()
            .map(|m| m.n_items())
            .unwrap_or(0);
        if threads > 0 {
            self.inner
                .list
                .view
                .emit_by_name::<()>("activate", &[&0u32]);
        }
    }

    pub fn set_inbox_count(&self, count: i64) {
        if self.inner.inbox_count.replace(count) != count {
            self.inner.signature.set(None);
            self.inner.queue();
        }
    }

    /// Asks for the list to be redrawn from `state`. Calls in a burst become
    /// one redraw, done before the next frame.
    pub fn refresh(&self, state: &SharedState, avatars: &Avatars) {
        *self.inner.source.borrow_mut() = Some((state.clone(), avatars.clone()));
        self.inner.queue();
    }
}

impl Inner {
    fn queue(self: &Rc<Self>) {
        if self.queued.replace(true) {
            return;
        }
        let weak = Rc::downgrade(self);
        // HIGH_IDLE runs before GTK's redraw, so the change is in this frame.
        glib::idle_add_local_full(glib::Priority::HIGH_IDLE, move || {
            if let Some(inner) = weak.upgrade() {
                inner.queued.set(false);
                inner.redraw();
            }
            glib::ControlFlow::Break
        });
    }

    fn redraw_now(self: &Rc<Self>) {
        self.signature.set(None);
        self.redraw();
    }

    fn set_mode(self: &Rc<Self>, mode: Mode) {
        self.mode.set(mode);
        if self.filter.is_active() != (mode == Mode::Unreads) {
            self.filter.set_active(mode == Mode::Unreads);
        }
        self.redraw_now();
    }

    fn redraw(self: &Rc<Self>) {
        let Some((state, avatars)) = self.source.borrow().clone() else {
            return;
        };
        // Off screen (a phone showing a conversation): catch up when shown.
        // The first draw happens regardless, so the list is ready.
        if !self.list.view.is_mapped() && self.list.len() > 0 {
            self.stale.set(true);
            return;
        }
        let st = state.borrow();
        let groups = st.sidebar_groups();
        let signature = {
            let mut hash = DefaultHasher::new();
            sidebar_signature(&st, &groups).hash(&mut hash);
            (
                self.mode.get() as u8,
                self.phone.get(),
                self.inbox_count.get(),
            )
                .hash(&mut hash);
            st.drafts.len().hash(&mut hash);
            st.bots.len().hash(&mut hash);
            st.unread_threads().hash(&mut hash);
            hash.finish()
        };
        if self.signature.replace(Some(signature)) == Some(signature) {
            return;
        }
        let team_name = st
            .current_team
            .as_ref()
            .and_then(|id| st.teams.iter().find(|t| &t.id == id))
            .map(|t| t.display_name.clone())
            .unwrap_or_else(|| crate::APP_NAME.to_string());
        self.title.set_text(&team_name);
        // The server's own name (its Site Name), as the Mattermost app shows
        // "GROUNDCONTROL" under the team; the address only when it has none.
        let host = st
            .client
            .site_url()
            .split("://")
            .nth(1)
            .unwrap_or_default()
            .split(['/', ':'])
            .next()
            .unwrap_or_default()
            .to_string();
        let server_name = st
            .config
            .get("SiteName")
            .map(str::trim)
            // Mattermost's default name says nothing about which server.
            .filter(|n| !n.is_empty() && !n.eq_ignore_ascii_case("Mattermost"))
            .map(str::to_string)
            .unwrap_or(host)
            .to_uppercase();
        self.server.set_text(&server_name);
        let items = build_items(
            &st,
            &groups,
            self.mode.get(),
            &self.folded,
            // The open channel stays tinted on a phone too, as in the
            // approved #14 mockup: back on the list, you see where you were.
            true,
        );
        drop(st);
        self.switcher.refresh(&state, &avatars);
        self.list.set_items(items);
        super::framelog::mark(&format!("list-refresh:{}", self.list.len()));
    }

    fn open_menu(&self, widget: &gtk::Widget, item: &Item, x: f64, y: f64) {
        let Some((state, _)) = self.source.borrow().clone() else {
            return;
        };
        let st = state.borrow();
        let entries: Vec<(String, RowAction, String)> = match item {
            Item::Channel(row) => row_menu_entries(&row.id, &st)
                .into_iter()
                .map(|(label, action)| (label, action, row.id.clone()))
                .collect(),
            Item::Header {
                id, custom: true, ..
            } => vec![
                ("Rename…".to_string(), RowAction::RenameCategory, id.clone()),
                ("Delete".to_string(), RowAction::DeleteCategory, id.clone()),
            ],
            _ => return,
        };
        drop(st);
        let menu = gtk::gio::Menu::new();
        let group = gtk::gio::SimpleActionGroup::new();
        for (i, (label, action, target)) in entries.into_iter().enumerate() {
            let name = format!("a{i}");
            let act = gtk::gio::SimpleAction::new(&name, None);
            act.connect_activate({
                let on = self.row_actions.clone();
                move |_, _| on(target.clone(), action.clone())
            });
            group.add_action(&act);
            menu.append(Some(&label), Some(&format!("clrow.{name}")));
        }
        widget.insert_action_group("clrow", Some(&group));
        let popover = gtk::PopoverMenu::from_model(Some(&menu));
        popover.set_parent(widget);
        popover.set_has_arrow(false);
        popover.set_pointing_to(Some(&gtk::gdk::Rectangle::new(x as i32, y as i32, 1, 1)));
        // A recycled row must not keep a popover for a channel it no longer
        // shows: each menu is its own and goes when it closes.
        popover.connect_closed(|p| {
            let p = p.clone();
            glib::idle_add_local_once(move || p.unparent());
        });
        popover.popup();
    }
}

/// The run of rows for the list (see the module comment of `channel_list`).
fn build_items(
    st: &crate::state::AppState,
    groups: &[(mattermost_api::models::SidebarCategory, Vec<Channel>)],
    mode: Mode,
    folded: &Folded,
    highlight_current: bool,
) -> Vec<Item> {
    let mut items = Vec::new();
    let team = st.current_team.clone().unwrap_or_default();
    if st.crt_enabled {
        items.push(Item::Top {
            kind: TopKind::Threads,
            count: 0,
            dot: st.unread_threads() > 0,
            active: false,
        });
    }
    let drafts = st
        .drafts
        .keys()
        .filter(|id| {
            st.channels
                .get(*id)
                .is_some_and(|c| c.team_id.is_empty() || c.team_id == team)
        })
        .count() as i64;
    if drafts > 0 || mode == Mode::Drafts {
        items.push(Item::Top {
            kind: TopKind::Drafts,
            count: drafts,
            dot: false,
            active: mode == Mode::Drafts,
        });
    }
    if !st.bots.is_empty() {
        items.push(Item::Top {
            kind: TopKind::Agents,
            count: 0,
            dot: false,
            active: false,
        });
    }

    let current = if highlight_current {
        st.current_channel.clone()
    } else {
        None
    };
    let row = |channel: &Channel, section: &str| -> Row {
        let unread = st.unread(&channel.id);
        let title = st.channel_title(channel);
        let icon = match channel.dm_teammate_id(&st.me.id) {
            Some(user_id) => RowIcon::Person {
                user_id: user_id.to_string(),
                name: title.clone(),
                presence: presence_class(st.presence(user_id)),
            },
            None if st.drafts.contains_key(&channel.id) => RowIcon::Draft,
            None => match channel.r#type {
                ChannelType::Private => RowIcon::Private,
                ChannelType::Group => RowIcon::Group,
                _ => RowIcon::Open,
            },
        };
        Row {
            id: channel.id.clone(),
            section: section.to_string(),
            title,
            icon,
            bold: !unread.muted && (unread.is_unread() || unread.mentions > 0),
            mentions: unread.mentions,
            urgent: unread.urgent,
            muted: unread.muted,
            selected: current.as_deref() == Some(channel.id.as_str()),
            call: st.active_calls.contains_key(&channel.id),
        }
    };
    let unread_of = |c: &Channel| {
        let u = st.unread(&c.id);
        super::channel_list::is_unread(u.mentions, u.is_unread(), u.muted)
    };

    match mode {
        Mode::Unreads | Mode::Drafts => {
            // One flat list, newest message first.
            let mut seen = HashSet::new();
            let mut picked: Vec<&Channel> = groups
                .iter()
                .flat_map(|(_, cs)| cs.iter())
                .filter(|c| seen.insert(c.id.clone()))
                .filter(|c| {
                    if mode == Mode::Unreads {
                        unread_of(c)
                    } else {
                        st.drafts.contains_key(&c.id)
                    }
                })
                .collect();
            picked.sort_by_key(|c| std::cmp::Reverse(c.last_post_at.max(c.create_at)));
            items.push(Item::Group {
                title: if mode == Mode::Unreads {
                    "Unreads"
                } else {
                    "Drafts"
                }
                .to_string(),
            });
            for c in picked {
                items.push(Item::Channel(row(c, "flat")));
            }
        }
        Mode::All => {
            for (category, channels) in groups {
                let collapsed = folded.contains(&category.id);
                items.push(Item::Header {
                    id: category.id.clone(),
                    name: category.display_name.clone(),
                    collapsed,
                    custom: category.r#type == CategoryType::Custom,
                });
                let dms = category.r#type == CategoryType::DirectMessages;
                for (i, c) in channels.iter().enumerate() {
                    let unread = unread_of(c);
                    // A folded category keeps its unread channels in view;
                    // read direct messages stop after the first twenty.
                    if (collapsed && !unread)
                        || (dms && i >= super::channel_list::DM_LIMIT && !unread)
                    {
                        continue;
                    }
                    items.push(Item::Channel(row(c, &category.id)));
                }
            }
        }
    }
    items
}

fn presence_class(p: Presence) -> &'static str {
    match p {
        Presence::Online => "presence-online",
        Presence::Away => "presence-away",
        Presence::Dnd => "presence-dnd",
        _ => "presence-offline",
    }
}

/// The entries of a channel row's menu: read state, mute, and moving it to
/// another category.
fn row_menu_entries(channel_id: &str, state: &crate::state::AppState) -> Vec<(String, RowAction)> {
    let muted = state
        .memberships
        .get(channel_id)
        .is_some_and(|m| m.is_muted());
    let mut entries = Vec::new();
    if state.unread(channel_id).is_unread() {
        entries.push(("Mark as Read".to_string(), RowAction::MarkRead));
    } else {
        entries.push(("Mark as Unread".to_string(), RowAction::MarkUnread));
    }
    entries.push((
        if muted { "Unmute" } else { "Mute" }.to_string(),
        RowAction::SetMuted(!muted),
    ));
    let current = state
        .categories
        .categories
        .iter()
        .find(|c| c.channel_ids.iter().any(|id| id == channel_id))
        .map(|c| c.id.clone())
        .unwrap_or_default();
    for category in &state.categories.categories {
        if category.id != current {
            entries.push((
                format!("Move to {}", category.display_name),
                RowAction::MoveTo(category.id.clone()),
            ));
        }
    }
    entries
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

/// Back on the channel list of a phone, a panel laid over the conversation
/// (the inbox, or a thread: shoptalk #18) is closed, so the next channel
/// opened shows that channel and not the panel left behind.
pub(crate) fn should_close_inbox_on_return(
    collapsed: bool,
    showing_content: bool,
    panel_open: bool,
) -> bool {
    collapsed && !showing_content && panel_open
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

/// A channel's square: a color of its own (from its id, so it never
/// changes) with "#", or a lock on gray for a private one.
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
    // The glyph expands to center itself; that must not make the tile take
    // a share of the row's spare width.
    tile.set_hexpand(false);
    tile
}

/// The tile colors of the approved sheet, in its order.
const TILE_COLOURS: [&str; 6] = ["tile-0", "tile-1", "tile-2", "tile-3", "tile-4", "tile-5"];

fn tile_colour(channel_id: &str) -> usize {
    channel_id
        .bytes()
        .fold(0u32, |h, b| h.wrapping_mul(31).wrapping_add(u32::from(b))) as usize
        % TILE_COLOURS.len()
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
        // The "you" tab's face (shoptalk #14).
        let avatar = adw::Avatar::builder().size(30).build();
        let avatar_dot = presence_dot(avatar.size());
        let header_dot = super::profile::header_presence_badge_size(avatar.size());
        avatar_dot.set_size_request(header_dot, header_dot);
        let avatar_stack = gtk::Overlay::builder().child(&avatar).build();
        avatar_stack.add_overlay(&avatar_dot);
        // Keep the overlay the avatar's size, not stretched by the tab bar:
        // the dot is End/End of the overlay, so it must hug the 30px face.
        avatar_stack.set_halign(gtk::Align::Center);
        avatar_stack.set_valign(gtk::Align::Center);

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
        account_stack.set_halign(gtk::Align::Center);
        account_stack.set_valign(gtk::Align::Center);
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
        // What the old main menu held (shoptalk #14: the list's bottom bar is
        // the tabs now, and "you" is where the app's settings live, as in the
        // Mattermost app).
        let app_items = gtk::gio::Menu::new();
        app_items.append(Some("Scheduled Messages"), Some("win.scheduled-posts"));
        app_items.append(Some("Preferences"), Some("win.preferences"));
        app_items.append(Some("Keyboard Shortcuts"), Some("win.show-help-overlay"));
        app_items.append(
            Some(concat!("About ", env!("NURA_APP_NAME"))),
            Some("app.about"),
        );
        app_items.append(Some("Quit"), Some("app.quit"));
        menu.append_section(None, &app_items);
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
                .wrap(true)
                .wrap_mode(gtk::pango::WrapMode::WordChar)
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

    // ── shoptalk #14: what the Mattermost-style list shows ──────────────

    use crate::state::AppState;
    use serde_json::json;

    /// A team with Favorites, a custom category, Channels and DMs; `spec` is
    /// (id, category, type, unread messages, mentions, muted, last_post_at).
    fn list_state(spec: &[(&str, &str, &str, i64, i64, bool, i64)]) -> AppState {
        let me: mattermost_api::models::User =
            serde_json::from_value(json!({"id": "me", "username": "me"})).unwrap();
        let mut st = AppState::new(
            Client::new("https://chat.example.com").expect("static url"),
            me,
            ClientConfig::default(),
            false,
        );
        st.current_team = Some("team".into());
        let mut cats: Vec<(String, String, Vec<String>)> = Vec::new();
        for (id, cat, kind, unread, mentions, muted, last) in spec {
            let name = if *kind == "D" {
                format!("me__{id}")
            } else {
                id.to_string()
            };
            let channel: Channel = serde_json::from_value(json!({
                "id": id, "team_id": if *kind == "D" { "" } else { "team" }, "type": kind,
                "display_name": id, "name": name, "total_msg_count": 10,
                "last_post_at": last, "create_at": 1
            }))
            .unwrap();
            let member: ChannelMember = serde_json::from_value(json!({
                "channel_id": id, "user_id": "me", "msg_count": 10 - unread,
                "mention_count": mentions,
                "notify_props": if *muted { json!({"mark_unread": "mention"}) } else { json!({}) }
            }))
            .unwrap();
            st.channels.insert(id.to_string(), channel);
            st.memberships.insert(id.to_string(), member);
            match cats.iter_mut().find(|c| c.0 == *cat) {
                Some(c) => c.2.push(id.to_string()),
                None => cats.push((cat.to_string(), cat.to_string(), vec![id.to_string()])),
            }
        }
        st.categories = serde_json::from_value(json!({
            "categories": cats.iter().map(|(id, _, chans)| json!({
                "id": id, "team_id": "team", "display_name": id,
                "type": match id.as_str() { "dms" => "direct_messages", "fav" => "favorites",
                                            "channels" => "channels", _ => "custom" },
                "sorting": if id == "dms" { "recent" } else { "alpha" },
                "channel_ids": chans
            })).collect::<Vec<_>>(),
            "order": cats.iter().map(|c| c.0.clone()).collect::<Vec<_>>()
        }))
        .unwrap();
        st
    }

    fn names(items: &[Item]) -> Vec<String> {
        items
            .iter()
            .map(|i| match i {
                Item::Top { kind, .. } => format!("[{kind:?}]"),
                Item::Group { title } => format!("<{title}>"),
                Item::Header {
                    name, collapsed, ..
                } => {
                    format!("{}{name}", if *collapsed { "+" } else { "-" })
                }
                Item::Channel(r) => r.id.clone(),
            })
            .collect()
    }

    fn items(st: &AppState, mode: Mode, folded: &[&str]) -> Vec<String> {
        let groups = st.sidebar_groups();
        names(&build_items(
            st,
            &groups,
            mode,
            &Folded::in_memory(folded),
            true,
        ))
    }

    const SPEC: &[(&str, &str, &str, i64, i64, bool, i64)] = &[
        ("dev", "fav", "O", 2, 1, false, 50),
        ("plan", "fav", "P", 0, 0, false, 40),
        ("site", "crew", "O", 1, 0, false, 30),
        ("general", "channels", "O", 0, 0, false, 60),
        ("random", "channels", "O", 3, 0, true, 70),
        ("loud", "channels", "O", 0, 2, true, 20),
    ];

    #[test]
    fn categories_list_their_channels_in_order() {
        let st = list_state(SPEC);
        assert_eq!(
            items(&st, Mode::All, &[]),
            [
                "-fav",
                "dev",
                "plan",
                "-crew",
                "site",
                "-channels",
                "general",
                "loud",
                "random"
            ]
        );
    }

    #[test]
    fn a_folded_category_keeps_its_unread_channels() {
        let st = list_state(SPEC);
        // general is read and random is muted: only the muted channel with a
        // mention stays, as in mattermost-mobile's flattenCategories.
        assert_eq!(
            items(&st, Mode::All, &["channels", "fav"]),
            ["+fav", "dev", "-crew", "site", "+channels", "loud"]
        );
    }

    #[test]
    fn the_unreads_filter_is_one_flat_list_newest_first() {
        let st = list_state(SPEC);
        assert_eq!(
            items(&st, Mode::Unreads, &[]),
            ["<Unreads>", "dev", "site", "loud"]
        );
    }

    #[test]
    fn read_direct_messages_stop_at_twenty_but_unread_ones_show() {
        let mut spec: Vec<(String, i64, i64)> =
            (0..25).map(|n| (format!("u{n:02}"), 0, 100 - n)).collect();
        spec[24].1 = 1; // the oldest one is unread
        let owned: Vec<(&str, &str, &str, i64, i64, bool, i64)> = spec
            .iter()
            .map(|(id, unread, last)| (id.as_str(), "dms", "D", *unread, 0, false, *last))
            .collect();
        let st = list_state(&owned);
        let shown = items(&st, Mode::All, &[]);
        assert_eq!(shown.len(), 1 + 20 + 1, "{shown:?}");
        assert!(shown.contains(&"u24".to_string()));
        assert!(!shown.contains(&"u23".to_string()));
    }

    #[test]
    fn drafts_and_agents_rows_show_only_when_there_is_something() {
        let mut st = list_state(SPEC);
        assert!(!items(&st, Mode::All, &[])
            .iter()
            .any(|n| n.starts_with('[')));
        st.drafts.insert("general".into(), "half a thought".into());
        st.bots = vec![serde_json::from_value(json!({"id": "bot", "username": "ai"})).unwrap()];
        let shown = items(&st, Mode::All, &[]);
        assert_eq!(&shown[..2], ["[Drafts]", "[Agents]"]);
        assert_eq!(
            items(&st, Mode::Drafts, &[]),
            ["[Drafts]", "[Agents]", "<Drafts>", "general"]
        );
    }

    #[test]
    fn threads_row_needs_collapsed_reply_threads() {
        let mut st = list_state(SPEC);
        st.crt_enabled = true;
        assert_eq!(items(&st, Mode::All, &[])[0], "[Threads]");
    }
}
