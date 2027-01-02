//! Answers to pick from (`#463`): what a question offers, how a reply picks
//! from it, and which question a run is waiting on.
//!
//! An agent that needs a person may offer answers with its question
//! (`task report --status blocked --option ...`), and so may an orchestrator
//! that leaves one to the owner. Every place a question can be answered from
//! -- the Inbox, the CLI, a button or a typed `1 3` on a channel -- hands over
//! *which* options were picked, and the one check is here, against the
//! question that is waiting when the answer arrives.
//!
//! Everything in this module is pure. A number a person reads or types starts
//! at 1; a `picked` index starts at 0.

use crate::task::TaskEntry;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// The most options a question with one answer offers: they become buttons in
/// one row of a phone.
pub const MAX_OPTIONS: usize = 4;
/// The most when several may be picked: a list to tick.
pub const MAX_OPTIONS_MULTI: usize = 12;
/// The longest option, in characters: a line, not a paragraph.
pub const MAX_OPTION_CHARS: usize = 120;

/// The journal kinds an orchestrator's decision leaves on the blocked task.
pub const DECIDED_KIND: &str = "orchestrator_decided";
pub const ESCALATED_KIND: &str = "orchestrator_escalated";

/// The answers a question offers, and how many of them may be picked.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Choice {
    pub options: Vec<String>,
    /// Several may be picked; otherwise exactly one is.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub multi: bool,
    /// The fewest and the most, with `multi`. Without a `min` picking none of
    /// them is an answer too.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max: Option<u32>,
}

/// What a typed reply says about a choice.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reply {
    /// These options, from 0, sorted, each once.
    Picked(Vec<usize>),
    /// An answer in words.
    Text(String),
    /// Numbers that pick nothing for certain, and why. Never guessed at: the
    /// question stays open and the person is told.
    Unclear(String),
}

impl Choice {
    /// A plain list of options, one of which is the answer -- what an
    /// escalation carried before there was a `Choice`. `None` for none.
    pub fn one_of(options: Vec<String>) -> Option<Self> {
        (!options.is_empty()).then(|| Self { options, ..Self::default() })
    }

    /// The choice a journal entry's data carries: its `choice`, or the bare
    /// `options` an older daemon wrote.
    pub fn of(data: Option<&serde_json::Value>) -> Option<Self> {
        let data = data?;
        if let Some(choice) = data.get("choice").and_then(|c| serde_json::from_value::<Self>(c.clone()).ok()) {
            return Some(choice);
        }
        Self::one_of(serde_json::from_value(data.get("options")?.clone()).ok()?)
    }

    /// Whether a question may offer this, or what to change about it -- in
    /// words for the agent that asked.
    pub fn validate(&self) -> Result<(), String> {
        let count = self.options.len();
        if !self.multi && (self.min.is_some() || self.max.is_some()) {
            return Err("a minimum or maximum needs --multi: without it exactly one option is picked".into());
        }
        let most = if self.multi { MAX_OPTIONS_MULTI } else { MAX_OPTIONS };
        if count < 2 {
            return Err("a choice needs at least 2 options".into());
        }
        if count > most {
            let several = if self.multi { "" } else { "; with --multi, when several may be picked, up to 12" };
            return Err(format!("at most {most} options, not {count}{several}"));
        }
        for (i, option) in self.options.iter().enumerate() {
            let at = i + 1;
            if option.trim().is_empty() {
                return Err(format!("option {at} is empty"));
            }
            if option.chars().any(char::is_control) {
                return Err(format!("option {at} is more than one line"));
            }
            if option.chars().count() > MAX_OPTION_CHARS {
                return Err(format!("option {at} is longer than {MAX_OPTION_CHARS} characters; put the detail into the question"));
            }
            if self.options[..i].iter().any(|o| o.trim() == option.trim()) {
                return Err(format!("option {at} is there twice"));
            }
            // "2" under a list of three is the second option to whoever
            // types it, whatever the option says.
            if matches!(self.read(option), Said::Numbers(_) | Said::All | Said::None) {
                return Err(format!("option {at} ({option:?}) reads as a pick by number; add a word to it"));
            }
        }
        let (least, most) = (self.least(), self.most());
        if self.max == Some(0) || most > count || least > count || least > most {
            return Err(format!("--min and --max must fit {count} options, with min at most max"));
        }
        Ok(())
    }

