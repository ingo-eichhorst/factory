//! What a reply on a channel says to a message of Factory's, and the one line
//! that goes back (`#463`). Pure, and by fixed rules: no model reads an
//! answer.
//!
//! Four things can be answered: a question, an approval (`1` approves, `2`
//! rejects), a failed gate's rework (`1` accepts it), and anything else, whose
//! answer is what the manager is to do about it. All of them are a choice
//! here, so there is one way of reading numbers.

use super::config::Language;
use super::render::Words;
use super::{OwnerItem, OwnerMessage, SOURCE_BRIDGE, SOURCE_BUDGET, SOURCE_NOTIFY};
use crate::choice::{parse_reply, Choice, Reply};
use crate::operations::Action;

/// How much of a title a line repeats.
const TITLE: usize = 80;

/// What can be answered about an item.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Asks {
    /// Its run's question, with the answers it offers to pick from.
    Question(Option<Choice>),
    Approval,
    Rework,
    /// What is to be done about it, for the manager to carry out, with the
    /// answers the manager offers: a failed run, a date, a server.
    Decision(Option<Choice>),
    /// Nothing: a text somebody sent, or that a channel has no bridge.
    Nothing,
}

/// What a reply comes to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Answer {
    Picked(Vec<usize>),
    /// In the owner's own words.
    Words(String),
    Approve,
    Reject,
    AcceptRework,
    /// It fits nothing that was asked, and nothing is done.
    Unclear,
}

impl Asks {
    pub fn of(item: &OwnerItem) -> Self {
        if item.is_answerable() {
            Self::Question(item.choice.clone())
        } else if item.actions.contains(&Action::Approve) {
            Self::Approval
        } else if item.actions.contains(&Action::AcceptRework) {
            Self::Rework
        } else if [SOURCE_NOTIFY, SOURCE_BRIDGE, SOURCE_BUDGET].contains(&item.source.as_str()) {
            Self::Nothing
        } else {
            Self::Decision(item.choice.clone())
        }
    }

    /// The numbers a reply may name, as a choice.
    fn numbered(&self) -> Option<Choice> {
        let of = |options: &[&str]| Choice::one_of(options.iter().map(|o| o.to_string()).collect());
        match self {
            Self::Question(choice) | Self::Decision(choice) => choice.clone(),
            Self::Approval => of(&["approve", "reject"]),
            Self::Rework => of(&["accept"]),
            Self::Nothing => None,
        }
    }

    /// Whether `text`, on its own in a conversation, is an answer to this: a
    /// number or several, or `alle` and `keine` where several may be picked.
    /// What offers nothing takes none, for a number in a conversation may be
    /// about anything.
    pub fn is_answered_by(&self, text: &str) -> bool {
        self.numbered().is_some_and(|choice| !matches!(parse_reply(text, &choice), Reply::Text(_)))
    }

    pub fn read(&self, text: &str) -> Answer {
        let reply = self.numbered().map(|choice| parse_reply(text, &choice));
        match (self, reply) {
            (_, Some(Reply::Unclear(_))) | (Self::Nothing, _) => Answer::Unclear,
            (Self::Question(_) | Self::Decision(_), Some(Reply::Picked(picked))) => Answer::Picked(picked),
            (Self::Question(_) | Self::Decision(_), _) if text.trim().is_empty() => Answer::Unclear,
            // `3` may answer a question that offers nothing, and tells nobody
            // what to do about a server.
            (Self::Decision(None), _) if !text.contains(char::is_alphabetic) => Answer::Unclear,
            (Self::Question(_) | Self::Decision(_), _) => Answer::Words(text.trim().to_string()),
            (Self::Approval, Some(Reply::Picked(picked))) if picked == [0] => Answer::Approve,
            (Self::Approval, Some(Reply::Picked(_))) => Answer::Reject,
            (Self::Rework, Some(Reply::Picked(_))) => Answer::AcceptRework,
            // `ja, aber erst morgen` is not an approval.
            (Self::Approval | Self::Rework, _) => Answer::Unclear,
        }
    }
}

/// `A 1 3`, `b: 2`: which of the messages that were asked about, and the rest.
/// `None` when it does not begin with one of the first `of` letters.
pub fn lettered(text: &str, of: usize) -> Option<(usize, &str)> {
    let text = text.trim().trim_start_matches('(');
    let first = text.chars().next().filter(char::is_ascii_alphabetic)?;
    let rest = &text[1..];
    // `also 1` begins with a letter and names none.
    if rest.starts_with(|c: char| c.is_alphanumeric() && !c.is_ascii_digit()) {
        return None;
    }
    let at = (first.to_ascii_uppercase() as u8 - b'A') as usize;
    (at < of).then(|| (at, rest.trim_start_matches([')', '.', ':', ',', ' ']).trim()))
}

