//! The words an owner message goes out in (`#463`): plain text, in the
//! configured language, with a source's own title and text inside it as the
//! source wrote them.
//!
//! What a message may say depends on where it goes. A channel marked
//! `sensitive: reduced` gets of a sensitive scope only that something waits
//! there, and the link: the reader opens Factory, and the provider of the
//! channel learns nothing.

use super::config::{Language, Notifications};
use super::{inbox_href, Class, Outcome, OwnerItem, OwnerMessage, Undecided, Why, SOURCE_NOTIFY};
use crate::choice::Choice;
use crate::operations::Action;
use std::collections::BTreeMap;

/// A title in a list, and the line of text under it.
const LIST_TITLE: usize = 120;
const LIST_TEXT: usize = 160;
/// Under Telegram's 4096, with room for the link and the closing lines.
const LIST_LIMIT: usize = 3500;
const TEXT_LIMIT: usize = super::NOTIFY_LIMIT;
/// The same with options or the orchestrator's notes beside it, so that one
/// message stays one: a long list of options takes its room from the text,
/// and never more than this of it.
const TEXT_LIMIT_BESIDE: usize = 2000;
const OPTIONS_ROOM: usize = 1000;
const TITLE_LIMIT: usize = 300;
const ASIDE_LIMIT: usize = 200;
/// At most this many texts of `factory notify owner` in one list, each of
/// them whole. With the rest of a full list that is two Telegram messages.
pub const LIST_TEXTS: usize = 6;

/// Where a message is going, as far as its words depend on it.
#[derive(Debug, Clone, Copy)]
pub struct Frame<'a> {
    pub language: Language,
    pub link_base: Option<&'a str>,
    /// A reply on this channel reaches Factory.
    pub takes_replies: bool,
    /// The manager does what the owner says about it. Only for what no run
    /// asked; a question's answer is its agent's.
    pub carries_out: bool,
    /// There is a button for each option. The text lists them all the same:
    /// a phone cuts a long button short, and a reply names one by its number.
    pub buttons: bool,
    /// The channel that did not work, when this one stands in for it.
    pub instead_of: Option<&'a str>,
}

impl<'a> Frame<'a> {
    pub fn new(config: &'a Notifications) -> Self {
        Self { language: config.language, link_base: config.link_base.as_deref(), takes_replies: false, carries_out: false, buttons: false, instead_of: None }
    }
}

/// A message, and whether this channel may carry its words.
#[derive(Debug, Clone, Copy)]
pub struct Shown<'a> {
    pub message: &'a OwnerMessage,
    pub reduced: bool,
}

pub(super) struct Words(pub(super) Language);

