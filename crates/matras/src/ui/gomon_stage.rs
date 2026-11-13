//! The big call view: every participant as a tile — camera or avatar — with a
//! spotlight for a screen share or whoever is talking, over the whole window
//! (meeting-web's stage, mobile `native/stage.tsx`). The dock is the compact
//! form of the same call; the two switch with the dock's expand button, the
//! header's restore button and Escape.
//!
//! The stage only presents: [`StageView`] says what to show, and every button
//! comes back through one [`StageAction`] callback. It also has room for more
//! — [`CallStage::menu`], [`CallStage::actions`] (the `call.` action group),
//! [`CallStage::set_side_panel`], [`CallStage::add_header_widget`] and
//! [`CallStage::add_overlay`] — which `gomon_ext.rs` fills in.

use std::cell::{Cell, RefCell};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::rc::Rc;

use adw::prelude::*;

use crate::avatars::Avatars;
use crate::video::Feed;

/// What a stage button asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StageAction {
    /// Back to the chat, the call carrying on in the dock.
    Minimize,
    Mute,
    Camera,
    Screen,
    Hand,
    React(String),
    Leave,
    EndForAll,
    /// The meeting link went to the clipboard.
    LinkCopied,
}

/// One tile: a camera (or its absence) or a screen share.
#[derive(Clone)]
pub struct Tile {
    /// `<connection id>:camera|screen`; ours uses `local`.
    pub key: String,
    pub name: String,
    /// For the avatar when there is no picture.
    pub user_id: Option<String>,
    pub feed: Option<Feed>,
    pub screen: bool,
    pub me: bool,
    pub muted: bool,
    pub speaking: bool,
    /// Place in the hand queue, from 1.
    pub hand: Option<usize>,
}