    /// The fewest options an answer picks.
    pub fn least(&self) -> usize {
        if self.multi { self.min.unwrap_or(0) as usize } else { 1 }
    }

    /// The most options an answer picks.
    pub fn most(&self) -> usize {
        if self.multi { self.max.map_or(self.options.len(), |max| max as usize) } else { 1 }
    }

    /// `picked` as the answer it is -- sorted, each once -- or why it is not
    /// one to this choice.
    pub fn check(&self, picked: &[usize]) -> Result<Vec<usize>, String> {
        let mut picked = picked.to_vec();
        picked.sort_unstable();
        picked.dedup();
        if let Some(outside) = picked.iter().find(|i| **i >= self.options.len()) {
            return Err(format!("there is no option {}: the question offers 1 to {}", outside.saturating_add(1), self.options.len()));
        }
        let count = picked.len();
        if !self.multi && count != 1 {
            return Err(format!("this question takes exactly one of its options, not {count}"));
        }
        if count < self.least() {
            return Err(format!("pick at least {} of them, not {count}", self.least()));
        }
        if count > self.most() {
            return Err(format!("pick at most {} of them, not {count}", self.most()));
        }
        Ok(picked)
    }

    /// How many may be picked, in words: "one", "any number", "1 to 3".
    pub fn rule(&self) -> String {
        let (least, most, all) = (self.least(), self.most(), self.options.len());
        match (least, most) {
            _ if !self.multi => "one".into(),
            (0, most) if most >= all => "any number".into(),
            (0, most) => format!("at most {most}"),
            (least, most) if least == most => format!("exactly {least}"),
            (least, most) if most >= all => format!("at least {least}"),
            (least, most) => format!("{least} to {most}"),
        }
    }

    /// The options as the numbered list a typed reply refers to.
    pub fn numbered(&self) -> String {
        self.options.iter().enumerate().map(|(i, option)| format!("{}. {option}", i + 1)).collect::<Vec<_>>().join("\n")
    }

    fn read(&self, text: &str) -> Said {
        let text = text.trim().trim_end_matches(['.', '!']).trim_end();
        match text.to_lowercase().as_str() {
            "all" | "alle" if self.multi => return Said::All,
            "none" | "keine" | "nichts" if self.multi => return Said::None,
            _ => {}
        }
        let (mut numbers, mut other) = (Vec::new(), false);
        for token in text.split(|c: char| c.is_whitespace() || matches!(c, ',' | ';' | '+' | '&')).filter(|t| !t.is_empty()) {
            let bare = token.trim_start_matches(['(', '#']).trim_end_matches(['.', ')', ':']);
            if !bare.is_empty() && bare.chars().all(|c| c.is_ascii_digit()) {
                // Past any list when it does not fit: refused by number.
                numbers.push(bare.parse::<usize>().unwrap_or(usize::MAX));
            } else if !matches!(bare.to_lowercase().as_str(), "und" | "and" | "u") {
                if bare.chars().any(char::is_alphabetic) {
                    return Said::Words;
                }
                other = true;
            }
        }
        match (numbers.is_empty(), other) {
            (false, false) => Said::Numbers(numbers),
            // `1-3`, `1/3`, `12:30`: figures, but not a list of numbers.
            _ if text.chars().any(|c| c.is_ascii_digit()) => Said::Figures,
            _ => Said::Words,
        }
    }
}

/// A reply before it is held against the options.
enum Said {
    Numbers(Vec<usize>),
    All,
    None,
    Figures,
    Words,
}

