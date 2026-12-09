//! The text field both composers are made of — the channel's and a thread's.
//!
//! A reply is a message like any other, so it is written the same way: the
//! same card, emoji button, send button, @/:/~ completion, Enter to send and
//! Shift+Enter for a new line, pasted pictures and files, a field that grows
//! with its text. Each pane adds only what is its own around it (the
//! channel's options button and edit quote).

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;

use gtk::glib;
use gtk::prelude::*;

use super::autocomplete::{Autocomplete, Query};
use super::chat::{self, RenderContext};

/// What a composer reports. Every hook is the pane's; the field only knows
/// when to call them.
pub struct ComposerHooks {
    /// The trimmed text, after the field has been cleared.
    pub on_send: Box<dyn Fn(String)>,
    pub on_complete: Box<dyn Fn(Option<Query>)>,
    /// Pasted files or a picture; `None` lets the paste through as text.
    pub on_files: Option<Box<dyn Fn(Vec<PathBuf>)>>,
    /// Up in an empty field; true when it was taken (edit the last message).
    pub on_up_when_empty: Box<dyn Fn() -> bool>,
    /// The text changed by typing (not by a restored draft): has it any?
    pub on_changed: Box<dyn Fn(bool)>,
}

pub struct ComposerField {
    /// The whole panel, as the Mattermost app draws it (shoptalk #8): the
    /// field across the top, the quick actions and Send under it.
    pub row: gtk::Box,
    /// The quick-action row under the field: `[@][/][emoji] … [send]`. A pane
    /// prepends its "+" and may add its own tools (the channel's "!").
    pub actions: gtk::Box,
    /// The @ / emoji group; a pane appends tools after them.
    pub tools: gtk::Box,
    /// The raised card holding the field; a pane may prepend a quote.
    pub card: gtk::Box,
    pub entry: gtk::TextView,
    /// The hint shown while the field is empty.
    pub hint: gtk::Label,
    pub complete: Rc<Autocomplete>,
    /// Set while text is put in programmatically, so it is not typing.
    pub restoring: Rc<RefCell<bool>>,
    /// Uploaded files waiting for the message, as chips over the field.
    pub attachments: gtk::Box,
}

