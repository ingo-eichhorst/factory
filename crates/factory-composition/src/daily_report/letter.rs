//! A report's parts as the two bodies of a mail: plain text, and HTML that
//! says the same. Both are made of one list of [`Block`]s, so neither can
//! hold something the other does not.
//!
//! The HTML has styles on its elements only, and no image, script or address
//! it would load something from. It names no colour for text or background:
//! the reader's own stay, light or dark, and what is set apart is set apart
//! by size and by opacity.

/// One piece of a section.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Block {
    /// A sentence of its own.
    Line(String),
    /// What the entries after it share.
    Head(String),
    Entry(Entry),
    /// A sentence about the whole section, apart from its entries.
    Note(String),
    /// What did not fit.
    More(String, Option<String>),
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Entry {
    pub title: String,
    pub link: Option<String>,
    pub lines: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Section {
    pub title: String,
    pub blocks: Vec<Block>,
}

/// Somebody's words as one line: no line break, no control character, and
/// nothing that turns the direction of what follows it.
pub fn clean(text: &str) -> String {
    let turns = |c: char| matches!(c, '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}' | '\u{200E}' | '\u{200F}');
    let words = text.split(|c: char| c.is_whitespace() || c.is_control()).map(|w| w.replace(turns, "")).filter(|w| !w.is_empty());
    words.collect::<Vec<_>>().join(" ")
}

/// [`clean`], and at most `limit` characters of it, cut at a word.
pub fn short(text: &str, limit: usize) -> String {
    let line = clean(text);
    if line.chars().count() <= limit {
        return line;
    }
    let mut kept: String = line.chars().take(limit - 1).collect();
    if let Some(space) = kept.rfind(' ').filter(|at| at * 2 > kept.len()) {
        kept.truncate(space);
    }
    format!("{}…", kept.trim_end())
}

/// A text of several lines that is shown whole, each line by itself.
pub fn lines(text: &str) -> Vec<String> {
    text.lines().map(clean).filter(|l| !l.is_empty()).collect()
}

pub fn text(intro: &[String], sections: &[Section]) -> String {
    let mut out = intro.join("\n\n");
    for section in sections {
        out.push_str(&format!("\n\n\n{}\n", section.title.to_uppercase()));
        // An entry of several lines stands by itself, one of a line in a list.
        let mut apart = false;
        for (n, block) in section.blocks.iter().enumerate() {
            let long = matches!(block, Block::Entry(entry) if !entry.lines.is_empty());
            let starts = matches!(block, Block::Head(_) | Block::Note(_));
            out.push_str(if n > 0 && (long || starts || apart) { "\n\n" } else { "\n" });
            match block {
                Block::Line(said) | Block::Head(said) | Block::Note(said) => out.push_str(said),
                Block::Entry(entry) => {
                    out.push_str(&format!("• {}", entry.title));
                    for line in entry.lines.iter().chain(&entry.link) {
                        out.push_str(&format!("\n  {line}"));
                    }
                }
                Block::More(said, link) => {
                    out.push_str(&format!("… {said}"));
                    out.extend(link.iter().map(|l| format!("\n  {l}")));
                }
            }
            apart = long;
        }
    }
    out.push('\n');
    out
}

fn escaped(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            c => out.push(c),
        }
    }
    out
}

fn linked(said: &str, link: Option<&String>) -> String {
    match link {
        // Its own colour would be the browser's blue, which nobody reads on
        // a dark page that the mail program darkened by itself.
        Some(link) => format!("<a href=\"{}\" style=\"color:inherit\">{}</a>", escaped(link), escaped(said)),
        None => escaped(said),
    }
}

pub fn html(language: &str, title: &str, intro: &[String], sections: &[Section]) -> String {
    let mut out = format!(
        "<!DOCTYPE html>\n<html lang=\"{language}\">\n<head>\n<meta charset=\"utf-8\">\n\
         <meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n\
         <meta name=\"color-scheme\" content=\"light dark\">\n<title>{}</title>\n</head>\n\
         <body style=\"margin:0;color-scheme:light dark\">\n\
         <div style=\"max-width:600px;margin:0 auto;padding:16px;font:16px/1.45 -apple-system,BlinkMacSystemFont,'Segoe UI',Roboto,sans-serif;overflow-wrap:anywhere\">\n",
        escaped(title)
    );
    for (n, said) in intro.iter().enumerate() {
        let size = if n == 0 { "font-size:19px;font-weight:600;" } else { "" };
        out.push_str(&format!("<p style=\"{size}margin:0 0 12px\">{}</p>\n", escaped(said)));
    }
    for section in sections {
        out.push_str(&format!(
            "<h2 style=\"font-size:17px;margin:28px 0 8px;padding-top:12px;border-top:1px solid rgba(128,128,128,.4)\">{}</h2>\n",
            escaped(&section.title)
        ));
        for block in &section.blocks {
            out.push_str(&match block {
                Block::Line(said) => format!("<p style=\"margin:0 0 8px\">{}</p>\n", escaped(said)),
                Block::Note(said) => format!("<p style=\"margin:14px 0 8px\">{}</p>\n", escaped(said)),
                Block::Head(said) => format!("<h3 style=\"font-size:15px;margin:16px 0 6px;opacity:.75\">{}</h3>\n", escaped(said)),
                Block::Entry(entry) => {
                    let lines: String = entry.lines.iter().map(|l| format!("<br><span style=\"font-size:15px;opacity:.8\">{}</span>", escaped(l))).collect();
                    let weight = if entry.lines.is_empty() { "" } else { "font-weight:600" };
                    format!("<p style=\"margin:0 0 10px\"><span style=\"{weight}\">{}</span>{lines}</p>\n", linked(&entry.title, entry.link.as_ref()))
                }
                Block::More(said, link) => format!("<p style=\"margin:0 0 8px;opacity:.75\">… {}</p>\n", linked(said, link.as_ref())),
            });
        }
    }
    out.push_str("</div>\n</body>\n</html>\n");
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_somebody_wrote_is_one_line_and_no_markup() {
        assert_eq!(clean(" a\r\n\tb\u{0}c \u{202E}d\u{2066} "), "a b c d");
        assert_eq!(short("one two three four", 12), "one two…");
        assert_eq!(short("onetwothreefour", 8), "onetwot…");
        let nasty = "<script>alert('x')</script> & \"y\"";
        let sections = [Section {
            title: nasty.into(),
            blocks: vec![
                Block::Entry(Entry { title: nasty.into(), link: Some("https://x.test/\"onclick=\"y".into()), lines: vec![nasty.into()] }),
                Block::Line(nasty.into()),
                Block::Head(nasty.into()),
                Block::Note(nasty.into()),
                Block::More(nasty.into(), None),
            ],
        }];
        let page = html("en", nasty, &[nasty.into()], &sections);
        assert!(!page.contains("<script") && !page.contains("\"onclick") && !page.contains("alert('"), "{page}");
        assert_eq!(page.matches("&lt;script&gt;alert(&#39;x&#39;)&lt;/script&gt; &amp; &quot;y&quot;").count(), 9);
    }
}
