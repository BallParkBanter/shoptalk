//! The Mattermost app's bottom sheets for a post (shoptalk #19): press and hold
//! a message for its options, press and hold a code block for "Copy Code",
//! and a tap on a code block opens it full screen.
//!
//! Order and labels follow mattermost-mobile `app/screens/post_options`:
//! the reaction bar, Reply, Mark as Unread, Copy Link, Save, Copy Text, Pin to
//! Channel, Edit, Delete. Shoptalk's own extras (Forward, Remind, Edit
//! History, Summarize Thread, Move Thread) come after them, so nothing is lost.

use adw::prelude::*;
use mattermost_api::models::Post;

use super::message::{MessageActions, PostAction};
use crate::emoji;
use crate::state::SharedState;

/// mattermost-mobile `reaction_bar/index.ts` `DEFAULT_EMOJIS`.
const DEFAULT_EMOJIS: &[&str] = &[
    "+1",
    "smiley",
    "white_check_mark",
    "heart",
    "eyes",
    "raised_hands",
];

/// Six quick reactions: the most used recent ones first, then the defaults
/// not already there (`mergeRecentWithDefault`).
pub fn quick_reactions(recent: &[String]) -> Vec<String> {
    let mut out: Vec<String> = recent.iter().take(6).cloned().collect();
    for name in DEFAULT_EMOJIS {
        if out.len() >= 6 {
            break;
        }
        if !out.iter().any(|n| n == name) {
            out.push((*name).to_string());
        }
    }
    out
}

fn sheet() -> (adw::Dialog, gtk::Box) {
    let dialog = adw::Dialog::builder()
        .presentation_mode(adw::DialogPresentationMode::BottomSheet)
        .width_request(360)
        .follows_content_size(true)
        .build();
    let content = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .margin_top(8)
        .margin_bottom(12)
        .build();
    content.add_css_class("post-sheet");
    (dialog, content)
}

/// One row of a sheet: icon and label, 48 px high as in the app.
fn option(
    content: &gtk::Box,
    dialog: &adw::Dialog,
    icon: &str,
    label: &str,
    destructive: bool,
    run: impl Fn() + 'static,
) {
    let row = gtk::Box::builder()
        .orientation(gtk::Orientation::Horizontal)
        .spacing(16)
        .build();
    row.append(&gtk::Image::from_icon_name(icon));
    row.append(&gtk::Label::builder().label(label).xalign(0.0).build());
    let button = gtk::Button::builder().child(&row).build();
    button.add_css_class("flat");
    button.add_css_class("sheet-option");
    if destructive {
        button.add_css_class("destructive");
    }
    let dialog = dialog.downgrade();
    button.connect_clicked(move |_| {
        if let Some(d) = dialog.upgrade() {
            d.close();
        }
        run();
    });
    content.append(&button);
}

pub struct PostSheet<'a> {
    pub post: &'a Post,
    pub state: &'a SharedState,
    pub avatars: &'a crate::avatars::Avatars,
    pub actions: &'a MessageActions,
    pub mine: bool,
    pub offer_reply: bool,
}