impl ComposerField {
    pub fn new(
        label: &str,
        send_tooltip: &str,
        context: &Rc<RefCell<Option<RenderContext>>>,
        hooks: ComposerHooks,
    ) -> ComposerField {
        let entry = gtk::TextView::builder()
            .wrap_mode(gtk::WrapMode::WordChar)
            .accepts_tab(false)
            .hexpand(true)
            .height_request(chat::COMPOSER_MIN_CONTENT_HEIGHT)
            .top_margin(6)
            .bottom_margin(6)
            .left_margin(12)
            .right_margin(12)
            .build();
        entry.update_property(&[gtk::accessible::Property::Label(label)]);
        // A message, not a form field: the keyboard offers suggestions and
        // capitals, and its Enter key is a return arrow (#26).
        entry.set_input_purpose(gtk::InputPurpose::FreeForm);
        entry.set_input_hints(
            gtk::InputHints::SPELLCHECK
                | gtk::InputHints::WORD_COMPLETION
                | gtk::InputHints::UPPERCASE_SENTENCES
                | gtk::InputHints::EMOJI,
        );
        entry.add_css_class("message-input");

        // The frame only caps the height; the card around it draws the field.
        let (frame, hint) = chat::build_composer_frame(&entry);
        frame.add_css_class("composer-input");
        let field = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        field.append(&frame);
        let card = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .hexpand(true)
            .build();
        card.add_css_class("card");
        card.add_css_class("chat-container");
        card.append(&field);
        // A tap anywhere on the field types into it (shoptalk #11).
        super::touch_keyboard::tap_to_type(&card, &entry);
        super::touch_debug::watch_text(
            if label == "Reply" {
                "thread-reply"
            } else {
                "channel-message"
            },
            &entry,
        );

        // The Mattermost app's quick actions (shoptalk #8): @ starts a
        // mention, / a slash command (only in an empty field), the face opens
        // the emoji table. Plain icons, no button backgrounds.
        let tools = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(4)
            .build();
        tools.add_css_class("composer-tools");
        let at = tool_button("mm-at-symbolic", "Mention someone");
        at.connect_clicked({
            let entry = entry.clone();
            move |_| type_into(&entry, "@", true)
        });
        let slash = tool_button("mm-slash-box-symbolic", "Slash command");
        slash.connect_clicked({
            let entry = entry.clone();
            move |_| {
                if entry.buffer().char_count() == 0 {
                    type_into(&entry, "/", false);
                }
            }
        });
        let emoji = chat::composer_emoji_button(&entry, context);
        emoji.add_css_class("composer-tool");
        emoji.set_icon_name("mm-emoticon-symbolic");
        emoji.set_valign(gtk::Align::Center);
        tools.append(&at);
        tools.append(&slash);
        tools.append(&emoji);

        let send = gtk::Button::builder()
            .icon_name("mm-send-symbolic")
            .tooltip_text(send_tooltip)
            .valign(gtk::Align::Center)
            .halign(gtk::Align::End)
            .hexpand(true)
            .build();
        send.add_css_class("mm-send");
        send.add_css_class("empty");
        // The composer's buttons leave the focus in the field (shoptalk #21):
        // a press that took focus closed the keyboard, the window grew, the
        // button moved out from under the finger and the tap never became a
        // click, so Send needed a second tap. Mattermost and Huddle keep the
        // keyboard up through a send.
        send.set_focus_on_click(false);
        emoji.set_focus_on_click(false);
        emoji.set_can_focus(false);

        let actions = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(6)
            .build();
        actions.add_css_class("composer-actions");
        actions.append(&tools);
        actions.append(&send);

        // One raised panel across the bottom: the field on top, the actions
        // under it, as in the Mattermost app.
        let row = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .build();
        row.add_css_class("composer-row");
        row.add_css_class("mm-composer");
        row.append(&card);
        row.append(&actions);

        // Uploaded files wait here until a message carries them.
        let attachments = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(6)
            .margin_start(14)
            .margin_end(14)
            .margin_bottom(4)
            .visible(false)
            .build();

        let ComposerHooks {
            on_send,
            on_complete,
            on_files,
            on_up_when_empty,
            on_changed,
        } = hooks;

        let submit = Rc::new({
            let entry = entry.clone();
            let attachments = attachments.clone();
            move || {
                let buffer = entry.buffer();
                let text = chat::composer_buffer_text(&buffer).trim().to_string();
                // A pasted picture with nothing to say about it is a message:
                // the chips — uploaded or still on their way — decide.
                if text.is_empty() && !attachments.is_visible() {
                    return;
                }
                buffer.set_text("");
                on_send(text);
            }
        });
        // Before sending, the on-screen keyboard finishes the word being typed
        // (autocorrect, homefront #11): FinishWord, then the field is read once
        // the correction has landed (it settles for 30 ms) or 100 ms have
        // passed. A second Send meanwhile is ignored, so nothing goes twice.
        // Only on a touchscreen device; a desktop sends at once.
        let submit = {
            let send_now = submit.clone();
            let entry = entry.clone();
            let pending = Rc::new(std::cell::Cell::new(false));
            Rc::new(move || {
                if !super::has_touchscreen() {
                    send_now();
                    return;
                }
                if pending.replace(true) {
                    super::touch_debug::log("send: already finishing a word, ignored");
                    return;
                }
                let (send_now, entry, pending) = (send_now.clone(), entry.clone(), pending.clone());
                super::touch_keyboard::finish_word(move || {
                    let fired = Rc::new(std::cell::Cell::new(false));
                    let handler: Rc<RefCell<Option<glib::SignalHandlerId>>> = Rc::default();
                    let settle: Rc<RefCell<Option<glib::SourceId>>> = Rc::default();
                    let fire = {
                        let (fired, handler, settle, entry, send_now, pending) = (
                            fired.clone(),
                            handler.clone(),
                            settle.clone(),
                            entry.clone(),
                            send_now.clone(),
                            pending.clone(),
                        );
                        Rc::new(move || {
                            if fired.replace(true) {
                                return;
                            }
                            if let Some(id) = handler.borrow_mut().take() {
                                entry.buffer().disconnect(id);
                            }
                            if let Some(id) = settle.borrow_mut().take() {
                                id.remove();
                            }
                            pending.set(false);
                            send_now();
                        })
                    };
                    let id = entry.buffer().connect_changed({
                        let (fire, settle) = (fire.clone(), settle.clone());
                        move |_| {
                            if let Some(id) = settle.borrow_mut().take() {
                                id.remove();
                            }
                            let fire = fire.clone();
                            let settle2 = settle.clone();
                            *settle.borrow_mut() = Some(glib::timeout_add_local_once(
                                std::time::Duration::from_millis(30),
                                move || {
                                    settle2.borrow_mut().take();
                                    fire();
                                },
                            ));
                        }
                    });
                    *handler.borrow_mut() = Some(id);
                    glib::timeout_add_local_once(
                        std::time::Duration::from_millis(100),
                        move || fire(),
                    );
                });
            }) as Rc<dyn Fn()>
        };
        send.connect_clicked({
            let submit = submit.clone();
            let entry = entry.clone();
            move |_| {
                let had_focus = entry.has_focus();
                super::touch_debug::log(&format!("send tapped, field focused={had_focus}"));
                submit();
                // Typing goes on: the field keeps focus and the keyboard stays.
                if super::has_touchscreen() && had_focus {
                    entry.grab_focus();
                    super::touch_keyboard::osk_set_visible(true);
                }
            }
        });

        // The completion popover has first refusal on keys: Enter picks a
        // candidate when the list is open, and only sends when it is not.
        let complete = Rc::new(Autocomplete::new(&entry, on_complete));

        if let Some(on_files) = on_files {
            entry.add_controller(paste_files(Rc::new(on_files)));
        }

        let keys = gtk::EventControllerKey::new();
        keys.connect_key_pressed({
            let complete = complete.clone();
            let submit = submit.clone();
            move |controller, key, _, modifier| {
                if complete.handle_key(key) {
                    return glib::Propagation::Stop;
                }
                // Up in an empty field edits your last message, as in
                // Mattermost and Telegram.
                let empty = controller
                    .widget()
                    .and_downcast::<gtk::TextView>()
                    .is_some_and(|e| e.buffer().char_count() == 0);
                if matches!(key, gtk::gdk::Key::Up | gtk::gdk::Key::KP_Up)
                    && empty
                    && modifier.is_empty()
                    && on_up_when_empty()
                {
                    return glib::Propagation::Stop;
                }
                let enter = matches!(key, gtk::gdk::Key::Return | gtk::gdk::Key::KP_Enter);
                // With the on-screen keyboard up, Enter is a new line and only
                // the Send button sends, as in the Mattermost app (shoptalk
                // #26: a half-typed message went out on Enter). A hardware
                // keyboard keeps Enter to send, Shift+Enter for a line.
                let osk_up = super::has_touchscreen()
                    && controller
                        .widget()
                        .and_then(|w| w.root())
                        .and_downcast::<gtk::Window>()
                        .is_some_and(|w| w.height() > 0 && w.height() < 640);
                if enter && osk_up {
                    super::touch_debug::log("enter with the keyboard up: new line");
                    return glib::Propagation::Proceed;
                }
                if enter && !modifier.contains(gtk::gdk::ModifierType::SHIFT_MASK) {
                    submit();
                    glib::Propagation::Stop
                } else {
                    glib::Propagation::Proceed
                }
            }
        });
        entry.add_controller(keys);

        let restoring = Rc::new(RefCell::new(false));
        chat::picture_emoji_while_typing(&entry, context);
        let follow = {
            let send = send.clone();
            let slash = slash.clone();
            let attachments = attachments.clone();
            move |buffer: &gtk::TextBuffer| {
                // Send is muted until there is something to send; "/" only
                // starts a command at the very beginning (shoptalk #8).
                let has_text = !chat::composer_buffer_text(buffer).trim().is_empty();
                if has_text || attachments.is_visible() {
                    send.remove_css_class("empty");
                } else {
                    send.add_css_class("empty");
                }
                slash.set_sensitive(buffer.char_count() == 0);
            }
        };
        attachments.connect_visible_notify({
            let entry = entry.clone();
            let follow = follow.clone();
            move |_| follow(&entry.buffer())
        });
        entry.buffer().connect_changed({
            let restoring = restoring.clone();
            let frame = frame.clone();
            move |buffer| {
                follow(buffer);
                frame.set_height_request(chat::composer_content_height(buffer.line_count()));
                // Restoring a draft is not typing.
                if !*restoring.borrow() {
                    on_changed(buffer.char_count() > 0);
                }
            }
        });

        ComposerField {
            row,
            actions,
            tools,
            card,
            entry,
            hint,
            complete,
            restoring,
            attachments,
        }
    }

