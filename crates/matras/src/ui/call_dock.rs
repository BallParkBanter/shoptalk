//! The call dock: a strip pinned to the bottom of the sidebar for as long as
//! you are in a call.
//!
//! A call outlives the channel you started it in — you can read somewhere else
//! while it runs — so its controls cannot live in the conversation header, the
//! way they used to. They live here, where they are reachable from every
//! channel, and the dock doubles as the way back to the call's own channel.
//!
//! It is the bottom bar of the sidebar's [`adw::ToolbarView`], which is the
//! idiomatic slot for this: space is reserved rather than overlaid, the
//! separator and background come free, and it survives navigation because it
//! sits outside the content stack.

use std::cell::Cell;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::rc::Rc;

use adw::prelude::*;

use crate::avatars::Avatars;
use crate::state::SharedState;

const HAND_ICON_NAME: &str = "hand-openyay-symbolic";
const CALL_ACTIVE_CONTROL_CLASS: &str = "accent";

pub(crate) fn dock_belongs_in_chat(collapsed: bool, showing_content: bool) -> bool {
    collapsed && showing_content
}

/// What the host can do to somebody else in the call.
#[derive(Debug, Clone, Copy)]
pub enum HostAction {
    MuteOthers,
    EndCall,
    Mute,
    RequestUnmute,
    LowerHand,
    Remove,
}

pub struct CallDock {
    pub widget: gtk::Box,
    roster: gtk::Box,
    /// The participant list as one value, so voice activity does not rebuild it.
    roster_drawn: Cell<Option<u64>>,
    on_host: Rc<dyn Fn(String, HostAction)>,
    caption: gtk::Label,
    mute_others: gtk::Button,
    end_call: gtk::Button,
    avatar: adw::Avatar,
    title: gtk::Label,
    subtitle: gtk::Label,
    mute: gtk::Button,
    screen: gtk::Button,
    camera: gtk::Button,
    hand: gtk::Button,
}

