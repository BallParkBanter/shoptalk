//! Mattermost messages are Markdown. This turns them into Pango markup.
//!
//! Not a renderer — a translator into what a `GtkLabel` can already draw.
//! Pango has no block layout, so anything structural (a code block, a table,
//! a quoted paragraph) is left to the caller as a separate [`Block`], and only
//! the inline span markup is produced here.
//!
//! Everything that reaches Pango is escaped first. A message is arbitrary text
//! from another person, and `<span>` in someone's message must render as those
//! six characters and never as a tag.

use pulldown_cmark::{CodeBlockKind, Event, Options, Parser, Tag, TagEnd};

/// A table column's alignment, as the header's `:---` / `:---:` / `---:` sets
/// it (shoptalk #13).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Align {
    /// No marker on the column: left.
    None,
    Left,
    Center,
    Right,
}

impl From<pulldown_cmark::Alignment> for Align {
    fn from(a: pulldown_cmark::Alignment) -> Self {
        match a {
            pulldown_cmark::Alignment::None => Align::None,
            pulldown_cmark::Alignment::Left => Align::Left,
            pulldown_cmark::Alignment::Center => Align::Center,
            pulldown_cmark::Alignment::Right => Align::Right,
        }
    }
}

/// The URL scheme mentions are rendered with. Not a real scheme — it exists so
/// a link handler can tell "open this person" from "open this web page".
pub const MENTION_SCHEME: &str = "mm-mention:";
/// `~channel-name` links (shoptalk #13): opens the channel.
pub const CHANNEL_SCHEME: &str = "mm-channel:";
/// `#hashtag` links (shoptalk #13): searches for the tag.
pub const HASHTAG_SCHEME: &str = "mm-hashtag:";
/// The Indigo theme's mention highlight (Mattermost `mentionHighlightBg` and
/// `mentionHighlightLink`), Bo's theme in the Mattermost app (shoptalk #19):
/// your own name and @here / @channel / @all.
const MENTION_HIGHLIGHT: (&str, &str) = ("#133A91", "#A4F4F4");
/// Inline code: the app's `codeSpan`, monospace on a faint tint of the text
/// colour, no border and no padding.
pub const INLINE_CODE_OPEN: &str = "<tt><span background=\"#DDDFE41F\">";

/// A message split into things a widget can be built from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Block {
    /// Pango markup for a run of prose.
    Text(String),
    /// Pango markup for a quoted paragraph, rendered in its own block.
    Quote(String),
    /// A fenced or indented code block, and its language when it named one.
    Code { language: String, text: String },
    /// A table: each cell is Pango markup, the header row apart, and each
    /// column's alignment from the header's markers.
    Table {
        header: Vec<String>,
        rows: Vec<Vec<String>>,
        align: Vec<Align>,
    },
}

/// Splits a message into blocks, translating inline Markdown into Pango markup.
pub fn parse(message: &str) -> Vec<Block> {
    // Everything resolves to itself when nobody says otherwise — used by the
    // tests and by callers with no roster to check against.
    parse_with(message, &|handle| Some(handle.to_string()))
}

