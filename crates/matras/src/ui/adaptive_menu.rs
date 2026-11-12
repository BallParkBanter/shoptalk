//! A menu shown as a popover on a wide window and as a bottom sheet on a
//! narrow one, built from one model. Ported from libcase's `Case.AdaptiveMenu`
//! and `Case.MenuButton` (<https://altlinux.space/rirusha/libcase>,
//! GPL-3.0-or-later, by Vladimir Romanov), which Shiza uses.
//!
//! Unlike `GtkPopoverMenu`, the rows draw their item's icon, and a radio item
//! shows a check in the same slot when its action's state matches.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use adw::prelude::*;
use gtk::glib;

/// Sections of items, drawn with a separator (or the section's heading)
/// between them.
#[derive(Clone, Default)]
pub struct Menu {
    pub sections: Vec<Section>,
}

#[derive(Clone, Default)]
pub struct Section {
    pub label: Option<String>,
    pub items: Vec<Item>,
}

#[derive(Clone, Default)]
pub struct Item {
    pub label: String,
    pub icon: Option<String>,
    pub action: Option<String>,
    /// With a stateful action, the row is checked while the state equals it.
    pub target: Option<glib::Variant>,
    pub submenu: Option<Menu>,
}

impl Item {
    pub fn action(label: &str, icon: &str, action: &str) -> Self {
        Item {
            label: label.into(),
            icon: Some(icon.into()),
            action: Some(action.into()),
            ..Default::default()
        }
    }

    pub fn radio(label: &str, action: &str, target: glib::Variant) -> Self {
        Item {
            label: label.into(),
            action: Some(action.into()),
            target: Some(target),
            ..Default::default()
        }
    }

    pub fn submenu(label: &str, icon: &str, menu: Menu) -> Self {
        Item {
            label: label.into(),
            icon: Some(icon.into()),
            submenu: Some(menu),
            ..Default::default()
        }
    }
}

/// A list row that GTK's actionable machinery can check: it sets `active` on
/// any actionable widget that has such a property, which a plain
/// `GtkListBoxRow` does not.
mod row {
    use std::cell::Cell;

    use gtk::glib;
    use gtk::prelude::*;
    use gtk::subclass::prelude::*;

    mod imp {
        use super::*;

        #[derive(Default, glib::Properties)]
        #[properties(wrapper_type = super::ActionRow)]
        pub struct ActionRow {
            #[property(get, set)]
            active: Cell<bool>,
        }

        #[glib::object_subclass]
        impl ObjectSubclass for ActionRow {
            const NAME: &'static str = "MatrasMenuActionRow";
            type Type = super::ActionRow;
            type ParentType = gtk::ListBoxRow;
        }

        #[glib::derived_properties]
        impl ObjectImpl for ActionRow {}
        impl WidgetImpl for ActionRow {}
        impl ListBoxRowImpl for ActionRow {}
    }

    glib::wrapper! {
        pub struct ActionRow(ObjectSubclass<imp::ActionRow>)
            @extends gtk::ListBoxRow, gtk::Widget,
            @implements gtk::Accessible, gtk::Actionable, gtk::Buildable, gtk::ConstraintTarget;
    }

    impl ActionRow {
        pub fn new() -> Self {
            glib::Object::new()
        }

        /// Names the row's action. Only once the row hangs, through every
        /// container, off a widget that reaches the actions: named before
        /// that, it never learns the action's state (GTK 4.22), and a radio
        /// row stays unchecked.
        pub fn bind(&self, item: &super::Item) {
            if let Some(action) = &item.action {
                self.set_action_name(Some(action));
                self.set_action_target_value(item.target.as_ref());
            }
        }
    }
}

use row::ActionRow;

/// Whether the rows on a page leave room for an icon: only when some item
/// there has one or can be checked, as libcase's `update_menu_icon_slots`.
fn page_has_icons(menu: &Menu) -> bool {
    menu.sections
        .iter()
        .flat_map(|s| &s.items)
        .any(|i| i.icon.is_some() || i.target.is_some())
}