impl Words {
    pub(super) fn pick<'a>(&self, en: &'a str, de: &'a str) -> &'a str {
        match self.0 {
            Language::En => en,
            Language::De => de,
        }
    }
    fn reminder(&self, n: u32) -> String {
        format!("🔁 {} {n}: {}", self.pick("Reminder", "Erinnerung"), self.pick("still open.", "noch offen."))
    }
    /// What a list of `n` is called, by the class they share.
    fn heading(&self, class: Option<Class>, n: usize) -> String {
        let what = match class {
            Some(Class::Urgent) => self.pick("urgent messages", "dringende Meldungen"),
            Some(Class::Question) => self.pick("things wait for you", "Dinge warten auf dich"),
            Some(Class::Update) => self.pick("updates", "Neuigkeiten"),
            Some(Class::Report) => self.pick("entries for the record", "Einträge zur Kenntnis"),
            None => self.pick("messages", "Meldungen"),
        };
        format!("{n} {what}")
    }
    /// What a mail about one message of `class` begins with.
    fn label(&self, class: Class) -> &'static str {
        match class {
            Class::Urgent => self.pick("Urgent", "Dringend"),
            Class::Question => self.pick("Needs you", "Braucht dich"),
            Class::Update => self.pick("Update", "Neuigkeit"),
            Class::Report => self.pick("For the record", "Zur Kenntnis"),
        }
    }
    fn waiting(&self, class: Class) -> &'static str {
        match class {
            Class::Urgent => self.pick("Something urgent is waiting", "Etwas Dringendes wartet"),
            Class::Question => self.pick("A question is waiting", "Eine Frage wartet"),
            Class::Update => self.pick("An update is waiting", "Eine Neuigkeit wartet"),
            Class::Report => self.pick("An entry for the record is waiting", "Ein Eintrag zur Kenntnis wartet"),
        }
    }
    fn in_scope(&self, scope: &str) -> String {
        format!("{} {scope}", self.pick("in scope", "im Scope"))
    }
    /// The word on the button below options to tick. The text that says to
    /// press it has it from here too.
    fn send(&self) -> &'static str {
        self.pick("Send", "Senden")
    }
    /// How to answer what offers `choice`, with a button for each option or
    /// without.
    fn how(&self, choice: Option<&Choice>, buttons: bool) -> String {
        let Some(choice) = choice else {
            return self.pick("Reply to this message to answer it.", "Antworte auf diese Nachricht, um sie zu beantworten.").into();
        };
        let count = self.count(choice);
        match (self.0, choice.multi, buttons) {
            (Language::En, false, true) => "Press a button, or reply to this message with a number or in your own words.".into(),
            (Language::En, false, false) => "Reply to this message with a number or in your own words.".into(),
            (Language::En, true, true) => {
                format!("Tick {count} of them and press {}, or reply to this message with their numbers, such as 1 3, or in your own words.", self.send())
            }
            (Language::En, true, false) => {
                format!("Pick {count} of them: reply to this message with their numbers, such as 1 3, or in your own words.")
            }
            (Language::De, false, true) => "Drück einen Knopf oder antworte auf diese Nachricht mit einer Nummer oder in eigenen Worten.".into(),
            (Language::De, false, false) => "Antworte auf diese Nachricht mit einer Nummer oder in eigenen Worten.".into(),
            (Language::De, true, true) => {
                format!("Hake {count} davon an und drück „{}“, oder antworte auf diese Nachricht mit den Nummern, etwa 1 3, oder in eigenen Worten.", self.send())
            }
            (Language::De, true, false) => {
                format!("Wähle {count} davon: Antworte auf diese Nachricht mit den Nummern, etwa 1 3, oder in eigenen Worten.")
            }
        }
    }
    /// The same for what is approved or accepted by a number.
    fn how_to_decide(&self, item: &OwnerItem) -> Option<&'static str> {
        if item.actions.contains(&Action::Approve) {
            return Some(self.pick(
                "Reply to this message with 1 to approve or 2 to reject.",
                "Antworte auf diese Nachricht mit 1 zum Freigeben oder 2 zum Ablehnen.",
            ));
        }
        item.actions.contains(&Action::AcceptRework).then(|| {
            self.pick("Reply to this message with 1 to accept the rework.", "Antworte auf diese Nachricht mit 1, um die Nacharbeit anzunehmen.")
        })
    }
    /// The same for what nobody asked about: what the manager is to do.
    fn how_to_say(&self, choice: Option<&Choice>, buttons: bool) -> String {
        match choice {
            Some(_) => format!("{} {}", self.how(choice, buttons), self.pick("The manager carries it out.", "Der Manager führt es aus.")),
            None => self
                .pick(
                    "Reply to this message with what is to be done, and the manager carries it out.",
                    "Antworte auf diese Nachricht mit dem, was geschehen soll, und der Manager führt es aus.",
                )
                .into(),
        }
    }
    /// `choice::taken` in the configured language: "1 and 3 taken".
    pub(super) fn taken(&self, picked: &[usize]) -> String {
        let numbers: Vec<String> = picked.iter().map(|i| (i + 1).to_string()).collect();
        let which = match numbers.as_slice() {
            [] => self.pick("none of them", "nichts davon").to_string(),
            [one] => one.clone(),
            [rest @ .., last] => format!("{} {} {last}", rest.join(", "), self.pick("and", "und")),
        };
        format!("{which} {}", self.pick("taken", "übernommen"))
    }
    /// `Choice::rule` in the configured language.
    pub(super) fn count(&self, choice: &Choice) -> String {
        let (least, most, all) = (choice.least(), choice.most(), choice.options.len());
        match (self.0, least, most) {
            (Language::En, ..) => choice.rule(),
            (Language::De, 0, most) if most >= all => "beliebig viele".into(),
            (Language::De, 0, most) => format!("höchstens {most}"),
            (Language::De, least, most) if least == most => format!("genau {least}"),
            (Language::De, least, most) if most >= all => format!("mindestens {least}"),
            (Language::De, least, most) => format!("{least} bis {most}"),
        }
    }
    /// That the manager had it first and did not decide it. Without a manager
    /// there is nothing to say.
    fn undecided(&self, message: &OwnerMessage) -> Option<&'static str> {
        match message.outcome()? {
            Outcome::Undecided { because: Undecided::TimeUp, .. } => {
                Some(self.pick("The manager had it first and did not decide in time.", "Der Manager hatte es zuerst und hat nicht rechtzeitig entschieden."))
            }
            Outcome::Undecided { because: Undecided::Ended, .. } => {
                Some(self.pick("The manager had it first and ended without deciding.", "Der Manager hatte es zuerst und hat nichts entschieden."))
            }
            _ => None,
        }
    }
    fn why(&self, why: Why) -> &'static str {
        match why {
            Why::Money => self.pick("it costs money", "es kostet Geld"),
            Why::People => self.pick("it reaches people outside", "es erreicht Menschen außerhalb"),
            Why::Legal => self.pick("it is a legal matter", "es ist eine rechtliche Frage"),
            Why::Secret => self.pick("it needs a secret", "es braucht ein Geheimnis"),
            Why::Irreversible => self.pick("it cannot be undone", "es lässt sich nicht zurücknehmen"),
            Why::Sensitive => self.pick("it is sensitive", "es ist vertraulich"),
            Why::Preference => self.pick("it is a matter of preference", "es ist Geschmackssache"),
        }
    }
    fn instead_of(&self, channel: &str) -> String {
        match self.0 {
            Language::En => format!("(The channel {channel} did not work, so this came here.)"),
            Language::De => format!("(Der Kanal {channel} hat nicht funktioniert, deshalb kommt das hier an.)"),
        }
    }
}