/// Parses a message, tinting only the mentions `known` recognises.
/// `known` answers with the name to show for a handle, or `None` when it
/// resolves to nobody.
pub fn parse_with(message: &str, known: &dyn Fn(&str) -> Option<String>) -> Vec<Block> {
    let mut options = Options::empty();
    options.insert(Options::ENABLE_STRIKETHROUGH);
    options.insert(Options::ENABLE_TABLES);
    // "- [x] done" draws a checkbox, as the Mattermost app does (shoptalk #19).
    options.insert(Options::ENABLE_TASKLISTS);

    let mut blocks = Vec::new();
    let mut text = String::new();
    let mut code: Option<(String, String)> = None;
    // Nesting depth of list items, so a nested bullet is indented rather than
    // flattened onto the parent.
    let mut list_depth: usize = 0;
    // Per open list: the next number of a numbered list, `None` for bullets.
    let mut numbers: Vec<Option<u64>> = Vec::new();
    let mut quote_depth: usize = 0;
    // The table being read: its column alignments and rows so far, and where
    // in `text` the current cell started (cells are written into `text` like
    // any prose, then cut).
    let mut table: Option<(Vec<Align>, Vec<Vec<String>>)> = None;
    let mut cell_start = 0;

    let flush = |text: &mut String, blocks: &mut Vec<Block>| {
        let trimmed = text.trim_matches('\n');
        if !trimmed.is_empty() {
            blocks.push(Block::Text(trimmed.to_string()));
        }
        text.clear();
    };

    let flush_quote = |text: &mut String, blocks: &mut Vec<Block>| {
        let trimmed = text.trim_matches('\n');
        if !trimmed.is_empty() {
            blocks.push(Block::Quote(trimmed.to_string()));
        }
        text.clear();
    };

    let mut in_link = false;
    // While inside ![alt](url): the picture is drawn by the message row
    // (inline_image_urls), so the alt text is dropped from the sentence
    // rather than spelled into it (shoptalk #13).
    let mut in_image = false;
    // Consecutive text, gathered: the parser splits a run at every `_` or
    // `*` that might have opened emphasis, which cut a URL in two.
    let mut prose = String::new();
    for event in Parser::new_ext(message, options) {
        if in_image {
            if let Event::End(TagEnd::Image) = event {
                in_image = false;
            }
            continue;
        }
        if let (Event::Text(t), None, false) = (&event, code.as_ref(), in_link) {
            prose.push_str(t);
            continue;
        }
        if !prose.is_empty() {
            text.push_str(&inline(&prose, known));
            prose.clear();
        }
        match event {
            Event::Start(Tag::CodeBlock(kind)) => {
                flush(&mut text, &mut blocks);
                let language = match kind {
                    CodeBlockKind::Fenced(lang) => lang.to_string(),
                    CodeBlockKind::Indented => String::new(),
                };
                code = Some((language, String::new()));
            }
            Event::End(TagEnd::CodeBlock) => {
                if let Some((language, body)) = code.take() {
                    blocks.push(Block::Code {
                        language,
                        text: body.trim_end_matches('\n').to_string(),
                    });
                }
            }
            Event::Text(t) => match code.as_mut() {
                Some((_, body)) => body.push_str(&t),
                // Inside [text](url) the text is already a link, and a link
                // cannot hold another; prose outside one is gathered above.
                None => text.push_str(&inline_plain(&t, known, false)),
            },
            // Inline code is a span, not a block: it belongs in the sentence.
            Event::Code(t) => {
                text.push_str(INLINE_CODE_OPEN);
                text.push_str(&escape(&t));
                text.push_str("</span></tt>");
            }
            Event::Start(Tag::Strong) => text.push_str("<b>"),
            Event::End(TagEnd::Strong) => text.push_str("</b>"),
            Event::Start(Tag::Emphasis) => text.push_str("<i>"),
            Event::End(TagEnd::Emphasis) => text.push_str("</i>"),
            Event::Start(Tag::Strikethrough) => text.push_str("<s>"),
            Event::End(TagEnd::Strikethrough) => text.push_str("</s>"),
            Event::Start(Tag::Link { dest_url, .. }) => {
                in_link = true;
                // Pango's own link markup, so the label handles activation.
                text.push_str(&format!("<a href=\"{}\">", escape(&dest_url)));
            }
            Event::End(TagEnd::Link) => {
                in_link = false;
                text.push_str("</a>");
            }
            // The picture itself is already shown under the post, so the alt
            // text carries nothing the reader is missing; only the words
            // around it stay (shoptalk #13).
            // Only pictures the message row can show (http/https, as
            // inline_image_urls draws them); any other image keeps its alt
            // text in the sentence so nothing disappears.
            Event::Start(Tag::Image { dest_url, .. })
                if dest_url.starts_with("http://") || dest_url.starts_with("https://") =>
            {
                in_image = true
            }
            // Sized as the official app sizes them against 16 px text (28, 25,
            // 22, 20, 18, 16), semi-bold (shoptalk #13).
            Event::Start(Tag::Heading { level, .. }) => {
                text.push_str(&format!(
                    "<span size=\"{}%\" weight=\"600\">",
                    heading_percent(level as usize)
                ));
            }
            Event::End(TagEnd::Heading(_)) => {
                text.push_str("</span>\n");
            }
            Event::Start(Tag::List(start)) => {
                // A nested list opens inside its parent's item, whose text has
                // just been written and has no line break after it yet.
                if list_depth > 0 {
                    text.push('\n');
                }
                list_depth += 1;
                numbers.push(start);
            }
            Event::End(TagEnd::List(_)) => {
                list_depth = list_depth.saturating_sub(1);
                numbers.pop();
                if list_depth == 0 {
                    text.push('\n');
                }
            }
            Event::TaskListMarker(checked) => {
                for bullet in ["• ", "◦ "] {
                    if let Some(stripped) = text.strip_suffix(bullet) {
                        text.truncate(stripped.len());
                        break;
                    }
                }
                text.push_str(if checked { "☑ " } else { "☐ " });
            }
            Event::Start(Tag::Item) => {
                text.push_str(&"    ".repeat(list_depth.saturating_sub(1)));
                // Numbered lists keep their numbers; bullets alternate by
                // depth, as the official app draws them.
                match numbers.last_mut() {
                    Some(Some(n)) => {
                        text.push_str(&format!("{n}. "));
                        *n += 1;
                    }
                    _ => text.push_str(if list_depth % 2 == 1 { "• " } else { "◦ " }),
                }
            }
            Event::End(TagEnd::Item) => {
                // A nested list already ended its last line.
                if !text.ends_with('\n') {
                    text.push('\n');
                }
            }
            Event::Start(Tag::BlockQuote(_)) => quote_depth += 1,
            Event::End(TagEnd::BlockQuote(_)) => {
                quote_depth = quote_depth.saturating_sub(1);
            }
            Event::Start(Tag::Paragraph) => {
                if quote_depth > 0 && list_depth == 0 {
                    // A quoted paragraph is a block of its own, not italic.
                    flush(&mut text, &mut blocks);
                } else if quote_depth > 0 {
                    text.push_str("<i>");
                }
            }
            Event::End(TagEnd::Paragraph) => {
                if quote_depth > 0 && list_depth == 0 {
                    flush_quote(&mut text, &mut blocks);
                } else {
                    if quote_depth > 0 {
                        text.push_str("</i>");
                    }
                    text.push('\n');
                }
            }
            // A table is a block of its own, drawn as a grid. The parser
            // names each column's alignment from the header's markers.
            Event::Start(Tag::Table(alignments)) => {
                flush(&mut text, &mut blocks);
                let align = alignments.into_iter().map(Align::from).collect();
                table = Some((align, Vec::new()));
            }
            Event::Start(Tag::TableHead) | Event::Start(Tag::TableRow) => {
                if let Some((_, rows)) = table.as_mut() {
                    rows.push(Vec::new());
                }
            }
            Event::Start(Tag::TableCell) => cell_start = text.len(),
            Event::End(TagEnd::TableCell) => {
                let cell = text.split_off(cell_start.min(text.len()));
                if let Some(row) = table.as_mut().and_then(|(_, rows)| rows.last_mut()) {
                    row.push(cell.trim().to_string());
                }
            }
            Event::End(TagEnd::Table) => {
                if let Some((align, mut rows)) = table.take() {
                    let header = if rows.is_empty() {
                        Vec::new()
                    } else {
                        rows.remove(0)
                    };
                    blocks.push(Block::Table { header, rows, align });
                }
                text.clear();
            }
            Event::SoftBreak | Event::HardBreak => text.push('\n'),
            Event::Rule => text.push_str("\n────────────────────\n"),
            // Tables, footnotes, HTML: rendered as their own text rather than
            // dropped, since dropping loses what someone wrote.
            Event::Html(t) | Event::InlineHtml(t) => text.push_str(&escape(&t)),
            _ => {}
        }
    }
    text.push_str(&inline(&prose, known));
    flush(&mut text, &mut blocks);
    blocks
}

