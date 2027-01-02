//! What a channel of kind `email` hands to its server (`#463`): the server it
//! may be, the message as RFC 5322 and MIME have it, and the `curl` config it
//! goes out with.
//!
//! Pure, like `channels`: reading the login and the addresses and running
//! `curl` are the daemon's L2 code. Nothing here puts a value into an error:
//! an address is as private as a chat id.

use crate::channels::{is_this_machine, quoted};
use chrono::{DateTime, Utc};

/// The longest text or HTML one mail carries. Far more than anything Factory
/// writes: a text over it is a mistake.
pub const BODY_LIMIT: usize = 512 * 1024;
/// A subject is cut here: a phone shows forty characters of it.
const SUBJECT_LIMIT: usize = 150;
/// The longest line of an encoded body, without its line break (RFC 2045).
const LINE: usize = 76;
/// How much of a header goes into one encoded word. With `Subject: ` and the
/// word's own frame around it, the line stays under the 76 RFC 2047 allows.
const WORD: usize = 52;

/// Where a mail is handed in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Server {
    url: String,
    /// The connection starts in the clear and is upgraded before anything
    /// else is said, or is given up.
    upgrade: bool,
}

impl Server {
    /// `smtps://host[:port]`, or `smtp://host[:port]`, which has to offer
    /// STARTTLS unless it is this machine. No login in the URL, and no path.
    pub fn parse(url: &str) -> Result<Self, String> {
        let (scheme, authority) = url.split_once("://").ok_or_else(|| format!("{url:?} is not a URL"))?;
        if authority.contains(['@', '?', '#', ' ']) || url.chars().any(char::is_control) {
            return Err("it carries credentials, a query or a fragment; give only scheme, host and port".into());
        }
        let authority = authority.trim_end_matches('/');
        if authority.is_empty() || authority.contains('/') {
            return Err(format!("{url:?} is not smtps://host:port"));
        }
        let upgrade = match scheme {
            "smtps" => false,
            "smtp" => !is_this_machine(authority),
            _ => return Err(format!("{url:?} is not an smtps:// or smtp:// URL")),
        };
        Ok(Self { url: format!("{scheme}://{authority}"), upgrade })
    }
}

/// One mail, before it has a form.
#[derive(Clone, Copy)]
pub struct Mail<'a> {
    pub from: &'a str,
    pub to: &'a str,
    pub subject: &'a str,
    pub text: &'a str,
    pub html: Option<&'a str>,
    /// What makes this mail this one: the same when it is tried again, so a
    /// reader that gets two of it can tell. Letters, digits and `-`.
    pub id: &'a str,
    pub date: DateTime<Utc>,
}

/// Whether `address` is one plain `name@host` and nothing a header or the
/// SMTP dialogue would read as more than that.
fn is_address(address: &str) -> bool {
    let Some((name, host)) = address.split_once('@') else { return false };
    let plain = |c: char| c.is_ascii_graphic() && !"<>()[],;:\\\"@".contains(c);
    !name.is_empty() && name.chars().all(plain) && is_host(host)
}

fn is_host(host: &str) -> bool {
    !host.is_empty() && host.split('.').all(|label| !label.is_empty() && label.chars().all(|c| c.is_ascii_alphanumeric() || c == '-'))
}

/// A subject as one line without anything a header could take for its end,
/// and not longer than anybody reads.
pub fn subject_line(text: &str) -> String {
    let line = text.split(|c: char| c.is_whitespace() || c.is_control()).filter(|w| !w.is_empty()).collect::<Vec<_>>().join(" ");
    if line.chars().count() <= SUBJECT_LIMIT {
        return line;
    }
    let cut: String = line.chars().take(SUBJECT_LIMIT - 1).collect();
    format!("{}…", cut.trim_end())
}