/// Everything the stage shows.
#[derive(Clone, Default)]
pub struct StageView {
    pub title: String,
    pub subtitle: String,
    pub tiles: Vec<Tile>,
    pub muted: bool,
    pub camera: bool,
    pub screen: bool,
    pub hand: bool,
    pub can_hand: bool,
    pub can_end: bool,
    pub reconnecting: bool,
    /// The meeting's short code (`xxx-xx-xxx`) and its link.
    pub link: Option<(String, String)>,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Layout {
    /// Spotlight while someone shares a screen, a grid otherwise.
    Auto,
    Grid,
    Spotlight,
}

pub struct CallStage {
    pub widget: adw::ToolbarView,
    /// The side panel slot. Public so the window's breakpoint can collapse it.
    pub split: adw::OverlaySplitView,
    title: adw::WindowTitle,
    link: gtk::Button,
    link_url: Rc<RefCell<String>>,
    banner: adw::Banner,
    side_button: gtk::ToggleButton,
    header: adw::HeaderBar,
    overlay: gtk::Overlay,
    spotlight: gtk::Box,
    strip: gtk::Box,
    strip_scroller: gtk::ScrolledWindow,
    grid: gtk::FlowBox,
    menu: gtk::gio::Menu,
    more: gtk::MenuButton,
    actions: gtk::gio::SimpleActionGroup,
    mute: gtk::Button,
    camera: gtk::Button,
    screen: gtk::Button,
    hand: gtk::Button,
    /// `call.end-for-all`, enabled for a host.
    end: gtk::gio::SimpleAction,
    layout: Cell<Layout>,
    /// A phone-width window: the header drops the side-panel toggle (the
    /// panels' own header buttons open it), or it would not fit.
    compact: Cell<bool>,
    /// Header widgets that give way at phone width.
    wide_only: RefCell<Vec<gtk::Widget>>,
    pinned: RefCell<Option<String>>,
    drawn: Cell<Option<u64>>,
    /// The tiles on screen by key, for what changes without a rebuild.
    frames: RefCell<Vec<(String, gtk::Box)>>,
    view: RefCell<StageView>,
    avatars: RefCell<Option<Avatars>>,
}

fn link_label(code: &str) -> gtk::Box {
    let b = gtk::Box::builder().spacing(6).build();
    b.append(&gtk::Image::from_icon_name("edit-copy-symbolic"));
    b.append(&gtk::Label::new(Some(code)));
    b
}

fn control(icon: &str, tooltip: &str) -> gtk::Button {
    let button = gtk::Button::builder()
        .icon_name(icon)
        .tooltip_text(tooltip)
        .valign(gtk::Align::Center)
        .build();
    button.add_css_class("circular");
    button.add_css_class("gomon-control");
    button
}

/// A control that is on: accent-coloured, as the dock does it.
fn set_on(button: &gtk::Button, on: bool, icon: &str, tooltip: &str) {
    // The dock's helper: it falls back to ✋ where the theme has no hand.
    super::call_dock::apply_named_icon(button, icon);
    button.set_tooltip_text(Some(tooltip));
    if on {
        button.add_css_class("accent");
    } else {
        button.remove_css_class("accent");
    }
}

impl CallStage {
    pub fn new(on_action: impl Fn(StageAction) + 'static) -> Rc<CallStage> {
        let on_action: Rc<dyn Fn(StageAction)> = Rc::new(on_action);
        let act = |what: StageAction| {
            let on_action = on_action.clone();
            move |_: &gtk::Button| on_action(what.clone())
        };

        // --- header
        let title = adw::WindowTitle::new("Звонок", "");
        let header = adw::HeaderBar::builder().title_widget(&title).build();
        let minimize = gtk::Button::builder()
            .icon_name("view-restore-symbolic")
            .tooltip_text("Свернуть в чат (Esc)")
            .build();
        minimize.connect_clicked(act(StageAction::Minimize));
        header.pack_start(&minimize);
        // The meeting code, as the web client's chip: a click copies the link.
        let link = gtk::Button::builder()
            .tooltip_text("Скопировать ссылку на встречу")
            .visible(false)
            .build();
        link.add_css_class("flat");
        let link_url: Rc<RefCell<String>> = Rc::default();
        link.connect_clicked({
            let (on_action, url) = (on_action.clone(), link_url.clone());
            move |button| {
                button.clipboard().set_text(&url.borrow());
                on_action(StageAction::LinkCopied);
            }
        });
        header.pack_start(&link);

        let menu = gtk::gio::Menu::new();
        let more = gtk::MenuButton::builder()
            .icon_name("view-more-symbolic")
            .tooltip_text("Ещё")
            .menu_model(&menu)
            .build();
        header.pack_end(&more);
        let side_button = gtk::ToggleButton::builder()
            .icon_name("sidebar-show-right-symbolic")
            .tooltip_text("Боковая панель")
            .visible(false)
            .build();
        header.pack_end(&side_button);

        // --- tiles
        let spotlight = gtk::Box::builder().vexpand(true).hexpand(true).build();
        let strip = gtk::Box::builder().spacing(8).build();
        let strip_scroller = gtk::ScrolledWindow::builder()
            .vscrollbar_policy(gtk::PolicyType::Never)
            .child(&strip)
            .height_request(116)
            // Explicitly not: the tiles inside expand, and that would
            // otherwise split the height with the spotlight.
            .vexpand(false)
            .build();
        let grid = gtk::FlowBox::builder()
            .homogeneous(true)
            .selection_mode(gtk::SelectionMode::None)
            .min_children_per_line(1)
            .max_children_per_line(4)
            .row_spacing(8)
            .column_spacing(8)
            .valign(gtk::Align::Fill)
            .build();
        let grid_scroller = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vexpand(true)
            .child(&grid)
            .build();
        let tiles = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(8)
            .margin_start(12)
            .margin_end(12)
            .margin_top(12)
            .margin_bottom(12)
            .vexpand(true)
            .build();
        tiles.append(&spotlight);
        tiles.append(&strip_scroller);
        tiles.append(&grid_scroller);
        let overlay = gtk::Overlay::builder().child(&tiles).build();

        let banner = adw::Banner::new("Переподключение…");

        // --- controls
        let mute = control("microphone-disabled-symbolic", "Включить микрофон");
        mute.connect_clicked(act(StageAction::Mute));
        let camera = control("camera-web-symbolic", "Включить камеру");
        camera.connect_clicked(act(StageAction::Camera));
        let screen = control("video-display-symbolic", "Показать экран");
        screen.connect_clicked(act(StageAction::Screen));
        #[cfg(not(feature = "video"))]
        for hidden in [&camera, &screen] {
            hidden.set_visible(false);
        }
        let hand = control("hand-openyay-symbolic", "Поднять руку");
        super::call_dock::apply_named_icon(&hand, "hand-openyay-symbolic");
        hand.connect_clicked(act(StageAction::Hand));
        let reactions = gtk::Box::builder().spacing(2).build();
        for (key, glyph) in gomon::conf::REACTIONS {
            let button = gtk::Button::builder()
                .label(glyph)
                .tooltip_text(key)
                .build();
            button.add_css_class("flat");
            button.add_css_class("circular");
            button.connect_clicked(act(StageAction::React(key.to_string())));
            reactions.append(&button);
        }
        let react = gtk::MenuButton::builder()
            .icon_name("face-smile-symbolic")
            .tooltip_text("Реакция")
            .valign(gtk::Align::Center)
            .popover(&gtk::Popover::builder().child(&reactions).build())
            .build();
        react.add_css_class("circular");
        react.add_css_class("gomon-control");
        let leave = control("call-stop-symbolic", "Выйти из звонка");
        leave.add_css_class("destructive-action");
        leave.connect_clicked(act(StageAction::Leave));

        let controls = gtk::Box::builder()
            .spacing(10)
            .halign(gtk::Align::Center)
            .margin_top(8)
            .margin_bottom(10)
            .build();
        for w in [
            mute.upcast_ref::<gtk::Widget>(),
            camera.upcast_ref(),
            screen.upcast_ref(),
            hand.upcast_ref(),
            react.upcast_ref(),
            leave.upcast_ref(),
        ] {
            controls.append(w);
        }
        let controls_scroller = gtk::ScrolledWindow::builder()
            .vscrollbar_policy(gtk::PolicyType::Never)
            .propagate_natural_height(true)
            .child(&controls)
            .build();

        let content = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .build();
        content.append(&banner);
        content.append(&overlay);
        content.append(&controls_scroller);

        let split = adw::OverlaySplitView::builder()
            .content(&content)
            .sidebar_position(gtk::PackType::End)
            .show_sidebar(false)
            .build();
        side_button
            .bind_property("active", &split, "show-sidebar")
            .bidirectional()
            .build();

        let widget = adw::ToolbarView::builder()
            .content(&split)
            .visible(false)
            .build();
        widget.add_top_bar(&header);
        widget.add_css_class("gomon-stage");
        widget.add_css_class("background");

        let actions = gtk::gio::SimpleActionGroup::new();
        widget.insert_action_group("call", Some(&actions));

        // Escape goes back to the chat — only while the stage is up, so the
        // key keeps its other meanings the rest of the time.
        let shortcuts = gtk::ShortcutController::new();
        shortcuts.set_scope(gtk::ShortcutScope::Global);
        shortcuts.add_shortcut(gtk::Shortcut::new(
            gtk::ShortcutTrigger::parse_string("Escape"),
            Some(gtk::CallbackAction::new({
                let on_action = on_action.clone();
                move |widget, _| {
                    if !widget.is_visible() {
                        return glib::Propagation::Proceed;
                    }
                    on_action(StageAction::Minimize);
                    glib::Propagation::Stop
                }
            })),
        ));
        widget.add_controller(shortcuts);

        let stage = Rc::new(CallStage {
            widget,
            split,
            title,
            link,
            link_url,
            banner,
            side_button,
            header,
            overlay,
            spotlight,
            strip,
            strip_scroller,
            grid,
            menu,
            more: more.clone(),
            actions,
            mute,
            camera,
            screen,
            hand,
            end: gtk::gio::SimpleAction::new("end-for-all", None),
            layout: Cell::new(Layout::Auto),
            compact: Cell::new(false),
            wide_only: RefCell::new(Vec::new()),
            pinned: RefCell::new(None),
            drawn: Cell::new(None),
            frames: RefCell::new(Vec::new()),
            view: RefCell::new(StageView::default()),
            avatars: RefCell::new(None),
        });
        // The stage's own menu items, first; extensions add sections after.
        // Kept off the control bar so it fits a phone.
        let own = gtk::gio::Menu::new();
        own.append(Some("Сетка / крупный план"), Some("call.layout"));
        own.append(Some("Завершить для всех"), Some("call.end-for-all"));
        stage.menu.append_section(None, &own);
        let layout = gtk::gio::SimpleAction::new("layout", None);
        layout.connect_activate({
            let stage = Rc::downgrade(&stage);
            move |_, _| {
                let Some(stage) = stage.upgrade() else { return };
                let next = if stage.spotlit() {
                    Layout::Grid
                } else {
                    Layout::Spotlight
                };
                stage.layout.set(next);
                stage.pinned.replace(None);
                stage.redraw_now();
            }
        });
        stage.actions.add_action(&layout);
        stage
            .end
            .connect_activate(move |_, _| on_action(StageAction::EndForAll));
        stage.actions.add_action(&stage.end);
        stage
    }