/// Read a typed reply by fixed rules, without a model: `2`, `1 3`, `1,3`,
/// `1 und 3`, and with several answers `all`/`alle` and
/// `none`/`keine`/`nichts`. Anything with other words in it is an answer in
/// words; numbers that do not fit the choice are `Unclear`.
pub fn parse_reply(text: &str, choice: &Choice) -> Reply {
    if text.trim().is_empty() {
        return Reply::Unclear("the reply is empty".into());
    }
    let picked = match choice.read(text) {
        Said::Words => return Reply::Text(text.trim().to_string()),
        Said::Figures => {
            return Reply::Unclear("that is not a list of numbers; write them with spaces between, such as 1 3, or answer in words".into())
        }
        Said::All => (0..choice.options.len()).collect(),
        Said::None => Vec::new(),
        Said::Numbers(numbers) if numbers.contains(&0) => {
            return Reply::Unclear(format!("there is no option 0: the question offers 1 to {}", choice.options.len()))
        }
        Said::Numbers(numbers) => numbers.into_iter().map(|n| n - 1).collect(),
    };
    match choice.check(&picked) {
        Ok(picked) => Reply::Picked(picked),
        Err(why) => Reply::Unclear(why),
    }
}

/// What the agent reads for `picked`: one line, since it is typed into a
/// session where a line break may send it early. One of one is the option's
/// own text, as a button always answered; several name their numbers and quote
/// their texts, so neither the count nor where one ends is in doubt.
pub fn answer_text(choice: &Choice, picked: &[usize], note: Option<&str>) -> String {
    let mut out = if choice.multi {
        let all = choice.options.len();
        let chosen: Vec<String> = picked
            .iter()
            .filter_map(|i| choice.options.get(*i).map(|option| format!("{}. \"{option}\"", i + 1)))
            .collect();
        match chosen.len() {
            0 => format!("Picked none of the {all} options"),
            n => format!("Picked {n} of the {all} options: {}", chosen.join("; ")),
        }
    } else {
        picked.first().and_then(|i| choice.options.get(*i)).cloned().unwrap_or_default()
    };
    if let Some(note) = note.map(str::trim).filter(|n| !n.is_empty()) {
        out.push_str(&format!(" -- note: {note}"));
    }
    out
}

/// The one line that confirms a pick: "1 and 3 taken".
pub fn taken(picked: &[usize]) -> String {
    let numbers: Vec<String> = picked.iter().map(|i| (i + 1).to_string()).collect();
    match numbers.as_slice() {
        [] => "none of them taken".into(),
        [one] => format!("{one} taken"),
        [rest @ .., last] => format!("{} and {last} taken", rest.join(", ")),
    }
}

/// The question a run is waiting on, as its journal tells it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Waiting {
    /// The question, in the agent's own words.
    pub question: String,
    /// What it offers now: an orchestrator's options when it left the
    /// question to the owner with some, otherwise the agent's own.
    pub choice: Option<Choice>,
    /// When it was first asked. An agent may repeat its question.
    pub since: DateTime<Utc>,
    /// The time of the journal entry `choice` was read from: how a reader of
    /// the journal finds what a pick's numbers meant.
    pub offered_at: Option<DateTime<Utc>>,
    /// Why the orchestrator left it to the owner, when it did.
    pub escalated: Option<String>,
}

impl Waiting {
    /// The question's short name: eight hex digits of its text and its
    /// options. Whoever shows a question passes it back with a pick, since
    /// "1 and 3" means nothing under another question.
    pub fn key(&self) -> String {
        short_name(&self.question, self.choice.as_ref())
    }

    /// `picked` as an answer to this question -- what it offers, and which of
    /// it -- or why it is none.
    pub fn pick(&self, picked: &[usize]) -> Result<(&Choice, Vec<usize>), String> {
        let choice = self.choice.as_ref().ok_or("this question offers nothing to pick from; answer it in words")?;
        Ok((choice, choice.check(picked)?))
    }