/// `text` as a header's value: itself when it is short, plain ASCII, else
/// encoded words (RFC 2047), one on a line.
fn header(text: &str) -> String {
    let plain = text.len() <= WORD && text.chars().all(|c| c == ' ' || c.is_ascii_graphic()) && !text.contains("=?");
    if plain {
        return text.to_string();
    }
    let mut words = vec![String::new()];
    for c in text.chars() {
        let coded = match c {
            ' ' => "_".to_string(),
            c if c.is_ascii_alphanumeric() => c.to_string(),
            c => hex(c),
        };
        if words.last().is_some_and(|w| w.len() + coded.len() > WORD) {
            words.push(String::new());
        }
        words.last_mut().expect("there is always one").push_str(&coded);
    }
    words.iter().map(|w| format!("=?UTF-8?Q?{w}?=")).collect::<Vec<_>>().join("\r\n ")
}

fn hex(c: char) -> String {
    c.encode_utf8(&mut [0; 4]).bytes().map(|b| format!("={b:02X}")).collect()
}

/// `text` as quoted-printable (RFC 2045): readable as it stands, and no line
/// longer than a server takes, whatever was written.
fn quoted_printable(text: &str) -> String {
    let mut out = String::new();
    for line in text.replace("\r\n", "\n").split('\n') {
        let mut width = 0;
        let mut chars = line.chars().peekable();
        while let Some(c) = chars.next() {
            let last = chars.peek().is_none();
            let coded = match c {
                // A server may take the blanks off the end of a line.
                ' ' | '\t' if last => hex(c),
                ' ' | '\t' => c.to_string(),
                c if c.is_ascii_graphic() && c != '=' => c.to_string(),
                c => hex(c),
            };
            // One column stays free for the `=` that says the line goes on.
            if width + coded.len() > LINE - 1 {
                out.push_str("=\r\n");
                width = 0;
            }
            width += coded.len();
            out.push_str(&coded);
        }
        out.push_str("\r\n");
    }
    out
}

/// The whole message, as it is handed in.
pub fn compose(mail: &Mail<'_>) -> Result<String, String> {
    for (what, address) in [("from", mail.from), ("to", mail.to)] {
        if !is_address(address) {
            return Err(format!("the {what} address is not a plain name@host"));
        }
    }
    if mail.text.trim().is_empty() {
        return Err("there is no text to send".into());
    }
    if mail.text.len().max(mail.html.map_or(0, str::len)) > BODY_LIMIT {
        return Err(format!("the text is longer than the {} KB one mail carries", BODY_LIMIT / 1024));
    }
    let host = mail.from.rsplit_once('@').map(|(_, host)| host).unwrap_or_default();
    let mut out = format!(
        "From: Factory <{}>\r\nTo: <{}>\r\nSubject: {}\r\nDate: {}\r\nMessage-ID: <{}@{host}>\r\n\
         Auto-Submitted: auto-generated\r\nMIME-Version: 1.0\r\n",
        mail.from,
        mail.to,
        header(&subject_line(mail.subject)),
        mail.date.to_rfc2822(),
        mail.id,
    );
    let part = |kind: &str, body: &str| {
        format!("Content-Type: text/{kind}; charset=utf-8\r\nContent-Transfer-Encoding: quoted-printable\r\n\r\n{}", quoted_printable(body))
    };
    match mail.html {
        None => out.push_str(&part("plain", mail.text)),
        Some(html) => {
            // `=_` is never in quoted-printable, so no body can hold this.
            let boundary = format!("=_{}", mail.id);
            out.push_str(&format!(
                "Content-Type: multipart/alternative; boundary=\"{boundary}\"\r\n\r\n\
                 --{boundary}\r\n{}--{boundary}\r\n{}--{boundary}--\r\n",
                part("plain", mail.text),
                part("html", html)
            ));
        }
    }
    Ok(out)
}