    /// Redraws the files waiting to go out with the next message.
    pub fn set_attachments(
        &self,
        files: &[(String, String)],
        on_remove: impl Fn(String) + 'static,
    ) {
        while let Some(child) = self.attachments.first_child() {
            self.attachments.remove(&child);
        }
        self.attachments.set_visible(!files.is_empty());

        let on_remove = Rc::new(on_remove);
        for (id, name) in files {
            let label = gtk::Label::builder()
                .label(name)
                .ellipsize(gtk::pango::EllipsizeMode::Middle)
                .max_width_chars(24)
                .build();
            let remove = gtk::Button::builder()
                .icon_name("window-close-symbolic")
                .tooltip_text("Remove")
                .build();
            remove.add_css_class("flat");
            remove.add_css_class("circular");
            remove.connect_clicked({
                let on_remove = on_remove.clone();
                let id = id.clone();
                move |_| on_remove(id.clone())
            });

            let chip = gtk::Box::builder()
                .orientation(gtk::Orientation::Horizontal)
                .spacing(4)
                .build();
            chip.add_css_class("attachment-chip");
            chip.append(&gtk::Image::from_icon_name("mail-attachment-symbolic"));
            chip.append(&label);
            chip.append(&remove);
            self.attachments.append(&chip);
        }
    }