fn heading_percent(level: usize) -> u32 {
    [175, 156, 138, 125, 113, 100][level.clamp(1, 6) - 1]
}

/// Whether a message is only emoji, one to eight of them: the official app
/// draws those large ("jumbo emoji", shoptalk #13).
pub fn jumbo_emoji(message: &str) -> bool {
    let tokens: Vec<&str> = message.split_whitespace().collect();
    if tokens.is_empty() || tokens.len() > 8 {
        return false;
    }
    tokens.iter().all(|t| {
        if let Some(name) = t.strip_prefix(':').and_then(|t| t.strip_suffix(':')) {
            return matches!(
                crate::emoji::resolve(name),
                crate::emoji::Rendered::Unicode(_)
            );
        }
        !t.is_empty() && t.chars().all(|c| !c.is_ascii() && !c.is_alphabetic())
    })
}

/// Escapes for Pango, then substitutes the things Mattermost writes as text
/// but means as something else: `:shortcode:` emoji and `@name` mentions.
///
/// Done after escaping, because both replacements *emit* markup and would
/// otherwise be escaped along with everything else.
/// A bare `https://…` in prose is a link, as every Mattermost client shows
/// it; CommonMark only links one written as `<https://…>`.
fn inline(text: &str, known: &dyn Fn(&str) -> Option<String>) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = find_url(rest) {
        out.push_str(&inline_plain(&rest[..start], known, true));
        let url = url_at(&rest[start..]);
        out.push_str(&format!("<a href=\"{0}\">{0}</a>", escape(url)));
        rest = &rest[start + url.len()..];
    }
    out.push_str(&inline_plain(rest, known, true));
    out
}