fn letter(at: usize) -> char {
    (b'A' + at as u8) as char
}

/// At most this many are named by a letter; the Inbox has the rest.
pub const LETTERS: usize = 8;

/// What was done, in the words of one line.
pub fn done(language: Language, title: &str, answer: &Answer) -> String {
    let words = Words(language);
    let what = match answer {
        Answer::Picked(picked) => words.taken(picked),
        Answer::Words(_) => words.pick("your answer is on its way", "deine Antwort ist unterwegs").into(),
        Answer::Approve => words.pick("approved", "freigegeben").into(),
        Answer::Reject => words.pick("rejected", "abgelehnt").into(),
        Answer::AcceptRework => words.pick("the rework is accepted", "die Nacharbeit ist angenommen").into(),
        Answer::Unclear => return words.pick("Nothing was done.", "Es wurde nichts getan.").into(),
    };
    format!("✓ {}: {what}.", short(title))
}

/// What was done with the owner's word on something nobody had asked about.
pub fn carried_out(language: Language, title: &str, answer: &Answer) -> String {
    let words = Words(language);
    let what = match answer {
        Answer::Picked(picked) => format!("{}; {}", words.taken(picked), words.pick("the manager carries it out", "der Manager führt es aus")),
        _ => words.pick("the manager carries out what you wrote", "der Manager führt aus, was du geschrieben hast").into(),
    };
    format!("✓ {}: {what}.", short(title))
}

/// It did not fit, with what would.
pub fn unclear(language: Language, asks: &Asks) -> String {
    let words = Words(language);
    let fits = match asks {
        Asks::Question(Some(choice)) | Asks::Decision(Some(choice)) => {
            let (all, count) = (choice.options.len(), words.count(choice));
            match language {
                Language::En => format!("there are the options 1 to {all}, and it takes {count} of them"),
                Language::De => format!("es gibt die Optionen 1 bis {all}, und sie nimmt {count} davon"),
            }
        }
        Asks::Approval => words.pick("reply 1 to approve or 2 to reject", "antworte 1 zum Freigeben oder 2 zum Ablehnen").into(),
        Asks::Rework => words.pick("reply 1 to accept the rework", "antworte 1, um die Nacharbeit anzunehmen").into(),
        Asks::Decision(None) => words.pick("say in words what is to be done", "sag in Worten, was geschehen soll").into(),
        Asks::Question(None) | Asks::Nothing => words.pick("it was empty", "sie war leer").into(),
    };
    format!("{}: {fits}.", words.pick("That does not answer it, and it is still open", "Das beantwortet es nicht, und es ist noch offen"))
}

/// Nobody waits for that answer any more.
pub fn stale(language: Language) -> String {
    Words(language).pick("That has been settled already; nothing was done with this.", "Das ist schon erledigt; damit ist nichts passiert.").into()
}

/// It asked for something else when it was sent.
pub fn changed(language: Language, link: Option<&str>) -> String {
    let words = Words(language);
    opened(words.pick("It asks for something else by now", "Inzwischen geht es dort um etwas anderes"), &words, link)
}

/// This message carried none of the words an answer would be about.
pub fn answer_there(language: Language, link: Option<&str>) -> String {
    let words = Words(language);
    opened(words.pick("This channel was only told that something waits", "Dieser Kanal weiß nur, dass etwas wartet"), &words, link)
}

/// A list says nothing about which of its entries a reply is for.
pub fn was_a_list(language: Language, link: Option<&str>) -> String {
    let words = Words(language);
    opened(words.pick("That was a list, and a reply does not say which of it is meant", "Das war eine Liste, und eine Antwort sagt nicht, was davon gemeint ist"), &words, link)
}

/// There is no question in it, and no manager that could do what is said.
pub fn no_question(language: Language, link: Option<&str>) -> String {
    let words = Words(language);
    opened(words.pick("That cannot be answered here", "Darauf lässt sich hier nicht antworten"), &words, link)
}

fn opened(why: &str, words: &Words, link: Option<&str>) -> String {
    let open = words.pick("open it in Factory", "öffne es in Factory");
    match link {
        Some(link) => format!("{why}; {open}: {link}"),
        None => format!("{why}; {open}."),
    }
}

/// The handler refused it: why, as it says it.
pub fn refused(language: Language, why: &str) -> String {
    format!("{}: {why}", Words(language).pick("That was not taken", "Das wurde nicht angenommen"))
}