    /// A file being uploaded shows as a chip that is not yet removable.
    pub fn set_uploading(&self, count: usize) {
        if count == 0 {
            return;
        }
        self.attachments.set_visible(true);
        let spinner = gtk::Spinner::new();
        spinner.start();
        let chip = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(6)
            .build();
        chip.add_css_class("attachment-chip");
        chip.append(&spinner);
        chip.append(&gtk::Label::new(Some(&match count {
            1 => "Uploading…".to_string(),
            n => format!("Uploading {n} files…"),
        })));
        self.attachments.append(&chip);
    }
}

/// Ctrl+V with an image or copied files on the clipboard attaches them.
/// Pasting a screenshot is how most images get into a chat, and the
/// alternative is saving it to disk first for no reason.
fn paste_files(on_files: Rc<Box<dyn Fn(Vec<PathBuf>)>>) -> gtk::EventControllerKey {
    let paste = gtk::EventControllerKey::new();
    // Capture, because the text view's own Ctrl+V binding would otherwise
    // take the keystroke first and paste nothing.
    paste.set_propagation_phase(gtk::PropagationPhase::Capture);
    paste.connect_key_pressed(move |controller, key, keycode, modifier| {
        let Some(widget) = controller.widget() else {
            return glib::Propagation::Proceed;
        };
        if !chat::is_paste(&widget.display(), key, keycode, modifier) {
            return glib::Propagation::Proceed;
        }
        let clipboard = widget.clipboard();
        let formats = clipboard.formats();
        // Only claim the keystroke when there really is something to attach;
        // otherwise the text paste has to go through untouched.
        if formats.contains_type(gtk::gdk::FileList::static_type()) {
            let on_files = on_files.clone();
            clipboard.read_value_async(
                gtk::gdk::FileList::static_type(),
                glib::Priority::DEFAULT,
                gtk::gio::Cancellable::NONE,
                move |result| {
                    let Ok(value) = result else { return };
                    let Ok(list) = value.get::<gtk::gdk::FileList>() else {
                        return;
                    };
                    let paths: Vec<_> = list.files().iter().filter_map(|f| f.path()).collect();
                    if !paths.is_empty() {
                        on_files(paths);
                    }
                },
            );
            return glib::Propagation::Stop;
        }
        if !formats.contains_type(gtk::gdk::Texture::static_type()) {
            return glib::Propagation::Proceed;
        }
        let on_files = on_files.clone();
        clipboard.read_texture_async(gtk::gio::Cancellable::NONE, move |result| {
            let Ok(Some(texture)) = result else { return };
            // The upload path takes paths, so the pasted image lands in a temp
            // file that the OS cleans up.
            let path =
                std::env::temp_dir().join(format!("matras-paste-{}.png", glib::monotonic_time()));
            if let Err(e) = texture.save_to_png(&path) {
                tracing::warn!(error = %e, "could not save the pasted image");
                return;
            }
            on_files(vec![path]);
        });
        glib::Propagation::Stop
    });
    paste
}