fn icon(class: Class) -> &'static str {
    match class {
        Class::Urgent => "🚨",
        Class::Question => "❓",
        Class::Update => "ℹ️",
        Class::Report => "📄",
    }
}

/// The button that sends what is ticked of `choice`, so far `ticked` of them.
pub fn send_button(language: Language, choice: &Choice, ticked: usize) -> String {
    let words = Words(language);
    let send = words.send();
    match ticked {
        0 if choice.least() == 0 => format!("{send}: {}", words.pick("none of them", "nichts davon")),
        0 => send.to_string(),
        n => format!("{send} ({n})"),
    }
}

/// Telegram counts UTF-16 units, so this does.
fn units(text: &str) -> usize {
    text.encode_utf16().count()
}

/// At most `limit` units of `text`, cut at a word where there is one near.
pub(super) fn shorten(text: &str, limit: usize) -> String {
    if units(text) <= limit {
        return text.to_string();
    }
    let mut used = 1;
    let mut kept: String = text
        .chars()
        .take_while(|c| {
            used += c.len_utf16();
            used <= limit
        })
        .collect();
    if let Some(space) = kept.rfind(char::is_whitespace).filter(|at| at * 4 > kept.len() * 3) {
        kept.truncate(space);
    }
    format!("{}…", kept.trim_end())
}

pub(super) fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Whether a list shows all an item says. What has a source behind it can be
/// read there; a text from `factory notify owner` is gone once it is sent.
pub fn fits_a_list(item: &OwnerItem) -> bool {
    item.source != SOURCE_NOTIFY || (units(&one_line(&item.title)) <= LIST_TITLE && units(&one_line(&item.text)) <= LIST_TEXT)
}

/// `href` as an address the owner can open from anywhere, when one is set.
pub fn link(frame: &Frame<'_>, href: &str) -> Option<String> {
    let base = frame.link_base?.trim_end_matches('/');
    (!href.is_empty()).then(|| format!("{base}/{href}"))
}

