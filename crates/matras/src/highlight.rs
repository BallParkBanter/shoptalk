//! Code colours for code blocks (shoptalk #19), as Pango markup.
//!
//! The Mattermost app colours code with highlight.js in the theme's code
//! theme; the Indigo theme's is Solarized Dark. This is a small lexer, not
//! highlight.js: comments, strings, numbers, keywords, types and calls, which
//! is what makes the colours in a chat code block. It runs once per post
//! version (the feed keeps built rows), and is linear in the text.

/// Solarized Dark, as highlight.js's `solarized-dark` theme uses it.
pub const TEXT: &str = "#839496";
const COMMENT: &str = "#586E75";
const KEYWORD: &str = "#859900";
const STRING: &str = "#2AA198";
const NUMBER: &str = "#2AA198";
const TYPE: &str = "#B58900";
const CALL: &str = "#268BD2";
const META: &str = "#CB4B16";

const KEYWORDS: &[&str] = &[
    "as",
    "async",
    "await",
    "break",
    "case",
    "catch",
    "class",
    "const",
    "continue",
    "def",
    "default",
    "do",
    "elif",
    "else",
    "enum",
    "except",
    "export",
    "extends",
    "false",
    "finally",
    "fn",
    "for",
    "from",
    "func",
    "function",
    "if",
    "impl",
    "import",
    "in",
    "is",
    "let",
    "loop",
    "match",
    "mod",
    "mut",
    "new",
    "nil",
    "None",
    "not",
    "null",
    "of",
    "or",
    "and",
    "package",
    "pass",
    "pub",
    "raise",
    "return",
    "self",
    "Self",
    "static",
    "struct",
    "super",
    "switch",
    "then",
    "fi",
    "done",
    "esac",
    "this",
    "throw",
    "trait",
    "true",
    "True",
    "False",
    "try",
    "type",
    "typeof",
    "use",
    "var",
    "where",
    "while",
    "with",
    "yield",
    "interface",
    "void",
    "local",
    "echo",
    "export",
    "select",
    "insert",
    "update",
    "delete",
    "create",
    "table",
    "into",
    "values",
    "set",
];

fn escape(s: &str) -> String {
    gtk::glib::markup_escape_text(s).to_string()
}

fn span(out: &mut String, colour: &str, text: &str) {
    out.push_str("<span foreground=\"");
    out.push_str(colour);
    out.push_str("\">");
    out.push_str(&escape(text));
    out.push_str("</span>");
}

/// How a language writes its line comments.
fn line_comment(language: &str) -> &'static [&'static str] {
    match language.to_ascii_lowercase().as_str() {
        "python" | "py" | "bash" | "sh" | "shell" | "zsh" | "yaml" | "yml" | "toml" | "ruby"
        | "rb" | "perl" | "r" | "dockerfile" | "make" | "makefile" | "ini" | "conf" => &["#"],
        "sql" | "lua" | "haskell" | "hs" => &["--"],
        "" | "text" | "txt" | "plaintext" | "log" | "output" => &[],
        _ => &["//", "#"],
    }
}