impl CallDock {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        on_open: impl Fn() + 'static,
        on_expand: impl Fn() + 'static,
        on_mute: impl Fn() + 'static,
        on_screen: impl Fn() + 'static,
        on_camera: impl Fn() + 'static,
        on_hand: impl Fn() + 'static,
        on_leave: impl Fn() + 'static,
        on_host: impl Fn(String, HostAction) + 'static,
        on_host_all: impl Fn(HostAction) + 'static,
        on_react: impl Fn(String, String) + 'static,
    ) -> Self {
        let avatar = adw::Avatar::builder().size(28).build();

        let title = gtk::Label::builder()
            .xalign(0.0)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .build();
        title.add_css_class("heading");
        let subtitle = gtk::Label::builder()
            .xalign(0.0)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .build();
        subtitle.add_css_class("caption");
        subtitle.add_css_class("dim-label");

        let labels = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .valign(gtk::Align::Center)
            .hexpand(true)
            .build();
        labels.append(&title);
        labels.append(&subtitle);

        let summary_box = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(10)
            .build();
        summary_box.append(&avatar);
        summary_box.append(&labels);
        summary_box.append(&gtk::Image::from_icon_name("go-next-symbolic"));

        // The whole summary is the way back to the call's channel — a chevron
        // alone would be a very small target for the most likely click here.
        let summary = gtk::Button::builder()
            .child(&summary_box)
            .tooltip_text("К звонку")
            .hexpand(true)
            .build();
        summary.add_css_class("flat");
        summary.add_css_class("call-dock-summary");
        summary.connect_clicked(move |_| on_open());

        // Who is actually in there, with their hands and microphones. A count
        // answers "is it worth joining"; the list answers "who is that".
        let roster = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(2)
            .width_request(240)
            .build();
        let people = gtk::MenuButton::builder()
            .icon_name("system-users-symbolic")
            .tooltip_text("Кто в звонке")
            .popover(
                &gtk::Popover::builder()
                    .child(
                        &gtk::ScrolledWindow::builder()
                            .hscrollbar_policy(gtk::PolicyType::Never)
                            .propagate_natural_height(true)
                            .max_content_height(280)
                            .child(&roster)
                            .build(),
                    )
                    .build(),
            )
            .valign(gtk::Align::Center)
            .build();
        people.add_css_class("flat");
        people.add_css_class("circular");

        let summary_row = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(2)
            .build();
        // The big view: every camera as a tile, a spotlight for the screen.
        let expand = icon_button("view-fullscreen-symbolic", "Развернуть звонок", on_expand);
        expand.set_valign(gtk::Align::Center);
        summary_row.append(&summary);
        summary_row.append(&expand);
        summary_row.append(&people);

        let controls = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(2)
            .build();

        let mute = icon_button("microphone-disabled-symbolic", "Включить микрофон", on_mute);
        let screen = icon_button("video-display-symbolic", "Показать экран", on_screen);
        let camera = icon_button("camera-web-symbolic", "Включить камеру", on_camera);
        let hand = icon_button(HAND_ICON_NAME, "Поднять руку", on_hand);

        // Without the video feature there is nothing behind these two; a
        // control that can never work is not drawn rather than drawn disabled.
        #[cfg(not(feature = "video"))]
        for hidden in [&screen, &camera] {
            hidden.set_visible(false);
        }

        // A quick reaction, which is how people agree without interrupting.
        let reactions = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(2)
            .build();
        let on_react = Rc::new(on_react);
        for (name, glyph) in gomon::conf::REACTIONS {
            let button = gtk::Button::builder()
                .label(glyph)
                .tooltip_text(name)
                .build();
            button.add_css_class("flat");
            button.add_css_class("circular");
            button.connect_clicked({
                let on_react = on_react.clone();
                move |_| on_react(name.to_string(), glyph.to_string())
            });
            reactions.append(&button);
        }
        let react = gtk::MenuButton::builder()
            .icon_name("face-smile-symbolic")
            .tooltip_text("Реакция")
            .popover(&gtk::Popover::builder().child(&reactions).build())
            .build();
        react.add_css_class("flat");
        react.add_css_class("circular");
        controls.append(&react);
        for button in [&mute, &screen, &camera, &hand] {
            controls.append(button);
        }

        // Host-only, and destructive for everyone else in the call, so they
        // sit apart from the controls that only affect you.
        let on_host_all = Rc::new(on_host_all);
        let mute_others = icon_button(
            "microphone-disabled-symbolic",
            "Выключить микрофоны всем",
            {
                let on_host = on_host_all.clone();
                move || on_host(HostAction::MuteOthers)
            },
        );
        mute_others.set_visible(false);
        let end_call = icon_button(
            "window-close-symbolic",
            "Завершить звонок для всех",
            {
                let on_host = on_host_all.clone();
                move || on_host(HostAction::EndCall)
            },
        );
        end_call.add_css_class("destructive-action");
        end_call.set_visible(false);
        controls.append(&mute_others);
        controls.append(&end_call);

        let leave = icon_button("call-stop-symbolic", "Выйти из звонка", on_leave);
        leave.add_css_class("destructive-action");
        leave.set_halign(gtk::Align::End);
        leave.set_hexpand(true);
        controls.append(&leave);

        // One line, replaced as it goes: a subtitle, not a transcript. It
        // takes no space when the server is not captioning.
        let caption = gtk::Label::builder()
            .xalign(0.0)
            .wrap(true)
            .lines(2)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .visible(false)
            .build();
        caption.add_css_class("caption");
        caption.add_css_class("dim-label");

        let widget = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(4)
            .margin_top(6)
            .margin_bottom(6)
            .margin_start(6)
            .margin_end(6)
            .build();
        widget.add_css_class("call-dock");
        widget.append(&summary_row);
        widget.append(&caption);
        widget.append(&controls);

        CallDock {
            widget,
            roster,
            roster_drawn: Cell::new(None),
            on_host: Rc::new(on_host),
            mute_others,
            end_call,
            caption,
            avatar,
            title,
            subtitle,
            mute,
            screen,
            camera,
            hand,
        }
    }

    /// Populates the dock with deterministic controls for issue screenshots.
    pub fn show_demo_preview(&self, hand_raised: bool) {
        self.title.set_text("Sara Okafor говорит");
        self.subtitle.set_text("Development · 3 участника");
        set_state(
            &self.mute,
            true,
            ("audio-input-microphone-symbolic", "Выключить микрофон"),
            CALL_ACTIVE_CONTROL_CLASS,
        );
        set_state(
            &self.screen,
            true,
            ("video-display-symbolic", "Остановить показ экрана"),
            CALL_ACTIVE_CONTROL_CLASS,
        );
        set_state(
            &self.camera,
            true,
            ("camera-web-symbolic", "Выключить камеру"),
            CALL_ACTIVE_CONTROL_CLASS,
        );
        let (icon, tooltip, flat) = hand_button_appearance(hand_raised);
        set_state(&self.hand, hand_raised, (icon, tooltip), "suggested-action");
        if flat {
            self.hand.add_css_class("flat");
        } else {
            self.hand.remove_css_class("flat");
        }
        self.widget.set_visible(true);
    }

    /// Shows one line of live transcription, or clears it.
    pub fn set_caption(&self, who: &str, text: &str) {
        let show = !text.trim().is_empty();
        self.caption.set_visible(show);
        if show {
            // A reaction arrives with no words around it, so it reads better
            // as "Anna 👏" than as "Anna: 👏".
            let separator = if who.is_empty() { "" } else { " " };
            self.caption.set_text(&format!("{who}{separator}{text}"));
        }
    }

    /// Fills the dock in from the call we are in. Returns whether there is one
    /// — the caller reveals or hides the bar on that.
    pub fn refresh(&self, state: &SharedState, avatars: &Avatars) -> bool {
        let st = state.borrow();
        let Some(call) = st.call.as_ref() else {
            return false;
        };

        // LiveKit names us among the speakers too; the dock is about the
        // others, so a quiet call falls back to the channel.
        let speaker = call.speaking.iter().find_map(|id| call.peer(id));
        match speaker {
            Some(peer) => {
                avatars.apply(
                    &self.avatar,
                    peer.user_id.as_deref().unwrap_or_default(),
                    &peer.name,
                );
                self.title.set_text(&format!("{} говорит", peer.name));
            }
            None => {
                self.avatar.set_show_initials(false);
                self.avatar.set_custom_image(None::<&gtk::gdk::Paintable>);
                self.avatar.set_icon_name(Some("audio-headphones-symbolic"));
                self.title.set_text("В звонке");
            }
        }

        let channel = st
            .channel(&call.channel_id)
            .map(|c| st.channel_title(c))
            .unwrap_or_else(|| "a channel".to_string());
        let subtitle = if call.reconnecting {
            format!("{channel} · Переподключение…")
        } else {
            let sharing = if call.people.iter().any(|p| p.screen) {
                " · показ экрана"
            } else {
                ""
            };
            format!(
                "{channel} · {} {}{sharing}",
                call.people.len() + 1,
                super::plural_ru(call.people.len() + 1, "участник", "участника", "участников")
            )
        };
        self.subtitle.set_text(&subtitle);

        self.refresh_roster(&st, avatars, call);

        self.mute_others.set_visible(call.can.mute_all);
        self.end_call.set_visible(call.host);

        set_state(
            &self.mute,
            !call.muted,
            if call.muted {
                ("microphone-disabled-symbolic", "Включить микрофон")
            } else {
                ("audio-input-microphone-symbolic", "Выключить микрофон")
            },
            CALL_ACTIVE_CONTROL_CLASS,
        );
        set_state(
            &self.screen,
            call.screen.is_some(),
            (
                "video-display-symbolic",
                if call.screen.is_some() {
                    "Остановить показ экрана"
                } else {
                    "Показать экран"
                },
            ),
            CALL_ACTIVE_CONTROL_CLASS,
        );
        set_state(
            &self.camera,
            call.camera.is_some(),
            (
                "camera-web-symbolic",
                if call.camera.is_some() {
                    "Выключить камеру"
                } else {
                    "Включить камеру"
                },
            ),
            CALL_ACTIVE_CONTROL_CLASS,
        );
        // Your own hand: the button reflects whether it is up, since you
        // cannot see yourself in the roster otherwise.
        let my_hand = call
            .hands
            .iter()
            .any(|id| id == call.session.connection_id());
        let (hand_icon, hand_tooltip, hand_flat) = hand_button_appearance(my_hand);
        set_state(
            &self.hand,
            my_hand,
            (hand_icon, hand_tooltip),
            "suggested-action",
        );
        if hand_flat {
            self.hand.add_css_class("flat");
        } else {
            self.hand.remove_css_class("flat");
        }
        self.hand.set_visible(call.can.raise_hand);
        true
    }
}