/// Where the next `http://` or `https://` starts, at the start of a word.
fn find_url(text: &str) -> Option<usize> {
    let mut from = 0;
    while let Some(at) = text[from..].find("http").map(|i| i + from) {
        let starts_word = text[..at]
            .chars()
            .next_back()
            .is_none_or(|c| !c.is_alphanumeric());
        let tail = &text[at..];
        if starts_word && (tail.starts_with("https://") || tail.starts_with("http://")) {
            return Some(at);
        }
        from = at + 4;
    }
    None
}

/// The URL at the start of `text`: up to whitespace, less the punctuation a
/// sentence puts after a link. A closing bracket stays when the URL opened
/// one, as Wikipedia's do.
fn url_at(text: &str) -> &str {
    let end = text
        .find(|c: char| c.is_whitespace() || matches!(c, '<' | '>' | '"'))
        .unwrap_or(text.len());
    let mut url = &text[..end];
    loop {
        let trimmed = url.trim_end_matches(['.', ',', ';', ':', '!', '?', '\'']);
        let trimmed = match trimmed.strip_suffix(')') {
            Some(inner) if inner.matches('(').count() < inner.matches(')').count() + 1 => inner,
            _ => trimmed,
        };
        if trimmed.len() == url.len() {
            return url;
        }
        url = trimmed;
    }
}

thread_local! {
    /// Your own username, so a mention of you is highlighted (set by the app
    /// once it knows who you are).
    static OWN_HANDLE: std::cell::RefCell<String> = const { std::cell::RefCell::new(String::new()) };
}

/// Tells the parser whose mentions to highlight: the signed-in user's.
pub fn set_own_handle(handle: &str) {
    OWN_HANDLE.with(|h| *h.borrow_mut() = handle.to_string());
}

fn highlighted(handle: &str) -> bool {
    matches!(handle, "here" | "channel" | "all")
        || OWN_HANDLE.with(|h| !h.borrow().is_empty() && h.borrow().eq_ignore_ascii_case(handle))
}

