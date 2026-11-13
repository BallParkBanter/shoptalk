//! Extensions of the big call view, for parity with meeting-web and the
//! mobile client (matras-mobile `native/sheets.tsx`, `moderation.tsx`,
//! `recording.tsx`, `phone.tsx`, `call_core/*`): the meeting chat, people
//! with the lobby and moderation, invitations, the guest link and the door,
//! recording, phone lines, server notices and flying reactions.
//!
//! Everything hangs off the stage's extension points (`gomon_stage.rs`): a
//! side panel (a stack of pages), header buttons with badges, the "more"
//! menu, and overlays over the tiles. The widgets are built once; the call
//! they talk about is [`Cur`], replaced on every join.
//!
//! The media API's snapshot is the truth. Commands do not patch local state:
//! the server wakes the event stream, the session re-reads the snapshot, and
//! [`Ui::gomon_snapshot`] redraws. The chat is re-read (`after_rev`) on the
//! same wake-up, as the web's ChatStore is.
//!
//! Texts are Russian, as in meeting-web and the mobile call screen.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashSet};
use std::future::Future;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::rc::{Rc, Weak};

use adw::prelude::*;
use gomon::media::{Call, ChatFilesPolicy, ChatMessage, DialTarget, Directory, Leg, MediaApi};
use gomon::{GomonError, ServerMsg};
use gtk::{gio, glib};

use super::call_dock::HostAction;
use super::Ui;
use crate::runtime;

// ------------------------------------------------------------------- texts

/// Russian text for a media API error code (`call_core/errors.ts`). A
/// server message that is already Russian is shown as is.
fn human(code: &str, message: &str) -> String {
    if message.chars().any(|c| matches!(c, 'А'..='я' | 'Ё' | 'ё')) {
        return message.to_string();
    }
    let ru = match code {
        "validation" => "Проверьте введённые данные.",
        "conflict" => "Действие конфликтует с текущим состоянием. Обновите и попробуйте снова.",
        "version_conflict" => "Данные изменил кто-то другой. Обновите.",
        "gone" => "Это больше недоступно.",
        "forbidden" => "Недостаточно прав для этого действия.",
        "not_found" => "Не найдено.",
        "unauthenticated" | "unauthorized" => "Сеанс истёк — войдите снова.",
        "unavailable" => "Сервис временно недоступен. Попробуйте позже.",
        "rate_limited" => "Слишком много попыток. Подождите немного.",
        "invalid_transition" => "Сейчас это действие недоступно.",
        "internal" => "Внутренняя ошибка. Попробуйте ещё раз.",
        "upstream" => "Внешний сервис не ответил. Попробуйте позже.",
        "too_large" => "Файл слишком большой.",
        "unsupported_media_type" => "Неподдерживаемый формат файла.",
        "idempotency_mismatch" => "Повторный запрос не совпал с исходным. Обновите.",
        "network" => "Нет связи с сервером.",
        _ if message.is_empty() => "Что-то пошло не так.",
        _ => return message.to_string(),
    };
    ru.to_string()
}

/// What to tell people about a failed call command (`humanError`).
pub(super) fn human_error(e: &GomonError) -> String {
    match e {
        GomonError::Media { code, message, .. } => human(code, message),
        GomonError::Http(_) => human("network", ""),
        other => other.to_string(),
    }
}

/// Why the call is over for us, by the server's final connection state.
pub(super) fn ended_text(reason: &str) -> &'static str {
    match reason {
        "REMOVED" => "Вас удалили из звонка",
        "AUTH_REVOKED" => "Доступ к звонку отозван",
        "DISCONNECTED" => "Связь со звонком потеряна",
        "MEDIA_FAILED" => "Не удалось подключить звук и видео: возможно, сеть блокирует звонки",
        _ => "Звонок завершён",
    }
}

/// Chat and file errors (`call_core/chat.ts` `chatError`).
fn chat_error(e: &GomonError, max_bytes: u64) -> String {
    let (code, raw) = match e {
        GomonError::Media { code, message, .. } => (code.as_str(), message.as_str()),
        _ => return human_error(e),
    };
    let text = match code {
        "executable" => "Исполняемые файлы и скрипты отправлять нельзя.",
        "forbidden_type" => "Этот тип файла не разрешён политикой организации.",
        "type_mismatch" => "Содержимое файла не совпадает с его расширением.",
        "too_large" if max_bytes > 0 => {
            return format!("Файл больше допустимого размера ({}).", fmt_size(max_bytes))
        }
        "too_large" => "Файл слишком большой.",
        "infected" => "Антивирус обнаружил угрозу в файле — он не отправлен.",
        "files_disabled" => "Отправка файлов отключена политикой организации.",
        "scanner_unavailable" => "Проверка файлов временно недоступна. Попробуйте позже.",
        "quota_exceeded" => "Хранилище файлов этой встречи заполнено.",
        "rate_limited" => "Слишком часто. Подождите несколько секунд.",
        "invalid_transition" => "Встреча уже завершена — писать в чат нельзя.",
        "validation" if raw.contains("longer") => "Сообщение слишком длинное.",
        "validation" if raw.contains("empty") => "Пустое сообщение.",
        "validation" => "Проверьте сообщение.",
        _ => return human_error(e),
    };
    text.to_string()
}

/// Dial and phone-line errors (`call_core/sip.ts` `sipError`).
fn sip_error(e: &GomonError) -> String {
    let text = match e.code() {
        Some("sip_destination_forbidden") => "Этот номер не входит в разрешённые направления.",
        Some("sip_quota_exceeded") => "Превышена квота исходящих звонков.",
        Some("sip_lines_busy") => "Все телефонные линии заняты.",
        Some("sip_no_trunk") => "Телефония не настроена администратором.",
        Some("forbidden") => "Звонить на телефоны могут только ведущие.",
        Some("validation") => "Проверьте номер.",
        _ => return human_error(e),
    };
    text.to_string()
}

/// A phone leg's state → label and a style class for its tone.
fn leg_state(state: &str) -> (&str, &'static str) {
    match state {
        "REQUESTED" => ("Запрос…", ""),
        "VALIDATING" => ("Проверка…", ""),
        "DIALING" => ("Набор номера", "accent"),
        "RINGING" => ("Звонит", "accent"),
        "ANSWERED" => ("На связи", "success"),
        "BUSY" => ("Занято", "warning"),
        "NO_ANSWER" => ("Не ответил", "warning"),
        "FAILED" => ("Не удалось", "error"),
        "CANCELLING" => ("Отмена…", ""),
        "CANCELLED" => ("Отменён", ""),
        "UNKNOWN_OUTCOME" => ("Исход неизвестен", "error"),
        "HANGING_UP" => ("Кладём трубку…", ""),
        "HUNG_UP" => ("Завершён", ""),
        "REJECTED" => ("Отклонён", "error"),
        "IVR" => ("В голосовом меню", "accent"),
        "WAITING_LOBBY" => ("Ждёт в лобби", "warning"),
        "CONNECTING" => ("Подключается", "accent"),
        other => (other, ""),
    }
}

fn invitation_state(state: &str) -> &'static str {
    match state {
        "ACCEPTED" => "принял",
        "DECLINED" => "отклонил",
        "EXPIRED" | "MISSED" => "не ответил",
        "BUSY" => "занят",
        "CANCELLED" => "отменено",
        "FAILED" => "не доставлено",
        _ => "вызов…",
    }
}

fn retention_label(r: &str) -> &str {
    match r {
        "unlimited" => "Без ограничения",
        "365d" => "1 год",
        "90d" => "90 дней",
        "30d" => "30 дней",
        other => other,
    }
}

/// How a stopped recording ended, said honestly (`recOutcome`).
fn rec_outcome(state: &str, reason: Option<&str>) -> String {
    let reason = reason.unwrap_or_default();
    match state {
        "READY" => "Запись сохранена — она в разделе «Записи»".into(),
        "PARTIAL" => format!("Запись прервалась и сохранена частично: {reason}"),
        "FAILED" => format!("Запись не удалась: {reason}"),
        _ => "Запись остановлена".into(),
    }
}

fn fmt_size(b: u64) -> String {
    const MB: u64 = 1 << 20;
    if b >= 10 * MB {
        format!("{} МБ", b / MB)
    } else if b >= MB {
        format!("{:.1} МБ", b as f64 / MB as f64)
    } else if b >= 1024 {
        format!("{} КБ", (b as f64 / 1024.0).round())
    } else {
        format!("{b} Б")
    }
}