/// Press and hold on a message.
pub fn post_options(anchor: &gtk::Widget, p: PostSheet) {
    super::touch_debug::log("post options sheet opened");
    let (dialog, content) = sheet();
    let post = p.post;
    let actions = p.actions;

    // The reaction bar.
    let recent = {
        let st = p.state.borrow();
        let me = st.me.id.clone();
        emoji::recent_names(
            st.preferences
                .iter()
                .find(|pr| pr.category == emoji::RECENT_CATEGORY && pr.name == me)
                .map(|pr| pr.value.as_str()),
        )
    };
    let bar = gtk::Box::builder()
        .orientation(gtk::Orientation::Horizontal)
        .homogeneous(true)
        .spacing(4)
        .margin_start(16)
        .margin_end(16)
        .margin_bottom(8)
        .build();
    bar.add_css_class("reaction-bar");
    for name in quick_reactions(&recent) {
        let b = gtk::Button::builder().label(emoji::label(&name)).build();
        b.add_css_class("reaction-bar-emoji");
        let (toggle, post_id, d) = (
            actions.toggle_reaction.clone(),
            post.id.clone(),
            dialog.downgrade(),
        );
        b.connect_clicked(move |_| {
            if let Some(d) = d.upgrade() {
                d.close();
            }
            toggle(post_id.clone(), name.clone());
        });
        bar.append(&b);
    }
    let more = gtk::Button::builder()
        .icon_name("mm-emoticon-symbolic")
        .tooltip_text("Add Reaction")
        .build();
    more.add_css_class("reaction-bar-emoji");
    more.connect_clicked({
        let (state, avatars, toggle, post_id, d) = (
            p.state.clone(),
            p.avatars.clone(),
            actions.toggle_reaction.clone(),
            post.id.clone(),
            dialog.downgrade(),
        );
        move |b| {
            let d2 = d.clone();
            let (toggle, post_id) = (toggle.clone(), post_id.clone());
            let picker = super::message::emoji_picker(&state, &avatars, move |name| {
                if let Some(d) = d2.upgrade() {
                    d.close();
                }
                toggle(post_id.clone(), name);
            });
            picker.set_parent(b);
            picker.connect_closed(|p| {
                let p = p.clone();
                gtk::glib::idle_add_local_once(move || p.unparent());
            });
            picker.popup();
        }
    });
    bar.append(&more);
    content.append(&bar);
    content.append(&gtk::Separator::new(gtk::Orientation::Horizontal));

    let act = |a: PostAction| {
        let (f, id) = (actions.post_action.clone(), post.id.clone());
        move || f(id.clone(), a)
    };
    let saved = p.state.borrow().saved_posts.contains(&post.id);
    if p.offer_reply {
        let (open, root) = (actions.open_thread.clone(), post.thread_root().to_string());
        option(
            &content,
            &dialog,
            "mail-reply-sender-symbolic",
            "Reply",
            false,
            move || open(root.clone()),
        );
    }
    option(
        &content,
        &dialog,
        "mail-unread-symbolic",
        "Mark as Unread",
        false,
        act(PostAction::MarkUnread),
    );
    option(
        &content,
        &dialog,
        "insert-link-symbolic",
        "Copy Link",
        false,
        act(PostAction::CopyLink),
    );
    if saved {
        option(
            &content,
            &dialog,
            "mm-bookmark-symbolic",
            "Unsave",
            false,
            act(PostAction::Unsave),
        );
    } else {
        option(
            &content,
            &dialog,
            "mm-bookmark-symbolic",
            "Save",
            false,
            act(PostAction::Save),
        );
    }
    if !post.message.is_empty() {
        option(
            &content,
            &dialog,
            "edit-copy-symbolic",
            "Copy Text",
            false,
            act(PostAction::CopyText),
        );
    }
    if post.is_pinned {
        option(
            &content,
            &dialog,
            "view-pin-symbolic",
            "Unpin from Channel",
            false,
            act(PostAction::Unpin),
        );
    } else {
        option(
            &content,
            &dialog,
            "view-pin-symbolic",
            "Pin to Channel",
            false,
            act(PostAction::Pin),
        );
    }
    if p.mine {
        option(
            &content,
            &dialog,
            "document-edit-symbolic",
            "Edit",
            false,
            act(PostAction::Edit),
        );
        option(
            &content,
            &dialog,
            "user-trash-symbolic",
            "Delete",
            true,
            act(PostAction::Delete),
        );
    }
    // Shoptalk's extras, after Mattermost's own.
    content.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
    option(
        &content,
        &dialog,
        "mail-forward-symbolic",
        "Forward",
        false,
        act(PostAction::Forward),
    );
    option(
        &content,
        &dialog,
        "alarm-symbolic",
        "Remind",
        false,
        act(PostAction::Remind),
    );
    if post.is_edited() {
        option(
            &content,
            &dialog,
            "document-open-recent-symbolic",
            "Edit History",
            false,
            act(PostAction::History),
        );
    }
    if post.reply_count > 0 {
        option(
            &content,
            &dialog,
            "format-justify-left-symbolic",
            "Summarize Thread",
            false,
            act(PostAction::Summarise),
        );
        option(
            &content,
            &dialog,
            "go-jump-symbolic",
            "Move Thread",
            false,
            act(PostAction::MoveThread),
        );
    }
    // A tall menu scrolls rather than leaving the screen.
    let scroller = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .propagate_natural_height(true)
        .max_content_height(620)
        .child(&content)
        .build();
    dialog.set_child(Some(&scroller));
    dialog.present(Some(anchor));
}