impl CallDock {
    /// Redraws the participant list: face, name, and whatever is true of them
    /// right now — talking, hand up, muted, camera, screen.
    fn refresh_roster(
        &self,
        st: &crate::state::AppState,
        avatars: &Avatars,
        call: &crate::state::ActiveCall,
    ) {
        // Voice activity arrives continuously while somebody talks. Rebuilding
        // takes the row out from under the pointer for a list that usually
        // did not change, so it is redrawn only when its content did.
        let talking = call.speaking.iter().find(|id| call.peer(id).is_some());
        let signature = {
            let mut hash = DefaultHasher::new();
            call.channel_id.hash(&mut hash);
            for peer in &call.people {
                peer.connection_id.hash(&mut hash);
                peer.name.hash(&mut hash);
                peer.user_id.hash(&mut hash);
                (peer.muted, peer.camera, peer.screen).hash(&mut hash);
            }
            call.hands.hash(&mut hash);
            talking.hash(&mut hash);
            (call.can.mute_other, call.can.lower_other_hand).hash(&mut hash);
            (call.can.request_unmute, call.host).hash(&mut hash);
            hash.finish()
        };
        if self.roster_drawn.get() == Some(signature) {
            return;
        }
        self.roster_drawn.set(Some(signature));

        while let Some(child) = self.roster.first_child() {
            self.roster.remove(&child);
        }

        // Ourselves first, so the list adds up to the count in the subtitle.
        let me = st.display_name(&st.me);
        let mine = crate::state::CallPeer {
            connection_id: call.session.connection_id().to_string(),
            name: format!("{me} (вы)"),
            user_id: Some(st.me.id.clone()),
            muted: call.muted,
            camera: call.camera.is_some(),
            screen: call.screen.is_some(),
        };
        for peer in std::iter::once(&mine).chain(&call.people) {
            let avatar = adw::Avatar::builder().size(24).build();
            avatars.apply(
                &avatar,
                peer.user_id.as_deref().unwrap_or_default(),
                &peer.name,
            );

            let label = gtk::Label::builder()
                .label(&peer.name)
                .xalign(0.0)
                .hexpand(true)
                .ellipsize(gtk::pango::EllipsizeMode::End)
                .build();

            let row = gtk::Box::builder()
                .orientation(gtk::Orientation::Horizontal)
                .spacing(8)
                .build();
            row.append(&avatar);
            row.append(&label);

            // A raised hand is a request and outranks the rest.
            if let Some(place) = call.hands.iter().position(|id| id == &peer.connection_id) {
                let hand = gtk::Label::new(Some(&format!("✋{}", place + 1)));
                hand.set_tooltip_text(Some("Хочет говорить"));
                row.append(&hand);
            }
            if peer.screen {
                let sharing = gtk::Image::from_icon_name("video-display-symbolic");
                sharing.add_css_class("accent");
                sharing.set_tooltip_text(Some("Показывает экран"));
                row.append(&sharing);
            }
            if peer.camera {
                let camera = gtk::Image::from_icon_name("camera-web-symbolic");
                camera.set_tooltip_text(Some("Камера включена"));
                row.append(&camera);
            }
            if talking == Some(&peer.connection_id) {
                let speaking = gtk::Image::from_icon_name("audio-input-microphone-symbolic");
                speaking.add_css_class("success");
                speaking.set_tooltip_text(Some("Говорит"));
                row.append(&speaking);
            } else if peer.muted {
                let muted = gtk::Image::from_icon_name("microphone-disabled-symbolic");
                muted.add_css_class("dim-label");
                muted.set_tooltip_text(Some("Микрофон выключен"));
                row.append(&muted);
            }

            // Moderation, on the people it applies to, as far as the server
            // says we may. Never on our own row: that is the dock's buttons.
            if peer.connection_id != mine.connection_id {
                let mut controls = Vec::new();
                if call.can.mute_other && !peer.muted {
                    controls.push((
                        "microphone-disabled-symbolic",
                        "Выключить микрофон",
                        HostAction::Mute,
                    ));
                }
                if call.can.request_unmute && peer.muted {
                    controls.push((
                        "audio-input-microphone-symbolic",
                        "Попросить включить микрофон",
                        HostAction::RequestUnmute,
                    ));
                }
                if call.can.lower_other_hand && call.hands.contains(&peer.connection_id) {
                    controls.push((HAND_ICON_NAME, "Опустить руку", HostAction::LowerHand));
                }
                if call.host {
                    controls.push((
                        "list-remove-symbolic",
                        "Удалить из звонка",
                        HostAction::Remove,
                    ));
                }
                for (icon, tooltip, action) in controls {
                    let button = gtk::Button::builder()
                        .tooltip_text(tooltip)
                        .valign(gtk::Align::Center)
                        .build();
                    apply_named_icon(&button, icon);
                    button.add_css_class("flat");
                    button.add_css_class("circular");
                    button.connect_clicked({
                        let on_host = self.on_host.clone();
                        let target = peer.connection_id.clone();
                        move |_| on_host(target.clone(), action)
                    });
                    row.append(&button);
                }
            }

            self.roster.append(&row);
        }
    }
}