/// The icon (or, while checked, the check) in front of a label.
fn icon_slot(item: &Item, active: Option<&ActionRow>, shown: bool) -> gtk::Box {
    let slot = gtk::Box::builder()
        .width_request(16)
        .valign(gtk::Align::Center)
        .visible(shown)
        .build();
    let check = gtk::Image::from_icon_name("object-select-symbolic");
    check.set_accessible_role(gtk::AccessibleRole::Presentation);
    let icon = gtk::Image::builder()
        .accessible_role(gtk::AccessibleRole::Presentation)
        .build();
    icon.set_icon_name(item.icon.as_deref());
    slot.append(&check);
    slot.append(&icon);
    let sync = move |active: bool| {
        check.set_visible(active);
        icon.set_visible(!active && icon.icon_name().is_some());
    };
    match active {
        Some(row) => {
            sync(row.active());
            row.connect_active_notify(move |row| sync(row.active()));
        }
        None => sync(false),
    }
    slot
}

// ---------------------------------------------------------------- popover

/// One page of the popover: its sections, and a way back when it is a
/// submenu.
fn popover_page(
    menu: &Menu,
    stack: &gtk::Stack,
    popover: &gtk::Popover,
    current: &str,
    back: Option<(&str, &str)>,
) {
    // Into the stack first, then filled: see `ActionRow::bind`.
    let page = gtk::Box::new(gtk::Orientation::Vertical, 0);
    stack.add_named(&page, Some(current));
    let icons = page_has_icons(menu);
    if let Some((label, previous)) = back {
        let list = gtk::ListBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .build();
        let center = gtk::CenterBox::new();
        center.set_center_widget(Some(&gtk::Label::new(Some(label))));
        let arrow = gtk::Image::from_icon_name("go-previous-symbolic");
        arrow.add_css_class("dim-label");
        center.set_start_widget(Some(&arrow));
        list.append(&gtk::ListBoxRow::builder().child(&center).build());
        let (stack, previous) = (stack.clone(), previous.to_string());
        list.connect_row_activated(move |_, _| {
            stack.set_transition_type(gtk::StackTransitionType::SlideRight);
            stack.set_visible_child_name(&previous);
        });
        page.append(&list);
    }
    for (i, section) in menu.sections.iter().enumerate() {
        match &section.label {
            Some(label) => {
                let heading = gtk::Label::builder()
                    .label(label)
                    .xalign(0.0)
                    .margin_top(18)
                    .margin_bottom(12)
                    .margin_start(12)
                    .build();
                heading.add_css_class("heading");
                page.append(&heading);
            }
            None if i > 0 || back.is_some() => {
                page.append(&gtk::Separator::new(gtk::Orientation::Horizontal))
            }
            None => {}
        }
        let list = gtk::ListBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .build();
        page.append(&list);
        for item in &section.items {
            let row = ActionRow::new();
            let content = gtk::Box::new(gtk::Orientation::Horizontal, 0);
            content.append(&icon_slot(
                item,
                item.target.is_some().then_some(&row),
                icons,
            ));
            let label = gtk::Label::builder()
                .label(&item.label)
                .xalign(0.0)
                .hexpand(true)
                .wrap(true)
                .wrap_mode(gtk::pango::WrapMode::WordChar)
                .build();
            content.append(&label);
            if let Some(submenu) = &item.submenu {
                let arrow = gtk::Image::from_icon_name("go-next-symbolic");
                arrow.add_css_class("dim-label");
                content.append(&arrow);
                let id = format!("{current}/{}", item.label);
                popover_page(submenu, stack, popover, &id, Some((&item.label, current)));
                // Opening the submenu is the row's whole job.
                // SAFETY: read back only below, as a String.
                unsafe { row.set_data("submenu", id) };
            }
            row.set_child(Some(&content));
            list.append(&row);
            row.bind(item);
        }
        list.connect_row_activated({
            let stack = stack.clone();
            let popover = popover.downgrade();
            move |_, row| {
                // SAFETY: set above, always a String.
                match unsafe { row.data::<String>("submenu") } {
                    Some(id) => {
                        stack.set_transition_type(gtk::StackTransitionType::SlideLeft);
                        stack.set_visible_child_name(unsafe { id.as_ref() });
                    }
                    // The row ran its action already; the menu is done.
                    None => {
                        if let Some(popover) = popover.upgrade() {
                            popover.popdown();
                        }
                    }
                }
            }
        });
    }
}