/// Several are open: which of them, by letter. Or one, and it is not certain
/// that it was meant.
pub fn which(language: Language, messages: &[&OwnerMessage]) -> String {
    let words = Words(language);
    let (head, how) = match messages {
        [one] => (
            words.pick("Did you mean this?", "Meinst du das hier?"),
            match Asks::of(&one.item) {
                Asks::Approval => words.pick("Reply A 1 to approve or A 2 to reject.", "Antworte A 1 zum Freigeben oder A 2 zum Ablehnen."),
                Asks::Rework => words.pick("Reply A 1 to accept the rework.", "Antworte A 1, um die Nacharbeit anzunehmen."),
                Asks::Question(_) | Asks::Decision(_) | Asks::Nothing => {
                    words.pick("Reply with A and your answer, such as A 1.", "Antworte mit A und deiner Antwort, etwa A 1.")
                }
            },
        ),
        _ => (
            words.pick("Which one? Several are open:", "Welche? Mehrere sind offen:"),
            words.pick("Reply with the letter and your answer, such as A 1.", "Antworte mit dem Buchstaben und deiner Antwort, etwa A 1."),
        ),
    };
    let mut out = String::from(head);
    for (at, message) in messages.iter().enumerate() {
        let scope = message.item.scope.as_ref().map(|s| format!(" ({s})")).unwrap_or_default();
        out.push_str(&format!("\n{}  {}{scope}", letter(at), short(&message.item.title)));
    }
    out.push('\n');
    out.push_str(how);
    out
}

fn short(title: &str) -> String {
    super::render::shorten(&super::render::one_line(title), TITLE)
}

#[cfg(test)]
mod tests {
    use super::super::testing::item;
    use super::super::Class;
    use super::*;

    fn question(choice: Option<Choice>) -> Asks {
        let mut asked = item("blocked:r1:0", Class::Question);
        asked.actions = vec![Action::Answer, Action::Cancel];
        asked.choice = choice;
        Asks::of(&asked)
    }

    fn three(multi: bool) -> Option<Choice> {
        Some(Choice { options: vec!["eu".into(), "us".into(), "asia".into()], multi, ..Default::default() })
    }

    #[test]
    fn a_question_takes_its_numbers_or_words_and_guesses_at_nothing() {
        let several = question(three(true));
        for (text, picked) in [("1 3", vec![0, 2]), ("1 und 3", vec![0, 2]), ("1,3", vec![0, 2]), ("alle", vec![0, 1, 2]), ("keine", vec![]), ("2.", vec![1])] {
            assert!(several.is_answered_by(text), "{text}");
            assert_eq!(several.read(text), Answer::Picked(picked), "{text}");
        }
        for text in ["4", "0", "1-3"] {
            assert!(several.is_answered_by(text), "{text} is for it, and wrong");
            assert_eq!(several.read(text), Answer::Unclear);
        }
        assert!(!several.is_answered_by("see you at 7"), "a conversation with somebody else");
        assert_eq!(several.read(" the first, but later "), Answer::Words("the first, but later".into()), "in reply to it, words are an answer");
        let one = question(three(false));
        assert_eq!((one.read("1 3"), one.read("2")), (Answer::Unclear, Answer::Picked(vec![1])));
        assert!(!one.is_answered_by("alle"), "a word like any other where one is picked");
        let free = question(None);
        assert!(!free.is_answered_by("3"));
        assert_eq!((free.read("3"), free.read("  ")), (Answer::Words("3".into()), Answer::Unclear));
    }

    #[test]
    fn an_approval_takes_one_and_two_and_no_half_hearted_yes() {
        let mut held = item("approval:r1", Class::Question);
        held.actions = vec![Action::Approve, Action::Reject, Action::Cancel];
        let held = Asks::of(&held);
        assert_eq!((held.read("1"), held.read("2"), held.read("3")), (Answer::Approve, Answer::Reject, Answer::Unclear));
        assert_eq!((held.read("ja, aber erst morgen"), held.read("1 2")), (Answer::Unclear, Answer::Unclear));
        let mut failed = item("rework:r1", Class::Question);
        failed.actions = vec![Action::AcceptRework, Action::Cancel];
        let failed = Asks::of(&failed);
        assert_eq!((failed.read("1"), failed.read("2")), (Answer::AcceptRework, Answer::Unclear));
        let server = Asks::of(&item("server:web", Class::Urgent));
        assert!(!server.is_answered_by("1"));
        assert_eq!(server.read("1"), Answer::Unclear);
    }