/// The `curl --config -` text that hands in the mail staged at `file`. On
/// `curl`'s stdin, so neither the login nor an address is on a command line.
pub fn curl_config(server: &Server, login: Option<(&str, &str)>, from: &str, to: &str, file: &str) -> Result<String, String> {
    // The name given at the start of the dialogue: the sender's own, and not
    // what this machine happens to be called.
    let host = from.rsplit_once('@').map(|(_, host)| host).unwrap_or_default();
    let line = |key: &str, what: &str, value: &str| quoted(value).map(|v| format!("{key} = {v}\n")).map_err(|e| format!("the {what} cannot be used: {e}"));
    let mut out = line("url", "server", &format!("{}/{host}", server.url))?;
    if server.upgrade {
        out.push_str("ssl-reqd\n");
    }
    if let Some((user, password)) = login {
        if user.contains(':') {
            return Err("the user cannot be used: it contains a colon".into());
        }
        out.push_str(&line("user", "login", &format!("{user}:{password}"))?);
    }
    out.push_str(&line("mail-from", "from address", &format!("<{from}>"))?);
    out.push_str(&line("mail-rcpt", "to address", &format!("<{to}>"))?);
    out.push_str(&line("upload-file", "staged mail", file)?);
    Ok(out)
}

/// What `curl` is asked to say at the end, on its error output: that one is
/// written at once, so it is there even when `curl` then waits for a server
/// that does not say goodbye.
pub const WRITE_OUT: &str = "%{stderr}\nfactory %{exitcode} %{response_code} %{size_upload}\n";

/// What became of a mail.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// The server said that it takes it.
    Taken,
    /// The server had all of it and said nothing any more.
    Unconfirmed,
    Failed(String),
}

/// Read `curl`'s error output. `bytes` is the size of what it was to hand in;
/// `ended` is whether it ended by itself.
///
/// The code is the server's last answer. After the whole mail was written,
/// `250` is its yes, `354` (go on, write) means no answer came after that,
/// and anything else is its no. Before that, nothing was handed in, whatever
/// the last answer was.
pub fn outcome(said: &str, bytes: usize, ended: bool) -> Outcome {
    let numbers = said.lines().rev().find_map(|line| {
        let mut words = line.strip_prefix("factory ")?.split(' ').map(|w| w.parse::<usize>().ok());
        Some((words.next()??, words.next()??, words.next()??))
    });
    let why = || {
        let line = said.lines().map(str::trim).find(|l| !l.is_empty() && !l.starts_with("factory "));
        line.map(|l| l.trim_start_matches("curl: ").to_string())
    };
    match numbers {
        Some((_, 250, written)) if written >= bytes => Outcome::Taken,
        Some((_, 354, written)) if written >= bytes => Outcome::Unconfirmed,
        Some((_, code, _)) => {
            Outcome::Failed(format!("the mail server did not take it: {}", why().unwrap_or_else(|| format!("it answered {code}"))))
        }
        // It hung, and was ended: there is no telling how far it was.
        None if !ended => Outcome::Unconfirmed,
        None => Outcome::Failed(format!("the mail server could not be reached: {}", why().unwrap_or_else(|| "no answer".into()))),
    }
}

/// The other way round, for tests and no reader of mail: a message's headers,
/// unfolded and with their words decoded, and its parts as they were written.
#[doc(hidden)]
pub mod reading {
    fn bytes(text: &str, word: bool) -> String {
        let (mut out, mut rest) = (Vec::new(), text.as_bytes());
        while let Some((&first, tail)) = rest.split_first() {
            rest = tail;
            match first {
                b'=' if tail.starts_with(b"\r\n") => rest = &tail[2..],
                b'=' => {
                    out.push(u8::from_str_radix(std::str::from_utf8(&tail[..2]).unwrap(), 16).unwrap());
                    rest = &tail[2..];
                }
                b'_' if word => out.push(b' '),
                other => out.push(other),
            }
        }
        String::from_utf8(out).unwrap().replace("\r\n", "\n")
    }