/// The popover, hung off `anchor` before it is filled: see `ActionRow::bind`.
fn build_popover(menu: &Menu, anchor: &gtk::Widget) -> gtk::Popover {
    let popover = gtk::Popover::new();
    popover.add_css_class("menu");
    popover.add_css_class("background");
    popover.set_parent(anchor);
    let scroller = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .propagate_natural_height(true)
        .propagate_natural_width(true)
        .width_request(150)
        .build();
    popover.set_child(Some(&scroller));
    let stack = gtk::Stack::builder()
        .vhomogeneous(false)
        .hhomogeneous(false)
        .build();
    scroller.set_child(Some(&stack));
    popover_page(menu, &stack, &popover, "root", None);
    stack.set_visible_child_name("root");
    popover.connect_closed(move |_| {
        stack.set_transition_type(gtk::StackTransitionType::None);
        stack.set_visible_child_name("root");
    });
    popover
}

// ------------------------------------------------------------------ sheet

/// A bottom sheet's rows sit in a dialog, outside the anchor's ancestors and
/// so out of reach of its actions. A hidden actionable row parented to the
/// anchor stands in for each: it reports the state and runs the action.
/// (libcase's `ActionActor`, for the same reason.)
fn sheet_page(
    menu: &Menu,
    title: &str,
    anchor: &gtk::Widget,
    nav: &adw::NavigationView,
    dialog: &adw::Dialog,
    trackers: &Rc<RefCell<Vec<ActionRow>>>,
) -> adw::NavigationPage {
    let icons = page_has_icons(menu);
    let prefs = adw::PreferencesPage::new();
    for section in &menu.sections {
        let group = adw::PreferencesGroup::new();
        if let Some(label) = &section.label {
            group.set_title(label);
        }
        for item in &section.items {
            let row = adw::ActionRow::builder()
                .title(&item.label)
                .activatable(true)
                .build();
            match &item.submenu {
                Some(submenu) => {
                    row.add_prefix(&icon_slot(item, None, icons));
                    row.add_suffix(&gtk::Image::from_icon_name("go-next-symbolic"));
                    let page = sheet_page(submenu, &item.label, anchor, nav, dialog, trackers);
                    let nav = nav.clone();
                    row.connect_activated(move |_| nav.push(&page));
                }
                None => {
                    let tracker = ActionRow::new();
                    tracker.set_visible(false);
                    tracker.set_parent(anchor);
                    tracker.bind(item);
                    tracker
                        .bind_property("sensitive", &row, "sensitive")
                        .sync_create()
                        .build();
                    row.add_prefix(&icon_slot(
                        item,
                        item.target.is_some().then_some(&tracker),
                        icons,
                    ));
                    trackers.borrow_mut().push(tracker);
                    let (anchor, dialog) = (anchor.downgrade(), dialog.downgrade());
                    let (action, target) = (item.action.clone(), item.target.clone());
                    row.connect_activated(move |_| {
                        if let (Some(anchor), Some(action)) = (anchor.upgrade(), &action) {
                            let _ = anchor.activate_action(action, target.as_ref());
                        }
                        if let Some(dialog) = dialog.upgrade() {
                            dialog.close();
                        }
                    });
                }
            }
            group.add(&row);
        }
        prefs.add(&group);
    }
    let view = adw::ToolbarView::new();
    view.add_top_bar(&adw::HeaderBar::new());
    view.set_content(Some(&prefs));
    adw::NavigationPage::builder()
        .title(title)
        .child(&view)
        .build()
}

fn build_sheet(menu: &Menu, title: &str, anchor: &gtk::Widget) -> adw::Dialog {
    let dialog = adw::Dialog::builder()
        .presentation_mode(adw::DialogPresentationMode::BottomSheet)
        .width_request(360)
        .follows_content_size(true)
        .title(title)
        .build();
    let nav = adw::NavigationView::new();
    let trackers: Rc<RefCell<Vec<ActionRow>>> = Rc::default();
    nav.push(&sheet_page(menu, title, anchor, &nav, &dialog, &trackers));
    dialog.set_child(Some(&nav));
    dialog.connect_closed(move |_| {
        for tracker in trackers.borrow_mut().drain(..) {
            tracker.unparent();
        }
    });
    dialog
}

// ---------------------------------------------------------------- the menu

type OnOpened = Box<dyn Fn(bool)>;