    // ----------------------------------------------------- extension points
    //
    // Used by `gomon_panels.rs`; allowed unused so the stage stands without it.

    /// The header's "more" menu. Items name actions in [`Self::actions`] as
    /// `call.<name>`.
    #[allow(dead_code)]
    pub fn menu(&self) -> &gtk::gio::Menu {
        &self.menu
    }

    /// The `call.` action group, installed on the stage.
    #[allow(dead_code)]
    pub fn actions(&self) -> &gtk::gio::SimpleActionGroup {
        &self.actions
    }

    /// Puts `child` in the side panel (or clears it). The header's panel
    /// toggle shows while there is one.
    #[allow(dead_code)]
    pub fn set_side_panel(&self, child: Option<&gtk::Widget>) {
        self.split.set_sidebar(child);
        self.side_button
            .set_visible(child.is_some() && !self.compact.get());
        if child.is_none() {
            self.split.set_show_sidebar(false);
        }
    }

    #[allow(dead_code)]
    pub fn show_side_panel(&self, show: bool) {
        self.split.set_show_sidebar(show);
    }

    /// An extra header button, next to the "more" menu.
    #[allow(dead_code)]
    /// Packs on the left, after the minimize button and the meeting code.
    pub fn add_header_start(&self, widget: &impl IsA<gtk::Widget>) {
        self.header.pack_start(widget);
    }