fn icon_button(icon: &str, tooltip: &str, on_click: impl Fn() + 'static) -> gtk::Button {
    let button = gtk::Button::builder().tooltip_text(tooltip).build();
    apply_named_icon(&button, icon);
    button.add_css_class("flat");
    button.add_css_class("circular");
    button.connect_clicked(move |_| on_click());
    button
}

fn set_state(button: &gtk::Button, on: bool, look: (&str, &str), class: &str) {
    apply_named_icon(button, look.0);
    button.set_tooltip_text(Some(look.1));
    if on {
        button.add_css_class(class);
    } else {
        button.remove_css_class(class);
    }
}

pub(super) fn apply_named_icon(button: &gtk::Button, icon: &str) {
    if icon == HAND_ICON_NAME
        && gtk::gdk::Display::default()
            .is_some_and(|display| !gtk::IconTheme::for_display(&display).has_icon(HAND_ICON_NAME))
    {
        // Only once: a new child is a relayout, and this runs on every
        // refresh of the call.
        if !button.child().is_some_and(|c| c.is::<gtk::Label>()) {
            button.set_icon_name("");
            button.set_child(Some(&gtk::Label::new(Some("✋"))));
        }
    } else {
        button.set_icon_name(icon);
    }
}

fn hand_button_appearance(raised: bool) -> (&'static str, &'static str, bool) {
    (
        HAND_ICON_NAME,
        if raised {
            "Опустить руку"
        } else {
            "Поднять руку"
        },
        !raised,
    )
}

#[cfg(test)]
mod hand_button_tests {
    use super::hand_button_appearance;

    #[test]
    fn raised_hand_uses_the_hand_icon_and_a_visible_active_button() {
        assert_eq!(
            hand_button_appearance(true),
            ("hand-openyay-symbolic", "Опустить руку", false)
        );
    }

    #[test]
    fn lowered_hand_keeps_the_flat_raise_action() {
        assert_eq!(
            hand_button_appearance(false),
            ("hand-openyay-symbolic", "Поднять руку", true)
        );
    }
}

#[cfg(test)]
mod active_control_tests {
    use super::CALL_ACTIVE_CONTROL_CLASS;

    #[test]
    fn active_call_controls_use_a_coloured_icon_without_a_white_suggested_action_fill() {
        assert_eq!(CALL_ACTIVE_CONTROL_CLASS, "accent");
    }
}

#[cfg(test)]
mod dock_location_tests {
    use super::dock_belongs_in_chat;

    #[test]
    fn mobile_dock_follows_the_visible_page() {
        assert!(!dock_belongs_in_chat(true, false));
        assert!(dock_belongs_in_chat(true, true));
        assert!(!dock_belongs_in_chat(false, true));
    }
}