/// One line of code as Pango markup in Solarized Dark. A block comment that
/// runs over lines is carried through `in_block`.
pub fn line(language: &str, text: &str, in_block: &mut bool) -> String {
    let plain = matches!(
        language.to_ascii_lowercase().as_str(),
        "text" | "txt" | "plaintext" | "log" | "output"
    );
    let mut out = String::with_capacity(text.len() * 2);
    if plain {
        span(&mut out, TEXT, text);
        return out;
    }
    let comments = line_comment(language);
    let chars: Vec<char> = text.chars().collect();
    let mut i = 0;
    let mut plain_run = String::new();
    let flush = |out: &mut String, run: &mut String| {
        if !run.is_empty() {
            span(out, TEXT, run);
            run.clear();
        }
    };
    while i < chars.len() {
        let rest: String = chars[i..].iter().collect();
        if *in_block {
            let end = rest.find("*/").map(|e| e + 2).unwrap_or(rest.len());
            flush(&mut out, &mut plain_run);
            span(&mut out, COMMENT, &rest[..end]);
            if end < rest.len() || rest.ends_with("*/") {
                *in_block = false;
            }
            i += rest[..end].chars().count();
            continue;
        }
        if rest.starts_with("/*") && !comments.is_empty() && comments[0] == "//" {
            *in_block = true;
            continue;
        }
        if comments.iter().any(|c| rest.starts_with(c)) {
            // `#` starts a comment only at a word boundary (`a#b`, `#[derive]`).
            let hash_attr = rest.starts_with("#[") || rest.starts_with("#!");
            let starts_word = i == 0 || chars[i - 1].is_whitespace();
            if !(rest.starts_with('#') && (hash_attr && comments.contains(&"//") || !starts_word)) {
                flush(&mut out, &mut plain_run);
                span(&mut out, COMMENT, &rest);
                return out;
            }
        }
        let c = chars[i];
        if c == '"' || c == '\'' || c == '`' {
            // A Rust lifetime (`'a`) is not a string.
            if c == '\'' && language.eq_ignore_ascii_case("rust") {
                let close = chars[i + 1..].iter().position(|&x| x == '\'');
                if close.map_or(true, |n| n > 2) {
                    plain_run.push(c);
                    i += 1;
                    continue;
                }
            }
            let mut j = i + 1;
            while j < chars.len() && chars[j] != c {
                if chars[j] == '\\' {
                    j += 1;
                }
                j += 1;
            }
            let end = (j + 1).min(chars.len());
            flush(&mut out, &mut plain_run);
            span(&mut out, STRING, &chars[i..end].iter().collect::<String>());
            i = end;
            continue;
        }
        if c.is_ascii_digit()
            && (i == 0 || !(chars[i - 1].is_alphanumeric() || chars[i - 1] == '_'))
        {
            let mut j = i;
            while j < chars.len()
                && (chars[j].is_ascii_alphanumeric() || chars[j] == '.' || chars[j] == '_')
            {
                j += 1;
            }
            flush(&mut out, &mut plain_run);
            span(&mut out, NUMBER, &chars[i..j].iter().collect::<String>());
            i = j;
            continue;
        }
        if c.is_alphabetic() || c == '_' {
            let mut j = i;
            while j < chars.len() && (chars[j].is_alphanumeric() || chars[j] == '_') {
                j += 1;
            }
            let word: String = chars[i..j].iter().collect();
            let next = chars.get(j).copied();
            let colour = if KEYWORDS.contains(&word.as_str()) {
                Some(KEYWORD)
            } else if next == Some('!') {
                Some(META)
            } else if next == Some('(') {
                Some(CALL)
            } else if !language.is_empty()
                && word.chars().next().is_some_and(char::is_uppercase)
                && word.chars().any(char::is_lowercase)
            {
                Some(TYPE)
            } else {
                None
            };
            match colour {
                Some(colour) => {
                    flush(&mut out, &mut plain_run);
                    span(&mut out, colour, &word);
                }
                None => plain_run.push_str(&word),
            }
            i = j;
            continue;
        }
        plain_run.push(c);
        i += 1;
    }
    flush(&mut out, &mut plain_run);
    out
}

/// Lines of code as markup, numbered the way the Mattermost app numbers a
/// block of more than one line: "1." in the text colour at 75 %.
pub fn block(language: &str, lines: &[&str], numbered: bool, first: usize) -> String {
    let digits = (first + lines.len()).to_string().len();
    let mut in_block = false;
    let mut out = String::new();
    for (n, text) in lines.iter().enumerate() {
        if n > 0 {
            out.push('\n');
        }
        if numbered {
            out.push_str(&format!(
                "<span foreground=\"{TEXT}\" alpha=\"75%\">{:>width$}. </span>",
                first + n,
                width = digits
            ));
        }
        out.push_str(&line(language, text, &mut in_block));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keywords_strings_and_comments_get_colours() {
        let mut b = false;
        let m = line("rust", "fn main() { let s = \"hi\"; } // done", &mut b);
        assert!(m.contains(&format!("<span foreground=\"{KEYWORD}\">fn</span>")));
        assert!(m.contains(&format!("<span foreground=\"{CALL}\">main</span>")));
        assert!(m.contains(&format!(
            "<span foreground=\"{STRING}\">&quot;hi&quot;</span>"
        )));
        assert!(m.contains(&format!("<span foreground=\"{COMMENT}\">// done</span>")));
    }

    #[test]
    fn block_comments_carry_over_lines_and_numbers_are_padded() {
        let m = block("c", &["/* a", "b */ int x = 1;"], true, 1);
        assert!(m.contains(&format!("<span foreground=\"{COMMENT}\">b */</span>")));
        assert!(m.contains("1. </span>"));
        assert!(m.contains(&format!("<span foreground=\"{NUMBER}\">1</span>")));
    }

    #[test]
    fn markup_is_escaped_and_plain_text_stays_plain() {
        let mut b = false;
        assert!(line("text", "a < b & c", &mut b).contains("a &lt; b &amp; c"));
        assert!(line("bash", "echo $HOME # where", &mut b).contains("# where"));
    }
}