    pub fn add_header_widget(&self, widget: &impl IsA<gtk::Widget>) {
        self.header.pack_end(widget);
    }

    /// Like [`Self::add_header_widget`], but hidden at phone width, where the
    /// header has no room for it — for what the menu also offers.
    #[allow(dead_code)]
    pub fn add_header_widget_wide(&self, widget: &impl IsA<gtk::Widget>) {
        self.header.pack_end(widget);
        widget.set_visible(!self.compact.get());
        self.wide_only.borrow_mut().push(widget.clone().upcast());
    }

    /// Something floating over the tiles (reactions, notices).
    #[allow(dead_code)]
    pub fn add_overlay(&self, widget: &impl IsA<gtk::Widget>) {
        self.overlay.add_overlay(widget);
    }

    // -------------------------------------------------------------- drawing

    pub fn set_compact(&self, compact: bool) {
        if self.compact.replace(compact) != compact {
            self.side_button
                .set_visible(self.split.sidebar().is_some() && !compact);
            for widget in self.wide_only.borrow().iter() {
                widget.set_visible(!compact);
            }
        }
    }

    /// Opens the "more" menu, as a click would (`MATRAS_AUTOCALL=…:menu`).
    pub fn popup_menu(&self) {
        self.more.popup();
    }

    pub fn is_open(&self) -> bool {
        self.widget.is_visible()
    }