fn fmt_clock(secs: i64) -> String {
    let (h, m, s) = (secs / 3600, secs / 60 % 60, secs % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

/// Pango markup for a chat message: escaped, links clickable, our own
/// `@username` bold.
fn chat_markup(text: &str, me: &str) -> String {
    let mut out = String::new();
    let mut word = String::new();
    let flush = |word: &mut String, out: &mut String| {
        if word.is_empty() {
            return;
        }
        let esc = glib::markup_escape_text(word);
        if word.starts_with("https://") || word.starts_with("http://") {
            out.push_str(&format!("<a href=\"{esc}\">{esc}</a>"));
        } else if !me.is_empty()
            && word.trim_end_matches([',', '.', '!', '?', ':']) == format!("@{me}")
        {
            out.push_str(&format!("<b>{esc}</b>"));
        } else {
            out.push_str(&esc);
        }
        word.clear();
    };
    for c in text.chars() {
        if c.is_whitespace() {
            flush(&mut word, &mut out);
            out.push(c);
        } else {
            word.push(c);
        }
    }
    flush(&mut word, &mut out);
    out
}

fn local_time(iso: &str) -> String {
    glib::DateTime::from_iso8601(iso, None)
        .and_then(|t| t.to_local())
        .and_then(|t| t.format("%H:%M"))
        .map(|s| s.to_string())
        .unwrap_or_default()
}

fn unix_of(iso: &str) -> Option<i64> {
    glib::DateTime::from_iso8601(iso, None)
        .ok()
        .map(|t| t.to_unix())
}

// ----------------------------------------------------------------- widgets

const CSS: &str = "
.gomon-rec { background: #c01c28; color: white; border-radius: 999px; padding: 2px 10px; font-weight: bold; font-size: 0.9em; }
.gomon-rec.pending { background: #77767b; }
.gomon-badge { background: @accent_bg_color; color: @accent_fg_color; border-radius: 999px; min-width: 14px; min-height: 14px; padding: 0 3px; font-size: 0.7em; font-weight: bold; }
.gomon-badge.mention { background: @error_bg_color; color: @error_fg_color; }
.gomon-knock { padding: 6px 6px 6px 14px; border-radius: 14px; }
.gomon-fly { font-size: 1.5em; padding: 2px 10px; border-radius: 999px; animation: gomon-fly 3s ease-out forwards; }
@keyframes gomon-fly { from { opacity: 1; margin-bottom: 0; } 70% { opacity: 1; } to { opacity: 0; margin-bottom: 220px; } }
.gomon-msg { padding: 2px 6px; }
.gomon-msg.mention { background: alpha(@accent_bg_color, 0.15); border-radius: 8px; }
.gomon-section { font-weight: bold; font-size: 0.85em; margin-top: 10px; }
";

fn label(text: &str) -> gtk::Label {
    gtk::Label::builder()
        .label(text)
        .xalign(0.0)
        .wrap(true)
        .wrap_mode(gtk::pango::WrapMode::WordChar)
        .build()
}

/// A name: one line, ellipsized rather than wrapped mid-word.
fn one_line(text: &str) -> gtk::Label {
    gtk::Label::builder()
        .label(text)
        .xalign(0.0)
        .ellipsize(gtk::pango::EllipsizeMode::End)
        .build()
}

fn dim(text: &str) -> gtk::Label {
    let l = label(text);
    l.add_css_class("dim-label");
    l.add_css_class("caption");
    l
}

fn section(text: &str) -> gtk::Label {
    let l = label(text);
    l.add_css_class("gomon-section");
    l.add_css_class("dim-label");
    l
}

fn vbox(spacing: i32) -> gtk::Box {
    gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(spacing)
        .build()
}

fn hbox(spacing: i32) -> gtk::Box {
    gtk::Box::builder().spacing(spacing).build()
}

fn clear(b: &gtk::Box) {
    while let Some(c) = b.first_child() {
        b.remove(&c);
    }
}

fn button(text: &str, on_click: impl Fn() + 'static) -> gtk::Button {
    let b = gtk::Button::with_label(text);
    b.connect_clicked(move |_| on_click());
    b
}

/// An icon button with a count in its corner.
fn badge_button(icon: &str, tooltip: &str) -> (gtk::Button, gtk::Label) {
    let badge = gtk::Label::builder()
        .halign(gtk::Align::End)
        .valign(gtk::Align::Start)
        .visible(false)
        .can_target(false)
        .build();
    badge.add_css_class("gomon-badge");
    let overlay = gtk::Overlay::builder()
        .child(&gtk::Image::from_icon_name(icon))
        .build();
    overlay.add_overlay(&badge);
    let b = gtk::Button::builder()
        .child(&overlay)
        .tooltip_text(tooltip)
        .build();
    b.update_property(&[gtk::accessible::Property::Label(tooltip)]);
    (b, badge)
}

fn scrolled(child: &impl IsA<gtk::Widget>) -> gtk::ScrolledWindow {
    gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .vexpand(true)
        .child(child)
        .build()
}

/// A page body with the standard padding.
fn page() -> gtk::Box {
    let b = vbox(6);
    b.set_margin_start(12);
    b.set_margin_end(12);
    b.set_margin_top(6);
    b.set_margin_bottom(12);
    b
}

// ------------------------------------------------------------------- state

/// What a "more" menu item does.
type MenuHandler = Box<dyn Fn(&Rc<Ui>)>;

/// The call the panels talk about.
#[derive(Clone)]
struct Cur {
    api: MediaApi,
    call_id: String,
    /// Our connection id.
    me: String,
}

/// Whatever state the extensions keep, on `Ui::gomon`.
#[derive(Default)]
pub(super) struct Panels {
    ext: RefCell<Option<Rc<Ext>>>,
}

struct Ext {
    /// For redraws that start from `&Ui` (`gomon_refresh`).
    ui: Weak<Ui>,
    cur: RefCell<Option<Cur>>,
    snapshot: RefCell<Option<Call>>,

    stack: gtk::Stack,
    title: gtk::Label,

    // chat
    chat_list: gtk::Box,
    chat_scroll: gtk::ScrolledWindow,
    chat_empty: gtk::Label,
    entry: gtk::Entry,
    attach: gtk::Button,
    send: gtk::Button,
    composer: gtk::Box,
    pending_row: gtk::Box,
    pending_label: gtk::Label,
    chat_error: gtk::Label,
    msgs: RefCell<BTreeMap<i64, ChatMessage>>,
    rev: Cell<i64>,
    loaded: Cell<bool>,
    seen_rev: Cell<i64>,
    unread: Cell<u32>,
    mentioned: Cell<bool>,
    policy: RefCell<ChatFilesPolicy>,
    chat_busy: Cell<bool>,
    chat_again: Cell<bool>,
    pending: RefCell<Option<gio::File>>,
    sending: Cell<bool>,

    // people
    people: gtk::Box,
    people_drawn: Cell<Option<u64>>,

    // invite
    invite_search: gtk::SearchEntry,
    invite_list: gtk::Box,
    invited: RefCell<HashSet<String>>,

    // access
    access: gtk::Box,
    guest: RefCell<Option<(String, String)>>,

    // phone
    phone_info: gtk::Box,
    phone_dial: gtk::Box,
    phone_only_host: gtk::Label,
    phone_number: gtk::Entry,
    phone_search: gtk::SearchEntry,
    phone_dir: gtk::Box,
    phone_error: gtk::Label,
    phone_legs: gtk::Box,
    /// Tones into the call, while a phone line is up (`phone.tsx` `Tones`).
    phone_tones: gtk::Box,
    phone_sent: gtk::Label,

    // header and overlays
    chat_badge: gtk::Label,
    people_badge: gtk::Label,
    rec: gtk::Label,
    knock: gtk::FlowBox,
    knock_label: gtk::Label,
    knock_admit: gtk::Button,
    reactions: gtk::Box,
    menu: gio::Menu,
    menu_drawn: Cell<Option<u64>>,
    /// The recording id last seen; outer `None` until the first snapshot.
    rec_seen: RefCell<Option<Option<String>>>,
    knocked: RefCell<HashSet<String>>,
    autopanel: Cell<bool>,
}

impl Ext {
    fn cur(&self) -> Option<Cur> {
        self.cur.borrow().clone()
    }

    fn reset_chat(&self) {
        self.msgs.borrow_mut().clear();
        self.rev.set(0);
        self.loaded.set(false);
        self.seen_rev.set(0);
        self.unread.set(0);
        self.mentioned.set(false);
        self.pending.replace(None);
        self.pending_row.set_visible(false);
        self.chat_error.set_visible(false);
        clear(&self.chat_list);
    }
}

impl Ui {
    fn ext(&self) -> Option<Rc<Ext>> {
        self.gomon.ext.borrow().clone()
    }

    fn cur(&self) -> Option<Cur> {
        self.ext().and_then(|e| e.cur())
    }

    /// Runs a media API call off the main thread; an error becomes a toast.
    fn gomon_run<T, F>(self: &Rc<Self>, fut: F, ok: impl FnOnce(&Rc<Ui>, T) + 'static)
    where
        T: Send + 'static,
        F: Future<Output = gomon::Result<T>> + Send + 'static,
    {
        let ui = self.clone();
        runtime::spawn(fut, move |r| match r {
            Ok(v) => ok(&ui, v),
            Err(e) => {
                tracing::debug!(error = %e, "gomon command failed");
                ui.toast(&human_error(&e));
            }
        });
    }

    fn copy_text(&self, text: &str) {
        self.window.clipboard().set_text(text);
        self.toast("Скопировано");
    }

    fn open_url(&self, url: &str) {
        gtk::UriLauncher::new(url).launch(Some(&self.window), None::<&gio::Cancellable>, |r| {
            if let Err(e) = r {
                tracing::debug!(error = %e, "could not open a link");
            }
        });
    }

    // ---------------------------------------------------------- building

    /// Once, when the window is built.
    pub(super) fn gomon_panels_init(self: &Rc<Self>) {
        if let Some(display) = gtk::gdk::Display::default() {
            let css = gtk::CssProvider::new();
            css.load_from_string(CSS);
            gtk::style_context_add_provider_for_display(
                &display,
                &css,
                gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
            );
        }

        // --- side panel: a header with the page title, then a stack
        let title = gtk::Label::builder()
            .hexpand(true)
            .xalign(0.0)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .build();
        title.add_css_class("heading");
        let close = gtk::Button::from_icon_name("window-close-symbolic");
        close.set_tooltip_text(Some("Закрыть"));
        close.add_css_class("flat");
        close.connect_clicked({
            let ui = self.clone();
            move |_| ui.stage.show_side_panel(false)
        });
        let head = hbox(6);
        head.set_margin_start(12);
        head.set_margin_end(6);
        head.set_margin_top(6);
        head.set_margin_bottom(6);
        head.append(&title);
        head.append(&close);
        let stack = gtk::Stack::builder()
            .transition_type(gtk::StackTransitionType::Crossfade)
            .vexpand(true)
            .build();
        let root = vbox(0);
        root.append(&head);
        root.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
        root.append(&stack);

        // --- chat
        let chat_list = vbox(4);
        chat_list.set_margin_start(8);
        chat_list.set_margin_end(8);
        chat_list.set_margin_top(6);
        chat_list.set_margin_bottom(6);
        let chat_empty = dim("Сообщений пока нет. Их увидят все участники встречи.");
        chat_empty.set_margin_start(12);
        chat_empty.set_margin_end(12);
        chat_empty.set_margin_top(12);
        let chat_column = vbox(0);
        chat_column.append(&chat_empty);
        chat_column.append(&chat_list);
        let chat_scroll = scrolled(&chat_column);
        let chat_error = label("");
        chat_error.add_css_class("error");
        chat_error.set_visible(false);
        chat_error.set_margin_start(12);
        chat_error.set_margin_end(12);
        let pending_label = gtk::Label::builder()
            .xalign(0.0)
            .hexpand(true)
            .ellipsize(gtk::pango::EllipsizeMode::Middle)
            .build();
        let pending_remove = gtk::Button::from_icon_name("window-close-symbolic");
        pending_remove.add_css_class("flat");
        pending_remove.set_tooltip_text(Some("Убрать файл"));
        pending_remove.connect_clicked({
            let ui = self.clone();
            move |_| {
                if let Some(ext) = ui.ext() {
                    ext.pending.replace(None);
                    ext.pending_row.set_visible(false);
                    ext.chat_error.set_visible(false);
                }
            }
        });
        let pending_row = hbox(6);
        pending_row.set_margin_start(12);
        pending_row.set_margin_end(6);
        pending_row.append(&gtk::Image::from_icon_name("mail-attachment-symbolic"));
        pending_row.append(&pending_label);
        pending_row.append(&pending_remove);
        pending_row.set_visible(false);
        let attach = gtk::Button::from_icon_name("mail-attachment-symbolic");
        attach.set_tooltip_text(Some("Прикрепить файл"));
        attach.add_css_class("flat");
        attach.connect_clicked({
            let ui = self.clone();
            move |_| ui.pick_chat_file()
        });
        let entry = gtk::Entry::builder()
            .placeholder_text("Сообщение")
            .hexpand(true)
            .max_length(4000)
            .build();
        entry.connect_activate({
            let ui = self.clone();
            move |_| ui.send_chat()
        });
        let send = gtk::Button::from_icon_name(super::chat::COMPOSER_SEND_ICON);
        send.set_tooltip_text(Some("Отправить"));
        send.add_css_class("suggested-action");
        send.add_css_class("circular");
        send.connect_clicked({
            let ui = self.clone();
            move |_| ui.send_chat()
        });
        let composer = hbox(6);
        composer.set_margin_start(6);
        composer.set_margin_end(6);
        composer.set_margin_top(6);
        composer.set_margin_bottom(6);
        composer.append(&attach);
        composer.append(&entry);
        composer.append(&send);
        let chat_page = vbox(4);
        chat_page.append(&chat_scroll);
        chat_page.append(&chat_error);
        chat_page.append(&pending_row);
        chat_page.append(&composer);
        stack.add_titled(&chat_page, Some("chat"), "Чат");

        // --- people
        let people = page();
        stack.add_titled(&scrolled(&people), Some("people"), "Участники");

        // --- invite
        let invite_search = gtk::SearchEntry::builder()
            .placeholder_text("Поиск")
            .search_delay(200)
            .build();
        invite_search.connect_search_changed({
            let ui = self.clone();
            move |e| ui.load_invitees(&e.text())
        });
        let invite_list = vbox(4);
        let invite_page = page();
        invite_page.append(&invite_search);
        invite_page.append(&invite_list);
        stack.add_titled(&scrolled(&invite_page), Some("invite"), "Пригласить");

        // --- access
        let access = page();
        stack.add_titled(
            &scrolled(&access),
            Some("access"),
            "Гостевая ссылка и доступ",
        );

        // --- phone
        let phone_info = vbox(4);
        let phone_number = gtk::Entry::builder()
            .placeholder_text("Номер телефона")
            .input_purpose(gtk::InputPurpose::Phone)
            .hexpand(true)
            .build();
        let dial = {
            let ui = self.clone();
            move || {
                let Some(ext) = ui.ext() else { return };
                let number = ext.phone_number.text().trim().to_string();
                if !number.is_empty() {
                    ui.dial(DialTarget::Number(number));
                }
            }
        };
        phone_number.connect_activate({
            let dial = dial.clone();
            move |_| dial()
        });
        let dial_button = button("Позвонить", dial);
        dial_button.add_css_class("suggested-action");
        let number_row = hbox(6);
        number_row.append(&phone_number);
        number_row.append(&dial_button);
        let phone_search = gtk::SearchEntry::builder()
            .placeholder_text("Имя или компания")
            .search_delay(200)
            .build();
        phone_search.connect_search_changed({
            let ui = self.clone();
            move |e| ui.load_directory(&e.text())
        });
        let phone_dir = vbox(4);
        let phone_error = label("");
        phone_error.add_css_class("error");
        phone_error.set_visible(false);
        let phone_dial = vbox(6);
        phone_dial.append(&section("Позвонить на телефон"));
        phone_dial.append(&number_row);
        phone_dial.append(&phone_error);
        phone_dial.append(&dim("Сотрудник или партнёр"));
        phone_dial.append(&phone_search);
        phone_dial.append(&phone_dir);
        let phone_only_host = dim("Звонить на телефоны из этого звонка может ведущий.");
        let phone_legs = vbox(6);
        let phone_page = page();
        phone_page.append(&phone_info);
        phone_page.append(&phone_dial);
        phone_page.append(&phone_only_host);
        phone_page.append(&section("Телефонные линии"));
        phone_page.append(&phone_legs);
        // Tones: an extension or a voice menu on the other end. LiveKit SIP
        // turns them into RFC 4733 events on every phone line of the room.
        let phone_tones = vbox(6);
        phone_tones.set_visible(false);
        phone_tones.append(&section("Тональный набор"));
        let phone_sent = dim("");
        let keypad = gtk::Grid::builder()
            .row_spacing(6)
            .column_spacing(6)
            .halign(gtk::Align::Start)
            .build();
        for (i, key) in "123456789*0#".chars().enumerate() {
            let k = gtk::Button::builder()
                .label(key.to_string())
                .width_request(56)
                .build();
            k.add_css_class("circular");
            k.connect_clicked({
                let ui = self.clone();
                move |_| ui.send_tone(key)
            });
            keypad.attach(&k, (i % 3) as i32, (i / 3) as i32, 1, 1);
        }
        phone_tones.append(&keypad);
        phone_tones.append(&phone_sent);
        phone_page.append(&phone_tones);
        stack.add_titled(&scrolled(&phone_page), Some("phone"), "Телефон");

        stack.connect_visible_child_name_notify({
            let ui = self.clone();
            move |s| {
                if let (Some(ext), Some(child)) = (ui.ext(), s.visible_child()) {
                    ext.title
                        .set_text(&s.page(&child).title().unwrap_or_default());
                }
                ui.chat_seen_if_open();
            }
        });
        self.stage.split.connect_show_sidebar_notify({
            let ui = self.clone();
            move |_| ui.chat_seen_if_open()
        });
        self.stage.split.set_min_sidebar_width(280.0);
        // A phone shows the collapsed panel over all but a 24 px strip.
        self.stage.split.set_max_sidebar_width(336.0);
        self.stage.set_side_panel(Some(root.upcast_ref()));

        // --- header: chat, people (pack_end: the last added is leftmost)
        // REC sits on the left of the header, by the meeting code.
        let rec = gtk::Label::builder()
            .valign(gtk::Align::Center)
            .visible(false)
            .build();
        rec.add_css_class("gomon-rec");
        let (chat_button, chat_badge) = badge_button("chat-message-new-symbolic", "Чат");
        chat_button.connect_clicked({
            let ui = self.clone();
            move |_| ui.toggle_panel("chat")
        });
        let (people_button, people_badge) = badge_button("system-users-symbolic", "Участники");
        people_button.connect_clicked({
            let ui = self.clone();
            move |_| ui.toggle_panel("people")
        });
        // Hidden at phone width: the menu has it, the knock bar shows the lobby.
        self.stage.add_header_widget_wide(&people_button);
        self.stage.add_header_widget(&chat_button);
        self.stage.add_header_start(&rec);

        // --- overlays: the knock bar and flying reactions
        let knock_label = gtk::Label::builder()
            .wrap(true)
            .xalign(0.0)
            .hexpand(true)
            .build();
        let deny = button("Отклонить", {
            let ui = self.clone();
            move || ui.answer_knock(false)
        });
        let knock_admit = button("Впустить", {
            let ui = self.clone();
            move || ui.answer_knock(true)
        });
        knock_admit.add_css_class("suggested-action");
        // Text and buttons, the buttons wrapping under the text when narrow.
        let knock_buttons = hbox(6);
        knock_buttons.set_halign(gtk::Align::End);
        knock_buttons.append(&deny);
        knock_buttons.append(&knock_admit);
        let knock = gtk::FlowBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .max_children_per_line(2)
            .column_spacing(8)
            .row_spacing(4)
            .build();
        knock.add_css_class("osd");
        knock.add_css_class("gomon-knock");
        knock.set_halign(gtk::Align::Center);
        knock.set_valign(gtk::Align::Start);
        knock.set_margin_top(8);
        knock.set_margin_start(8);
        knock.set_margin_end(8);
        knock.append(&knock_label);
        knock.append(&knock_buttons);
        knock.set_visible(false);
        self.stage.add_overlay(&knock);
        let reactions = vbox(4);
        reactions.set_halign(gtk::Align::Start);
        reactions.set_valign(gtk::Align::End);
        reactions.set_margin_start(16);
        reactions.set_margin_bottom(16);
        reactions.set_can_target(false);
        self.stage.add_overlay(&reactions);

        // --- the "more" menu: our own section, rebuilt with the snapshot
        let menu = gio::Menu::new();
        self.stage.menu().append_section(None, &menu);
        let actions = self.stage.actions();
        let add = |name: &str, f: MenuHandler| {
            let action = gio::SimpleAction::new(name, None);
            let ui = self.clone();
            action.connect_activate(move |_, _| f(&ui));
            actions.add_action(&action);
        };
        for page in ["chat", "people", "invite", "access", "phone"] {
            add(
                &format!("gomon-{page}"),
                Box::new(move |ui| ui.open_panel(page)),
            );
        }
        add(
            "gomon-record",
            Box::new(|ui| {
                ui.record_dialog();
            }),
        );
        add(
            "gomon-recordings",
            Box::new(|ui| {
                if let Some(cur) = ui.cur() {
                    ui.open_url(&format!("{}/recordings", cur.api.origin()));
                }
            }),
        );
        add("gomon-mute-all", Box::new(|ui| ui.mute_all()));
        add(
            "gomon-copy-link",
            Box::new(|ui| {
                let url = ui
                    .ext()
                    .and_then(|e| e.snapshot.borrow().as_ref()?.meet_url.clone());
                if let Some(url) = url {
                    ui.copy_text(&url);
                }
            }),
        );

        stack.set_visible_child_name("chat");
        title.set_text("Чат");
        let ext = Ext {
            ui: Rc::downgrade(self),
            cur: RefCell::default(),
            snapshot: RefCell::default(),
            stack,
            title,
            chat_list,
            chat_scroll,
            chat_empty,
            entry,
            attach,
            send,
            composer,
            pending_row,
            pending_label,
            chat_error,
            msgs: RefCell::default(),
            rev: Cell::new(0),
            loaded: Cell::new(false),
            seen_rev: Cell::new(0),
            unread: Cell::new(0),
            mentioned: Cell::new(false),
            policy: RefCell::default(),
            chat_busy: Cell::new(false),
            chat_again: Cell::new(false),
            pending: RefCell::default(),
            sending: Cell::new(false),
            people,
            people_drawn: Cell::new(None),
            invite_search,
            invite_list,
            invited: RefCell::default(),
            access,
            guest: RefCell::default(),
            phone_info,
            phone_dial,
            phone_only_host,
            phone_number,
            phone_search,
            phone_dir,
            phone_error,
            phone_legs,
            phone_tones,
            phone_sent,
            chat_badge,
            people_badge,
            rec,
            knock,
            knock_label,
            knock_admit,
            reactions,
            menu,
            menu_drawn: Cell::new(None),
            rec_seen: RefCell::default(),
            knocked: RefCell::default(),
            autopanel: Cell::new(false),
        };
        *self.gomon.ext.borrow_mut() = Some(Rc::new(ext));

        // The REC timer: a tick a second, a no-op without a recording.
        let ui = Rc::downgrade(self);
        glib::timeout_add_seconds_local(1, move || {
            let Some(ui) = ui.upgrade() else {
                return glib::ControlFlow::Break;
            };
            ui.draw_rec();
            glib::ControlFlow::Continue
        });
    }

    // --------------------------------------------------------- lifecycle

    /// We joined a call (or rejoined it after the network dropped).
    pub(super) fn gomon_started(self: &Rc<Self>) {
        let Some(ext) = self.ext() else { return };
        let Some(session) = self.state.borrow().call.as_ref().map(|c| c.session.clone()) else {
            return;
        };
        let cur = Cur {
            api: session.api().clone(),
            call_id: session.call_id().to_string(),
            me: session.connection_id().to_string(),
        };
        if !ext.cur().is_some_and(|c| c.call_id == cur.call_id) {
            ext.reset_chat();
            ext.guest.replace(None);
            ext.invited.borrow_mut().clear();
            ext.knocked.borrow_mut().clear();
            ext.rec_seen.replace(None);
            ext.snapshot.replace(None);
            ext.people_drawn.set(None);
            ext.menu_drawn.set(None);
        }
        ext.cur.replace(Some(cur));
        // The first snapshot was applied before we were told of the call.
        match session.snapshot() {
            Some(snapshot) => self.gomon_snapshot(&snapshot),
            None => self.refresh_chat(),
        }

        // `MATRAS_GOMON_PANEL=chat|people|invite|access|phone|rec|stage|end|hangup`
        // opens that once the call is up — for screenshots without a mouse.
        if let Ok(panel) = std::env::var("MATRAS_GOMON_PANEL") {
            if !ext.autopanel.replace(true) {
                let ui = self.clone();
                glib::timeout_add_local_once(std::time::Duration::from_millis(2500), move || {
                    ui.set_stage_open(true);
                    let (page, then) = panel.split_once(':').unwrap_or((&panel, ""));
                    match page {
                        "rec" => {
                            // `rec:start` / `rec:stop` answer it as a click would.
                            if let Some(d) = ui.record_dialog() {
                                if let Some(r) = then.strip_prefix("answer=") {
                                    // Detailed, as connect_response(Some(..)) listens.
                                    let id = glib::subclass::signal::SignalId::lookup(
                                        "response",
                                        adw::AlertDialog::static_type(),
                                    );
                                    if let Some(id) = id {
                                        d.emit_with_details::<()>(
                                            id,
                                            glib::Quark::from_str(r),
                                            &[&r],
                                        );
                                    }
                                    d.close();
                                }
                            }
                        }
                        "end" => ui.confirm_end_for_all(),
                        "hangup" => ui.hang_up(),
                        "" | "stage" => {}
                        page => ui.open_panel(page),
                    }
                    ui.gomon_demo_step(then);
                });
            }
        }
    }

    /// The second half of `MATRAS_GOMON_PANEL=<page>:<step>`: drives the
    /// same handlers the buttons do, for screenshots of the resulting state.
    fn gomon_demo_step(self: &Rc<Self>, step: &str) {
        let Some(ext) = self.ext() else { return };
        let (step, arg) = step.split_once('=').unwrap_or((step, ""));
        match step {
            "send" => {
                ext.entry.set_text(arg);
                self.send_chat();
            }
            "file" => self.set_chat_file(gio::File::for_path(arg)),
            "upload" => {
                self.set_chat_file(gio::File::for_path(arg));
                self.send_chat();
            }
            "guest" => self.make_guest_link(),
            "invite" => {
                let name = {
                    let st = self.state.borrow();
                    st.users.get(arg).map(|u| st.display_name(u))
                };
                self.invite(arg, &name.unwrap_or_default())
            }
            "dial" => self.dial(DialTarget::Number(arg.to_string())),
            // `dialtones=<number>/<keys>`: dial, and once it has answered
            // (the testserver answers after 5 s) press the keys.
            "dialtones" => {
                let (number, keys) = arg.split_once('/').unwrap_or((arg, ""));
                self.dial(DialTarget::Number(number.to_string()));
                let ui = self.clone();
                // Spaced as fingers would press them.
                for (i, key) in keys.chars().enumerate() {
                    let ui = ui.clone();
                    glib::timeout_add_local_once(
                        std::time::Duration::from_millis(7000 + 300 * i as u64),
                        move || ui.send_tone(key),
                    );
                }
            }
            "remove" => {
                let target = ext.snapshot.borrow().as_ref().and_then(|c| {
                    let me = ext.cur()?.me;
                    c.connections
                        .iter()
                        .find(|k| k.connection_id != me)
                        .map(|k| (k.connection_id.clone(), k.display_name.clone()))
                });
                if let Some((conn, name)) = target {
                    self.confirm_remove(&conn, &name);
                }
            }
            "react" => self.call_react(arg.to_string()),
            "admit" => self.answer_knock(true),
            "muteall" => self.mute_all(),
            _ => {}
        }
    }

    /// The call is over for us.
    pub(super) fn gomon_ended(self: &Rc<Self>) {
        let Some(ext) = self.ext() else { return };
        ext.cur.replace(None);
        ext.snapshot.replace(None);
        ext.reset_chat();
        ext.guest.replace(None);
        ext.knock.set_visible(false);
        ext.rec.set_visible(false);
        ext.chat_badge.set_visible(false);
        ext.people_badge.set_visible(false);
        ext.menu.remove_all();
        ext.menu_drawn.set(None);
        ext.people_drawn.set(None);
        self.stage.show_side_panel(false);
    }

    /// After every redraw of the call UI (dock and stage): microphones,
    /// cameras and hands in the people panel follow.
    pub(super) fn gomon_refresh(&self) {
        let Some(ext) = self.ext() else { return };
        if let Some(ui) = ext.ui.upgrade() {
            ui.draw_people(&ext);
        }
    }

    /// A fresh media-API snapshot of the call we are in.
    pub(super) fn gomon_snapshot(self: &Rc<Self>, snapshot: &Call) {
        let Some(ext) = self.ext() else { return };
        if ext.cur.borrow().is_none() {
            return;
        }
        let first = ext.snapshot.replace(Some(snapshot.clone())).is_none();
        self.announce_recording(&ext, snapshot);
        self.draw_knock(&ext, snapshot, first);
        self.draw_menu(&ext, snapshot);
        self.draw_people(&ext);
        self.draw_access(&ext);
        self.draw_phone(&ext);
        self.draw_rec();
        // The snapshot is re-read on every event; so is the chat.
        self.refresh_chat();
    }

    // --------------------------------------------------------- the panel

    fn panel_shows(&self, page: &str) -> bool {
        self.stage.is_open()
            && self.stage.split.shows_sidebar()
            && self
                .ext()
                .is_some_and(|e| e.stack.visible_child_name().as_deref() == Some(page))
    }

    fn open_panel(self: &Rc<Self>, page: &str) {
        let Some(ext) = self.ext() else { return };
        if ext.stack.child_by_name(page).is_none() {
            return;
        }
        if !self.stage.is_open() {
            self.set_stage_open(true);
        }
        ext.stack.set_visible_child_name(page);
        self.stage.show_side_panel(true);
        match page {
            "invite" => {
                ext.invite_search.set_text("");
                self.load_invitees("");
            }
            "phone" => self.load_directory(&ext.phone_search.text()),
            "chat" => {
                ext.entry.grab_focus();
                self.scroll_chat_down();
            }
            _ => {}
        }
        self.chat_seen_if_open();
    }

    fn toggle_panel(self: &Rc<Self>, page: &str) {
        if self.panel_shows(page) {
            self.stage.show_side_panel(false);
        } else {
            self.open_panel(page);
        }
    }

    /// The "more" menu's items for what this call offers us.
    fn draw_menu(self: &Rc<Self>, ext: &Ext, call: &Call) {
        let can = call
            .conf
            .as_ref()
            .map(|c| c.can.clone())
            .unwrap_or_default();
        let sip = call.sip.as_ref().is_some_and(|s| s.present());
        let mut h = DefaultHasher::new();
        (
            call.moderator(),
            sip,
            call.recording.is_some(),
            can.mute_all,
            call.meet_url.is_some(),
        )
            .hash(&mut h);
        let key = h.finish();
        if ext.menu_drawn.replace(Some(key)) == Some(key) {
            return;
        }
        let m = &ext.menu;
        m.remove_all();
        m.append(Some("Чат"), Some("call.gomon-chat"));
        m.append(Some("Участники"), Some("call.gomon-people"));
        m.append(Some("Пригласить"), Some("call.gomon-invite"));
        m.append(Some("Гостевая ссылка и доступ"), Some("call.gomon-access"));
        if sip {
            m.append(Some("Телефон"), Some("call.gomon-phone"));
        }
        if call.moderator() {
            let text = if call.recording.is_some() {
                "Остановить запись"
            } else {
                "Начать запись"
            };
            m.append(Some(text), Some("call.gomon-record"));
        }
        m.append(Some("Записи встреч"), Some("call.gomon-recordings"));
        if can.mute_all {
            m.append(
                Some("Выключить микрофоны всем"),
                Some("call.gomon-mute-all"),
            );
        }
        if call.meet_url.is_some() {
            m.append(
                Some("Скопировать ссылку на встречу"),
                Some("call.gomon-copy-link"),
            );
        }
    }

    // ------------------------------------------------------------- chat

    /// Re-reads the chat after the last revision. Overlapping calls coalesce
    /// into one more round, as the web's ChatStore does.
    fn refresh_chat(self: &Rc<Self>) {
        let Some(ext) = self.ext() else { return };
        let Some(cur) = ext.cur() else { return };
        if ext.chat_busy.replace(true) {
            ext.chat_again.set(true);
            return;
        }
        let after = if ext.loaded.get() { ext.rev.get() } else { 0 };
        let ui = self.clone();
        runtime::spawn(
            async move { cur.api.chat(&cur.call_id, after).await },
            move |result| {
                let Some(ext) = ui.ext() else { return };
                ext.chat_busy.set(false);
                match result {
                    Ok(page) => ui.apply_chat(&ext, page),
                    Err(e) => tracing::debug!(error = %e, "gomon chat read failed"),
                }
                if ext.chat_again.replace(false) {
                    ui.refresh_chat();
                }
            },
        );
    }

    fn apply_chat(self: &Rc<Self>, ext: &Ext, page: gomon::media::ChatPage) {
        if ext.cur.borrow().is_none() {
            return;
        }
        let first = !ext.loaded.get();
        let open = self.panel_shows("chat");
        let changed = !page.messages.is_empty();
        for m in page.messages {
            let prev = ext.msgs.borrow_mut().insert(m.id, m.clone());
            let fresh = prev.is_none() && !m.deleted && !m.author.me && m.rev > ext.seen_rev.get();
            if fresh && !open {
                ext.unread.set(ext.unread.get() + 1);
                if m.mentions_me {
                    ext.mentioned.set(true);
                }
                // Not for the history loaded on (re)join.
                if !first && (m.mentions_me || !self.stage.is_open()) {
                    self.chat_toast(&m);
                }
            }
        }
        ext.rev.set(ext.rev.get().max(page.rev));
        ext.loaded.set(true);
        if let Some(files) = page.files {
            ext.policy.replace(files);
        }
        ext.attach.set_visible(ext.policy.borrow().can_upload);
        ext.composer.set_visible(page.can_post);
        if open {
            self.mark_chat_seen(ext);
        }
        if changed || first {
            self.draw_chat(ext);
        }
        self.draw_chat_badge(ext);
    }

    fn chat_toast(self: &Rc<Self>, m: &ChatMessage) {
        let what = if m.text.is_empty() {
            m.file
                .as_ref()
                .map(|f| format!("Файл: {}", f.name))
                .unwrap_or_default()
        } else {
            m.text.clone()
        };
        let title = if m.mentions_me {
            format!("{} упомянул(а) вас: {what}", m.author.name)
        } else {
            format!("{}: {what}", m.author.name)
        };
        let toast = adw::Toast::builder()
            .title(glib::markup_escape_text(&title).as_str())
            .button_label("Открыть")
            .timeout(5)
            .build();
        let ui = self.clone();
        toast.connect_button_clicked(move |_| ui.open_panel("chat"));
        self.toasts.add_toast(toast);
    }

    fn mark_chat_seen(&self, ext: &Ext) {
        ext.unread.set(0);
        ext.mentioned.set(false);
        ext.seen_rev.set(ext.rev.get());
        self.draw_chat_badge(ext);
    }

    fn chat_seen_if_open(&self) {
        if self.panel_shows("chat") {
            if let Some(ext) = self.ext() {
                self.mark_chat_seen(&ext);
            }
        }
    }

    fn draw_chat_badge(&self, ext: &Ext) {
        let n = ext.unread.get();
        ext.chat_badge.set_visible(n > 0);
        ext.chat_badge
            .set_text(&if n > 99 { "99+".into() } else { n.to_string() });
        if ext.mentioned.get() {
            ext.chat_badge.add_css_class("mention");
        } else {
            ext.chat_badge.remove_css_class("mention");
        }
    }

    fn scroll_chat_down(&self) {
        let Some(ext) = self.ext() else { return };
        let adj = ext.chat_scroll.vadjustment();
        // After the new rows are measured.
        glib::timeout_add_local_once(std::time::Duration::from_millis(80), move || {
            adj.set_value(adj.upper());
        });
    }

    fn draw_chat(self: &Rc<Self>, ext: &Ext) {
        let adj = ext.chat_scroll.vadjustment();
        let at_bottom = adj.value() + adj.page_size() >= adj.upper() - 40.0;
        clear(&ext.chat_list);
        let me = self.state.borrow().me.username.clone();
        let msgs = ext.msgs.borrow();
        ext.chat_empty
            .set_visible(msgs.is_empty() && ext.loaded.get());
        let mut prev: Option<&ChatMessage> = None;
        for m in msgs.values() {
            let grouped = prev.is_some_and(|p| {
                !p.deleted
                    && !m.deleted
                    && p.author.name == m.author.name
                    && p.source == m.source
                    && matches!(
                        (unix_of(&p.created_at), unix_of(&m.created_at)),
                        (Some(a), Some(b)) if b - a < 180
                    )
            });
            ext.chat_list.append(&self.message_row(m, grouped, &me));
            prev = Some(m);
        }
        if at_bottom || !ext.loaded.get() {
            self.scroll_chat_down();
        }
    }

    fn message_row(self: &Rc<Self>, m: &ChatMessage, grouped: bool, me: &str) -> gtk::Box {
        let row = vbox(2);
        row.add_css_class("gomon-msg");
        if m.mentions_me {
            row.add_css_class("mention");
        }
        if !grouped {
            row.set_margin_top(6);
            let head = hbox(6);
            let name = gtk::Label::builder()
                .label(if m.author.me {
                    format!("{} (вы)", m.author.name)
                } else {
                    m.author.name.clone()
                })
                .xalign(0.0)
                .ellipsize(gtk::pango::EllipsizeMode::End)
                .build();
            name.add_css_class("heading");
            head.append(&name);
            if m.author.kind == "guest" {
                head.append(&dim("Гость"));
            }
            if m.source == "mattermost" {
                head.append(&dim("Mattermost"));
            }
            head.append(&dim(&local_time(&m.created_at)));
            row.append(&head);
        }
        if m.deleted {
            row.append(&dim("Сообщение удалено"));
            return row;
        }
        if !m.text.is_empty() {
            let body = label("");
            body.set_markup(&chat_markup(&m.text, me));
            body.set_selectable(true);
            row.append(&body);
        }
        if let Some(file) = &m.file {
            let content = hbox(8);
            content.append(&gtk::Image::from_icon_name(if file.kind == "image" {
                "image-x-generic-symbolic"
            } else {
                "text-x-generic-symbolic"
            }));
            let text = vbox(0);
            text.append(
                &gtk::Label::builder()
                    .label(&file.name)
                    .xalign(0.0)
                    .ellipsize(gtk::pango::EllipsizeMode::Middle)
                    .build(),
            );
            text.append(&dim(&fmt_size(file.size)));
            content.append(&text);
            let open = gtk::Button::builder()
                .child(&content)
                .halign(gtk::Align::Start)
                .tooltip_text(format!("Открыть {}", file.name))
                .build();
            let (ui, id) = (self.clone(), file.file_id.clone());
            open.connect_clicked(move |_| ui.open_chat_file(&id));
            row.append(&open);
        }
        row
    }

    fn open_chat_file(self: &Rc<Self>, file_id: &str) {
        let Some(cur) = self.cur() else { return };
        let id = file_id.to_string();
        self.gomon_run(
            async move { cur.api.file_link(&id, false).await },
            |ui, link| ui.open_url(&link.url),
        );
    }

    fn pick_chat_file(self: &Rc<Self>) {
        let ui = self.clone();
        gtk::FileDialog::builder()
            .title("Прикрепить файл")
            .modal(true)
            .build()
            .open(Some(&self.window), None::<&gio::Cancellable>, move |r| {
                if let Ok(file) = r {
                    ui.set_chat_file(file);
                }
            });
    }

    /// Puts a file into the composer, to go with the next message.
    fn set_chat_file(&self, file: gio::File) {
        let Some(ext) = self.ext() else { return };
        let name = file
            .basename()
            .map(|p| p.to_string_lossy().to_string())
            .unwrap_or_default();
        let size = file
            .query_info(
                "standard::size",
                gio::FileQueryInfoFlags::NONE,
                None::<&gio::Cancellable>,
            )
            .map(|i| i.size() as u64)
            .unwrap_or_default();
        ext.pending_label
            .set_text(&format!("{name} · {}", fmt_size(size)));
        ext.pending_row.set_visible(true);
        let max = ext.policy.borrow().max_bytes;
        let too_big = max > 0 && size > max;
        ext.chat_error.set_visible(too_big);
        if too_big {
            ext.chat_error.set_text(&format!(
                "Файл больше {} — такой отправить нельзя.",
                fmt_size(max)
            ));
        }
        ext.pending.replace(Some(file));
    }

    fn send_chat(self: &Rc<Self>) {
        let Some(ext) = self.ext() else { return };
        let Some(cur) = ext.cur() else { return };
        let text = ext.entry.text().trim().to_string();
        let file = ext.pending.borrow().clone();
        if (text.is_empty() && file.is_none()) || ext.sending.get() {
            return;
        }
        let max = ext.policy.borrow().max_bytes;
        ext.sending.set(true);
        ext.send.set_sensitive(false);
        ext.chat_error.set_visible(false);
        if file.is_some() {
            ext.pending_label.set_text("Загрузка…");
        }
        let ui = self.clone();
        glib::spawn_future_local(async move {
            let upload = match &file {
                Some(f) => match f.load_contents_future().await {
                    Ok((bytes, _)) => Some((
                        f.basename()
                            .map(|p| p.to_string_lossy().to_string())
                            .unwrap_or_else(|| "file".into()),
                        bytes.to_vec(),
                    )),
                    Err(e) => return ui.chat_failed(&e.to_string()),
                },
                None => None,
            };
            if upload
                .as_ref()
                .is_some_and(|(_, b)| max > 0 && b.len() as u64 > max)
            {
                return ui.chat_failed(&format!(
                    "Файл больше {} — такой отправить нельзя.",
                    fmt_size(max)
                ));
            }
            let ui2 = ui.clone();
            runtime::spawn(
                async move {
                    match upload {
                        Some((name, bytes)) => {
                            let f = cur.api.upload_chat_file(&cur.call_id, &name, bytes).await?;
                            cur.api
                                .post_chat_file(&cur.call_id, &text, &f.file_id)
                                .await
                        }
                        None => cur.api.post_chat(&cur.call_id, &text).await,
                    }
                },
                move |r| match r {
                    Ok(m) => {
                        let Some(ext) = ui2.ext() else { return };
                        ext.sending.set(false);
                        ext.send.set_sensitive(true);
                        ext.entry.set_text("");
                        ext.pending.replace(None);
                        ext.pending_row.set_visible(false);
                        ext.msgs.borrow_mut().insert(m.id, m);
                        ui2.draw_chat(&ext);
                        ui2.scroll_chat_down();
                        ui2.refresh_chat();
                    }
                    Err(e) => ui2.chat_failed(&chat_error(&e, max)),
                },
            );
        });
    }

    fn chat_failed(&self, text: &str) {
        let Some(ext) = self.ext() else { return };
        ext.sending.set(false);
        ext.send.set_sensitive(true);
        ext.chat_error.set_text(text);
        ext.chat_error.set_visible(true);
        let name = ext
            .pending
            .borrow()
            .as_ref()
            .and_then(|f| f.basename())
            .map(|p| p.to_string_lossy().to_string());
        if let Some(name) = name {
            ext.pending_label.set_text(&name);
        }
    }

    // ----------------------------------------------------------- people

    fn draw_people(self: &Rc<Self>, ext: &Ext) {
        let snap = ext.snapshot.borrow();
        let Some(call) = snap.as_ref() else { return };
        let Some(cur) = ext.cur() else { return };
        // Microphones and cameras come from LiveKit, not the snapshot.
        let media: Vec<(String, bool, bool)> = {
            let st = self.state.borrow();
            let Some(active) = st.call.as_ref() else {
                return;
            };
            call.connections
                .iter()
                .map(|c| {
                    if c.connection_id == cur.me {
                        (
                            c.connection_id.clone(),
                            !active.muted,
                            active.camera.is_some(),
                        )
                    } else {
                        let p = active.peer(&c.connection_id);
                        (
                            c.connection_id.clone(),
                            p.is_some_and(|p| !p.muted),
                            p.is_some_and(|p| p.camera),
                        )
                    }
                })
                .collect()
        };
        let conf = call.conf.clone().unwrap_or_default();
        let lobby: Vec<_> = if call.moderator() {
            call.waiting().cloned().collect()
        } else {
            Vec::new()
        };
        let present: Vec<_> = call
            .connections
            .iter()
            .filter(|c| matches!(c.state.as_str(), "CONNECTED" | "CONNECTING"))
            .collect();

        let mut h = DefaultHasher::new();
        for c in &present {
            (&c.connection_id, &c.display_name, &c.principal_id).hash(&mut h);
        }
        media.hash(&mut h);
        for a in &lobby {
            (&a.admission_id, &a.display_name).hash(&mut h);
        }
        for hand in &conf.hands {
            (&hand.connection_ids, &hand.position).hash(&mut h);
        }
        for i in &call.invitations {
            (&i.invitee_id, &i.state).hash(&mut h);
        }
        (call.locked, &call.my_role, &call.cohost_ids, &call.host_id).hash(&mut h);
        format!("{:?}", conf.can).hash(&mut h);
        let key = h.finish();
        if ext.people_drawn.replace(Some(key)) == Some(key) {
            return;
        }

        let b = &ext.people;
        clear(b);
        ext.people_badge.set_visible(!lobby.is_empty());
        ext.people_badge.set_text(&lobby.len().to_string());
        ext.people_badge.add_css_class("mention");
        let title = format!("Участники · {}", present.len());
        if let Some(child) = ext.stack.child_by_name("people") {
            ext.stack.page(&child).set_title(&title);
            if ext.stack.visible_child_name().as_deref() == Some("people") {
                ext.title.set_text(&title);
            }
        }

        // The lobby: guests waiting for a moderator.
        if !lobby.is_empty() {
            b.append(&section(&format!("Ждут входа · {}", lobby.len())));
            if call.locked {
                b.append(&dim("Вход закрыт: новые участники не могут войти"));
            }
            for a in &lobby {
                let row = hbox(8);
                row.append(&adw::Avatar::new(24, Some(&a.display_name), true));
                let names = vbox(0);
                names.set_hexpand(true);
                names.append(&one_line(&a.display_name));
                names.append(&dim("Гость"));
                row.append(&names);
                let deny = button("Отклонить", {
                    let (ui, id) = (self.clone(), a.admission_id.clone());
                    move || ui.admit(&id, false)
                });
                deny.set_valign(gtk::Align::Center);
                let admit = button("Впустить", {
                    let (ui, id) = (self.clone(), a.admission_id.clone());
                    move || ui.admit(&id, true)
                });
                admit.set_valign(gtk::Align::Center);
                admit.add_css_class("suggested-action");
                admit.set_sensitive(!call.locked);
                // Two lines when the panel is phone-narrow.
                let wrap = gtk::FlowBox::builder()
                    .selection_mode(gtk::SelectionMode::None)
                    .max_children_per_line(2)
                    .build();
                let buttons = hbox(6);
                buttons.set_halign(gtk::Align::End);
                buttons.append(&deny);
                buttons.append(&admit);
                wrap.append(&row);
                wrap.append(&buttons);
                b.append(&wrap);
            }
        }

        // Buttons that wrap rather than widen a phone-narrow panel.
        let actions = gtk::FlowBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .column_spacing(6)
            .row_spacing(6)
            .max_children_per_line(3)
            .build();
        actions.append(&button("Пригласить", {
            let ui = self.clone();
            move || ui.open_panel("invite")
        }));
        actions.append(&button("Гостевая ссылка", {
            let ui = self.clone();
            move || ui.open_panel("access")
        }));
        if conf.can.mute_all && present.len() > 1 {
            actions.append(&button("Выключить микрофоны всем", {
                let ui = self.clone();
                move || ui.mute_all()
            }));
        }
        b.append(&actions);

        // The hand queue, in order.
        if !conf.hands.is_empty() {
            b.append(&section(&format!("Поднятые руки · {}", conf.hands.len())));
            let mut hands = conf.hands.clone();
            hands.sort_by_key(|h| h.position.unwrap_or(u32::MAX));
            for hand in hands {
                let row = hbox(8);
                row.append(&gtk::Label::new(Some("✋")));
                let text = match hand.position {
                    Some(p) => format!("{p}. {}", hand.display_name),
                    None => hand.display_name.clone(),
                };
                let l = label(&text);
                l.set_hexpand(true);
                row.append(&l);
                if let Some(conn) = hand
                    .connection_ids
                    .first()
                    .filter(|_| conf.can.lower_other_hand)
                {
                    let lower = gtk::Button::with_label("Опустить");
                    lower.add_css_class("flat");
                    lower.set_tooltip_text(Some("Опустить руку"));
                    let (ui, conn) = (self.clone(), conn.clone());
                    lower.connect_clicked(move |_| {
                        ui.host_control(conn.clone(), HostAction::LowerHand)
                    });
                    row.append(&lower);
                }
                b.append(&row);
            }
        }

        b.append(&section(&format!("В звонке · {}", present.len())));
        for c in &present {
            let me = c.connection_id == cur.me;
            let (mic, cam) = media
                .iter()
                .find(|(id, _, _)| id == &c.connection_id)
                .map(|(_, mic, cam)| (*mic, *cam))
                .unwrap_or_default();
            let row = hbox(8);
            let avatar = adw::Avatar::new(28, Some(&c.display_name), true);
            if let Some(uid) = c.principal_id.as_ref().filter(|_| c.kind == "employee") {
                self.avatars.apply(&avatar, uid, &c.display_name);
            }
            row.append(&avatar);
            let names = vbox(0);
            names.set_hexpand(true);
            names.append(
                &gtk::Label::builder()
                    .label(if me {
                        format!("{} (вы)", c.display_name)
                    } else {
                        c.display_name.clone()
                    })
                    .xalign(0.0)
                    .ellipsize(gtk::pango::EllipsizeMode::End)
                    .build(),
            );
            let principal = c.principal_id.as_deref();
            let host = principal.is_some() && principal == call.host_id.as_deref();
            let cohost = principal.is_some_and(|p| call.cohost_ids.iter().any(|x| x == p));
            let role = if c.kind == "guest" {
                "Гость"
            } else if host {
                "Организатор"
            } else if cohost {
                "Соорганизатор"
            } else {
                ""
            };
            if !role.is_empty() {
                names.append(&dim(role));
            }
            row.append(&names);
            if conf.hand_of(&c.connection_id).is_some() {
                let hand = gtk::Label::new(Some("✋"));
                hand.set_tooltip_text(Some("Поднята рука"));
                row.append(&hand);
            }
            let cam_icon = gtk::Image::from_icon_name(if cam {
                "camera-web-symbolic"
            } else {
                "camera-disabled-symbolic"
            });
            if !cam {
                cam_icon.add_css_class("dim-label");
            }
            cam_icon.set_tooltip_text(Some(if cam {
                "Камера включена"
            } else {
                "Камера выключена"
            }));
            row.append(&cam_icon);
            let mic_icon = gtk::Image::from_icon_name(if mic {
                "audio-input-microphone-symbolic"
            } else {
                "microphone-disabled-symbolic"
            });
            if !mic {
                mic_icon.add_css_class("error");
            }
            mic_icon.set_tooltip_text(Some(if mic {
                "Микрофон включён"
            } else {
                "Микрофон выключен"
            }));
            row.append(&mic_icon);
            if call.moderator() && !me {
                row.append(&self.person_menu(call, c, mic, host, cohost));
            }
            b.append(&row);
        }

        let present_ids: HashSet<_> = present
            .iter()
            .filter_map(|c| c.principal_id.clone())
            .collect();
        let invited: Vec<_> = call
            .invitations
            .iter()
            .filter(|i| !present_ids.contains(&i.invitee_id))
            .collect();
        if !invited.is_empty() {
            b.append(&section("Приглашены"));
            for i in invited {
                let row = hbox(8);
                let avatar = adw::Avatar::new(24, Some(&i.invitee_name), true);
                self.avatars.apply(&avatar, &i.invitee_id, &i.invitee_name);
                row.append(&avatar);
                let names = vbox(0);
                names.append(&one_line(&i.invitee_name));
                names.append(&dim(invitation_state(&i.state)));
                row.append(&names);
                b.append(&row);
            }
        }
    }

    /// What a moderator can do to one participant (`ParticipantActions`).
    fn person_menu(
        self: &Rc<Self>,
        call: &Call,
        c: &gomon::media::Connection,
        mic: bool,
        host: bool,
        cohost: bool,
    ) -> gtk::MenuButton {
        let conf = call.conf.clone().unwrap_or_default();
        let items = vbox(0);
        let popover = gtk::Popover::builder().child(&items).build();
        let item = |text: &str, danger: bool, f: Box<dyn Fn()>| {
            let b = gtk::Button::builder()
                .child(&gtk::Label::builder().label(text).xalign(0.0).build())
                .build();
            b.add_css_class("flat");
            if danger {
                b.add_css_class("error");
            }
            let p = popover.clone();
            b.connect_clicked(move |_| {
                p.popdown();
                f();
            });
            items.append(&b);
        };
        let conn = c.connection_id.clone();
        let name = c.display_name.clone();
        if conf.can.mute_other && mic {
            let (ui, conn) = (self.clone(), conn.clone());
            item(
                "Выключить микрофон",
                false,
                Box::new(move || ui.host_control(conn.clone(), HostAction::Mute)),
            );
        }
        if conf.can.request_unmute && !mic && c.kind != "room" {
            let (ui, conn, name) = (self.clone(), conn.clone(), name.clone());
            item(
                "Попросить включить микрофон",
                false,
                Box::new(move || {
                    let Some(cur) = ui.cur() else { return };
                    let (conn, name) = (conn.clone(), name.clone());
                    ui.gomon_run(
                        async move { cur.api.request_unmute(&cur.call_id, &conn).await },
                        move |ui, ()| ui.toast(&format!("{name}: попросили включить микрофон")),
                    );
                }),
            );
        }
        if conf.can.lower_other_hand && conf.hand_of(&c.connection_id).is_some() {
            let (ui, conn) = (self.clone(), conn.clone());
            item(
                "Опустить руку",
                false,
                Box::new(move || ui.host_control(conn.clone(), HostAction::LowerHand)),
            );
        }
        if let Some(uid) = c
            .principal_id
            .clone()
            .filter(|_| call.my_role == "host" && c.kind == "employee" && !host && !cohost)
        {
            let ui = self.clone();
            item(
                "Сделать соведущим",
                false,
                Box::new(move || {
                    let Some(cur) = ui.cur() else { return };
                    let uid = uid.clone();
                    ui.gomon_run(
                        async move { cur.api.make_cohost(&cur.call_id, &uid).await },
                        |_, ()| {},
                    );
                }),
            );
        }
        if !host {
            let (ui, conn, name) = (self.clone(), conn.clone(), name.clone());
            item(
                "Удалить из звонка",
                true,
                Box::new(move || ui.confirm_remove(&conn, &name)),
            );
        }
        let menu = gtk::MenuButton::builder()
            .icon_name("view-more-symbolic")
            .tooltip_text(format!("Действия: {}", c.display_name))
            .popover(&popover)
            .valign(gtk::Align::Center)
            .build();
        menu.add_css_class("flat");
        menu.set_visible(items.first_child().is_some());
        menu
    }

    fn confirm_remove(self: &Rc<Self>, connection_id: &str, name: &str) {
        let dialog = adw::AlertDialog::builder()
            .heading(format!("Удалить {name} из звонка?"))
            .close_response("cancel")
            .default_response("cancel")
            .build();
        dialog.add_responses(&[("cancel", "Отмена"), ("remove", "Удалить из звонка")]);
        dialog.set_response_appearance("remove", adw::ResponseAppearance::Destructive);
        let (ui, conn) = (self.clone(), connection_id.to_string());
        dialog.connect_response(Some("remove"), move |_, _| {
            ui.host_control(conn.clone(), HostAction::Remove)
        });
        dialog.present(Some(&self.window));
    }

    fn mute_all(self: &Rc<Self>) {
        let Some(cur) = self.cur() else { return };
        self.gomon_run(
            async move { cur.api.mute_all(&cur.call_id).await },
            |ui, n| ui.toast(&format!("Выключено микрофонов: {n}")),
        );
    }

    fn admit(self: &Rc<Self>, admission_id: &str, admit: bool) {
        let Some(cur) = self.cur() else { return };
        let id = admission_id.to_string();
        self.gomon_run(
            async move { cur.api.admission(&id, admit).await },
            |_, ()| {},
        );
    }

    /// «X просится в звонок (+N)» over the tiles, and a toast with
    /// «Впустить» for whoever is not looking at the stage.
    fn draw_knock(self: &Rc<Self>, ext: &Ext, call: &Call, joining: bool) {
        let lobby: Vec<_> = if call.moderator() {
            call.waiting().collect()
        } else {
            Vec::new()
        };
        ext.knock.set_visible(!lobby.is_empty());
        let Some(first) = lobby.first() else { return };
        let more = lobby.len() - 1;
        ext.knock_label.set_text(&if more > 0 {
            format!("{} просится в звонок (+{more})", first.display_name)
        } else {
            format!("{} просится в звонок", first.display_name)
        });
        ext.knock_admit.set_sensitive(!call.locked);
        for a in &lobby {
            // Who was already waiting when we joined has the bar, not a toast.
            let new = ext.knocked.borrow_mut().insert(a.admission_id.clone());
            if new && !joining && !self.stage.is_open() {
                let toast = adw::Toast::builder()
                    .title(format!("{} просится в звонок", a.display_name))
                    .button_label("Впустить")
                    .timeout(15)
                    .build();
                let (ui, id) = (self.clone(), a.admission_id.clone());
                toast.connect_button_clicked(move |_| ui.admit(&id, true));
                self.toasts.add_toast(toast);
            }
        }
    }

    fn answer_knock(self: &Rc<Self>, admit: bool) {
        let id = self.ext().and_then(|e| {
            let snap = e.snapshot.borrow();
            let id = snap.as_ref()?.waiting().next()?.admission_id.clone();
            Some(id)
        });
        if let Some(id) = id {
            self.admit(&id, admit);
        }
    }

    // ----------------------------------------------------------- invite

    fn load_invitees(self: &Rc<Self>, q: &str) {
        let Some(cur) = self.cur() else { return };
        let q = q.to_string();
        self.gomon_run(async move { cur.api.users(&q).await }, |ui, users| {
            ui.draw_invitees(users)
        });
    }

    fn draw_invitees(self: &Rc<Self>, users: Vec<gomon::media::UserRef>) {
        let Some(ext) = self.ext() else { return };
        let list = &ext.invite_list;
        clear(list);
        let mut busy: HashSet<String> = ext.invited.borrow().clone();
        if let Some(call) = ext.snapshot.borrow().as_ref() {
            busy.extend(call.host_id.clone());
            busy.extend(
                call.connections
                    .iter()
                    .filter(|c| c.state == "CONNECTED")
                    .filter_map(|c| c.principal_id.clone()),
            );
            busy.extend(
                call.invitations
                    .iter()
                    .filter(|i| {
                        matches!(
                            i.state.as_str(),
                            "CREATED" | "DISPATCHING" | "RINGING" | "ACCEPTED"
                        )
                    })
                    .map(|i| i.invitee_id.clone()),
            );
        }
        if users.is_empty() {
            list.append(&dim("Никого не нашли"));
        }
        for u in users {
            let row = hbox(8);
            let avatar = adw::Avatar::new(28, Some(&u.display_name), true);
            self.avatars.apply(&avatar, &u.id, &u.display_name);
            row.append(&avatar);
            let name = one_line(&u.display_name);
            name.set_hexpand(true);
            row.append(&name);
            if busy.contains(&u.id) {
                let done = gtk::Image::from_icon_name("object-select-symbolic");
                done.set_tooltip_text(Some("Уже в звонке или приглашён"));
                row.append(&done);
            } else {
                let ui = self.clone();
                row.append(&button("Пригласить", move || {
                    ui.invite(&u.id, &u.display_name)
                }));
            }
            list.append(&row);
        }
    }

    fn invite(self: &Rc<Self>, user_id: &str, name: &str) {
        let Some(cur) = self.cur() else { return };
        let (id, name) = (user_id.to_string(), name.to_string());
        let sent = id.clone();
        self.gomon_run(
            async move { cur.api.invite(&cur.call_id, &[&sent]).await },
            move |ui, ()| {
                if let Some(ext) = ui.ext() {
                    ext.invited.borrow_mut().insert(id);
                    ui.load_invitees(&ext.invite_search.text());
                }
                ui.toast(&format!("Приглашение отправлено: {name}"));
            },
        );
    }

    // ----------------------------------------------------------- access

    fn draw_access(self: &Rc<Self>, ext: &Ext) {
        let snap = ext.snapshot.borrow();
        let Some(call) = snap.as_ref() else { return };
        let b = &ext.access;
        clear(b);
        if let Some(url) = &call.meet_url {
            b.append(&section("Ссылка на встречу"));
            let l = label(url);
            l.set_selectable(true);
            b.append(&l);
            let (ui, url) = (self.clone(), url.clone());
            let copy = button("Скопировать", move || ui.copy_text(&url));
            copy.set_halign(gtk::Align::Start);
            b.append(&copy);
        }
        b.append(&section("Гостевая ссылка"));
        b.append(&dim(
            "Для людей вне организации: действует 24 часа, гости ждут в лобби, пока их не впустят.",
        ));
        let row = hbox(6);
        match ext.guest.borrow().clone() {
            Some((id, url)) => {
                let l = label(&url);
                l.set_selectable(true);
                b.append(&l);
                let ui = self.clone();
                row.append(&button("Скопировать", move || {
                    ui.copy_text(&url)
                }));
                let ui = self.clone();
                let revoke = button("Отозвать ссылку", move || {
                    ui.revoke_guest_link(&id)
                });
                revoke.add_css_class("destructive-action");
                row.append(&revoke);
            }
            None => {
                let ui = self.clone();
                let make = button("Создать гостевую ссылку", move || {
                    ui.make_guest_link()
                });
                make.set_sensitive(call.moderator());
                row.append(&make);
            }
        }
        b.append(&row);
        if call.moderator() {
            b.append(&section("Вход"));
            if call.locked {
                b.append(&dim("Вход закрыт: новые участники не могут войти"));
            }
            let locked = call.locked;
            let ui = self.clone();
            let lock = button(
                if locked {
                    "Открыть вход в звонок"
                } else {
                    "Закрыть вход в звонок"
                },
                move || {
                    let Some(cur) = ui.cur() else { return };
                    ui.gomon_run(
                        async move { cur.api.lock(&cur.call_id, !locked).await },
                        |_, ()| {},
                    );
                },
            );
            lock.set_halign(gtk::Align::Start);
            b.append(&lock);
        }
    }

    fn make_guest_link(self: &Rc<Self>) {
        let Some(cur) = self.cur() else { return };
        let api = cur.api.clone();
        self.gomon_run(
            async move { cur.api.guest_link(&cur.call_id).await },
            move |ui, link| {
                let Some(ext) = ui.ext() else { return };
                ext.guest
                    .replace(Some((link.link_id.clone(), api.guest_url(&link))));
                ui.draw_access(&ext);
            },
        );
    }

    fn revoke_guest_link(self: &Rc<Self>, link_id: &str) {
        let Some(cur) = self.cur() else { return };
        let id = link_id.to_string();
        self.gomon_run(
            async move { cur.api.revoke_guest_link(&id).await },
            |ui, ()| {
                if let Some(ext) = ui.ext() {
                    ext.guest.replace(None);
                    ui.draw_access(&ext);
                }
                ui.toast("Ссылка отозвана");
            },
        );
    }

    // -------------------------------------------------------- recording

    /// Start (what to record, summary, retention) or stop: the web's dialog.
    fn record_dialog(self: &Rc<Self>) -> Option<adw::AlertDialog> {
        let ext = self.ext()?;
        let call = ext.snapshot.borrow().clone()?;
        let cur = ext.cur()?;
        if !call.moderator() {
            return None;
        }
        if call.recording.is_some() {
            let dialog = adw::AlertDialog::builder()
                .heading("Остановить запись?")
                .body("Запись будет обработана и появится в разделе «Записи» у участников встречи.")
                .close_response("cancel")
                .default_response("stop")
                .build();
            dialog.add_responses(&[("cancel", "Отмена"), ("stop", "Остановить запись")]);
            dialog.set_response_appearance("stop", adw::ResponseAppearance::Destructive);
            let ui = self.clone();
            dialog.connect_response(Some("stop"), move |_, _| {
                let cur = cur.clone();
                ui.gomon_run(
                    async move { cur.api.stop_recording(&cur.call_id).await },
                    |_, ()| {},
                );
            });
            dialog.present(Some(&self.window));
            return Some(dialog);
        }

        let opts = call.recording_options.clone().unwrap_or_default();
        let hint_for = |audio: bool| {
            if audio {
                "Все участники, в том числе гости и те, кто войдёт позже, увидят индикатор записи. Записываются общий звук и отдельные аудиодорожки участников (для расшифровки), без видео."
            } else {
                "Все участники, в том числе гости и те, кто войдёт позже, увидят индикатор записи. Записываются общее видео и отдельные аудиодорожки участников (для расшифровки)."
            }
        };
        let body = vbox(6);
        let hint = dim(hint_for(false));
        body.append(&hint);
        if call.recording_options.is_some() && !opts.enabled {
            let l = label("Хранилище записей не настроено на сервере.");
            l.add_css_class("error");
            body.append(&l);
        }
        body.append(&section("Что записывать"));
        let video = gtk::CheckButton::with_label("Видео и звук");
        let audio = gtk::CheckButton::with_label("Только звук (для ИИ)");
        audio.set_group(Some(&video));
        video.set_active(true);
        audio.connect_toggled(move |a| hint.set_text(hint_for(a.is_active())));
        body.append(&video);
        body.append(&audio);
        let summary = gtk::Switch::builder()
            .active(opts.summary_available)
            .valign(gtk::Align::Center)
            .build();
        if opts.summary_available {
            let row = hbox(12);
            let text = vbox(0);
            text.set_hexpand(true);
            text.append(&label("Сделать саммари"));
            text.append(&dim(
                "после расшифровки ИИ составит краткое и подробное саммари и пришлёт их в чат встречи",
            ));
            row.append(&text);
            row.append(&summary);
            body.append(&row);
        }
        body.append(&section("Срок хранения"));
        let allowed = if opts.allowed.is_empty() {
            vec!["unlimited".to_string()]
        } else {
            opts.allowed.clone()
        };
        let default = if opts.default.is_empty() {
            "unlimited".to_string()
        } else {
            opts.default.clone()
        };
        let retention = Rc::new(RefCell::new(default.clone()));
        let mut group: Option<gtk::CheckButton> = None;
        for r in &allowed {
            let text = if *r == opts.default {
                format!("{} · по умолчанию", retention_label(r))
            } else {
                retention_label(r).to_string()
            };
            let check = gtk::CheckButton::with_label(&text);
            check.set_group(group.as_ref());
            check.set_active(*r == default);
            let (retention, r) = (retention.clone(), r.clone());
            check.connect_toggled(move |c| {
                if c.is_active() {
                    *retention.borrow_mut() = r.clone();
                }
            });
            body.append(&check);
            group.get_or_insert(check);
        }

        let dialog = adw::AlertDialog::builder()
            .heading("Начать запись встречи?")
            .extra_child(&body)
            .close_response("cancel")
            .default_response("start")
            .build();
        dialog.add_responses(&[("cancel", "Отмена"), ("start", "Начать запись")]);
        dialog.set_response_appearance("start", adw::ResponseAppearance::Suggested);
        dialog.set_response_enabled("start", call.recording_options.is_none() || opts.enabled);
        let ui = self.clone();
        dialog.connect_response(Some("start"), move |_, _| {
            let cur = cur.clone();
            let mode = if audio.is_active() { "audio" } else { "video" };
            let summary = summary.is_active() && opts.summary_available;
            let retention = retention.borrow().clone();
            ui.gomon_run(
                async move {
                    cur.api
                        .start_recording(&cur.call_id, &retention, mode, summary)
                        .await
                },
                |_, ()| {},
            );
        });
        dialog.present(Some(&self.window));
        Some(dialog)
    }

    /// Says once when a recording starts, was already running when we came,
    /// or ended — and how it ended.
    fn announce_recording(self: &Rc<Self>, ext: &Ext, call: &Call) {
        let id = call.recording.as_ref().map(|r| r.recording_id.clone());
        let by = call
            .recording
            .as_ref()
            .map(|r| r.by.clone())
            .unwrap_or_default();
        let prev = ext.rec_seen.replace(Some(id.clone()));
        match (prev, id) {
            (None, Some(_)) => {
                self.toast(&format!("Эта встреча записывается (запись начал(а) {by})"))
            }
            (Some(prev), Some(id)) if prev.as_ref() != Some(&id) => {
                self.toast(&format!("{by} начал(а) запись встречи"))
            }
            (Some(Some(prev)), None) => {
                let Some(cur) = ext.cur() else { return };
                let ui = self.clone();
                runtime::spawn(
                    async move { cur.api.recording(&prev).await },
                    move |r| match r {
                        Ok(r) => ui.toast(&rec_outcome(&r.state, r.outcome_reason.as_deref())),
                        Err(_) => ui.toast(&rec_outcome("", None)),
                    },
                );
            }
            _ => {}
        }
    }

    /// «● REC 1:23» in the stage header, for everyone.
    fn draw_rec(&self) {
        let Some(ext) = self.ext() else { return };
        let snap = ext.snapshot.borrow();
        let rec = snap.as_ref().and_then(|c| c.recording.as_ref());
        ext.rec.set_visible(rec.is_some());
        let Some(rec) = rec else { return };
        if rec.starting() || rec.stopping() {
            ext.rec.add_css_class("pending");
        } else {
            ext.rec.remove_css_class("pending");
        }
        let elapsed = (rec.state == "RECORDING")
            .then(|| unix_of(&rec.started_at))
            .flatten()
            .map(|t| glib::real_time() / 1_000_000 - t)
            .filter(|s| *s >= 0);
        ext.rec.set_text(&match elapsed {
            Some(s) => format!("● REC {}", fmt_clock(s)),
            None => "● REC".to_string(),
        });
        let tip = if rec.starting() {
            "Запись запускается".to_string()
        } else if rec.stopping() {
            "Запись останавливается".to_string()
        } else {
            format!("Идёт запись, начал(а) {}", rec.by)
        };
        ext.rec.set_tooltip_text(Some(&tip));
        ext.rec
            .update_property(&[gtk::accessible::Property::Label(&tip)]);
    }

    // ------------------------------------------------------------ phone

    fn draw_phone(self: &Rc<Self>, ext: &Ext) {
        let snap = ext.snapshot.borrow();
        let Some(call) = snap.as_ref() else { return };
        let sip = call.sip.clone().unwrap_or_default();
        let info = &ext.phone_info;
        clear(info);
        if let Some(d) = sip.dial_in.as_ref().filter(|d| !d.numbers.is_empty()) {
            info.append(&section("Подключиться по телефону"));
            let mut text = d.numbers.join(", ");
            if let Some(pin) = &d.pin {
                text.push_str(&format!("   PIN {pin}"));
            }
            let l = label(&text);
            l.add_css_class("title-4");
            l.set_selectable(true);
            info.append(&l);
            info.append(&dim(
                "Сотрудники с известным номером попадают в звонок автоматически.",
            ));
            // `dialInText`: what a partner needs, ready to paste.
            let mut share = format!(
                "Подключиться к звонку «{}» по телефону: {}",
                if call.title.is_empty() {
                    "Звонок"
                } else {
                    &call.title
                },
                d.numbers.join(", ")
            );
            if let Some(pin) = &d.pin {
                share.push_str(&format!(", после ответа введите PIN {pin} и #"));
            }
            if let Some(url) = &call.meet_url {
                share.push_str(&format!("\nСсылка на встречу: {url}"));
            }
            let ui = self.clone();
            let copy = button("Скопировать для партнёра", move || ui.copy_text(&share));
            copy.set_halign(gtk::Align::Start);
            info.append(&copy);
        }
        ext.phone_dial.set_visible(sip.can_dial);
        ext.phone_only_host.set_visible(!sip.can_dial);

        let legs = &ext.phone_legs;
        clear(legs);
        let active: Vec<_> = sip.legs.iter().filter(|l| !l.terminal).collect();
        let recent: Vec<_> = sip.legs.iter().filter(|l| l.terminal).take(6).collect();
        if active.is_empty() && recent.is_empty() {
            legs.append(&dim("Пока никто не подключён по телефону."));
        }
        let me = ext
            .cur()
            .and_then(|cur| call.connection(&cur.me)?.principal_id.clone());
        ext.phone_tones.set_visible(!active.is_empty());
        for l in active {
            legs.append(&self.leg_row(l, call.moderator(), me.as_deref()));
        }
        if !recent.is_empty() {
            legs.append(&section("Недавние"));
            for l in recent {
                legs.append(&self.leg_row(l, call.moderator(), me.as_deref()));
            }
        }
    }

    /// One keypad key as a DTMF tone to the phone lines.
    fn send_tone(self: &Rc<Self>, key: char) {
        let Some(session) = self.state.borrow().call.as_ref().map(|c| c.session.clone()) else {
            return;
        };
        let ui = self.clone();
        runtime::spawn(
            async move { session.send_dtmf(key).await },
            move |result| match result {
                Ok(()) => {
                    tracing::debug!(%key, "DTMF tone sent");
                    // The last 16 keys, as the mobile keypad shows them.
                    if let Some(ext) = ui.ext() {
                        let sent = format!("{}{key}", ext.phone_sent.text());
                        let skip = sent.chars().count().saturating_sub(16);
                        ext.phone_sent
                            .set_text(&sent.chars().skip(skip).collect::<String>());
                    }
                }
                Err(e) => {
                    tracing::warn!(error = %e, "DTMF tone failed");
                    ui.toast(&format!("Не удалось отправить тон: {}", human_error(&e)))
                }
            },
        );
    }

    fn leg_row(self: &Rc<Self>, l: &Leg, moderator: bool, me: Option<&str>) -> gtk::Box {
        let (state, tone) = leg_state(&l.state);
        let number = if moderator {
            &l.number
        } else {
            &l.number_masked
        };
        let row = vbox(2);
        row.set_margin_bottom(6);
        let head = hbox(8);
        head.append(&gtk::Image::from_icon_name(if l.direction == "inbound" {
            "call-incoming-symbolic"
        } else {
            "call-outgoing-symbolic"
        }));
        head.append(
            &gtk::Label::builder()
                .label(if l.display_name.is_empty() {
                    number
                } else {
                    &l.display_name
                })
                .xalign(0.0)
                .hexpand(true)
                .ellipsize(gtk::pango::EllipsizeMode::End)
                .build(),
        );
        let st = gtk::Label::new(Some(state));
        st.add_css_class("caption-heading");
        if !tone.is_empty() {
            st.add_css_class(tone);
        }
        head.append(&st);
        row.append(&head);
        let mut sub = format!(
            "{} · {number}",
            if l.direction == "inbound" {
                "позвонил сам"
            } else {
                "исходящий"
            }
        );
        if let Some(s) = l.sip_status {
            sub.push_str(&format!(" · SIP {s}"));
        }
        row.append(&dim(&sub));
        if l.state == "UNKNOWN_OUTCOME" {
            row.append(&dim(
                "Нет подтверждения от телефонной сети — сверяем. Это не значит, что звонок состоялся.",
            ));
        }
        let mine = moderator || (l.requested_by.is_some() && l.requested_by.as_deref() == me);
        let acts = hbox(6);
        let act = |text: &str, action: &'static str, danger: bool| {
            let (ui, id) = (self.clone(), l.leg_id.clone());
            let b = button(text, move || ui.leg_action(&id, action));
            if danger {
                b.add_css_class("destructive-action");
            }
            acts.append(&b);
        };
        if mine && (l.in_flight() || l.state == "UNKNOWN_OUTCOME") {
            act("Отменить", "cancel", false);
        }
        if mine && matches!(l.state.as_str(), "ANSWERED" | "CONNECTING") {
            act("Положить трубку", "hangup", true);
        }
        if mine && l.direction == "outbound" && (l.terminal || l.state == "UNKNOWN_OUTCOME") {
            act("Повторить", "redial", false);
        }
        if acts.first_child().is_some() {
            row.append(&acts);
        }
        row
    }

    fn leg_action(self: &Rc<Self>, leg_id: &str, action: &'static str) {
        let Some(cur) = self.cur() else { return };
        let id = leg_id.to_string();
        let ui = self.clone();
        runtime::spawn(
            async move { cur.api.sip_leg(&id, action).await },
            move |r| {
                if let Err(e) = r {
                    ui.toast(&sip_error(&e));
                }
            },
        );
    }

    fn dial(self: &Rc<Self>, target: DialTarget) {
        let Some(ext) = self.ext() else { return };
        let Some(cur) = ext.cur() else { return };
        ext.phone_error.set_visible(false);
        let ui = self.clone();
        runtime::spawn(
            async move { cur.api.sip_dial(&cur.call_id, &target).await },
            move |r| {
                let Some(ext) = ui.ext() else { return };
                match r {
                    Ok(()) => ext.phone_number.set_text(""),
                    Err(e) => {
                        ext.phone_error.set_text(&sip_error(&e));
                        ext.phone_error.set_visible(true);
                    }
                }
            },
        );
    }

    fn load_directory(self: &Rc<Self>, q: &str) {
        let Some(cur) = self.cur() else { return };
        let q = q.to_string();
        let ui = self.clone();
        runtime::spawn(async move { cur.api.sip_directory(&q).await }, move |r| {
            ui.draw_directory(r.unwrap_or_default())
        });
    }

    fn draw_directory(self: &Rc<Self>, dir: Directory) {
        let Some(ext) = self.ext() else { return };
        let list = &ext.phone_dir;
        clear(list);
        if dir.employees.is_empty() && dir.partners.is_empty() {
            list.append(&dim("Никого с телефоном не нашли"));
        }
        let row = |name: &str, sub: &str, target: DialTarget| {
            let r = hbox(8);
            let text = vbox(0);
            text.set_hexpand(true);
            text.append(&one_line(name));
            text.append(&dim(sub));
            r.append(&text);
            let call = gtk::Button::from_icon_name("call-start-symbolic");
            call.set_tooltip_text(Some(&format!("Позвонить: {name}")));
            call.add_css_class("circular");
            call.add_css_class("success");
            call.set_valign(gtk::Align::Center);
            let ui = self.clone();
            call.connect_clicked(move |_| ui.dial(target.clone()));
            r.append(&call);
            list.append(&r);
        };
        let with_label = |base: String, label: &str| {
            if label.is_empty() {
                base
            } else {
                format!("{base} · {label}")
            }
        };
        for e in &dir.employees {
            row(
                &e.display_name,
                &with_label(format!("Сотрудник · {}", e.number), &e.label),
                DialTarget::Employee(e.id.clone()),
            );
        }
        for p in &dir.partners {
            for n in &p.numbers {
                row(
                    &p.name,
                    &with_label(format!("{} · {}", p.company, n.number_masked), &n.label),
                    DialTarget::Partner {
                        id: p.id.clone(),
                        reference: n.reference,
                    },
                );
            }
        }
    }

    // ---------------------------------------------------- server notices

    /// A server control message (reaction, muted, unmute request).
    pub(super) fn gomon_server(self: &Rc<Self>, msg: ServerMsg) {
        match msg {
            ServerMsg::Reaction { reaction, name, .. } => {
                let Some(ext) = self.ext() else { return };
                let glyph = gomon::conf::emoji_of(&reaction).unwrap_or("👍");
                let fly = gtk::Label::new(Some(&format!("{glyph} {name}")));
                fly.add_css_class("gomon-fly");
                fly.add_css_class("osd");
                fly.set_halign(gtk::Align::Start);
                ext.reactions.append(&fly);
                let reactions = ext.reactions.clone();
                glib::timeout_add_local_once(std::time::Duration::from_secs(3), move || {
                    reactions.remove(&fly);
                });
            }
            ServerMsg::Muted { by, all } => {
                let by = if by.is_empty() {
                    "Ведущий".into()
                } else {
                    by
                };
                self.toast(&if all {
                    format!("{by} выключил(а) микрофоны всем")
                } else {
                    format!("{by} выключил(а) ваш микрофон")
                });
            }
            ServerMsg::UnmuteRequest { by, .. } => {
                // Only a request: unmuting stays the user's own decision.
                let by = if by.is_empty() {
                    "Ведущий".into()
                } else {
                    by
                };
                let toast = adw::Toast::builder()
                    .title(format!("{by} просит включить микрофон"))
                    .button_label("Включить")
                    .timeout(15)
                    .build();
                let ui = self.clone();
                toast.connect_button_clicked(move |_| {
                    let muted = ui.state.borrow().call.as_ref().is_some_and(|c| c.muted);
                    if muted {
                        ui.toggle_mute();
                    }
                });
                self.toasts.add_toast(toast);
            }
        }
    }

    /// The red hang-up button, as the web client has it: a host is asked
    /// whether to leave or to end the call for everyone, anyone else simply
    /// leaves.
    pub(super) fn hang_up(self: &Rc<Self>) {
        let host = self.state.borrow().call.as_ref().is_some_and(|c| c.host);
        if !host {
            self.leave_call();
            return;
        }
        let dialog = adw::AlertDialog::builder()
            .heading("Выйти из звонка?")
            .body("Можно выйти самому, и звонок продолжится, или завершить его у всех участников.")
            .close_response("cancel")
            .default_response("leave")
            .build();
        dialog.add_responses(&[
            ("cancel", "Отмена"),
            ("end", "Завершить для всех"),
            ("leave", "Выйти"),
        ]);
        dialog.set_response_appearance("end", adw::ResponseAppearance::Destructive);
        dialog.set_response_appearance("leave", adw::ResponseAppearance::Suggested);
        let ui = self.clone();
        dialog.connect_response(None, move |_, response| match response {
            "leave" => ui.leave_call(),
            "end" => ui.host_control(String::new(), HostAction::EndCall),
            _ => {}
        });
        dialog.present(Some(&self.window));
    }

    /// «Завершить звонок для всех?» — then ends it.
    pub(super) fn confirm_end_for_all(self: &Rc<Self>) {
        let dialog = adw::AlertDialog::builder()
            .heading("Завершить звонок для всех?")
            .body("Звонок закончится у всех участников.")
            .close_response("cancel")
            .default_response("cancel")
            .build();
        dialog.add_responses(&[("cancel", "Отмена"), ("end", "Завершить для всех")]);
        dialog.set_response_appearance("end", adw::ResponseAppearance::Destructive);
        let ui = self.clone();
        dialog.connect_response(Some("end"), move |_, _| {
            ui.host_control(String::new(), HostAction::EndCall)
        });
        dialog.present(Some(&self.window));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn media(code: &str) -> GomonError {
        GomonError::Media {
            status: 400,
            code: code.into(),
            message: "x".into(),
        }
    }

    #[test]
    fn errors_are_russian_by_code_unless_already_russian() {
        assert_eq!(
            human("forbidden", "nope"),
            "Недостаточно прав для этого действия."
        );
        assert_eq!(human("whatever", "Уже идёт"), "Уже идёт");
        assert_eq!(human("weird", ""), "Что-то пошло не так.");
        assert_eq!(human("weird", "raw"), "raw");
        assert_eq!(
            chat_error(&media("too_large"), 5 << 20),
            "Файл больше допустимого размера (5.0 МБ)."
        );
        assert_eq!(
            chat_error(&media("executable"), 0),
            "Исполняемые файлы и скрипты отправлять нельзя."
        );
        assert_eq!(
            sip_error(&media("sip_lines_busy")),
            "Все телефонные линии заняты."
        );
        assert_eq!(ended_text("REMOVED"), "Вас удалили из звонка");
    }

    #[test]
    fn chat_text_links_and_mentions() {
        assert_eq!(
            chat_markup("see https://a.b/?x=1&y <b> @anton, hi", "anton"),
            "see <a href=\"https://a.b/?x=1&amp;y\">https://a.b/?x=1&amp;y</a> &lt;b&gt; <b>@anton,</b> hi"
        );
        assert_eq!(chat_markup("@antonio", "anton"), "@antonio");
    }

    #[test]
    fn sizes_and_clock() {
        assert_eq!(fmt_size(512), "512 Б");
        assert_eq!(fmt_size(2048), "2 КБ");
        assert_eq!(fmt_size(12 << 20), "12 МБ");
        assert_eq!(fmt_clock(83), "1:23");
        assert_eq!(fmt_clock(3723), "1:02:03");
    }

    #[test]
    fn recording_outcome_is_honest() {
        assert!(rec_outcome("READY", None).contains("сохранена"));
        assert!(rec_outcome("FAILED", Some("egress died")).ends_with("egress died"));
    }
}