/// One message in full.
pub fn single(shown: Shown<'_>, frame: &Frame<'_>) -> String {
    let words = Words(frame.language);
    let Shown { message, reduced } = shown;
    let item = &message.item;
    let mut parts: Vec<String> = Vec::new();
    if message.sends > 0 {
        parts.push(words.reminder(message.sends));
    }
    let scope = item.scope.as_deref();
    if reduced {
        let place = scope.map(|s| format!(" {}", words.in_scope(s))).unwrap_or_default();
        parts.push(format!("{} {}{place}.", icon(message.class), words.waiting(message.class)));
    } else {
        let place = scope.map(|s| format!(" ({s})")).unwrap_or_default();
        let asks = if item.is_answerable() {
            words.pick(" is waiting for your answer:", " wartet auf deine Antwort:")
        } else if item.actions.contains(&Action::Approve) {
            words.pick(" is waiting for your approval:", " wartet auf deine Freigabe:")
        } else if item.text.is_empty() {
            ""
        } else {
            ":"
        };
        parts.push(format!("{} {}{place}{asks}", icon(message.class), shorten(&one_line(&item.title), TITLE_LIMIT)));
        // As `Choice::numbered`, but for what an older CLI sent unchecked.
        let option = |(i, text): (usize, &String)| format!("{}. {}", i + 1, shorten(&one_line(text), ASIDE_LIMIT));
        let options = item.choice.as_ref().map(|c| c.options.iter().enumerate().map(option).collect::<Vec<_>>().join("\n"));
        if !item.text.is_empty() {
            let alone = options.is_none() && item.why_owner.is_none() && item.tried.is_none() && item.recommendation.is_none();
            let beside = TEXT_LIMIT_BESIDE - options.as_deref().map_or(0, units).min(OPTIONS_ROOM);
            parts.push(shorten(item.text.trim(), if alone { TEXT_LIMIT } else { beside }));
        }
        parts.extend(options);
        parts.extend(words.undecided(message).map(str::to_string));
        // The kind of reason in the owner's language, the reason itself as
        // the manager wrote it.
        let kind = match message.outcome() {
            Some(Outcome::Escalated { handover, .. }) => handover.why.map(|w| words.why(w)),
            _ => None,
        };
        let why = match (kind, &item.why_owner) {
            (Some(kind), Some(said)) => Some(format!("{kind}. {said}")),
            (Some(kind), None) => Some(format!("{kind}.")),
            (None, said) => said.clone(),
        };
        for (label, said) in [
            (words.pick("Why you", "Warum du"), &why),
            (words.pick("Tried", "Versucht"), &item.tried),
            (words.pick("Recommended", "Empfohlen"), &item.recommendation),
        ] {
            if let Some(said) = said.as_deref().filter(|s| !s.trim().is_empty()) {
                parts.push(format!("{label}: {}", shorten(said.trim(), ASIDE_LIMIT)));
            }
        }
    }
    let mut end = Vec::new();
    if item.is_answerable() && frame.takes_replies && !reduced {
        end.push(words.how(item.choice.as_ref(), frame.buttons));
    } else if frame.takes_replies && !reduced {
        let said = words.how_to_decide(item).map(str::to_string);
        end.extend(said.or_else(|| frame.carries_out.then(|| words.how_to_say(item.choice.as_ref(), frame.buttons))));
    }
    end.extend(link(frame, &item.href));
    end.extend(frame.instead_of.map(|c| words.instead_of(c)));
    if !end.is_empty() {
        parts.push(end.join("\n"));
    }
    parts.join("\n\n")
}