    pub fn set_open(&self, open: bool) {
        self.widget.set_visible(open);
        if open {
            self.widget.grab_focus();
        }
    }

    fn spotlit(&self) -> bool {
        match self.layout.get() {
            Layout::Grid => self.pinned.borrow().is_some(),
            Layout::Spotlight => true,
            Layout::Auto => {
                self.pinned.borrow().is_some() || self.view.borrow().tiles.iter().any(|t| t.screen)
            }
        }
    }

    /// Shows `view`. Tiles are rebuilt only when what they show changed —
    /// voice activity arrives many times a second.
    pub fn update(self: &Rc<Self>, view: StageView, avatars: &Avatars) {
        self.title.set_title(&view.title);
        self.title.set_subtitle(&view.subtitle);
        match &view.link {
            Some((code, url)) => {
                self.link.set_child(Some(&link_label(code)));
                self.link_url.replace(url.clone());
                self.link.set_visible(true);
            }
            None => self.link.set_visible(false),
        }
        self.banner.set_revealed(view.reconnecting);
        set_on(
            &self.mute,
            !view.muted,
            if view.muted {
                "microphone-disabled-symbolic"
            } else {
                "audio-input-microphone-symbolic"
            },
            if view.muted {
                "Включить микрофон"
            } else {
                "Выключить микрофон"
            },
        );
        set_on(
            &self.camera,
            view.camera,
            "camera-web-symbolic",
            if view.camera {
                "Выключить камеру"
            } else {
                "Включить камеру"
            },
        );
        set_on(
            &self.screen,
            view.screen,
            "video-display-symbolic",
            if view.screen {
                "Остановить показ экрана"
            } else {
                "Показать экран"
            },
        );
        set_on(
            &self.hand,
            view.hand,
            "hand-openyay-symbolic",
            if view.hand {
                "Опустить руку"
            } else {
                "Поднять руку"
            },
        );
        self.hand.set_visible(view.can_hand);
        self.end.set_enabled(view.can_end);

        *self.view.borrow_mut() = view;
        self.redraw(avatars);
    }

    fn redraw_now(self: &Rc<Self>) {
        self.drawn.set(None);
        // Bound first: an `if let` keeps the borrow guard to the end of the
        // block, and redraw() replaces `avatars` — a tile click panicked
        // with "already borrowed".
        let avatars = self.avatars.borrow().clone();
        if let Some(avatars) = avatars {
            self.redraw(&avatars);
        }
    }