struct Inner {
    anchor: glib::WeakRef<gtk::Widget>,
    menu: Menu,
    sheet_title: String,
    /// Built on first opening, once the anchor is in a window: a popover
    /// parented earlier never hears of the actions above the anchor.
    popover: RefCell<Option<gtk::Popover>>,
    sheet: RefCell<Option<adw::Dialog>>,
    opened: Cell<bool>,
    on_opened: RefCell<Option<OnOpened>>,
}

#[derive(Clone)]
pub struct AdaptiveMenu(Rc<Inner>);

impl AdaptiveMenu {
    pub fn new(anchor: &impl IsA<gtk::Widget>, menu: Menu, sheet_title: &str) -> Self {
        let anchor = anchor.upcast_ref::<gtk::Widget>();
        let inner = Rc::new(Inner {
            anchor: anchor.downgrade(),
            menu,
            sheet_title: sheet_title.into(),
            popover: RefCell::default(),
            sheet: RefCell::default(),
            opened: Cell::new(false),
            on_opened: RefCell::default(),
        });
        let weak = Rc::downgrade(&inner);
        anchor.connect_destroy(move |_| {
            if let Some(popover) = weak.upgrade().and_then(|i| i.popover.take()) {
                popover.unparent();
            }
        });
        AdaptiveMenu(inner)
    }

    fn popover_for(&self, anchor: &gtk::Widget) -> gtk::Popover {
        if let Some(popover) = self.0.popover.borrow().as_ref() {
            return popover.clone();
        }
        let popover = build_popover(&self.0.menu, anchor);
        let weak = Rc::downgrade(&self.0);
        popover.connect_closed(move |_| {
            if let Some(inner) = weak.upgrade() {
                AdaptiveMenu(inner).set_opened(false);
            }
        });
        *self.0.popover.borrow_mut() = Some(popover.clone());
        popover
    }

    pub fn connect_opened(&self, f: impl Fn(bool) + 'static) {
        *self.0.on_opened.borrow_mut() = Some(Box::new(f));
    }

    fn set_opened(&self, opened: bool) {
        if self.0.opened.replace(opened) != opened {
            if let Some(f) = self.0.on_opened.borrow().as_ref() {
                f(opened);
            }
        }
    }

    /// A sheet when the window is phone-sized, as libcase decides it.
    fn wants_sheet(anchor: &gtk::Widget) -> bool {
        anchor
            .root()
            .and_then(|root| root.surface())
            .is_some_and(|s| s.width() <= 450 || s.height() <= 360)
    }

    // ponytail: the mode is chosen on opening; libcase also closes an open
    // menu when a resize crosses the line. Add that if a rotation bites.
    pub fn popup(&self) {
        let Some(anchor) = self.0.anchor.upgrade() else {
            return;
        };
        if self.0.opened.get() || anchor.root().is_none() {
            return;
        }
        if Self::wants_sheet(&anchor) {
            let sheet = build_sheet(&self.0.menu, &self.0.sheet_title, &anchor);
            let weak = Rc::downgrade(&self.0);
            sheet.connect_closed(move |_| {
                if let Some(inner) = weak.upgrade() {
                    inner.sheet.borrow_mut().take();
                    AdaptiveMenu(inner).set_opened(false);
                }
            });
            sheet.present(Some(&anchor));
            *self.0.sheet.borrow_mut() = Some(sheet);
        } else {
            self.popover_for(&anchor).popup();
        }
        self.set_opened(true);
    }