    #[test]
    fn what_nobody_asked_about_takes_the_managers_options_or_words() {
        let mut down = item("server:web", Class::Update);
        let plain = Asks::of(&down);
        assert_eq!(plain.read("restart it"), Answer::Words("restart it".into()));
        for nothing in ["1", "👍", "?!", " "] {
            assert_eq!(plain.read(nothing), Answer::Unclear, "{nothing:?} says nothing about what to do");
        }
        down.choice = Choice::one_of(vec!["restart it".into(), "leave it".into()]);
        let offered = Asks::of(&down);
        assert!(offered.is_answered_by("2") && !offered.is_answered_by("leave it"), "words on their own are for whoever");
        assert_eq!((offered.read("2"), offered.read("3")), (Answer::Picked(vec![1]), Answer::Unclear));
        assert_eq!(offered.read("neither, call me"), Answer::Words("neither, call me".into()));
        for source in [SOURCE_NOTIFY, SOURCE_BRIDGE, SOURCE_BUDGET] {
            let mut theirs = down.clone();
            theirs.source = source.into();
            assert_eq!(Asks::of(&theirs), Asks::Nothing);
        }
    }

    #[test]
    fn a_letter_names_one_of_those_asked_about_and_a_word_names_none() {
        assert_eq!(lettered("A 1 3", 2), Some((0, "1 3")));
        assert_eq!(lettered(" b: 2", 2), Some((1, "2")));
        assert_eq!(lettered("b2", 2), Some((1, "2")));
        assert_eq!(lettered("(B) alle", 2), Some((1, "alle")));
        assert_eq!(lettered("B", 2), Some((1, "")));
        for text in ["C 1", "also 1", "1 3", "", "ä 1", "Aé 1"] {
            assert_eq!(lettered(text, 2), None, "{text}");
        }
    }

    #[test]
    fn the_lines_are_one_line_in_either_language() {
        let asks = question(three(true));
        let title = "Import\nof the night";
        for (language, taken, open) in [(Language::En, "1 and 3 taken", "open it in Factory: https://f/#x"), (Language::De, "1 und 3 übernommen", "öffne es in Factory: https://f/#x")] {
            let lines = [
                done(language, title, &Answer::Picked(vec![0, 2])),
                unclear(language, &asks),
                unclear(language, &Asks::Approval),
                stale(language),
                changed(language, Some("https://f/#x")),
                answer_there(language, Some("https://f/#x")),
                was_a_list(language, None),
                no_question(language, Some("https://f/#x")),
                carried_out(language, title, &Answer::Picked(vec![1])),
                carried_out(language, title, &Answer::Words("my private words".into())),
                unclear(language, &Asks::Decision(None)),
                refused(language, "the task is closed"),
            ];
            assert!(lines.iter().all(|l| !l.contains('\n')), "{lines:?}");
            assert_eq!(lines[0], format!("✓ Import of the night: {taken}."));
            assert!(lines[4].ends_with(open) && lines[7].ends_with(open), "{lines:?}");
        }
        assert_eq!(unclear(Language::De, &asks), "Das beantwortet es nicht, und es ist noch offen: es gibt die Optionen 1 bis 3, und sie nimmt beliebig viele davon.");
        for said in [done, carried_out] {
            assert!(!said(Language::En, title, &Answer::Words("my private words".into())).contains("private"), "it repeats nothing that was written");
        }
        assert_eq!(carried_out(Language::En, "Shop", &Answer::Picked(vec![1])), "✓ Shop: 2 taken; the manager carries it out.");
        assert_eq!(carried_out(Language::De, "Shop", &Answer::Picked(vec![1])), "✓ Shop: 2 übernommen; der Manager führt es aus.");
        assert_eq!(carried_out(Language::De, "Shop", &Answer::Words("x".into())), "✓ Shop: der Manager führt aus, was du geschrieben hast.");
    }

    #[test]
    fn asked_back_every_open_one_has_its_letter() {
        let message = |key: &str| OwnerMessage::new(item(key, Class::Question), Class::Question, super::super::testing::at("2026-11-02T09:00:00Z"));
        let (a, b) = (message("blocked:1"), message("blocked:2"));
        assert_eq!(
            which(Language::En, &[&a, &b]),
            "Which one? Several are open:\nA  title of blocked:1 (demo)\nB  title of blocked:2 (demo)\nReply with the letter and your answer, such as A 1."
        );
        // One that is open, and somebody else may have been meant.
        assert_eq!(which(Language::En, &[&a]), "Did you mean this?\nA  title of blocked:1 (demo)\nReply with A and your answer, such as A 1.");
        let (mut held, mut failed) = (a.clone(), b.clone());
        held.item.actions = vec![Action::Approve, Action::Reject];
        failed.item.actions = vec![Action::AcceptRework];
        assert_eq!(which(Language::De, &[&held]), "Meinst du das hier?\nA  title of blocked:1 (demo)\nAntworte A 1 zum Freigeben oder A 2 zum Ablehnen.");
        assert!(which(Language::En, &[&failed]).ends_with("Reply A 1 to accept the rework."));
    }
}