    fn redraw(self: &Rc<Self>, avatars: &Avatars) {
        self.avatars.replace(Some(avatars.clone()));
        let view = self.view.borrow().clone();
        // A pinned tile that left unpins itself.
        // Same guard rule as in redraw_now().
        let pinned = self.pinned.borrow().clone();
        if let Some(key) = pinned {
            if !view.tiles.iter().any(|t| t.key == key) {
                self.pinned.replace(None);
            }
        }
        let spotlit = self.spotlit();
        let signature = {
            let mut hash = DefaultHasher::new();
            for t in &view.tiles {
                // The feed itself, not whether there is one: a camera that
                // came back is a new feed, and a tile still attached to the
                // old one stays blank.
                (&t.key, &t.name, &t.user_id, t.feed.as_ref().map(Feed::id)).hash(&mut hash);
                (t.muted, t.hand).hash(&mut hash);
            }
            (spotlit, self.layout.get(), self.pinned.borrow().clone()).hash(&mut hash);
            hash.finish()
        };
        if self.drawn.get() == Some(signature) {
            self.mark_speaking(&view.tiles);
            return;
        }
        self.drawn.set(Some(signature));
        self.frames.borrow_mut().clear();

        for container in [&self.spotlight, &self.strip] {
            while let Some(child) = container.first_child() {
                container.remove(&child);
            }
        }
        self.grid.remove_all();

        if !spotlit {
            // As many columns as a square-ish grid needs, no more: otherwise
            // two people on a wide window take two of four columns and leave
            // the right half empty.
            self.grid
                .set_max_children_per_line(grid_columns(view.tiles.len()));
            for t in &view.tiles {
                let tile = self.tile(t, avatars, 320, 180);
                self.grid.append(&tile);
            }
            self.spotlight.set_visible(false);
            self.strip_scroller.set_visible(false);
            self.grid
                .parent()
                .and_then(|p| p.parent())
                .inspect(|s| s.set_visible(true));
            self.mark_speaking(&view.tiles);
            return;
        }

        let star = spotlight_index(&view.tiles, self.pinned.borrow().as_deref());
        if let Some(t) = view.tiles.get(star) {
            let big = self.tile(t, avatars, -1, -1);
            big.set_hexpand(true);
            big.set_vexpand(true);
            self.spotlight.append(&big);
        }
        for (i, t) in view.tiles.iter().enumerate() {
            if i != star {
                self.strip.append(&self.tile(t, avatars, 176, 99));
            }
        }
        self.spotlight.set_visible(true);
        self.strip_scroller.set_visible(view.tiles.len() > 1);
        self.grid
            .parent()
            .and_then(|p| p.parent())
            .inspect(|s| s.set_visible(false));
        self.mark_speaking(&view.tiles);
    }

    /// Voice activity is a class on the tile, not a rebuild: it changes many
    /// times a second, and a rebuild each time kept the window from ever
    /// settling its layout.
    fn mark_speaking(&self, tiles: &[Tile]) {
        for (key, frame) in self.frames.borrow().iter() {
            let speaking = tiles
                .iter()
                .any(|t| &t.key == key && t.speaking && !t.screen);
            if speaking {
                frame.add_css_class("speaking");
            } else {
                frame.remove_css_class("speaking");
            }
        }
    }