fn inline_plain(
    text: &str,
    known: &dyn Fn(&str) -> Option<String>,
    linkify_mentions: bool,
) -> String {
    let escaped = escape(text);
    let mut out = String::with_capacity(escaped.len());
    let mut rest = escaped.as_str();

    while let Some(start) = rest.find([':', '@', '~', '#']) {
        out.push_str(&rest[..start]);
        let sigil = rest.as_bytes()[start];
        let after = &rest[start + 1..];
        // `~` and `#` only start a word (not "a~b", not the "&#39;" of an
        // escaped quote), as in the official app.
        let word_start = out
            .chars()
            .next_back()
            .is_none_or(|c| c.is_whitespace() || matches!(c, '(' | '[' | '>' | ','));

        let end = match sigil {
            b'~' | b'#' if !word_start => None,
            b'~' => Some(
                after
                    .find(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '-' | '_')))
                    .unwrap_or(after.len()),
            )
            .filter(|end| *end > 0),
            // A hashtag: a letter, then at least two more (Mattermost's rule).
            b'#' => Some(
                after
                    .find(|c: char| !(c.is_alphanumeric() || matches!(c, '-' | '_' | '.')))
                    .unwrap_or(after.len()),
            )
            .map(|end| after[..end].trim_end_matches('.').len())
            .filter(|end| *end >= 3 && after.chars().next().is_some_and(char::is_alphabetic)),
            b':' => after.find(':').filter(|end| {
                // A shortcode has no spaces in it; "10:30 and" is not one.
                let name = &after[..*end];
                !name.is_empty()
                    && name
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '+' || c == '-')
            }),
            b'@' if !word_start => None,
            b'@' => Some(
                after
                    .find(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_')))
                    .unwrap_or(after.len()),
            )
            .filter(|end| (1..=64).contains(end)),
            _ => Some(
                after
                    .find(|c: char| !(c.is_alphanumeric() || matches!(c, '.' | '-' | '_')))
                    .unwrap_or(after.len()),
            ),
        };

        match (sigil, end) {
            (b'~', Some(end)) => {
                let name = &after[..end];
                out.push_str(&format!("<a href=\"{CHANNEL_SCHEME}{name}\">~{name}</a>"));
                rest = &after[end..];
            }
            (b'#', Some(end)) => {
                let tag = &after[..end];
                out.push_str(&format!("<a href=\"{HASHTAG_SCHEME}{tag}\">#{tag}</a>"));
                rest = &after[end..];
            }
            (b':', Some(end)) => {
                let name = &after[..end];
                match crate::emoji::resolve(name) {
                    crate::emoji::Rendered::Unicode(glyph) => out.push_str(glyph),
                    // ponytail: a custom emoji stays as its shortcode in
                    // message bodies. Substituting the image needs a TextView
                    // with child anchors instead of a Label, which is a
                    // rewrite of the whole message row for a rare case; the
                    // shortcode is at least readable, and reaction chips do
                    // draw the picture. Upgrade when custom emoji in prose
                    // actually get in the way.
                    crate::emoji::Rendered::Custom => {
                        out.push(':');
                        out.push_str(name);
                        out.push(':');
                    }
                }
                rest = &after[end + 1..];
            }
            (b'@', Some(end)) if end > 0 && linkify_mentions => {
                // Shown as the name, not the handle: "@Anna Petrova" is who
                // was addressed, and "@apetrova" is an implementation detail
                // of the account. Tinted rather than linked — making it
                // clickable would promise a profile card this does not open.
                let handle = &after[..end];
                let shown = known(handle).unwrap_or_else(|| handle.to_string());
                // A link rather than a coloured span, so clicking it opens the
                // person. The scheme is ours; the label's activate-link
                // handler recognises it and never lets it reach a browser.
                out.push_str(&format!("<a href=\"{MENTION_SCHEME}{}\">", escape(handle)));
                if highlighted(handle) {
                    let (bg, fg) = MENTION_HIGHLIGHT;
                    out.push_str(&format!(
                        "<span background=\"{bg}\" foreground=\"{fg}\">@{}</span>",
                        escape(&shown)
                    ));
                } else {
                    out.push('@');
                    out.push_str(&escape(&shown));
                }
                out.push_str("</a>");
                rest = &after[end..];
            }
            _ => {
                out.push(sigil as char);
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

/// Escapes the five characters Pango treats as markup. Public because message
/// rendering builds a little markup of its own.
pub fn escape_for_pango(text: &str) -> String {
    escape(text)
}

/// Escapes the five characters Pango treats as markup.
fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            _ => out.push(ch),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shoptalk_13_lists_headings_links() {
        // Numbered lists keep their numbers; bullets alternate by depth.
        let t = text_of("1. one\n2. two\n   - inner\n3. three");
        assert!(
            t.contains("1. one") && t.contains("2. two") && t.contains("3. three"),
            "{t}"
        );
        assert!(t.contains("    ◦ inner"), "{t}");
        assert!(
            !t.contains("\n\n3."),
            "no blank line after a nested list: {t:?}"
        );
        let t = text_of("4. four\n5. five");
        assert!(t.starts_with("4. four"), "{t}");
        // Headings graded by level.
        assert!(text_of("# Big").contains("size=\"175%\""));
        assert!(text_of("### Small").contains("size=\"138%\""));
        // ~channel and #hashtag link; not inside words or escaped quotes.
        let t = text_of("see ~town-square and #release ok");
        assert!(
            t.contains("<a href=\"mm-channel:town-square\">~town-square</a>"),
            "{t}"
        );
        assert!(
            t.contains("<a href=\"mm-hashtag:release\">#release</a>"),
            "{t}"
        );
        let t = text_of("a~b it's #1 c#sharp #ab");
        assert!(
            !t.contains("mm-channel") && !t.contains("mm-hashtag"),
            "{t}"
        );
    }

    #[test]
    fn shoptalk_13_jumbo_emoji() {
        assert!(jumbo_emoji(":tada:"));
        assert!(jumbo_emoji(":tada: :thumbsup:"));
        assert!(jumbo_emoji("🎉👍"));
        assert!(!jumbo_emoji("yay :tada:"));
        assert!(!jumbo_emoji(""));
        assert!(!jumbo_emoji(":a: :a: :a: :a: :a: :a: :a: :a: :a:"));
    }

    fn text_of(message: &str) -> String {
        match parse(message).as_slice() {
            [Block::Text(t)] => t.clone(),
            other => panic!("expected one text block, got {other:?}"),
        }
    }

    #[test]
    fn bare_urls_become_links() {
        assert_eq!(
            text_of("see https://altlinux.space/a/b?x=1&y=2."),
            "see <a href=\"https://altlinux.space/a/b?x=1&amp;y=2\">https://altlinux.space/a/b?x=1&amp;y=2</a>."
        );
        // Brackets: kept when the URL has its own, dropped when they wrap it.
        assert_eq!(
            text_of("(https://en.wikipedia.org/wiki/Rust_(language))"),
            "(<a href=\"https://en.wikipedia.org/wiki/Rust_(language)\">https://en.wikipedia.org/wiki/Rust_(language)</a>)"
        );
        // Not inside a word, and not twice inside a written link.
        assert_eq!(text_of("xhttps://a.b"), "xhttps://a.b");
        assert_eq!(
            text_of("[docs](https://example.com)"),
            "<a href=\"https://example.com\">docs</a>"
        );
    }

    #[test]
    fn inline_styles_become_pango_spans() {
        assert_eq!(
            text_of("**bold** and *soft*"),
            "<b>bold</b> and <i>soft</i>"
        );
        assert_eq!(text_of("~~gone~~"), "<s>gone</s>");
    }

    #[test]
    fn markup_in_a_message_is_never_markup() {
        // The whole reason to escape: this is someone's text, not a tag.
        assert_eq!(
            text_of("<span foreground='red'>hi</span> & <b>"),
            "&lt;span foreground=&apos;red&apos;&gt;hi&lt;/span&gt; &amp; &lt;b&gt;"
        );
    }

    #[test]
    fn code_fences_come_out_as_their_own_block() {
        let blocks = parse("before\n\n```rust\nlet x = 1;\n```\n\nafter");
        assert_eq!(
            blocks,
            vec![
                Block::Text("before".into()),
                Block::Code {
                    language: "rust".into(),
                    text: "let x = 1;".into()
                },
                Block::Text("after".into()),
            ]
        );
    }

    #[test]
    fn code_content_is_not_escaped_twice() {
        // It goes into a non-markup label, so it must stay literal.
        let blocks = parse("```\n<b>&\n```");
        assert_eq!(
            blocks,
            vec![Block::Code {
                language: String::new(),
                text: "<b>&".into()
            }]
        );
    }

    #[test]
    fn links_keep_their_target() {
        assert_eq!(
            text_of("[docs](https://example.com/a?b=1&c=2)"),
            "<a href=\"https://example.com/a?b=1&amp;c=2\">docs</a>"
        );
    }

    #[test]
    fn inline_image_alt_is_dropped_from_the_sentence() {
        // shoptalk #13: the picture is drawn by the message row, so the alt
        // text is not also spelled into it; the words around it remain, and
        // a link in the same sentence is untouched.
        assert_eq!(text_of("look ![chart](https://x/y.png) here"), "look  here");
        assert_eq!(
            text_of("see [docs](https://example.com) and ![c](https://x/y.png) here"),
            "see <a href=\"https://example.com\">docs</a> and  here"
        );
    }

    #[test]
    fn a_picture_the_row_cannot_show_keeps_its_alt_text() {
        // Not http(s): inline_image_urls does not draw it, so the words stay.
        assert_eq!(text_of("see ![the chart](files/chart.png) here"), "see the chart here");
    }

    #[test]
    fn an_image_only_message_leaves_no_text_block() {
        // shoptalk #13: the picture is the whole message, so there is nothing
        // to say in prose — no empty Block::Text above it.
        assert!(parse("![chart](https://x/y.png)").is_empty());
    }

    #[test]
    fn lists_are_indented_by_depth() {
        assert_eq!(text_of("- one\n- two"), "• one\n• two");
        assert_eq!(text_of("- [x] done\n- [ ] todo"), "☑ done\n☐ todo");
        // shoptalk #13: nested bullets alternate, as in the official app.
        assert_eq!(text_of("- one\n    - deep"), "• one\n    ◦ deep");
    }

    #[test]
    fn an_unknown_mention_is_left_alone() {
        let blocks = parse_with("hi @nobody and @anna", &|name| {
            (name == "anna").then(|| "Anna Petrova".to_string())
        });
        let Block::Text(rendered) = &blocks[0] else {
            panic!("expected text");
        };
        // Unknown but username-shaped: linked by handle and shown as @handle.
        assert!(
            rendered.contains("<a href=\"mm-mention:nobody\">@nobody</a>"),
            "got {rendered:?}"
        );
        // Shown by name, linked by handle: the label shows who was
        // addressed, the target says which account to open.
        assert!(
            rendered.contains("<a href=\"mm-mention:anna\">@Anna Petrova</a>"),
            "got {rendered:?}"
        );
    }

    #[test]
    fn unknown_username_shaped_mention_becomes_a_link() {
        let blocks = parse_with("hi @sam.k", &|_| None);
        let Block::Text(rendered) = &blocks[0] else {
            panic!("expected text");
        };
        assert!(
            rendered.contains("<a href=\"mm-mention:sam.k\">@sam.k</a>"),
            "got {rendered:?}"
        );
    }

    #[test]
    fn email_address_is_not_a_mention() {
        assert_eq!(text_of("email@host.com"), "email@host.com");
    }

    #[test]
    fn shortcodes_become_emoji_and_mentions_are_linked() {
        assert_eq!(text_of("nice :tada:"), "nice 🎉");
        // Linked, not merely coloured: clicking a mention opens the person.
        assert!(text_of("hi @anna").contains("<a href=\"mm-mention:anna\">@anna</a>"));
    }

    #[test]
    fn colons_that_are_not_shortcodes_are_left_alone() {
        // A time, a ratio and an unknown name must all survive as written.
        assert_eq!(text_of("at 10:30 sharp"), "at 10:30 sharp");
        assert_eq!(text_of("ratio 4:3"), "ratio 4:3");
        assert_eq!(text_of(":not_an_emoji:"), ":not_an_emoji:");
    }

    #[test]
    fn a_table_is_a_grid_of_its_cells() {
        let blocks =
            parse("before\n\n| a | **b** |\n| - | - |\n| 1 | [2](https://x.org) |\n\nafter");
        assert!(matches!(&blocks[0], Block::Text(t) if t == "before"));
        let Block::Table { header, rows, .. } = &blocks[1] else {
            panic!("no table in {blocks:?}");
        };
        assert_eq!(header, &["a", "<b>b</b>"]);
        assert_eq!(
            rows,
            &[vec![
                "1".to_string(),
                "<a href=\"https://x.org\">2</a>".to_string()
            ]]
        );
        assert!(matches!(&blocks[2], Block::Text(t) if t == "after"));
    }

    #[test]
    fn a_table_keeps_each_column_alignment() {
        // `:--` left, `:-:` center, `--:` right (shoptalk #13).
        let blocks = parse("| a | b | c |\n|:--|:-:|--:|\n| 1 | 2 | 3 |");
        let Block::Table { align, .. } = &blocks[0] else {
            panic!("no table in {blocks:?}");
        };
        assert_eq!(align, &[Align::Left, Align::Center, Align::Right]);
        // No markers on the column at all: left.
        let blocks = parse("| a | b |\n| - | - |\n| 1 | 2 |");
        let Block::Table { align, .. } = &blocks[0] else {
            panic!("no table in {blocks:?}");
        };
        assert_eq!(align, &[Align::None, Align::None]);
    }

    #[test]
    fn block_quotes_are_their_own_blocks() {
        assert_eq!(parse("> hello"), vec![Block::Quote("hello".into())]);
        assert_eq!(
            parse("> hello\n\nafter"),
            vec![Block::Quote("hello".into()), Block::Text("after".into()),]
        );
    }

    #[test]
    fn plain_text_survives_unchanged() {
        assert_eq!(text_of("just a sentence"), "just a sentence");
    }
}