    pub fn close(&self) {
        let sheet = self.0.sheet.borrow().clone();
        match sheet {
            Some(sheet) => {
                sheet.close();
            }
            None => {
                if let Some(popover) = self.0.popover.borrow().as_ref() {
                    popover.popdown();
                }
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn popover(&self) -> gtk::Popover {
        self.popover_for(&self.0.anchor.upgrade().unwrap())
    }
}

/// A toggle button that opens `menu`, pressed while it is open: libcase's
/// `Case.MenuButton`.
pub fn menu_button(
    icon: &str,
    tooltip: &str,
    menu: Menu,
    sheet_title: &str,
) -> (gtk::ToggleButton, AdaptiveMenu) {
    let button = gtk::ToggleButton::builder()
        .icon_name(icon)
        .tooltip_text(tooltip)
        .build();
    let adaptive = AdaptiveMenu::new(&button, menu, sheet_title);
    adaptive.connect_opened({
        let button = button.downgrade();
        move |opened| {
            if let Some(button) = button.upgrade() {
                button.set_active(opened);
            }
        }
    });
    button.connect_toggled({
        let adaptive = adaptive.clone();
        move |button| {
            if button.is_active() {
                adaptive.popup();
                // No window yet: nothing opened, so the button stays up.
                if !adaptive.0.opened.get() {
                    button.set_active(false);
                }
            } else {
                adaptive.close();
            }
        }
    });
    (button, adaptive)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Menu {
        Menu {
            sections: vec![
                Section {
                    label: None,
                    items: vec![Item::action(
                        "Attach File…",
                        "mail-attachment-symbolic",
                        "t.attach",
                    )],
                },
                Section {
                    label: None,
                    items: vec![Item::submenu(
                        "Priority",
                        "emblem-important-symbolic",
                        Menu {
                            sections: vec![Section {
                                label: None,
                                items: vec![
                                    Item::radio("Standard", "t.priority", "standard".to_variant()),
                                    Item::radio("Urgent", "t.priority", "urgent".to_variant()),
                                ],
                            }],
                        },
                    )],
                },
            ],
        }
    }

    /// The popover draws each item's icon, checks the radio item whose target
    /// is the action's state, and runs the action a row stands for.
    #[test]
    fn popover_rows_show_icons_and_follow_the_action_state() {
        let ran = crate::gtk_test::run(|| {
            let group = gtk::gio::SimpleActionGroup::new();
            let priority = gtk::gio::SimpleAction::new_stateful(
                "priority",
                Some(&String::static_variant_type()),
                &"urgent".to_variant(),
            );
            priority.connect_activate(|a, t| a.set_state(t.unwrap()));
            group.add_action(&priority);
            let holder = gtk::Box::new(gtk::Orientation::Vertical, 0);
            holder.insert_action_group("t", Some(&group));
            let (button, menu) = menu_button("view-grid-symbolic", "Options", sample(), "Options");
            holder.append(&button);

            let images = |w: &gtk::Widget| {
                let mut names = Vec::new();
                let mut stack = vec![w.clone()];
                while let Some(w) = stack.pop() {
                    if let Some(image) = w.downcast_ref::<gtk::Image>() {
                        // The popover is closed, so ask for the flag itself.
                        if image.property::<bool>("visible") {
                            names.extend(image.icon_name().map(|n| n.to_string()));
                        }
                    }
                    let mut child = w.first_child();
                    while let Some(c) = child {
                        child = c.next_sibling();
                        stack.push(c);
                    }
                }
                names
            };
            let all = images(menu.popover().upcast_ref());
            assert!(
                all.contains(&"mail-attachment-symbolic".to_string()),
                "{all:?}"
            );
            assert!(
                all.contains(&"emblem-important-symbolic".to_string()),
                "{all:?}"
            );
            // Urgent is the state: its row, not Standard's, shows the check.
            let rows: Vec<ActionRow> = {
                let mut found = Vec::new();
                let mut stack = vec![menu.popover().upcast::<gtk::Widget>()];
                while let Some(w) = stack.pop() {
                    if let Ok(row) = w.clone().downcast::<ActionRow>() {
                        found.push(row);
                    }
                    let mut child = w.first_child();
                    while let Some(c) = child {
                        child = c.next_sibling();
                        stack.push(c);
                    }
                }
                found
            };
            let checked: Vec<_> = rows
                .iter()
                .filter(|r| r.active())
                .filter_map(|r| r.action_target_value())
                .filter_map(|v| v.get::<String>())
                .collect();
            assert_eq!(checked, ["urgent"]);
            // Activating Standard's row sets the state and moves the check.
            let standard = rows
                .iter()
                .find(|r| {
                    r.action_target_value()
                        .and_then(|v| v.get::<String>())
                        .as_deref()
                        == Some("standard")
                })
                .unwrap();
            standard.activate();
            assert_eq!(
                priority.state().and_then(|s| s.get::<String>()).as_deref(),
                Some("standard")
            );
            assert!(standard.active());
        });
        if !ran {
            eprintln!("skipping: no display");
        }
    }
}