    /// One tile: the picture if there is one, else the avatar, with the name
    /// and state in the corners. Clicking pins it to the spotlight (again to
    /// unpin).
    fn tile(self: &Rc<Self>, t: &Tile, avatars: &Avatars, width: i32, height: i32) -> gtk::Widget {
        // A growing tile with video takes the video's shape, so the speaking
        // ring goes round the picture and not round black bars beside it.
        let mut shape = None;
        let body: gtk::Widget = match &t.feed {
            Some(feed) => {
                let picture = gtk::Picture::builder()
                    .content_fit(gtk::ContentFit::Contain)
                    .build();
                if width < 0 {
                    let aspect = gtk::AspectFrame::new(0.5, 0.5, 16.0 / 9.0, false);
                    aspect.set_hexpand(true);
                    aspect.set_vexpand(true);
                    let follow = {
                        let aspect = aspect.downgrade();
                        move |picture: &gtk::Picture| {
                            let ratio = picture
                                .paintable()
                                .map_or(0.0, |p| p.intrinsic_aspect_ratio());
                            if let Some(aspect) = aspect.upgrade() {
                                if ratio > 0.0 && (aspect.ratio() as f64 - ratio).abs() > 0.01 {
                                    aspect.set_ratio(ratio as f32);
                                }
                            }
                        }
                    };
                    picture.connect_paintable_notify(follow.clone());
                    shape = Some((aspect, follow));
                }
                feed.attach(&picture);
                if let Some((_, follow)) = &shape {
                    follow(&picture);
                }
                crate::video::labelled(&picture, &t.name)
            }
            None => {
                let avatar = adw::Avatar::builder()
                    .size(if width < 0 { 128 } else { 56 })
                    .halign(gtk::Align::Center)
                    .valign(gtk::Align::Center)
                    .build();
                avatars.apply(&avatar, t.user_id.as_deref().unwrap_or_default(), &t.name);
                let overlay = gtk::Overlay::builder()
                    .child(&avatar)
                    .hexpand(true)
                    .vexpand(true)
                    .build();
                let name = gtk::Label::builder()
                    .label(&t.name)
                    .halign(gtk::Align::Start)
                    .valign(gtk::Align::End)
                    .ellipsize(gtk::pango::EllipsizeMode::End)
                    .build();
                name.add_css_class("caption");
                name.add_css_class("video-pip-name");
                overlay.add_overlay(&name);
                overlay.upcast()
            }
        };
        let overlay = gtk::Overlay::builder().child(&body).build();
        let badges = gtk::Box::builder()
            .spacing(4)
            .halign(gtk::Align::End)
            .valign(gtk::Align::Start)
            .margin_top(4)
            .margin_end(4)
            .build();
        if let Some(place) = t.hand {
            let hand = gtk::Label::new(Some(&format!("✋{place}")));
            hand.add_css_class("video-pip-name");
            badges.append(&hand);
        }
        if t.muted && !t.screen {
            let muted = gtk::Image::from_icon_name("microphone-disabled-symbolic");
            muted.add_css_class("video-pip-name");
            muted.set_tooltip_text(Some("Микрофон выключен"));
            badges.append(&muted);
        }
        overlay.add_overlay(&badges);

        let frame = gtk::Box::builder()
            .width_request(width)
            .height_request(height)
            .overflow(gtk::Overflow::Hidden)
            .tooltip_text(if self.pinned.borrow().as_deref() == Some(t.key.as_str()) {
                "Открепить"
            } else {
                "Закрепить крупно"
            })
            .build();
        frame.add_css_class("gomon-tile");
        if width > 0 {
            // A thumbnail keeps its size; only the spotlight and the grid
            // grow with the window.
            frame.set_hexpand(false);
            frame.set_vexpand(false);
        }
        self.frames
            .borrow_mut()
            .push((t.key.clone(), frame.clone()));
        frame.append(&overlay);

        let click = gtk::GestureClick::new();
        click.connect_released({
            let stage = Rc::downgrade(self);
            let key = t.key.clone();
            move |_, _, _, _| {
                if let Some(stage) = stage.upgrade() {
                    stage.toggle_pin(&key);
                }
            }
        });
        frame.add_controller(click);
        match shape {
            Some((aspect, _)) => {
                aspect.set_child(Some(&frame));
                aspect.upcast()
            }
            None => frame.upcast(),
        }
    }