    /// The value of `name`, as a reader shows it.
    pub fn header(message: &str, name: &str) -> Option<String> {
        let head = message.split("\r\n\r\n").next()?.replace("\r\n ", " ");
        let value = head.split("\r\n").find_map(|line| line.strip_prefix(&format!("{name}: ")))?.to_string();
        if !value.starts_with("=?") {
            return Some(value);
        }
        Some(value.split(' ').map(|w| bytes(w.strip_prefix("=?UTF-8?Q?").unwrap().strip_suffix("?=").unwrap(), true)).collect())
    }

    /// The part of type `text/<kind>`, decoded.
    pub fn part(message: &str, kind: &str) -> Option<String> {
        let begin = format!("Content-Type: text/{kind}; charset=utf-8\r\nContent-Transfer-Encoding: quoted-printable\r\n\r\n");
        let body = &message[message.find(&begin)? + begin.len()..];
        let body = body.split("\r\n--=_").next()?;
        Some(bytes(body.strip_suffix("\r\n").unwrap_or(body), false))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mail<'a>(subject: &'a str, text: &'a str, html: Option<&'a str>) -> Mail<'a> {
        Mail { from: "factory@example.com", to: "owner@example.com", subject, text, html, id: "abc123", date: "2026-11-02T06:30:00Z".parse().unwrap() }
    }

    #[test]
    fn a_mail_has_its_headers_and_both_bodies_whole() {
        let text = "Guten Morgen,\n\n3 Aufgaben für dich. 1 + 1 = 2 \n.\n..two dots\nhttps://f.example/#a?b=c";
        let html = format!("<p>{}</p>", "ä".repeat(3000));
        let message = compose(&mail("Tagesbericht: 3 Dinge für dich", text, Some(&html))).unwrap();
        for (name, value) in [
            ("From", "Factory <factory@example.com>"),
            ("To", "<owner@example.com>"),
            ("Subject", "Tagesbericht: 3 Dinge für dich"),
            ("Date", "Mon, 2 Nov 2026 06:30:00 +0000"),
            ("Message-ID", "<abc123@example.com>"),
            ("Auto-Submitted", "auto-generated"),
            ("MIME-Version", "1.0"),
        ] {
            assert_eq!(reading::header(&message, name).as_deref(), Some(value));
        }
        assert_eq!(reading::part(&message, "plain").unwrap(), text);
        assert_eq!(reading::part(&message, "html").unwrap(), html);
        assert!(message.is_ascii(), "nothing a server without 8BITMIME would break");
        let longest = message.split("\r\n").map(str::len).max().unwrap();
        assert!(longest <= 78, "{longest}");
        assert!(!message.replace("\r\n", "").contains(['\r', '\n']), "every line ends in CRLF");

        let plain = compose(&mail("Plain", "hello", None)).unwrap();
        assert!(plain.contains("\r\nSubject: Plain\r\n") && !plain.contains("multipart"));
        assert_eq!(reading::part(&plain, "plain").unwrap(), "hello");
    }

    #[test]
    fn a_title_cannot_add_a_header_or_end_them() {
        for title in [
            "Deploy\r\nBcc: someone@example.com\r\n\r\nhello",
            "Deploy\nBcc: someone@example.com",
            "Déploy\rBcc: someone@example.com",
            "=?UTF-8?Q?Deploy=0D=0ABcc:_someone@example.com?=",
            "Deploy\u{2028}Bcc: x\u{0}y",
        ] {
            let message = compose(&mail(title, "hello", None)).unwrap();
            let head = message.split("\r\n\r\n").next().unwrap();
            assert_eq!(head.split("\r\n").filter(|l| !l.starts_with(' ')).count(), 9, "{head}");
            assert!(!head.to_lowercase().contains("\r\nbcc"), "{head}");
            assert!(head.contains("quoted-printable"), "{head}");
        }
        assert_eq!(reading::header(&compose(&mail("=?x?=", "hello", None)).unwrap(), "Subject").unwrap(), "=?x?=");
        let long = compose(&mail(&"wörter ".repeat(200), "hello", None)).unwrap();
        assert!(long.split("\r\n").all(|l| l.len() <= 76), "{long}");
        assert!(reading::header(&long, "Subject").unwrap().ends_with('…'));
    }

    #[test]
    fn an_address_that_is_more_than_one_is_refused_without_being_named() {
        for bad in ["", "owner", "a@b@c", "a@b.com>, <c@d.com", "a b@c.com", "a@b.com\r\nRCPT TO:<c@d.com>", "Öwner@example.com", "a@", "@b", "a@b..c"] {
            let e = compose(&Mail { to: bad, ..mail("s", "t", None) }).unwrap_err();
            assert_eq!(e, "the to address is not a plain name@host");
        }
        assert!(compose(&Mail { from: "first.last+tag@mail.example.com", ..mail("s", "t", None) }).is_ok());
    }

    #[test]
    fn a_server_is_reached_with_tls_or_is_this_machine() {
        for (url, lines) in [
            ("smtps://mail.example.net:465", "url = \"smtps://mail.example.net:465/example.com\"\nuser"),
            ("smtp://mail.example.net:587/", "url = \"smtp://mail.example.net:587/example.com\"\nssl-reqd\nuser"),
            ("smtp://127.0.0.1:2525", "url = \"smtp://127.0.0.1:2525/example.com\"\nuser"),
            ("smtp://[::1]:2525", "url = \"smtp://[::1]:2525/example.com\"\nuser"),
        ] {
            let config = curl_config(&Server::parse(url).unwrap(), Some(("u", "p\"w")), "f@example.com", "t@example.com", "/tmp/x/mail").unwrap();
            assert!(config.starts_with(lines), "{url}: {config}");
            assert!(config.contains("user = \"u:p\\\"w\"\nmail-from = \"<f@example.com>\"\nmail-rcpt = \"<t@example.com>\"\nupload-file = \"/tmp/x/mail\""));
        }
        // A name that only begins like this machine is another one.
        assert!(Server::parse("smtp://localhost.example.net").unwrap().upgrade);
        for bad in ["mail.example.net", "https://mail.example.net", "smtps://", "smtps://u:p@mail.example.net", "smtps://mail.example.net/x", "smtps://a b"] {
            assert!(Server::parse(bad).is_err(), "{bad}");
        }
        let server = Server::parse("smtps://mail.example.net").unwrap();
        assert!(!curl_config(&server, Some(("u:x", "p")), "f@e.com", "t@e.com", "/x").unwrap_err().contains("u:x"));
        assert!(!curl_config(&server, Some(("u", "p\nurl = x")), "f@e.com", "t@e.com", "/x").unwrap_err().contains("url"));
    }

    #[test]
    fn only_what_the_server_had_whole_may_have_arrived() {
        let said = |line: &str| format!("curl: (56) response reading failed\n\nfactory {line}\n");
        assert_eq!(outcome("\nfactory 0 250 105\n", 100, true), Outcome::Taken);
        assert_eq!(outcome("\nfactory 0 250 105\n", 100, false), Outcome::Taken, "taken, and then it did not say goodbye");
        assert_eq!(outcome(&said("56 250 105"), 100, true), Outcome::Taken);
        assert_eq!(outcome(&said("56 354 105"), 100, true), Outcome::Unconfirmed);
        assert_eq!(outcome("", 100, false), Outcome::Unconfirmed);
        for failed in [said("56 354 60"), said("56 250 0"), said("56 554 105"), "curl: (7) Failed to connect\n\nfactory 7 000 0\n".into(), "curl: (2) no".into()] {
            assert!(matches!(outcome(&failed, 100, true), Outcome::Failed(why) if !why.contains("factory ")), "{failed}");
        }
    }
}