/// One of the quick actions under the field: a plain icon.
fn tool_button(icon: &str, tooltip: &str) -> gtk::Button {
    let button = gtk::Button::builder()
        .icon_name(icon)
        .tooltip_text(tooltip)
        .valign(gtk::Align::Center)
        .build();
    button.add_css_class("flat");
    button.add_css_class("composer-tool");
    // Leaves the focus, and the keyboard, with the field (shoptalk #21).
    button.set_focus_on_click(false);
    button
}

/// Types `text` at the cursor and puts the cursor in the field, with the
/// keyboard up on a phone. With `word`, a space goes first when the cursor
/// sits right after a word, so "@" starts a new one.
fn type_into(entry: &gtk::TextView, text: &str, word: bool) {
    let buffer = entry.buffer();
    let mut at = buffer.iter_at_mark(&buffer.get_insert());
    let mut before = at.clone();
    let after_word = word && before.backward_char() && !before.char().is_whitespace();
    let insert = if after_word {
        format!(" {text}")
    } else {
        text.to_string()
    };
    buffer.insert(&mut at, &insert);
    entry.grab_focus();
    super::touch_keyboard::osk_set_visible(true);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_alone_sends_and_an_empty_field_does_not() {
        let ran = crate::gtk_test::run(|| {
            let sent = Rc::new(RefCell::new(Vec::new()));
            let field = ComposerField::new(
                "Reply",
                "Reply",
                &Rc::new(RefCell::new(None)),
                ComposerHooks {
                    on_send: Box::new({
                        let sent = sent.clone();
                        move |text| sent.borrow_mut().push(text)
                    }),
                    on_complete: Box::new(|_| {}),
                    on_files: None,
                    on_up_when_empty: Box::new(|| false),
                    on_changed: Box::new(|_| {}),
                },
            );
            let send = field
                .row
                .last_child()
                .and_downcast::<gtk::Button>()
                .unwrap();
            send.emit_clicked();
            assert!(sent.borrow().is_empty(), "nothing to send");

            field.set_attachments(&[("f1".into(), "image.png".into())], |_| {});
            send.emit_clicked();
            assert_eq!(*sent.borrow(), vec![String::new()]);
        });
        if !ran {
            eprintln!("no display: composer file test skipped");
        }
    }
}