    /// What a click on a tile does: pin it to the spotlight, or unpin it.
    fn toggle_pin(self: &Rc<Self>, key: &str) {
        let pinned = self.pinned.borrow().clone();
        self.pinned
            .replace((pinned.as_deref() != Some(key)).then(|| key.to_string()));
        self.redraw_now();
    }
}

use gtk::glib;

/// Columns for a grid of `n` tiles: 1, 2×2, 3×3, then 4 wide.
fn grid_columns(n: usize) -> u32 {
    match n {
        0 | 1 => 1,
        2..=4 => 2,
        5..=9 => 3,
        _ => 4,
    }
}

/// Who is in the spotlight: a pin, else a screen (someone else's first),
/// else whoever is talking, else anyone but us.
fn spotlight_index(tiles: &[Tile], pinned: Option<&str>) -> usize {
    pinned
        .and_then(|k| tiles.iter().position(|t| t.key == k))
        .or_else(|| tiles.iter().position(|t| t.screen && !t.me))
        .or_else(|| tiles.iter().position(|t| t.screen))
        .or_else(|| tiles.iter().position(|t| t.speaking && !t.me))
        .or_else(|| tiles.iter().position(|t| !t.me))
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tile(key: &str, me: bool, screen: bool, speaking: bool) -> Tile {
        Tile {
            key: key.into(),
            name: key.into(),
            user_id: None,
            feed: None,
            screen,
            me,
            muted: false,
            speaking,
            hand: None,
        }
    }

    #[test]
    fn spotlight_prefers_pin_then_remote_screen_then_speaker() {
        let tiles = [
            tile("local:camera", true, false, true),
            tile("local:screen", true, true, false),
            tile("a:camera", false, false, false),
            tile("b:camera", false, false, true),
            tile("b:screen", false, true, false),
        ];
        assert_eq!(spotlight_index(&tiles, Some("a:camera")), 2);
        assert_eq!(spotlight_index(&tiles, Some("gone")), 4);
        assert_eq!(spotlight_index(&tiles[..4], None), 1);
        assert_eq!(spotlight_index(&tiles[2..4], None), 1);
        assert_eq!(spotlight_index(&tiles[..1], None), 0);
    }

    /// A tile click on a drawn stage: pins, redraws, unpins. It panicked
    /// with "already borrowed" when a guard outlived its statement. Needs a
    /// display (headless mutter will do); without one it says so and passes.
    #[test]
    fn clicking_a_tile_pins_and_unpins_it() {
        let ran = crate::gtk_test::run(|| {
            let stage = CallStage::new(|_| {});
            let client = mattermost_api::Client::new("https://demo.invalid").unwrap();
            let avatars = Avatars::new(client);
            let view = StageView {
                tiles: vec![
                    tile("local:camera", true, false, false),
                    tile("a:camera", false, false, true),
                    tile("b:camera", false, false, false),
                ],
                ..Default::default()
            };
            stage.update(view, &avatars);
            assert!(!stage.spotlit(), "three cameras, no screen: a grid");

            stage.toggle_pin("b:camera");
            assert_eq!(stage.pinned.borrow().as_deref(), Some("b:camera"));
            assert!(stage.spotlit());
            assert!(stage.spotlight.first_child().is_some());

            stage.toggle_pin("b:camera");
            assert_eq!(stage.pinned.borrow().as_deref(), None);
            assert!(!stage.spotlit());
        });
        if !ran {
            eprintln!("no display: tile click test skipped");
        }
    }

    #[test]
    fn the_meeting_code_copies_the_link() {
        let ran = crate::gtk_test::run(|| {
            let copied = Rc::new(Cell::new(false));
            let stage = CallStage::new({
                let copied = copied.clone();
                move |a| copied.set(a == StageAction::LinkCopied)
            });
            let client = mattermost_api::Client::new("https://demo.invalid").unwrap();
            let avatars = Avatars::new(client);
            stage.update(StageView::default(), &avatars);
            assert!(!stage.link.get_visible(), "no code, no chip");

            let url = "https://meet.example/m/abc-de-fgh";
            let view = StageView {
                link: Some(("abc-de-fgh".into(), url.into())),
                ..Default::default()
            };
            stage.update(view, &avatars);
            assert!(stage.link.get_visible());
            stage.link.emit_clicked();
            assert!(copied.get());
            let clipboard = stage.link.clipboard();
            let text = Rc::new(RefCell::new(None));
            clipboard.read_text_async(gtk::gio::Cancellable::NONE, {
                let text = text.clone();
                move |r| *text.borrow_mut() = Some(r.ok().flatten().map(|s| s.to_string()))
            });
            let ctx = glib::MainContext::default();
            while text.borrow().is_none() {
                ctx.iteration(true);
            }
            assert_eq!(text.borrow().clone().flatten().as_deref(), Some(url));
        });
        if !ran {
            eprintln!("no display: link chip test skipped");
        }
    }

    #[test]
    fn grid_fills_the_width_it_uses() {
        assert_eq!(
            [1, 2, 3, 4, 5, 9, 10].map(grid_columns),
            [1, 2, 2, 2, 3, 3, 4]
        );
    }
}