fn copy(anchor: &gtk::Widget, text: &str) {
    anchor.clipboard().set_text(text);
    if let Some(window) = anchor.root().and_downcast::<adw::ApplicationWindow>() {
        super::message::window_toast(&window, "Code copied");
    }
}

/// Press and hold on a code block (`markdown_code_block` `handleLongPress`).
pub fn code_options(anchor: &gtk::Widget, code: &str) {
    let (dialog, content) = sheet();
    let (anchor2, code) = (anchor.clone(), code.to_string());
    option(
        &content,
        &dialog,
        "edit-copy-symbolic",
        "Copy Code",
        false,
        move || copy(&anchor2, &code),
    );
    dialog.set_child(Some(&content));
    dialog.present(Some(anchor));
}

/// The title the app gives the code screen: "Rust Code", or "Code".
pub fn code_title(language: &str) -> String {
    let l = language.trim();
    if l.is_empty() {
        return "Code".into();
    }
    let name = match l.to_ascii_lowercase().as_str() {
        "rs" | "rust" => "Rust".to_string(),
        "js" | "javascript" => "JavaScript".to_string(),
        "ts" | "typescript" => "TypeScript".to_string(),
        "py" | "python" => "Python".to_string(),
        "sh" | "bash" | "shell" => "Bash".to_string(),
        "json" => "JSON".to_string(),
        "sql" => "SQL".to_string(),
        "yaml" | "yml" => "YAML".to_string(),
        "html" => "HTML".to_string(),
        "css" => "CSS".to_string(),
        "go" | "golang" => "Go".to_string(),
        "cpp" | "c++" => "C++".to_string(),
        other => {
            let mut c = other.chars();
            c.next()
                .map(|f| f.to_uppercase().collect::<String>() + c.as_str())
                .unwrap_or_default()
        }
    };
    format!("{name} Code")
}

/// A tap on a code block: the whole block full screen, numbered and
/// colored, with a copy button in the header (the app copies from here by
/// selecting; the button is the same action in one tap).
pub fn code_view(anchor: &gtk::Widget, code: &str, language: &str) {
    let dialog = adw::Dialog::builder()
        .title(code_title(language))
        .content_width(400)
        .content_height(760)
        .build();
    let header = adw::HeaderBar::new();
    let copy_button = gtk::Button::builder()
        .icon_name("edit-copy-symbolic")
        .tooltip_text("Copy Code")
        .build();
    {
        let code = code.to_string();
        copy_button.connect_clicked(move |b| copy(b.upcast_ref(), &code));
    }
    header.pack_end(&copy_button);
    let lines: Vec<&str> = code.lines().collect();
    let label = gtk::Label::builder()
        .xalign(0.0)
        .yalign(0.0)
        .selectable(true)
        .wrap(false)
        .build();
    label.set_markup(&crate::highlight::block(
        language,
        &lines,
        lines.len() > 1,
        1,
    ));
    label.add_css_class("message-code");
    label.add_css_class("monospace");
    let scroller = gtk::ScrolledWindow::builder()
        .child(&label)
        .vexpand(true)
        .build();
    scroller.add_css_class("code-view");
    let view = adw::ToolbarView::new();
    view.add_top_bar(&header);
    view.set_content(Some(&scroller));
    dialog.set_child(Some(&view));
    dialog.present(Some(anchor));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quick_reactions_put_recent_first_then_defaults() {
        assert_eq!(
            quick_reactions(&[]),
            [
                "+1",
                "smiley",
                "white_check_mark",
                "heart",
                "eyes",
                "raised_hands"
            ]
        );
        let recent = vec!["fire".to_string(), "heart".to_string()];
        assert_eq!(
            quick_reactions(&recent),
            ["fire", "heart", "+1", "smiley", "white_check_mark", "eyes"]
        );
    }

    #[test]
    fn code_titles_name_the_language() {
        assert_eq!(code_title("rust"), "Rust Code");
        assert_eq!(code_title(""), "Code");
        assert_eq!(code_title("kotlin"), "Kotlin Code");
    }
}