/// The class of all of them, if they have one.
fn shared_class(messages: &[Shown<'_>]) -> Option<Class> {
    messages.first().map(|s| s.message.class).filter(|c| messages.iter().all(|s| s.message.class == *c))
}

/// What a mail with these messages is called: what it is, and of a single one
/// what about -- unless the channel may not carry that.
pub fn subject(messages: &[Shown<'_>], frame: &Frame<'_>) -> String {
    let words = Words(frame.language);
    let [Shown { message, reduced }] = messages else { return words.heading(shared_class(messages), messages.len()) };
    let scope = message.item.scope.as_deref();
    let said = if *reduced {
        format!("{}{}", words.waiting(message.class), scope.map(|s| format!(" {}", words.in_scope(s))).unwrap_or_default())
    } else {
        format!("{}: {}{}", words.label(message.class), one_line(&message.item.title), scope.map(|s| format!(" ({s})")).unwrap_or_default())
    };
    if message.sends > 0 { format!("{}: {said}", words.pick("Reminder", "Erinnerung")) } else { said }
}

/// Several messages as one: by scope, in the order given within each, a
/// title, a line of text and a link each -- and how many more there are when
/// they do not all fit.
pub fn list(messages: &[Shown<'_>], frame: &Frame<'_>) -> String {
    let words = Words(frame.language);
    let class = shared_class(messages);
    let mut out = format!("{} {}", icon(class.unwrap_or(Class::Update)), words.heading(class, messages.len()));

    // The scopes in the order of their first message, so the oldest and the
    // urgent stay on top.
    let mut order: Vec<Option<&str>> = Vec::new();
    let mut by_scope: BTreeMap<Option<&str>, Vec<Shown<'_>>> = BTreeMap::new();
    for shown in messages {
        let scope = shown.message.item.scope.as_deref();
        if !by_scope.contains_key(&scope) {
            order.push(scope);
        }
        by_scope.entry(scope).or_default().push(*shown);
    }

    let (mut listed, mut full) = (0, false);
    for scope in order {
        let members = &by_scope[&scope];
        let mut heading = format!("\n\n{}", scope.unwrap_or(words.pick("This Factory", "Diese Factory")));
        // A scope whose words may not go out says how many there are, once.
        let hidden: Vec<_> = members.iter().filter(|s| s.reduced).collect();
        let mut entries: Vec<(usize, bool, String)> = Vec::new();
        if let Some(first) = hidden.first() {
            let said = if hidden.len() == 1 {
                words.waiting(first.message.class).to_string()
            } else {
                format!("{} {}", hidden.len(), words.pick("messages are waiting", "Meldungen warten"))
            };
            let href = if hidden.len() == 1 { first.message.item.href.clone() } else { inbox_href(scope) };
            entries.push((hidden.len(), false, entry(&said, "", link(frame, &href))));
        }
        for shown in members.iter().filter(|s| !s.reduced) {
            let item = &shown.message.item;
            let mut title = shorten(&one_line(&item.title), LIST_TITLE);
            if shown.message.sends > 0 {
                title.push_str(words.pick(" (reminder)", " (Erinnerung)"));
            }
            if words.undecided(shown.message).is_some() {
                title.push_str(words.pick(" (the manager did not decide)", " (der Manager hat nicht entschieden)"));
            }
            if class.is_none() {
                title = format!("{} {title}", icon(shown.message.class));
            }
            entries.push((1, item.source == SOURCE_NOTIFY, entry(&title, &shorten(&one_line(&item.text), LIST_TEXT), link(frame, &item.href))));
        }
        for (count, whole, text) in entries {
            full |= units(&out) + units(&heading) + units(&text) > LIST_LIMIT;
            if full && !whole {
                continue;
            }
            out.push_str(&std::mem::take(&mut heading));
            out.push_str(&text);
            listed += count;
        }
    }
    if listed < messages.len() {
        out.push_str(&format!("\n\n… {} {} {}", words.pick("and", "und"), messages.len() - listed, words.pick("more", "weitere")));
        if let Some(link) = link(frame, &inbox_href(None)) {
            out.push_str(&format!("\n{link}"));
        }
    }
    if let Some(channel) = frame.instead_of {
        out.push_str(&format!("\n\n{}", words.instead_of(channel)));
    }
    out
}

fn entry(title: &str, text: &str, link: Option<String>) -> String {
    let mut out = format!("\n• {title}");
    if !text.is_empty() {
        out.push_str(&format!("\n  {text}"));
    }
    if let Some(link) = link {
        out.push_str(&format!("\n  {link}"));
    }
    out
}

/// What `factory notifications test` sends: that it is a test, of which
/// class, and nothing that could be taken for a message.
pub fn test(class: Class, frame: &Frame<'_>) -> String {
    let mut text = match frame.language {
        Language::En => format!("🧪 Test from Factory: a message of class {class} arrives here. Nothing to do."),
        Language::De => format!("🧪 Test von Factory: Eine Meldung der Klasse {class} kommt hier an. Nichts zu tun."),
    };
    if let Some(link) = link(frame, &inbox_href(None)) {
        text.push_str(&format!("\n\n{link}"));
    }
    text
}

#[cfg(test)]
mod tests {
    use super::super::route::went;
    use super::super::testing::{at, item};
    use super::super::Handover;
    use super::*;

    fn frame(language: Language) -> Frame<'static> {
        Frame { language, link_base: Some("https://factory.example.net/"), takes_replies: true, carries_out: false, buttons: false, instead_of: None }
    }

    fn question() -> OwnerMessage {
        let mut asked = item("blocked:r1:00000000", Class::Question);
        asked.title = "Deploy the site".into();
        asked.text = "Which region?".into();
        asked.actions = vec![Action::Answer, Action::Cancel];
        asked.choice = Choice::one_of(vec!["Frankfurt".into(), "Dublin".into()]);
        OwnerMessage::new(asked, Class::Question, at("2026-11-02T09:00:00Z"))
    }

    fn plain(key: &str, scope: &str) -> OwnerMessage {
        let mut i = item(key, Class::Update);
        i.scope = Some(scope.into());
        OwnerMessage::new(i, Class::Update, at("2026-11-02T09:00:00Z"))
    }

    fn open(message: &OwnerMessage) -> Shown<'_> {
        Shown { message, reduced: false }
    }

    #[test]
    fn a_question_says_who_asks_what_how_to_answer_and_where_it_is() {
        let asked = question();
        assert_eq!(
            single(open(&asked), &frame(Language::En)),
            "❓ Deploy the site (demo) is waiting for your answer:\n\nWhich region?\n\n1. Frankfurt\n2. Dublin\n\n\
             Reply to this message with a number or in your own words.\nhttps://factory.example.net/#demo/proc/tasks/task/t1"
        );
        let german = single(open(&asked), &Frame { buttons: true, ..frame(Language::De) });
        assert!(german.starts_with("❓ Deploy the site (demo) wartet auf deine Antwort:\n\nWhich region?\n\n1. Frankfurt\n2. Dublin\n\nDrück einen Knopf"), "{german}");
        let mut free = question();
        free.item.choice = None;
        assert!(single(open(&free), &frame(Language::En)).contains("Which region?\n\nReply to this message to answer it.\n"));
        let send_only = single(open(&asked), &Frame { takes_replies: false, link_base: None, ..frame(Language::En) });
        assert!(send_only.ends_with("2. Dublin"), "no promise the channel cannot keep: {send_only}");
        assert!(!send_only.contains("Reply") && !send_only.contains("http"), "no promise the channel cannot keep: {send_only}");
    }

    #[test]
    fn what_nobody_asked_says_what_a_reply_does_where_somebody_would_do_it() {
        let mut down = plain("server:shop", "demo");
        let does = |language| Frame { carries_out: true, ..frame(language) };
        assert_eq!(
            single(open(&down), &does(Language::En)),
            "ℹ️ title of server:shop (demo):\n\ntext of server:shop\n\n\
             Reply to this message with what is to be done, and the manager carries it out.\nhttps://factory.example.net/#demo/proc/tasks/task/t1"
        );
        assert!(single(open(&down), &does(Language::De)).contains("mit dem, was geschehen soll, und der Manager führt es aus."));
        for silent in [frame(Language::En), Frame { takes_replies: false, ..does(Language::En) }] {
            assert!(!single(open(&down), &silent).contains("Reply"), "no promise nobody keeps");
        }
        assert!(!single(Shown { message: &down, reduced: true }, &does(Language::En)).contains("Reply"));
        down.item.choice = Choice::one_of(vec!["restart it".into(), "leave it".into()]);
        let said = single(open(&down), &does(Language::En));
        assert!(said.contains("1. restart it\n2. leave it\n\nReply to this message with a number or in your own words. The manager carries it out."), "{said}");
        // An approval is given, and nobody carries it out.
        down.item.actions = vec![Action::Approve, Action::Reject];
        down.item.choice = None;
        let held = single(open(&down), &does(Language::En));
        assert!(held.contains("with 1 to approve or 2 to reject") && !held.contains("manager"), "{held}");
    }

    #[test]
    fn a_reduced_message_says_only_that_something_waits_and_where() {
        let mut asked = question();
        asked.item.why_owner = Some("it costs money".into());
        let said = single(Shown { message: &asked, reduced: true }, &frame(Language::En));
        assert_eq!(said, "❓ A question is waiting in scope demo.\n\nhttps://factory.example.net/#demo/proc/tasks/task/t1");
        assert!(single(Shown { message: &asked, reduced: true }, &frame(Language::De)).starts_with("❓ Eine Frage wartet im Scope demo."));
    }

    #[test]
    fn a_mail_is_called_what_it_is_and_a_reduced_one_by_no_title() {
        let mut asked = question();
        assert_eq!(subject(&[open(&asked)], &frame(Language::De)), "Braucht dich: Deploy the site (demo)");
        let reduced = Shown { message: &asked, reduced: true };
        assert_eq!(subject(&[reduced], &frame(Language::En)), "A question is waiting in scope demo");
        let more = [plain("a", "site"), plain("b", "app")];
        assert_eq!(subject(&[open(&more[0]), open(&more[1])], &frame(Language::De)), "2 Neuigkeiten");
        assert_eq!(subject(&[open(&more[0]), reduced], &frame(Language::En)), "2 messages");
        went(&mut asked, "mail", true, at("2026-11-02T09:00:00Z"));
        assert_eq!(subject(&[open(&asked)], &frame(Language::En)), "Reminder: Needs you: Deploy the site (demo)");
    }

    #[test]
    fn a_reminder_and_a_fallback_say_what_they_are() {
        let mut asked = question();
        went(&mut asked, "phone", true, at("2026-11-02T09:00:00Z"));
        let said = single(open(&asked), &Frame { instead_of: Some("phone"), ..frame(Language::En) });
        assert!(said.starts_with("🔁 Reminder 1: still open.\n\n❓ Deploy the site"), "{said}");
        assert!(said.ends_with("(The channel phone did not work, so this came here.)"), "{said}");
    }

    #[test]
    fn what_the_manager_found_out_goes_with_the_question() {
        let mut asked = question();
        asked.item.tried = Some("compared the prices".into());
        asked.item.why_owner = Some("it costs money".into());
        asked.item.recommendation = Some("Frankfurt".into());
        let said = single(open(&asked), &frame(Language::En));
        assert!(said.contains("Why you: it costs money\n\nTried: compared the prices\n\nRecommended: Frankfurt"), "{said}");
    }

    /// A phone shows both, one below the other.
    #[test]
    fn the_button_that_sends_the_ticks_is_called_what_the_text_calls_it() {
        let mut several = question();
        several.item.choice = Some(Choice { options: ["a", "b", "c"].map(String::from).to_vec(), multi: true, ..Default::default() });
        let choice = several.item.choice.clone().unwrap();
        for (language, quoted, button, none) in [(Language::En, "press Send,", "Send", "Send: none of them"), (Language::De, "drück „Senden“,", "Senden", "Senden: nichts davon")] {
            let said = single(open(&several), &Frame { buttons: true, ..frame(language) });
            assert!(said.contains(quoted), "{said}");
            assert_eq!((send_button(language, &choice, 0), send_button(language, &choice, 2)), (none.into(), format!("{button} (2)")));
            assert_eq!(send_button(language, &Choice { min: Some(1), ..choice.clone() }, 0), button);
        }
    }

    #[test]
    fn what_kind_of_reason_it_is_goes_before_the_managers_own_words() {
        let mut asked = question();
        let now = at("2026-11-02T09:20:00Z");
        let handover = Handover { reason: "the large plan is 40 a month".into(), why: Some(Why::Money), ..Default::default() };
        asked.end_turn(Outcome::Escalated { at: now, handover }, now);
        assert!(single(open(&asked), &frame(Language::En)).contains("Why you: it costs money. the large plan is 40 a month"));
        assert!(single(open(&asked), &frame(Language::De)).contains("Warum du: es kostet Geld. the large plan"));
        for why in Why::ALL {
            assert!(!Words(Language::En).why(why).is_empty() && Words(Language::En).why(why) != Words(Language::De).why(why));
        }
    }

    #[test]
    fn what_the_manager_did_not_decide_says_so_in_one_line() {
        let now = at("2026-11-02T09:30:00Z");
        let undecided = |because, message: &mut OwnerMessage| message.end_turn(Outcome::Undecided { at: now, because }, now);
        let mut asked = question();
        undecided(Undecided::TimeUp, &mut asked);
        let said = single(open(&asked), &frame(Language::En));
        assert_eq!(said.matches("The manager had it first and did not decide in time.").count(), 1, "{said}");
        assert!(single(open(&asked), &frame(Language::De)).contains("nicht rechtzeitig entschieden"));
        let mut one = plain("a", "site");
        undecided(Undecided::Ended, &mut one);
        assert!(list(&[open(&one), open(&plain("b", "app"))], &frame(Language::En)).contains("• title of a (the manager did not decide)\n"));
        // No manager any more: it is simply the owner's.
        let mut gone = question();
        undecided(Undecided::NoManager, &mut gone);
        assert_eq!(single(open(&gone), &frame(Language::En)), single(open(&question()), &frame(Language::En)));
    }

    #[test]
    fn a_bundle_is_grouped_by_scope_with_a_link_each() {
        let messages = [plain("a", "site"), plain("b", "app"), plain("c", "site")];
        let shown: Vec<_> = messages.iter().map(open).collect();
        assert_eq!(
            list(&shown, &Frame { link_base: Some("https://f.example"), ..frame(Language::En) }),
            "ℹ️ 3 updates\n\n\
             site\n• title of a\n  text of a\n  https://f.example/#demo/proc/tasks/task/t1\n\
             • title of c\n  text of c\n  https://f.example/#demo/proc/tasks/task/t1\n\n\
             app\n• title of b\n  text of b\n  https://f.example/#demo/proc/tasks/task/t1"
        );
        assert!(list(&shown, &frame(Language::De)).starts_with("ℹ️ 3 Neuigkeiten"));
    }

    #[test]
    fn a_question_with_several_answers_says_how_many_and_how() {
        let mut asked = question();
        let mut how = |min, max, buttons, language| {
            asked.item.choice = Some(Choice { options: ["a", "b", "c"].map(String::from).to_vec(), multi: true, min, max });
            single(open(&asked), &Frame { buttons, ..frame(language) })
        };
        assert!(how(Some(1), None, true, Language::En).contains("3. c\n\nTick at least 1 of them and press Send, or reply"));
        assert!(how(None, None, false, Language::En).contains("Pick any number of them: reply"));
        for (min, max, count) in [(None, None, "beliebig viele"), (None, Some(2), "höchstens 2"), (Some(2), Some(2), "genau 2"), (Some(1), None, "mindestens 1"), (Some(1), Some(2), "1 bis 2")] {
            assert!(how(min, max, true, Language::De).contains(&format!("Hake {count} davon an")), "{count}");
        }
        assert!(how(None, None, false, Language::De).contains("Wähle beliebig viele davon"));
    }

    #[test]
    fn a_sensitive_scope_in_a_bundle_is_a_count_and_one_link() {
        let messages = [plain("a", "private"), plain("b", "app"), plain("c", "private")];
        let shown: Vec<_> = messages.iter().map(|m| Shown { message: m, reduced: m.item.scope.as_deref() == Some("private") }).collect();
        let said = list(&shown, &frame(Language::En));
        assert!(said.contains("private\n• 2 messages are waiting\n  https://factory.example.net/#private/dash/inbox"), "{said}");
        assert!(!said.contains("title of a") && !said.contains("text of c") && said.contains("title of b"), "{said}");
    }

    #[test]
    fn a_list_of_different_classes_marks_each() {
        let (mut a, b) = (question(), plain("b", "demo"));
        a.item.choice = None;
        let said = list(&[open(&a), open(&b)], &frame(Language::En));
        assert!(said.starts_with("ℹ️ 2 messages") && said.contains("• ❓ Deploy the site") && said.contains("• ℹ️ title of b"), "{said}");
    }

    #[test]
    fn what_does_not_fit_is_counted_and_the_message_stays_one() {
        let messages: Vec<_> = (0..80).map(|n| plain(&format!("{n} {}", "word ".repeat(40)), "demo")).collect();
        let shown: Vec<_> = messages.iter().map(open).collect();
        let said = list(&shown, &frame(Language::En));
        assert!(units(&said) < 4096, "{}", units(&said));
        let listed = said.matches("\n• ").count();
        assert!(listed > 3 && said.contains(&format!("… and {} more\nhttps://factory.example.net/#all/dash/inbox", 80 - listed)), "{said}");
    }

    #[test]
    fn a_text_kept_nowhere_else_is_in_the_list_even_when_it_is_full() {
        let mut messages: Vec<_> = (0..80).map(|n| plain(&format!("{n} {}", "word ".repeat(40)), "demo")).collect();
        let mut said = plain("notify:x", "zoo");
        said.item.source = SOURCE_NOTIFY.into();
        said.item.text = "the whole of it".into();
        messages.push(said);
        let shown: Vec<_> = messages.iter().map(open).collect();
        let list = list(&shown, &frame(Language::En));
        assert!(list.contains("zoo\n• title of notify:x\n  the whole of it") && list.contains("more\nhttps"), "{list}");
    }

    #[test]
    fn a_long_text_is_cut_at_a_word_and_says_so() {
        assert_eq!(shorten("one two three", 20), "one two three");
        assert_eq!(shorten("one two three four", 15), "one two three…");
        assert_eq!(shorten(&"x".repeat(50), 10), format!("{}…", "x".repeat(9)));
        assert_eq!(units(&shorten(&"🚨".repeat(50), 10)), 9, "two units each");
        let mut asked = question();
        asked.item.text = "word ".repeat(2000);
        asked.item.title = "title ".repeat(200);
        for said in [&mut asked.item.tried, &mut asked.item.why_owner, &mut asked.item.recommendation] {
            *said = Some("because ".repeat(100));
        }
        asked.sends = 2;
        let twelve = Choice { options: (10..22).map(|n| format!("{n}{}", "o".repeat(118))).collect(), multi: true, ..Default::default() };
        assert_eq!(twelve.validate(), Ok(()));
        // What an older CLI sent with an escalation nobody checked.
        for choice in [twelve, Choice { options: vec!["option ".repeat(100); 4], ..Default::default() }] {
            asked.item.choice = Some(choice);
            for language in [Language::En, Language::De] {
                let said = single(open(&asked), &Frame { buttons: true, instead_of: Some("phone"), ..frame(language) });
                assert!(units(&said) < 4096 && said.contains("word word") && said.contains("\n4. "), "{}", units(&said));
            }
        }
    }

    #[test]
    fn a_test_says_it_is_one() {
        let said = test(Class::Urgent, &frame(Language::En));
        assert!(said.contains("Test from Factory") && said.contains("class urgent") && said.contains("#all/dash/inbox"), "{said}");
    }
}
