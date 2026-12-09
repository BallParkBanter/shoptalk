//! The channel list in the Mattermost app's layout (shoptalk #14), built for
//! speed (shoptalk #16).
//!
//! One `GtkListView`: rows are recycled as they scroll, and every row is the
//! same light widget (an icon or a 24 px face, a name, a count) whose parts are
//! shown or hidden when it is bound. The list is a flat run of [`Item`]s; a
//! refresh works out the new run and replaces only the items that changed, so
//! a badge going up rebinds one row, not the list.
//!
//! What goes in the run, and in what order, follows mattermost-mobile
//! (`categories_list/categories/helpers/flatten_categories.ts` and
//! `utils/categories.ts`, read 2026-12-08): the Threads, Drafts and Agents rows,
//! then each category's heading and channels; a folded category still shows
//! its unread channels; the filter button shows only unread channels, newest
//! first, under one "Unreads" heading.

use std::cell::RefCell;
use std::collections::HashSet;
use std::rc::Rc;

use adw::prelude::*;
use gtk::glib;

/// One row of the list.
#[derive(Clone, Debug, PartialEq)]
pub enum Item {
    /// Threads, Drafts or Agents, above the categories.
    Top {
        kind: TopKind,
        count: i64,
        dot: bool,
        active: bool,
    },
    /// A heading that is not a category ("Unreads", "Drafts").
    Group {
        title: String,
    },
    /// A category heading: tap to fold or unfold.
    Header {
        id: String,
        name: String,
        collapsed: bool,
        custom: bool,
    },
    Channel(Row),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TopKind {
    Threads,
    Drafts,
    Agents,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    pub id: String,
    /// Which section it sits in, so the same channel under "Unreads" and under
    /// its category are two rows.
    pub section: String,
    pub title: String,
    pub icon: RowIcon,
    pub bold: bool,
    pub mentions: i64,
    pub urgent: bool,
    pub muted: bool,
    pub selected: bool,
    pub call: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub enum RowIcon {
    Open,
    Private,
    Draft,
    Group,
    /// A direct message: the person's face and their status.
    Person {
        user_id: String,
        name: String,
        presence: &'static str,
    },
}

impl Item {
    fn key(&self) -> String {
        match self {
            Item::Top { kind, .. } => format!("top:{kind:?}"),
            Item::Group { title } => format!("group:{title}"),
            Item::Header { id, .. } => format!("h:{id}"),
            Item::Channel(row) => format!("c:{}:{}", row.section, row.id),
        }
    }
}

/// What a tap on a row asks for.
pub enum Activated {
    Channel(String),
    Fold(String),
    Top(TopKind),
}

/// The pieces of one row, kept on the row so binding does not search for them.
#[derive(Clone)]
struct Parts {
    root: gtk::Box,
    chevron: gtk::Image,
    icon: gtk::Image,
    face: adw::Avatar,
    face_box: gtk::Overlay,
    face_dot: gtk::Box,
    name: gtk::Label,
    pencil: gtk::Image,
    count: gtk::Label,
    badge: gtk::Label,
    dot: gtk::Box,
    call: gtk::Image,
}

pub struct ChannelList {
    pub view: gtk::ListView,
    pub scroller: gtk::ScrolledWindow,
    store: gtk::gio::ListStore,
    items: RefCell<Vec<Item>>,
}

/// Builds a row's menu for whatever item it is bound to (right click, long
/// press): the widget to point at, the item, and where.
pub type MenuHook = Rc<dyn Fn(&gtk::Widget, &Item, f64, f64)>;

impl ChannelList {
    pub fn new(
        avatars: crate::avatars::Avatars,
        on_activate: impl Fn(Activated) + 'static,
        menu: MenuHook,
    ) -> Self {
        let store = gtk::gio::ListStore::new::<glib::BoxedAnyObject>();
        let factory = gtk::SignalListItemFactory::new();

        factory.connect_setup(move |_, object| {
            let Some(list_item) = object.downcast_ref::<gtk::ListItem>() else {
                return;
            };
            let parts = build_parts();
            attach_menu(&parts.root, menu.clone());
            list_item.set_child(Some(&parts.root));
            unsafe { parts.root.set_data("parts", parts.clone()) };
        });
        factory.connect_bind(move |_, object| {
            let Some(list_item) = object.downcast_ref::<gtk::ListItem>() else {
                return;
            };
            let (Some(root), Some(item)) = (
                list_item.child(),
                list_item.item().and_downcast::<glib::BoxedAnyObject>(),
            ) else {
                return;
            };
            let Some(parts) = (unsafe { root.data::<Parts>("parts") }) else {
                return;
            };
            let parts = unsafe { parts.as_ref() };
            let item = item.borrow::<Item>();
            bind(parts, &item, &avatars);
            unsafe { root.set_data("bound", item.clone()) };
            // Headings and the Unreads label are not things to land on with
            // the keyboard the way channels are.
            list_item.set_activatable(!matches!(*item, Item::Group { .. }));
        });

        let view = gtk::ListView::builder()
            .model(&gtk::NoSelection::new(Some(store.clone())))
            .factory(&factory)
            .single_click_activate(true)
            .build();
        view.add_css_class("cl-list");
        view.add_css_class("navigation-sidebar");
        view.connect_activate({
            let store = store.clone();
            move |_, position| {
                let Some(item) = store.item(position).and_downcast::<glib::BoxedAnyObject>() else {
                    return;
                };
                let action = match &*item.borrow::<Item>() {
                    Item::Channel(row) => Activated::Channel(row.id.clone()),
                    Item::Header { id, .. } => {
                        super::framelog::mark("category-fold");
                        Activated::Fold(id.clone())
                    }
                    Item::Top { kind, .. } => Activated::Top(*kind),
                    Item::Group { .. } => return,
                };
                on_activate(action);
            }
        });

        let scroller = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vexpand(true)
            .child(&view)
            .build();

        ChannelList {
            view,
            scroller,
            store,
            items: RefCell::new(Vec::new()),
        }
    }

    /// Puts `new` on screen, touching only the rows that changed.
    pub fn set_items(&self, new: Vec<Item>) {
        let mut old = self.items.borrow_mut();
        let same_shape =
            old.len() == new.len() && old.iter().zip(&new).all(|(a, b)| a.key() == b.key());
        if same_shape {
            // The common case: counts, bold, selection. Each changed row is
            // replaced where it stands and nothing else is rebound.
            for (i, (a, b)) in old.iter().zip(&new).enumerate() {
                if a != b {
                    self.store
                        .splice(i as u32, 1, &[glib::BoxedAnyObject::new(b.clone())]);
                }
            }
        } else {
            // Rows came or went (a fold, a filter, a new channel): replace the
            // span between the unchanged start and end.
            let prefix = old.iter().zip(&new).take_while(|(a, b)| a == b).count();
            let suffix = old[prefix..]
                .iter()
                .rev()
                .zip(new[prefix..].iter().rev())
                .take_while(|(a, b)| a == b)
                .count();
            let removed = old.len() - prefix - suffix;
            let added: Vec<glib::BoxedAnyObject> = new[prefix..new.len() - suffix]
                .iter()
                .cloned()
                .map(glib::BoxedAnyObject::new)
                .collect();
            self.store.splice(prefix as u32, removed as u32, &added);
        }
        *old = new;
    }

    pub fn len(&self) -> usize {
        self.items.borrow().len()
    }
}

fn build_parts() -> Parts {
    let root = gtk::Box::builder()
        .orientation(gtk::Orientation::Horizontal)
        .spacing(12)
        .build();
    root.add_css_class("cl-row");

    let chevron = gtk::Image::builder().pixel_size(16).visible(false).build();
    chevron.add_css_class("cl-chevron");
    let icon = gtk::Image::builder().pixel_size(22).build();
    icon.add_css_class("cl-icon");

    let face = adw::Avatar::builder().size(24).build();
    let face_dot = gtk::Box::builder()
        .width_request(10)
        .height_request(10)
        .halign(gtk::Align::End)
        .valign(gtk::Align::End)
        .build();
    face_dot.add_css_class("presence-badge");
    let face_box = gtk::Overlay::builder().child(&face).visible(false).build();
    face_box.add_overlay(&face_dot);

    let name = gtk::Label::builder()
        .xalign(0.0)
        .hexpand(true)
        .ellipsize(gtk::pango::EllipsizeMode::End)
        .single_line_mode(true)
        .build();
    name.add_css_class("cl-name");

    let call = gtk::Image::builder()
        .icon_name("audio-headphones-symbolic")
        .pixel_size(14)
        .visible(false)
        .build();
    call.add_css_class("cl-call");
    let pencil = gtk::Image::builder()
        .icon_name("mm-pencil-symbolic")
        .pixel_size(14)
        .visible(false)
        .build();
    pencil.add_css_class("cl-count");
    let count = gtk::Label::builder().visible(false).build();
    count.add_css_class("cl-count");
    let badge = gtk::Label::builder()
        .visible(false)
        .valign(gtk::Align::Center)
        .build();
    badge.add_css_class("cl-badge");
    let dot = gtk::Box::builder()
        .valign(gtk::Align::Center)
        .visible(false)
        .build();
    dot.add_css_class("unread-dot");

    root.append(&chevron);
    root.append(&icon);
    root.append(&face_box);
    root.append(&name);
    root.append(&call);
    root.append(&pencil);
    root.append(&count);
    root.append(&badge);
    root.append(&dot);
    Parts {
        root,
        chevron,
        icon,
        face,
        face_box,
        face_dot,
        name,
        pencil,
        count,
        badge,
        dot,
        call,
    }
}

const ROW_CLASSES: &[&str] = &[
    "cl-top",
    "cl-group",
    "cl-header",
    "cl-channel",
    "cl-bold",
    "cl-muted",
    "cl-selected",
    "cl-active",
];

fn bind(p: &Parts, item: &Item, avatars: &crate::avatars::Avatars) {
    for class in ROW_CLASSES {
        p.root.remove_css_class(class);
    }
    p.chevron.set_visible(false);
    p.icon.set_visible(false);
    p.face_box.set_visible(false);
    p.pencil.set_visible(false);
    p.count.set_visible(false);
    p.badge.set_visible(false);
    p.dot.set_visible(false);
    p.call.set_visible(false);
    p.badge.remove_css_class("urgent");

    match item {
        Item::Top {
            kind,
            count,
            dot,
            active,
        } => {
            p.root.add_css_class("cl-top");
            if *active {
                p.root.add_css_class("cl-active");
            }
            let (icon, name) = match kind {
                TopKind::Threads => ("mm-threads-symbolic", "Threads"),
                TopKind::Drafts => ("mm-drafts-symbolic", "Drafts"),
                TopKind::Agents => ("mm-agents-symbolic", "Agents"),
            };
            p.icon.set_icon_name(Some(icon));
            p.icon.set_visible(true);
            p.name.set_text(name);
            match kind {
                // Drafts shows its count beside a pencil, as the app does.
                TopKind::Drafts if *count > 0 => {
                    p.pencil.set_visible(true);
                    p.count.set_text(&count.to_string());
                    p.count.set_visible(true);
                }
                TopKind::Threads if *count > 0 => {
                    p.root.add_css_class("cl-bold");
                    p.badge.set_text(&count.to_string());
                    p.badge.set_visible(true);
                }
                // Unread threads: the row goes bold, as in the app.
                TopKind::Threads if *dot => p.root.add_css_class("cl-bold"),
                _ => {}
            }
        }
        Item::Group { title } => {
            p.root.add_css_class("cl-group");
            p.name.set_text(&title.to_uppercase());
        }
        Item::Header {
            name, collapsed, ..
        } => {
            p.root.add_css_class("cl-header");
            p.chevron.set_icon_name(Some(if *collapsed {
                "mm-chevron-right-symbolic"
            } else {
                "mm-chevron-down-symbolic"
            }));
            p.chevron.set_visible(true);
            p.name.set_text(&name.to_uppercase());
        }
        Item::Channel(row) => {
            p.root.add_css_class("cl-channel");
            if row.bold {
                p.root.add_css_class("cl-bold");
            }
            if row.muted {
                p.root.add_css_class("cl-muted");
            }
            if row.selected {
                p.root.add_css_class("cl-selected");
            }
            match &row.icon {
                RowIcon::Person {
                    user_id,
                    name,
                    presence,
                } => {
                    avatars.apply(&p.face, user_id, name);
                    for class in [
                        "presence-online",
                        "presence-away",
                        "presence-dnd",
                        "presence-offline",
                    ] {
                        p.face_dot.remove_css_class(class);
                    }
                    p.face_dot.add_css_class(presence);
                    p.face_box.set_visible(true);
                }
                other => {
                    p.icon.set_icon_name(Some(match other {
                        RowIcon::Private => "mm-lock-symbolic",
                        RowIcon::Draft => "mm-pencil-symbolic",
                        RowIcon::Group => "system-users-symbolic",
                        _ => "mm-globe-symbolic",
                    }));
                    p.icon.set_visible(true);
                }
            }
            p.name.set_text(&row.title);
            p.call.set_visible(row.call);
            if row.mentions > 0 {
                p.badge.set_text(&row.mentions.to_string());
                if row.urgent {
                    p.badge.add_css_class("urgent");
                }
                p.badge.set_visible(true);
            }
        }
    }
}

/// Right click, or a long press on a touchscreen, opens the bound row's menu.
fn attach_menu(root: &gtk::Box, menu: MenuHook) {
    let open = move |widget: &gtk::Widget, x: f64, y: f64| {
        if let Some(item) = unsafe { widget.data::<Item>("bound") } {
            menu(widget, unsafe { item.as_ref() }, x, y);
        }
    };
    let open = Rc::new(open);
    let click = gtk::GestureClick::new();
    click.set_button(gtk::gdk::BUTTON_SECONDARY);
    click.connect_pressed({
        let open = open.clone();
        move |gesture, _, x, y| {
            if let Some(widget) = gesture.widget() {
                open(&widget, x, y);
            }
        }
    });
    root.add_controller(click);
    // A press that turns into the menu must not also open the channel: the
    // gesture claims the touch, which cancels the list's own click. Only a
    // resting finger opens it; a moving one scrolls the list (backroom #20).
    let weak_root = root.downgrade();
    super::press::LongPress::new()
        .delay_ms(500)
        .on_fire(move |x, y| {
            if let Some(widget) = weak_root.upgrade() {
                open(widget.upcast_ref(), x, y);
            }
        })
        .attach(root);
}

/// Folded categories, kept on this device only (the Mattermost app keeps them
/// in its local database, not on the server).
pub struct Folded {
    path: std::path::PathBuf,
    ids: RefCell<HashSet<String>>,
}

impl Folded {
    pub fn load() -> Self {
        let path = crate::writable_data_dir()
            .join(crate::APP_ID)
            .join("folded-categories");
        let ids = std::fs::read_to_string(&path)
            .map(|s| {
                s.lines()
                    .filter(|l| !l.is_empty())
                    .map(String::from)
                    .collect()
            })
            .unwrap_or_default();
        Folded {
            path,
            ids: RefCell::new(ids),
        }
    }

    /// Folded categories that live only in memory (tests).
    #[cfg(test)]
    pub fn in_memory(ids: &[&str]) -> Self {
        Folded {
            path: std::path::PathBuf::from("/nonexistent/folded"),
            ids: RefCell::new(ids.iter().map(|s| s.to_string()).collect()),
        }
    }

    pub fn contains(&self, id: &str) -> bool {
        self.ids.borrow().contains(id)
    }

    pub fn toggle(&self, id: &str) {
        {
            let mut ids = self.ids.borrow_mut();
            if !ids.remove(id) {
                ids.insert(id.to_string());
            }
        }
        // Written off the main thread: a fold must not wait for the disk.
        let path = self.path.clone();
        let text: String = self
            .ids
            .borrow()
            .iter()
            .map(|id| format!("{id}\n"))
            .collect();
        std::thread::spawn(move || {
            if let Some(dir) = path.parent() {
                let _ = std::fs::create_dir_all(dir);
            }
            let _ = std::fs::write(&path, text);
        });
    }
}

/// Which rows the list shows (the filter button, the Drafts row).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    All,
    Unreads,
    Drafts,
}

/// How many direct messages a category shows when they are read
/// (Mattermost's `CHANNEL_SIDEBAR_LIMIT_DMS_DEFAULT`); unread ones always show.
pub const DM_LIMIT: usize = 20;

/// Whether a channel counts as unread in the list (mattermost-mobile
/// `isUnreadChannel`): any mention, or new messages in a channel that is not
/// muted.
pub fn is_unread(mentions: i64, unread: bool, muted: bool) -> bool {
    mentions > 0 || (!muted && unread)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ch(id: &str) -> Item {
        Item::Channel(Row {
            id: id.into(),
            section: "s".into(),
            title: id.into(),
            icon: RowIcon::Open,
            bold: false,
            mentions: 0,
            urgent: false,
            muted: false,
            selected: false,
            call: false,
        })
    }

    #[test]
    fn unread_follows_the_mattermost_rule() {
        assert!(
            is_unread(1, false, true),
            "a mention counts even when muted"
        );
        assert!(is_unread(0, true, false));
        assert!(!is_unread(0, true, true), "muted new messages do not");
        assert!(!is_unread(0, false, false));
    }

    #[test]
    fn keys_tell_sections_apart() {
        let a = ch("x");
        let mut b = ch("x");
        if let Item::Channel(row) = &mut b {
            row.section = "unreads".into();
        }
        assert_ne!(a.key(), b.key());
    }
}