    /// Whether picking none of the options answers it, so that an answer with
    /// neither a pick nor a word is one.
    pub fn takes_none(&self) -> bool {
        self.pick(&[]).is_ok()
    }

    /// Whether something `entry` records about a question -- it was sent, an
    /// orchestrator was asked -- is about this one: recorded since it was
    /// first asked, or of the same words and options.
    pub fn is_about(&self, entry: &TaskEntry) -> bool {
        let same = || {
            let data = entry.data.as_ref();
            data.and_then(|d| d.get("question")?.as_str()) == Some(self.question.as_str()) && Choice::of(data) == self.choice
        };
        entry.at >= self.since || same()
    }
}

fn short_name(question: &str, choice: Option<&Choice>) -> String {
    let mut hash = Sha256::new();
    hash.update(question.as_bytes());
    for option in choice.iter().flat_map(|c| &c.options) {
        hash.update([0]);
        hash.update(option.as_bytes());
    }
    hash.finalize()[..4].iter().map(|b| format!("{b:02x}")).collect()
}

/// The short name of the question `entries` leave open as its agent asked
/// it. Unlike [`Waiting::key`] it stays the same when an orchestrator hands
/// the question on with options of its own: what is offered is another
/// matter then, and the question is not.
pub fn question_key(entries: &[TaskEntry]) -> Option<String> {
    let asked = open_question(entries)?;
    Some(short_name(&asked.message, Choice::of(asked.data.as_ref()).as_ref()))
}

/// The entry that asks the question `entries` -- one run's journal, oldest
/// first -- leave open: its agent's newest `blocked` report, unless an answer
/// or a later report of the agent's own came after it. A note does not take a
/// question back, and neither does what an orchestrator said about it, which
/// is written down as an agent's as well.
pub fn open_question(entries: &[TaskEntry]) -> Option<&TaskEntry> {
    for entry in entries.iter().rev() {
        if entry.kind == "answer" {
            return None;
        }
        if entry.source == "agent" {
            match entry.kind.as_str() {
                "blocked" => return Some(entry),
                "note" | "routed_to" | DECIDED_KIND | ESCALATED_KIND => continue,
                _ => return None,
            }
        }
    }
    None
}

/// The open question with everything said about it since it was first asked.
pub fn waiting(entries: &[TaskEntry]) -> Option<Waiting> {
    let newest = open_question(entries)?;
    let own = Choice::of(newest.data.as_ref());
    // The same words with the same options are the same question, however
    // often they are said: what was decided or sent about it still holds.
    let mut first = newest;
    for entry in entries.iter().rev().filter(|e| e.source == "agent" && e.kind == "blocked") {
        if entry.message != newest.message || Choice::of(entry.data.as_ref()) != own {
            break;
        }
        first = entry;
    }
    let about = || entries.iter().rev().filter(|e| e.at >= first.at);
    let escalated = about().find(|e| e.kind == ESCALATED_KIND);
    let offered = about()
        .filter(|e| e.kind == ESCALATED_KIND || e.kind == "escalation_sent")
        .find_map(|e| Some((e.at, Choice::of(e.data.as_ref())?)))
        .or_else(|| own.map(|own| (newest.at, own)));
    let (offered_at, choice) = offered.unzip();
    Some(Waiting {
        question: newest.message.clone(),
        choice,
        since: first.at,
        offered_at,
        escalated: escalated.map(|e| {
            e.data.as_ref().and_then(|d| d.get("reason")?.as_str()).unwrap_or_default().to_string()
        }),
    })
}

/// When the block `entries` end in was answered: an answer reached the
/// session and nothing has asked since. Whether it unblocked the agent is the
/// agent's to report, and its next report says so whatever it holds (`#490`);
/// until then the run is still blocked, but waits for nobody.
pub fn answered_at(entries: &[TaskEntry]) -> Option<DateTime<Utc>> {
    let newest = entries.iter().rev().find(|e| matches!(e.kind.as_str(), "answer" | "answer_unsent" | "blocked"))?;
    (newest.kind == "answer").then_some(newest.at)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Duration;
    use serde_json::json;

    fn options(texts: &[&str]) -> Vec<String> {
        texts.iter().map(|t| t.to_string()).collect()
    }

    fn one(texts: &[&str]) -> Choice {
        Choice { options: options(texts), ..Default::default() }
    }

    fn several(texts: &[&str], min: Option<u32>, max: Option<u32>) -> Choice {
        Choice { options: options(texts), multi: true, min, max }
    }

    fn abc() -> Choice {
        several(&["Update the docs", "Add a test", "Bump the version"], None, None)
    }

    #[test]
    fn a_choice_has_two_to_four_options_or_up_to_twelve_when_several_may_be_picked() {
        assert!(one(&["a", "b"]).validate().is_ok());
        assert!(one(&["a"]).validate().unwrap_err().contains("at least 2"));
        let five = options(&["a", "b", "c", "d", "e"]);
        let refused = Choice { options: five.clone(), ..Default::default() }.validate().unwrap_err();
        assert!(refused.contains("at most 4 options, not 5") && refused.contains("--multi"), "{refused}");
        assert!(Choice { options: five, multi: true, ..Default::default() }.validate().is_ok());
        let thirteen = (0..13).map(|i| format!("option {i}")).collect();
        assert!(Choice { options: thirteen, multi: true, ..Default::default() }.validate().unwrap_err().contains("at most 12"));
    }

    #[test]
    fn an_option_is_one_short_line_of_its_own_and_never_reads_as_a_number() {
        for (bad, why) in [
            (vec!["a", " "], "empty"),
            (vec!["a", "b\nc"], "more than one line"),
            (vec!["a", "a "], "twice"),
            (vec!["a", "2"], "reads as a pick"),
            (vec!["1 3", "b"], "reads as a pick"),
        ] {
            let refused = one(&bad).validate().unwrap_err();
            assert!(refused.contains(why), "{bad:?}: {refused}");
        }
        assert!(one(&["a", &"x".repeat(121)]).validate().unwrap_err().contains("120"));
        assert!(several(&["All", "b"], None, None).validate().is_err(), "`all` picks every one of them");
        assert!(one(&["All", "None"]).validate().is_ok(), "with one answer it is a word like any other");
        assert!(one(&["2 workers", "4 workers"]).validate().is_ok());
        assert!(one(&["12:30", "50 %"]).validate().is_ok(), "figures no list of numbers is made of");
    }

    #[test]
    fn a_minimum_and_a_maximum_belong_to_several_answers_and_fit_the_list() {
        assert!(Choice { min: Some(1), ..one(&["a", "b"]) }.validate().unwrap_err().contains("--multi"));
        assert!(several(&["a", "b"], Some(1), Some(2)).validate().is_ok());
        for (min, max) in [(Some(3), None), (None, Some(3)), (Some(2), Some(1)), (None, Some(0))] {
            assert!(several(&["a", "b"], min, max).validate().is_err(), "{min:?} {max:?}");
        }
    }

    #[test]
    fn a_numbered_reply_is_read_by_fixed_rules() {
        let choice = abc();
        for (text, picked) in [
            ("2", vec![1]),
            ("1 3", vec![0, 2]),
            ("3,1", vec![0, 2]),
            ("1, 3", vec![0, 2]),
            ("1 und 3", vec![0, 2]),
            ("1 and 3.", vec![0, 2]),
            ("1. und 3.", vec![0, 2]),
            ("1) 3)", vec![0, 2]),
            ("1+3", vec![0, 2]),
            (" 1\n3 ", vec![0, 2]),
            ("3 3", vec![2]),
            ("All", vec![0, 1, 2]),
            ("alle!", vec![0, 1, 2]),
            ("none", vec![]),
            ("Keine.", vec![]),
            ("nichts", vec![]),
        ] {
            assert_eq!(parse_reply(text, &choice), Reply::Picked(picked), "{text:?}");
        }
        assert_eq!(parse_reply("2", &one(&["a", "b"])), Reply::Picked(vec![1]));
    }

    #[test]
    fn a_number_that_does_not_fit_is_never_guessed_at() {
        let bounded = several(&["a", "b", "c"], Some(2), Some(2));
        for (text, choice, why) in [
            ("4", abc(), "no option 4"),
            ("0", abc(), "no option 0"),
            ("13", abc(), "no option 13"),
            ("99999999999999999999999", abc(), "no option"),
            ("1 2", one(&["a", "b"]), "exactly one"),
            ("1", bounded.clone(), "at least 2"),
            ("1 2 3", bounded.clone(), "at most 2"),
            ("all", bounded.clone(), "at most 2"),
            ("none", bounded, "at least 2"),
            ("1-3", abc(), "not a list of numbers"),
            ("1/3", abc(), "not a list of numbers"),
            ("  ", abc(), "empty"),
        ] {
            match parse_reply(text, &choice) {
                Reply::Unclear(said) => assert!(said.contains(why), "{text:?}: {said}"),
                other => panic!("{text:?} was read as {other:?}"),
            }
        }
    }

    #[test]
    fn anything_with_other_words_in_it_is_an_answer_in_words() {
        for text in ["1 but only after the release", "the first two", "eu-central", "none of these, ask legal", "👍"] {
            assert_eq!(parse_reply(text, &abc()), Reply::Text(text.into()), "{text:?}");
        }
        // With one answer these are words, not picks.
        assert_eq!(parse_reply("none", &one(&["a", "b"])), Reply::Text("none".into()));
    }

    #[test]
    fn the_agent_reads_which_were_picked_and_nothing_it_could_take_for_another() {
        let choice = abc();
        assert_eq!(answer_text(&choice, &[0, 2], None), "Picked 2 of the 3 options: 1. \"Update the docs\"; 3. \"Bump the version\"");
        assert_eq!(answer_text(&choice, &[1], Some("  ")), "Picked 1 of the 3 options: 2. \"Add a test\"");
        assert_eq!(
            answer_text(&choice, &[0], Some("only the README")),
            "Picked 1 of the 3 options: 1. \"Update the docs\" -- note: only the README"
        );
        assert_eq!(answer_text(&choice, &[], None), "Picked none of the 3 options");
        // One of one is the option itself, as a button has always answered.
        assert_eq!(answer_text(&one(&["Merge as-is", "Wait"]), &[0], None), "Merge as-is");
        assert_eq!(answer_text(&one(&["Merge as-is", "Wait"]), &[1], Some("until Monday")), "Wait -- note: until Monday");
        assert!(!answer_text(&choice, &[0, 1, 2], None).contains('\n'), "typed into a session, one line");
    }

    #[test]
    fn a_pick_is_confirmed_and_the_rule_is_said_in_words() {
        assert_eq!(taken(&[0, 2]), "1 and 3 taken");
        assert_eq!(taken(&[0, 1, 3]), "1, 2 and 4 taken");
        assert_eq!(taken(&[1]), "2 taken");
        assert_eq!(taken(&[]), "none of them taken");
        let rule = |min, max| several(&["a", "b", "c"], min, max).rule();
        assert_eq!(one(&["a", "b"]).rule(), "one");
        assert_eq!(rule(None, None), "any number");
        assert_eq!(rule(None, Some(2)), "at most 2");
        assert_eq!(rule(Some(2), None), "at least 2");
        assert_eq!(rule(Some(1), Some(2)), "1 to 2");
        assert_eq!(rule(Some(2), Some(2)), "exactly 2");
    }

    #[test]
    fn an_entry_from_before_there_was_a_choice_still_offers_its_options() {
        let old = json!({ "reason": "r", "options": ["Merge as-is", "Wait"] });
        assert_eq!(Choice::of(Some(&old)), Some(one(&["Merge as-is", "Wait"])));
        assert_eq!(Choice::of(Some(&json!({ "options": [] }))), None);
        assert_eq!(Choice::of(None), None);
        let new = json!({ "options": ["a", "b", "c"], "choice": { "options": ["a", "b", "c"], "multi": true, "max": 2 } });
        assert_eq!(Choice::of(Some(&new)), Some(several(&["a", "b", "c"], None, Some(2))));
        // What a single choice looks like on the wire says nothing it need not.
        assert_eq!(serde_json::to_value(one(&["a", "b"])).unwrap(), json!({ "options": ["a", "b"] }));
    }

    /// A journal line `minute` minutes in.
    fn entry(minute: i64, source: &str, kind: &str, message: &str, data: Option<serde_json::Value>) -> TaskEntry {
        let mut entry = TaskEntry::new(source, kind, message);
        entry.at = DateTime::from_timestamp(1_790_000_000, 0).unwrap() + Duration::minutes(minute);
        entry.data = data;
        entry
    }

    #[test]
    fn the_waiting_question_is_the_agents_newest_with_what_it_offers() {
        let offers = json!({ "choice": abc() });
        let asked = entry(0, "agent", "blocked", "which ones?", Some(offers));
        let open = waiting(std::slice::from_ref(&asked)).unwrap();
        assert_eq!((open.question.as_str(), open.choice.clone(), open.escalated.clone()), ("which ones?", Some(abc()), None));
        assert_eq!((open.since, open.offered_at), (asked.at, Some(asked.at)));

        let noted = [asked.clone(), entry(1, "agent", "note", "while I wait", None)];
        assert_eq!(waiting(&noted), Some(open), "a note does not take it back");
        for (source, kind) in [("owner", "answer"), ("agent", "running"), ("agent", "done")] {
            assert_eq!(waiting(&[asked.clone(), entry(1, source, kind, "", None)]), None, "{kind}");
        }
        assert_eq!(waiting(&[entry(0, "daemon", "blocked", "a hook said so", None)]), None, "only the agent asks");
        let plain = waiting(&[entry(0, "agent", "blocked", "what now?", None)]).unwrap();
        assert!(plain.pick(&[0]).unwrap_err().contains("nothing to pick from") && !plain.takes_none());
        assert_eq!(waiting(&[]), None);
    }

    /// An orchestrator speaks in the journal as an agent, in the blocked run:
    /// what it says must not pass for the blocked agent moving on, or the
    /// question it hands to the owner could never be answered.
    #[test]
    fn an_escalation_leaves_the_question_open_with_the_orchestrators_options_or_the_agents() {
        let asked = entry(0, "agent", "blocked", "which ones?", Some(json!({ "choice": abc() })));
        let own = json!({ "reason": "yours to weigh", "choice": one(&["Ship it", "Wait"]) });
        let escalated = waiting(&[asked.clone(), entry(1, "agent", ESCALATED_KIND, "", Some(own))]).unwrap();
        assert_eq!(escalated.choice, Some(one(&["Ship it", "Wait"])));
        assert_eq!(escalated.escalated.as_deref(), Some("yours to weigh"));
        assert_eq!(escalated.offered_at, Some(entry(1, "", "", "", None).at), "where a pick's numbers are explained");
        // With none of its own, the agent's still stand.
        let bare = json!({ "reason": "yours", "options": [] });
        let kept = waiting(&[asked.clone(), entry(1, "agent", ESCALATED_KIND, "", Some(bare))]).unwrap();
        assert_eq!((kept.choice, kept.escalated.as_deref()), (Some(abc()), Some("yours")));
        assert!(waiting(&[asked, entry(1, "agent", DECIDED_KIND, "", None)]).is_some(), "decided is not yet answered");
    }

    #[test]
    fn a_repeated_question_is_the_same_one_and_another_one_starts_anew() {
        let ask = |minute, text: &str, choice: &Choice| entry(minute, "agent", "blocked", text, Some(json!({ "choice": choice })));
        let told = json!({ "reason": "yours", "choice": one(&["Ship it", "Wait"]) });
        let sent = entry(2, "daemon", "escalation_sent", "", Some(json!({ "question": "which ones?", "choice": one(&["Ship it", "Wait"]) })));
        let first = vec![ask(0, "which ones?", &abc()), entry(1, "agent", ESCALATED_KIND, "", Some(told)), sent.clone()];

        let mut repeated = first.clone();
        repeated.push(ask(3, "which ones?", &abc()));
        let open = waiting(&repeated).unwrap();
        assert_eq!(open.choice, Some(one(&["Ship it", "Wait"])), "what the owner was sent still holds");
        assert_eq!(open.since, first[0].at);
        assert!(open.is_about(&sent));

        for other in [ask(3, "and which region?", &abc()), ask(3, "which ones?", &one(&["a", "b"]))] {
            let mut moved_on = first.clone();
            moved_on.push(other.clone());
            let open = waiting(&moved_on).unwrap();
            assert_eq!(open.choice, Choice::of(other.data.as_ref()));
            assert_eq!(open.escalated, None);
            assert!(!open.is_about(&sent), "a button under the first question does not answer this one");
        }
    }

    /// What a message about it goes by: the agent's question stays what it is
    /// when an orchestrator offers something else under it.
    #[test]
    fn an_escalation_with_other_options_is_still_the_agents_question() {
        let asked = entry(0, "agent", "blocked", "which ones?", Some(json!({ "choice": abc() })));
        let own = json!({ "reason": "yours to weigh", "choice": one(&["Ship it", "Wait"]) });
        let escalated = [asked.clone(), entry(1, "agent", ESCALATED_KIND, "", Some(own))];
        let before = question_key(std::slice::from_ref(&asked));
        assert_eq!(before, Some(waiting(std::slice::from_ref(&asked)).unwrap().key()));
        assert_eq!(question_key(&escalated), before);
        assert_ne!(Some(waiting(&escalated).unwrap().key()), before, "a pick under it is another matter");
        assert_eq!(question_key(&[asked, entry(1, "owner", "answer", "", None)]), None);
    }

    #[test]
    fn a_question_is_named_by_its_words_and_its_options() {
        let key = |question: &str, choice: Option<Choice>| {
            Waiting { question: question.into(), choice, since: DateTime::<Utc>::UNIX_EPOCH, offered_at: None, escalated: None }.key()
        };
        assert_eq!(key("which?", None).len(), 8);
        assert_eq!(key("which?", Some(abc())), key("which?", Some(abc())));
        assert_ne!(key("which?", Some(abc())), key("which?", None));
        assert_ne!(key("which?", Some(abc())), key("which?", Some(several(&["Update the docs"], None, None))));
        assert_ne!(key("which?", None), key("which one?", None));
    }

    #[test]
    fn an_answered_block_waits_for_nobody_until_the_agent_asks_again_or_the_answer_did_not_go() {
        let asked = entry(0, "agent", "blocked", "which?", None);
        let answer = entry(1, "owner", "answer", "answered", None);
        assert_eq!(answered_at(std::slice::from_ref(&asked)), None);
        assert_eq!(answered_at(&[asked.clone(), answer.clone()]), Some(answer.at));
        assert_eq!(answered_at(&[asked.clone(), answer.clone(), entry(2, "daemon", "answer_unsent", "", None)]), None);
        assert_eq!(answered_at(&[asked.clone(), answer, entry(2, "agent", "blocked", "and?", None)]), None);
    }
}
