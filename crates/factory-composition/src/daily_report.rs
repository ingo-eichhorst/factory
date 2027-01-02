//! The daily report (`#463`): one mail a day that says what the owner would
//! otherwise have to look for. What needs them, what was decided for them,
//! what failed and what was finished, what moved, and what it cost.
//!
//! Pure. The daemon's `daily_report.rs` reads the [`Records`] across the
//! levels and hands them in with the time; this picks what is worth saying,
//! in the owner's language, and lays it out twice (`letter`). Nothing is
//! asked of a model, and nothing is said that the records do not hold: a part
//! that could not be read says so, and whether a pull request was merged is
//! not in them at all.
//!
//! It is read on a phone over breakfast. So every section is short and counts
//! the rest, every entry leads to its page, and somebody's own words are cut
//! to what fits -- except a text that is kept nowhere else.
//!
//! Of a scope in [`Frame::reduced`] no section says more than how many and
//! where: the channel's provider reads along.
//!
//! A mail may be as long as it is. On a chat there is an end to it
//! ([`Day::limit`]), and a longer one is written again with less in every
//! section, each still counting the rest, before anything is left out.

mod letter;

use chrono::{DateTime, Datelike, Duration, NaiveDate, Utc};
use chrono_tz::Tz;
use factory_direction::budget;
use factory_direction::goals::{Band, CycleReport};
use factory_direction::policy_report::PolicyReport;
use factory_kernel::{CostReport, DateSource, ImportantDateEntry, StatusKind};
use factory_process::owner_messages::config::Language;
use factory_process::owner_messages::report::{self, Before, DealtWith, Letter};
use factory_process::owner_messages::{self as om, encode_segment, inbox_href, task_href, Class, OwnerMessage, SOURCE_NOTIFY};
use factory_process::run::{Run, RunStatus};
use factory_process::task::{Task, TaskEntry};
use letter::{clean, lines, short, Block, Entry, Section};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

// How many entries a section has before it counts the rest.
const NEEDS: usize = 10;
const DECIDED: usize = 8;
const FAILED: usize = 8;
const SCOPES: usize = 8;
const FINISHED_PER_SCOPE: usize = 4;
const PULLS: usize = 10;
const CHANGES: usize = 10;
const DATES: usize = 10;
const COSTS: usize = 6;
const LIMITS: usize = 8;
const HIDDEN: usize = 12;
/// What is left of those numbers, one after the other, until a report fits
/// its channel: the last is one entry a section.
const PARTS: [usize; 4] = [1, 2, 4, 12];

const TITLE: usize = 110;
const TEXT: usize = 180;
/// What needs the owner says what to do about it at its end.
const NEED_TEXT: usize = 240;
/// How far ahead a deadline is worth a line.
const AHEAD_DAYS: i64 = 14;

/// Who reads it, and where.
#[derive(Debug, Clone)]
pub struct Frame {
    pub language: Language,
    pub tz: Tz,
    /// In front of every link; without it there is none.
    pub link_base: Option<String>,
    /// The scopes this channel may only count.
    pub reduced: BTreeSet<String>,
}

/// A pull request somebody reported, and by which work.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pull {
    pub scope: String,
    pub title: String,
    pub url: String,
}

/// What the report is made of. `None` is what could not be read.
#[derive(Debug, Clone, Default)]
pub struct Records {
    /// The open messages that wait for the owner.
    pub needs: Option<Vec<OwnerMessage>>,
    /// How many the manager has and has said nothing about yet.
    pub with_manager: usize,
    /// The titles of the open messages, by id. What the manager settled is
    /// open for as long as its source reports it, and the journal keeps none
    /// of its words.
    pub titles: BTreeMap<String, String>,
    /// The failed runs that somebody has dealt with, by id, though no later
    /// run went through.
    pub dealt_with: BTreeMap<String, DealtWith>,
    /// The messages that waited for this report. All of them are in it.
    pub noted: Vec<OwnerMessage>,
    /// How many more wait for the next one.
    pub noted_later: usize,
    /// The runs since the last report, with those still going.
    pub runs: Option<Vec<Run>>,
    /// Every task, for the titles.
    pub tasks: Option<Vec<Task>>,
    /// The journal's entries on what was decided, each with its task's id.
    pub decisions: Option<Vec<(String, TaskEntry)>>,
    /// What workflows opened by themselves, beside what runs report.
    pub pulls: Vec<Pull>,
    pub policies: Option<PolicyReport>,
    pub goals: Option<CycleReport>,
    pub dates: Option<Vec<ImportantDateEntry>>,
    pub spend: Option<CostReport>,
    pub budgets: Option<budget::Report>,
}

/// The journal kinds [`Records::decisions`] is read by: `decided` is on the
/// task that asked, `decision` on the decision task.
#[derive(Debug, Clone, Copy)]
pub struct DecisionKinds {
    pub decided: &'static str,
    pub decision: &'static str,
    /// A decision task carries one of these labels.
    pub labels: &'static [&'static str],
}

/// How the controls and key results stood, for the next report to compare.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Seen {
    /// By scope and `framework/id`. `None` where they were never read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    controls: Option<BTreeMap<String, StatusKind>>,
    /// By cycle and key result.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    goals: Option<BTreeMap<String, Option<Band>>>,
}

fn control_key(scope: &str, control: &factory_kernel::ControlRef) -> String {
    format!("{scope} {}/{}", control.framework, control.id)
}

fn goal_key(cycle: &str, kr: &factory_direction::goals::KrRef) -> String {
    format!("{cycle} {}/{}", kr.objective, kr.kr)
}

impl Seen {
    /// How they stand in `records`. What could not be read there is as it
    /// was before: its change is then said when it can be.
    pub fn now(records: &Records, before: Option<&Seen>) -> Self {
        let controls = records.policies.as_ref().map(|report| {
            let of = |row: &factory_direction::policy_report::ScopePolicy| {
                row.statuses.iter().map(|s| (control_key(&row.scope, &s.control), s.status.kind())).collect::<Vec<_>>()
            };
            report.rows.iter().flat_map(of).collect()
        });
        let goals = records.goals.as_ref().map(|cycle| {
            let results = cycle.objectives.iter().flat_map(|o| &o.key_results);
            results.map(|r| (goal_key(&cycle.cycle_id, &r.kr), r.band)).collect()
        });
        Self {
            controls: controls.or_else(|| before.and_then(|b| b.controls.clone())),
            goals: goals.or_else(|| before.and_then(|b| b.goals.clone())),
        }
    }
}

/// One report: from when until when, what the one before became, and the
/// records it is made of.
pub struct Day<'a> {
    pub since: DateTime<Utc>,
    pub now: DateTime<Utc>,
    pub before: Before,
    pub seen: Option<&'a Seen>,
    pub frame: &'a Frame,
    pub kinds: DecisionKinds,
    pub records: &'a Records,
    /// How many characters the text may have, on a channel with an end to it.
    pub limit: Option<usize>,
}

/// The report. `Letter::text` is the whole of it, and `Letter::html` too.
pub fn write(day: &Day<'_>) -> Letter {
    let fits = |letter: &Letter| day.limit.is_none_or(|limit| letter.text.chars().count() <= limit);
    let [.., least] = PARTS;
    // Still too long with one entry a section: whole sections go, the last
    // ones first. What needs the owner stays, and so does what waited for
    // this report, which nothing else may ever say.
    let without = (1..SECTIONS).map(|left_out| (least, left_out));
    let mut letters = PARTS.into_iter().map(|part| (part, 0)).chain(without).map(|(part, left_out)| draft(day, part, left_out));
    letters.find(fits).unwrap_or_else(|| draft(day, least, SECTIONS - 1))
}

/// The sections every report has.
const SECTIONS: usize = 6;

/// One with a `part`th of the entries, and without what the last `left_out`
/// of its [`SECTIONS`] say.
fn draft(day: &Day<'_>, part: usize, left_out: usize) -> Letter {
    let w = Writer { day, part, tasks: day.records.tasks.iter().flatten().map(|t| (t.id.as_str(), t)).collect() };
    let failures = w.failures();
    let needs = day.records.needs.as_ref().map(Vec::len);
    let mut sections: [Section; SECTIONS] = [w.needs(), w.decided(), w.failed(failures.as_deref()), w.finished(), w.moved(), w.cost()];
    for section in sections.iter_mut().skip(SECTIONS - left_out) {
        let said = w.pick("Left out: the report would be too long for this channel. Look in Factory.", "Weggelassen: Der Bericht würde für diesen Kanal zu lang. Schau in Factory nach.");
        section.blocks = vec![Block::Line(said.into())];
    }
    let mut sections = Vec::from(sections);
    sections.extend(w.noted(failures.as_deref().unwrap_or_default()));
    let mut intro = vec![w.lead(needs, failures.as_deref())];
    intro.extend(w.before());
    let date = w.date(day.now);
    let wants = match needs {
        None => w.pick("could not be read in full", "konnte nicht ganz gelesen werden").to_string(),
        Some(0) => w.pick("nothing needs you", "nichts braucht dich").to_string(),
        Some(n) => w.count(n, ("thing needs you", "things need you"), ("Sache braucht dich", "Dinge brauchen dich")),
    };
    let subject = format!("{} {date}: {wants}", w.pick("Daily report", "Tagesbericht"));
    let language = w.pick("en", "de");
    Letter { text: letter::text(&intro, &sections), html: letter::html(language, &subject, &intro, &sections), subject }
}

/// What failed of one task.
struct Failure<'a> {
    run: &'a Run,
    task: Option<&'a Task>,
    times: usize,
    fixed: Option<DateTime<Utc>>,
    dealt_with: Option<DealtWith>,
}

#[derive(Default)]
struct Spent {
    usd: f64,
    runs: usize,
    unknown: usize,
    tokens: u64,
}

/// Whether the scope at `path` is nested in the one at `outer`.
fn is_below(path: &str, outer: &str) -> bool {
    std::path::Path::new(path).starts_with(if outer == "." { "" } else { outer })
}

struct Writer<'a> {
    day: &'a Day<'a>,
    part: usize,
    tasks: BTreeMap<&'a str, &'a Task>,
}

impl<'a> Writer<'a> {
    // ------------------------------------------------------------- words

    fn pick(&self, en: &'a str, de: &'a str) -> &'a str {
        match self.day.frame.language {
            Language::En => en,
            Language::De => de,
        }
    }

    /// `n` with the word for one or for several.
    fn count(&self, n: usize, en: (&'a str, &'a str), de: (&'a str, &'a str)) -> String {
        format!("{n} {}", if n == 1 { self.pick(en.0, de.0) } else { self.pick(en.1, de.1) })
    }

    fn date_of(&self, date: NaiveDate) -> String {
        match self.day.frame.language {
            Language::En => date.format("%-d %b").to_string(),
            Language::De => format!("{}.{}.", date.day(), date.month()),
        }
    }

    fn date(&self, at: DateTime<Utc>) -> String {
        self.date_of(at.with_timezone(&self.day.frame.tz).date_naive())
    }

    fn weekday(&self, at: DateTime<Utc>) -> &'static str {
        let n = at.with_timezone(&self.day.frame.tz).weekday().num_days_from_monday() as usize;
        match self.day.frame.language {
            Language::En => ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"][n],
            Language::De => ["Mo", "Di", "Mi", "Do", "Fr", "Sa", "So"][n],
        }
    }

    /// A moment of the last days, or of the next: the day, and the time.
    fn moment(&self, at: DateTime<Utc>) -> String {
        let (there, here) = (at.with_timezone(&self.day.frame.tz), self.day.now.with_timezone(&self.day.frame.tz));
        let time = there.format("%H:%M");
        match (here.date_naive() - there.date_naive()).num_days() {
            0 => format!("{} {time}", self.pick("today", "heute")),
            1 => format!("{} {time}", self.pick("yesterday", "gestern")),
            _ => format!("{} {} {time}", self.weekday(at), self.date(at)),
        }
    }

    fn money(&self, usd: f64) -> String {
        match self.day.frame.language {
            Language::En => format!("${usd:.2}"),
            Language::De => format!("{} $", format!("{usd:.2}").replace('.', ",")),
        }
    }

    fn millions(&self, n: u64) -> String {
        let (figure, word) = match n {
            0..1_000 => return n.to_string(),
            1_000..1_000_000 => (format!("{:.0}", n as f64 / 1e3), self.pick("thousand", "Tsd.")),
            _ => (format!("{:.1}", n as f64 / 1e6), self.pick("million", "Mio.")),
        };
        format!("{} {word}", if self.day.frame.language == Language::De { figure.replace('.', ",") } else { figure })
    }

    /// What something without a task was: a settled message has no title any
    /// more, and its kind is what is left of it.
    fn kind(&self, kind: &str) -> &'a str {
        match kind {
            om::KIND_APPROVAL => self.pick("An approval", "Eine Freigabe"),
            om::KIND_DEADLINE => self.pick("A reporting deadline", "Eine Meldefrist"),
            om::KIND_DATE => self.pick("A date that came near", "Ein Termin, der näher kam"),
            om::KIND_SERVER => self.pick("A server that did not answer", "Ein Server, der nicht antwortete"),
            om::KIND_SKILL_PROPOSAL => self.pick("A proposed skill change", "Ein Vorschlag für einen Skill"),
            om::KIND_BACKUP => self.pick("A backup", "Ein Backup"),
            om::KIND_INTAKE => self.pick("New intake", "Ein neuer Eingang"),
            om::KIND_BRIDGE => self.pick("A channel's bridge that did not work", "Die Brücke eines Kanals, die nicht arbeitete"),
            om::KIND_BUDGET => self.pick("A budget that was nearly or fully used", "Ein Budget, das fast oder ganz verbraucht war"),
            "harness_unhealthy" => self.pick("An agent program that did not work", "Ein Agentenprogramm, das nicht lief"),
            "sandbox_not_ready" | "sandbox_image_stale" => self.pick("A sandbox that was not ready", "Eine Sandbox, die nicht bereit war"),
            "credential_expiring" => self.pick("A credential about to expire", "Ein Zugang, der bald abläuft"),
            "liveness_lost" => self.pick("An agent that went silent", "Ein Agent, der verstummte"),
            _ => self.pick("Something that waited for you", "Etwas, das auf dich wartete"),
        }
    }

    fn unread(&self) -> Block {
        Block::Line(self.pick("This could not be read just now. Look in Factory.", "Das ließ sich gerade nicht lesen. Schau in Factory nach.").into())
    }

    // ------------------------------------------------------------- links

    fn link(&self, href: &str) -> Option<String> {
        let base = self.day.frame.link_base.as_deref()?.trim_end_matches('/');
        (!href.is_empty()).then(|| format!("{base}/{href}"))
    }

    fn page(&self, scope: Option<&str>, page: &str) -> Option<String> {
        self.link(&format!("#{}/{page}", scope.map_or_else(|| "all".into(), encode_segment)))
    }

    /// How many entries of a section that has `all` of them at most.
    fn most(&self, all: usize) -> usize {
        (all / self.part).max(1)
    }

    fn more(&self, left: usize, link: Option<String>) -> Option<Block> {
        let said = match self.day.frame.language {
            Language::En => format!("and {left} more"),
            Language::De => format!("und {left} weitere"),
        };
        (left > 0).then(|| Block::More(said, link))
    }

    /// The same where what is left is scopes, and not more of one of them.
    fn more_scopes(&self, left: usize, link: Option<String>) -> Option<Block> {
        let said = self.count(left, ("more scope", "more scopes"), ("weiterer Scope", "weitere Scopes"));
        (left > 0).then(|| Block::More(format!("{} {said}", self.pick("and", "und")), link))
    }

    // ------------------------------------------------- what may be said

    fn is_reduced(&self, scope: Option<&str>) -> bool {
        scope.is_some_and(|s| self.day.frame.reduced.contains(s))
    }

    /// `all` in the ones that may be told of, and for every scope that may
    /// only be counted how many there are.
    fn split<T>(&self, all: Vec<T>, scope: impl Fn(&T) -> Option<&str>) -> (Vec<T>, BTreeMap<String, usize>) {
        let mut hidden: BTreeMap<String, usize> = BTreeMap::new();
        let mut open = Vec::new();
        for one in all {
            match scope(&one).filter(|s| self.is_reduced(Some(s))) {
                Some(s) => *hidden.entry(s.to_string()).or_default() += 1,
                None => open.push(one),
            }
        }
        (open, hidden)
    }

    /// The scope something of `scope` is told or counted under: when it also
    /// holds words of others, the first of them that may only be counted.
    fn told_of<'s>(&self, scope: Option<&'s str>, also_of: &'s [String]) -> Option<&'s str> {
        scope.into_iter().chain(also_of.iter().map(String::as_str)).find(|s| self.is_reduced(Some(s))).or(scope)
    }

    fn told_of_item<'s>(&self, item: &'s om::OwnerItem) -> Option<&'s str> {
        self.told_of(item.scope.as_deref(), &item.also_of)
    }

    fn hidden(&self, counts: &BTreeMap<String, usize>, page: &str, en: (&'a str, &'a str), de: (&'a str, &'a str)) -> Vec<Block> {
        let entry = |(scope, n): (&String, &usize)| {
            let title = format!("{scope}: {}", self.count(*n, en, de));
            Block::Entry(Entry { title, link: self.page(Some(scope), page), lines: Vec::new() })
        };
        let most = self.most(HIDDEN);
        counts.iter().take(most).map(entry).chain(self.more_scopes(counts.len().saturating_sub(most), self.page(None, page))).collect()
    }

    /// Whether the words of `task`'s runs may be in it. One that is not there
    /// any more cannot say which scope it was in.
    fn may_tell(&self, task: Option<&Task>) -> bool {
        task.is_some() || self.day.frame.reduced.is_empty()
    }

    fn named(&self, title: &str, scope: Option<&str>) -> String {
        format!("{}{}", short(title, TITLE), scope.map(|s| format!(" ({s})")).unwrap_or_default())
    }

    // ------------------------------------------------------------- the lead

    fn since(&self) -> String {
        let (since, now) = (self.day.since.with_timezone(&self.day.frame.tz), self.day.now.with_timezone(&self.day.frame.tz));
        let time = since.format("%H:%M");
        let days = (now.date_naive() - since.date_naive()).num_days();
        match (self.day.frame.language, days) {
            (Language::En, 0) => format!("Since {time} today"),
            (Language::En, 1) => format!("Since yesterday {time}"),
            (Language::En, _) => format!("Since {} {}, {time}", self.weekday(self.day.since), self.date(self.day.since)),
            (Language::De, 0) => format!("Seit heute {time} Uhr"),
            (Language::De, 1) => format!("Seit gestern {time} Uhr"),
            (Language::De, _) => format!("Seit {} {}, {time} Uhr", self.weekday(self.day.since), self.date(self.day.since)),
        }
    }

    /// The day in one sentence.
    fn lead(&self, needs: Option<usize>, failures: Option<&[Failure<'_>]>) -> String {
        let mut parts = Vec::new();
        match needs {
            Some(0) => parts.push(self.pick("nothing needs you", "nichts braucht dich").to_string()),
            Some(n) => parts.push(self.count(n, ("thing needs you", "things need you"), ("Sache braucht dich", "Dinge brauchen dich"))),
            None => {}
        }
        if let Some((tasks, routine)) = self.done_counts() {
            if tasks > 0 {
                parts.push(self.count(tasks, ("task was finished", "tasks were finished"), ("Aufgabe wurde fertig", "Aufgaben wurden fertig")));
            } else if routine > 0 {
                parts.push(self.count(routine, ("scheduled run went through", "scheduled runs went through"), ("geplanter Lauf ging durch", "geplante Läufe gingen durch")));
            } else {
                parts.push(self.pick("nothing was finished", "nichts wurde fertig").to_string());
            }
        }
        if let Some(failures) = failures {
            let fixed = failures.iter().filter(|f| f.fixed.is_some()).count();
            let mut said = match failures.len() {
                0 => self.pick("nothing failed", "nichts schlug fehl").to_string(),
                n => self.count(n, ("task failed", "tasks failed"), ("Aufgabe schlug fehl", "Aufgaben schlugen fehl")),
            };
            match (fixed, failures.len()) {
                (0, _) => {}
                (fixed, all) if fixed == all => said.push_str(self.pick(" and is working again", " und läuft wieder")),
                (fixed, _) => said.push_str(&match self.day.frame.language {
                    Language::En => format!(", {fixed} of them fixed since"),
                    Language::De => format!(", {fixed} davon inzwischen behoben"),
                }),
            }
            parts.push(said);
        }
        let Some(last) = parts.pop() else {
            return format!("{}: {}", self.since(), self.pick("the records could not be read.", "Die Aufzeichnungen ließen sich nicht lesen."));
        };
        let and = self.pick("and", "und");
        let said = if parts.is_empty() { last } else { format!("{} {and} {last}", parts.join(", ")) };
        format!("{}: {said}.", self.since())
    }

    fn before(&self) -> Option<String> {
        let (day, failed) = match self.day.before {
            Before::Fine => return None,
            Before::Failed(day) => (day, true),
            Before::Unconfirmed(day) => (day, false),
        };
        let day = self.date_of(day);
        Some(match (self.day.frame.language, failed) {
            (Language::En, true) => format!("The last report, of {day}, did not arrive. What it would have said is in this one."),
            (Language::En, false) => format!("Nobody knows whether the last report, of {day}, arrived: it was sent, and not confirmed."),
            (Language::De, true) => format!("Der letzte Bericht, vom {day}, ist nicht angekommen. Was darin gestanden hätte, steht in diesem."),
            (Language::De, false) => format!("Ob der letzte Bericht, vom {day}, angekommen ist, weiß niemand: Er wurde gesendet und nicht bestätigt."),
        })
    }

    // ------------------------------------------------------- 1. needs you

    fn needs(&self) -> Section {
        let title = self.pick("What needs you", "Was dich braucht").to_string();
        let Some(needs) = &self.day.records.needs else { return Section { title, blocks: vec![self.unread()] } };
        if needs.is_empty() {
            let nothing = Block::Line(self.pick("Nothing.", "Nichts.").into());
            return Section { title, blocks: std::iter::once(nothing).chain(self.with_the_manager()).collect() };
        }
        let mut sorted: Vec<&OwnerMessage> = needs.iter().collect();
        sorted.sort_by(|a, b| (a.class, a.item.since, &a.id).cmp(&(b.class, b.item.since, &b.id)));
        let (open, hidden) = self.split(sorted, |m| self.told_of_item(&m.item));
        let left = open.len().saturating_sub(self.most(NEEDS));
        let entry = |m: &OwnerMessage| {
            let urgent = if m.class == Class::Urgent { self.pick("Urgent: ", "Dringend: ") } else { "" };
            let mut lines = vec![short(&m.item.text, NEED_TEXT)];
            lines.extend(m.item.recommendation.as_ref().map(|r| format!("{}: {}", self.pick("Recommended", "Empfohlen"), short(r, TEXT))));
            lines.retain(|l| !l.is_empty());
            let title = format!("{urgent}{}", self.named(&m.item.title, m.item.scope.as_deref()));
            Block::Entry(Entry { title, link: self.link(&m.item.href), lines })
        };
        let mut blocks: Vec<Block> = open.into_iter().take(self.most(NEEDS)).map(entry).collect();
        blocks.extend(self.more(left, self.link(&inbox_href(None))));
        blocks.extend(self.hidden(&hidden, "dash/inbox", ("thing is waiting", "things are waiting"), ("Sache wartet", "Dinge warten")));
        blocks.extend(self.with_the_manager());
        Section { title, blocks }
    }

    /// What is not the owner's yet and may become so.
    fn with_the_manager(&self) -> Option<Block> {
        let n = self.day.records.with_manager;
        let has = self.count(n, ("thing is with the manager", "things are with the manager"), ("Sache liegt beim Manager", "Dinge liegen beim Manager"));
        let then = self.pick("What is not settled there comes to you.", "Was dort nicht geklärt wird, kommt zu dir.");
        (n > 0).then(|| Block::Note(format!("{has}. {then}")))
    }

    // ------------------------------------------- 2. what was decided

    fn decided(&self) -> Section {
        let title = self.pick("What the manager decided for you", "Was der Manager für dich entschieden hat").to_string();
        // Without the tasks nobody can say which scope a decision is of.
        let (Some(entries), Some(_)) = (&self.day.records.decisions, &self.day.records.tasks) else {
            return Section { title, blocks: vec![self.unread()] };
        };
        let kinds = self.day.kinds;
        let said = |entry: &TaskEntry, key: &str| entry.data.as_ref().and_then(|d| Some(d.get(key)?.as_str()?.to_string()));
        struct Decided {
            what: String,
            scope: Option<String>,
            also_of: Vec<String>,
            task: Option<String>,
            how: Option<String>,
            why: Option<String>,
        }
        let mut all: Vec<(DateTime<Utc>, Decided)> = Vec::new();
        let mut counted: BTreeSet<String> = BTreeSet::new();
        for (id, entry) in entries.iter().filter(|(_, e)| e.kind == kinds.decided) {
            counted.extend(said(entry, "decision_task"));
            let task = self.tasks.get(id.as_str()).copied();
            let words = |key: &str| said(entry, key).filter(|_| self.may_tell(task));
            let how = words("answer").map(|a| format!("{}: {}", self.pick("Answer", "Antwort"), short(&a, TEXT)));
            let what = task.map_or_else(|| self.pick("A question", "Eine Frage").to_string(), |t| t.title.clone());
            let scope = task.map(|t| t.scope.clone());
            all.push((entry.at, Decided { what, scope, also_of: Vec::new(), task: Some(id.clone()), how, why: words("reason") }));
        }
        // What is on the decision task and not on the task that asked: what
        // the manager settled without an answer to give, one entry for each.
        // An escalation is the owner's, and is in the first section; what came
        // too late decided nothing.
        let is_late = |entry: &TaskEntry| entry.data.as_ref().is_some_and(|d| d.get("stale").and_then(|s| s.as_bool()) == Some(true));
        for (id, entry) in entries.iter().filter(|(_, e)| e.kind == kinds.decision && !is_late(e)) {
            let how = match said(entry, "decision").as_deref() {
                Some("settle") => self.pick("Dealt with.", "Erledigt."),
                Some("answer") if !counted.contains(id) => self.pick("Answered.", "Beantwortet."),
                _ => continue,
            };
            let items = entry.data.as_ref().and_then(|d| d.get("items")?.as_array().cloned()).unwrap_or_default();
            let field = |item: &serde_json::Value, key: &str| item.get(key).and_then(|v| v.as_str()).map(str::to_string);
            let known = |item: &serde_json::Value| field(item, "task_id").and_then(|t| self.tasks.get(t.as_str()).copied());
            let scope_of = |item: &serde_json::Value| field(item, "scope").or_else(|| known(item).map(|t| t.scope.clone()));
            let also_of = |item: &serde_json::Value| -> Vec<String> {
                let scopes = item.get("also_of").and_then(|v| v.as_array()).into_iter().flatten();
                scopes.filter_map(|s| s.as_str()).map(str::to_string).collect()
            };
            let task_of = |item: &serde_json::Value| field(item, "task_id").filter(|t| !t.is_empty());
            // A backup is of no scope and nobody's secret. What came from a
            // task that is gone is of one that nobody can name any more.
            let may_tell = |item: &serde_json::Value| match self.told_of(scope_of(item).as_deref(), &also_of(item)) {
                Some(scope) => !self.is_reduced(Some(scope)),
                None => task_of(item).is_none() || self.may_tell(None),
            };
            // One reason for all of them: with one among them that may not be
            // told of, it may speak of that.
            let may_say_why = items.iter().all(may_tell);
            for item in &items {
                let title = field(item, "id").and_then(|id| self.day.records.titles.get(&id)).filter(|_| may_tell(item));
                let what = known(item).map(|t| &t.title).or(title).cloned();
                let what = what.unwrap_or_else(|| self.kind(field(item, "kind").as_deref().unwrap_or_default()).to_string());
                let why = said(entry, "reason").filter(|_| may_say_why);
                all.push((entry.at, Decided { what, scope: scope_of(item), also_of: also_of(item), task: task_of(item), how: Some(how.into()), why }));
            }
        }
        if all.is_empty() {
            let nothing = Block::Line(self.pick("Nothing.", "Nichts.").into());
            return Section { title, blocks: std::iter::once(nothing).chain(self.gave_up()).collect() };
        }
        all.sort_by_key(|(at, _)| *at);
        let (open, hidden) = self.split(all, |(_, d)| self.told_of(d.scope.as_deref(), &d.also_of));
        let left = open.len().saturating_sub(self.most(DECIDED));
        let entry = |(_, d): (DateTime<Utc>, Decided)| {
            let why = d.why.filter(|w| !w.trim().is_empty()).map(|w| format!("{}: {}", self.pick("Why", "Warum"), short(&w, TEXT)));
            let link = match &d.task {
                Some(task) => self.link(&task_href(d.scope.as_deref(), task)),
                None => self.link(&inbox_href(d.scope.as_deref())),
            };
            Block::Entry(Entry { title: self.named(&d.what, d.scope.as_deref()), link, lines: d.how.into_iter().chain(why).collect() })
        };
        let mut blocks: Vec<Block> = open.into_iter().take(self.most(DECIDED)).map(entry).collect();
        blocks.extend(self.more(left, self.page(None, "proc/tasks")));
        blocks.extend(self.hidden(&hidden, "proc/tasks", ("decision", "decisions"), ("Entscheidung", "Entscheidungen")));
        blocks.extend(self.gave_up());
        Section { title, blocks }
    }

    /// The manager's own runs that failed. They are no work of the owner's,
    /// and what they were about is said where it belongs.
    fn gave_up(&self) -> Option<Block> {
        let failed = |run: &&Run| self.is_decision(run) && self.ended(run, RunStatus::Failed).is_some();
        let n = self.day.records.runs.iter().flatten().filter(failed).count();
        let said = self.count(n, ("run of the manager failed", "runs of the manager failed"), ("Lauf des Managers schlug fehl", "Läufe des Managers schlugen fehl"));
        let then = self.pick("What was left undecided came to you.", "Was dabei offen blieb, kam zu dir.");
        (n > 0).then(|| Block::Note(format!("{said}. {then}")))
    }

    // ------------------------------------------------- 3. what failed

    fn ended(&self, run: &Run, status: RunStatus) -> Option<DateTime<Utc>> {
        run.ended_at.filter(|at| run.status == status && *at > self.day.since && *at <= self.day.now)
    }

    /// An attempt of a benchmark fails or passes for the benchmark, and is
    /// read there.
    fn is_bench(&self, run: &Run) -> bool {
        self.tasks.get(run.task_id.as_str()).is_some_and(|t| t.bench_origin.is_some())
    }

    /// The manager deciding something: what came of it is the second section.
    fn is_decision(&self, run: &Run) -> bool {
        self.tasks.get(run.task_id.as_str()).is_some_and(|t| self.day.kinds.labels.iter().any(|label| t.labels.contains_key(*label)))
    }

    /// By task, the newest first. Fixed is what a later run of the same task
    /// did.
    fn failures(&self) -> Option<Vec<Failure<'a>>> {
        let (runs, _) = (self.day.records.runs.as_ref()?, self.day.records.tasks.as_ref()?);
        let mut by_task: BTreeMap<&str, (usize, &Run, DateTime<Utc>)> = BTreeMap::new();
        for run in runs {
            let Some(at) = self.ended(run, RunStatus::Failed).filter(|_| !self.is_bench(run) && !self.is_decision(run)) else { continue };
            let entry = by_task.entry(&run.task_id).or_insert((0, run, at));
            entry.0 += 1;
            if at >= entry.2 {
                (entry.1, entry.2) = (run, at);
            }
        }
        let mut failures: Vec<(DateTime<Utc>, Failure<'a>)> = by_task
            .into_values()
            .map(|(times, run, at)| {
                let later = |r: &&Run| r.task_id == run.task_id && self.ended(r, RunStatus::Done).is_some_and(|done| done > at);
                let fixed = runs.iter().filter(later).filter_map(|r| r.ended_at).max();
                let dealt_with = self.day.records.dealt_with.get(&run.id).copied();
                (at, Failure { run, task: self.tasks.get(run.task_id.as_str()).copied(), times, fixed, dealt_with })
            })
            .collect();
        // What is still broken first.
        failures.sort_by_key(|(at, f)| (f.fixed.is_some(), f.dealt_with.is_some(), std::cmp::Reverse(*at)));
        Some(failures.into_iter().map(|(_, f)| f).collect())
    }

    /// What is known of a failure nobody has fixed.
    fn not_fixed(&self, f: &Failure<'_>) -> String {
        let under_way = self.day.records.runs.iter().flatten().any(|r| r.task_id == f.run.task_id && r.started_at > f.run.started_at && !r.status.is_terminal());
        if under_way {
            return self.pick("Not fixed yet: it is being tried again right now.", "Noch nicht behoben: Gerade läuft ein neuer Versuch.").into();
        }
        let Some(task) = f.task else { return self.pick("Not fixed.", "Nicht behoben.").into() };
        if task.status.is_terminal() {
            return self.pick("No later run succeeded; the task is closed.", "Kein späterer Lauf gelang; die Aufgabe ist geschlossen.").into();
        }
        let next = task.next_run_at.filter(|at| !task.schedule_paused && *at > self.day.now);
        let stands = match f.dealt_with {
            Some(DealtWith::ByManager) => self.pick("The manager has dealt with it.", "Vom Manager erledigt."),
            Some(DealtWith::ByOwner) => self.pick("You have decided what is to be done.", "Du hast entschieden, was zu tun ist."),
            None if next.is_none() => self.pick("Not fixed, and no further run is planned.", "Nicht behoben, und kein weiterer Lauf ist geplant."),
            None => self.pick("Not fixed yet.", "Noch nicht behoben."),
        };
        let due = next.map(|at| format!(" {} {}.", self.pick("The next run is due", "Der nächste Lauf ist geplant für"), self.moment(at)));
        format!("{stands}{}", due.unwrap_or_default())
    }

    fn failed(&self, failures: Option<&[Failure<'_>]>) -> Section {
        let title = self.pick("What failed", "Was fehlgeschlagen ist").to_string();
        let Some(failures) = failures else { return Section { title, blocks: vec![self.unread()] } };
        if failures.is_empty() {
            return Section { title, blocks: vec![Block::Line(self.pick("Nothing.", "Nichts.").into())] };
        }
        let (open, hidden) = self.split(failures.iter().collect(), |f| f.task.map(|t| t.scope.as_str()));
        let left = open.len().saturating_sub(self.most(FAILED));
        let entry = |f: &Failure<'_>| {
            let at = self.moment(f.run.ended_at.unwrap_or(f.run.started_at));
            let when = match (f.times, self.day.frame.language) {
                (1, Language::En) => format!("Failed {at}"),
                (1, Language::De) => format!("Fehlgeschlagen {at}"),
                (n, Language::En) => format!("Failed {n} times, last {at}"),
                (n, Language::De) => format!("{n}-mal fehlgeschlagen, zuletzt {at}"),
            };
            let why = f.run.error.as_deref().filter(|_| self.may_tell(f.task)).map(|e| short(e, TEXT)).filter(|e| !e.is_empty());
            let now = match f.fixed {
                Some(at) => format!("{} {}.", self.pick("Fixed: a later run succeeded", "Behoben: Ein späterer Lauf gelang"), self.moment(at)),
                None => self.not_fixed(f),
            };
            let scope = f.task.map(|t| t.scope.as_str());
            let title = self.named(f.task.map_or(f.run.task_id.as_str(), |t| t.title.as_str()), scope);
            let lines = vec![why.map_or_else(|| format!("{when}."), |why| format!("{when}: {why}")), now];
            Block::Entry(Entry { title, link: self.link(&task_href(scope, &f.run.task_id)), lines })
        };
        let mut blocks: Vec<Block> = open.into_iter().take(self.most(FAILED)).map(entry).collect();
        blocks.extend(self.more(left, self.page(None, "proc/tasks")));
        blocks.extend(self.hidden(&hidden, "proc/tasks", ("task failed", "tasks failed"), ("Aufgabe schlug fehl", "Aufgaben schlugen fehl")));
        Section { title, blocks }
    }

    // ----------------------------------------------- 4. what was finished

    /// The runs that ended well, with what the owner gave up by asking for a
    /// benchmark or the manager by deciding left out: those have their own
    /// place.
    fn done(&self) -> Option<Vec<(DateTime<Utc>, &'a Run, Option<&'a Task>)>> {
        let (runs, _) = (self.day.records.runs.as_ref()?, self.day.records.tasks.as_ref()?);
        let mut done: Vec<_> = runs
            .iter()
            .filter_map(|run| Some((self.ended(run, RunStatus::Done)?, run, self.tasks.get(run.task_id.as_str()).copied())))
            .filter(|(_, run, _)| !self.is_bench(run) && !self.is_decision(run))
            .collect();
        done.sort_by_key(|(at, ..)| std::cmp::Reverse(*at));
        Some(done)
    }

    /// How many tasks were finished, and how many runs of a schedule went
    /// through.
    fn done_counts(&self) -> Option<(usize, usize)> {
        let (routine, once): (Vec<_>, Vec<_>) = self.done()?.into_iter().partition(|(_, _, t)| t.is_some_and(|t| t.schedule.is_some()));
        Some((once.iter().map(|(_, r, _)| r.task_id.as_str()).collect::<BTreeSet<_>>().len(), routine.len()))
    }

    fn finished(&self) -> Section {
        let title = self.pick("What was finished", "Was fertig wurde").to_string();
        let Some(done) = self.done() else { return Section { title, blocks: vec![self.unread()] } };
        let mut blocks = Vec::new();
        let mut pulls: Vec<Pull> = self.day.records.pulls.clone();
        let mut scopes: BTreeMap<&str, (Vec<(&Run, &str)>, usize)> = BTreeMap::new();
        for (_, run, task) in &done {
            let (scope, title) = task.map_or(("", run.task_id.as_str()), |t| (t.scope.as_str(), t.title.as_str()));
            let said = run.result.as_deref().filter(|_| self.may_tell(*task)).unwrap_or_default();
            pulls.extend(pull_requests(said).into_iter().map(|url| Pull { scope: scope.into(), title: title.into(), url }));
            let (once, routine) = scopes.entry(scope).or_default();
            if task.is_some_and(|t| t.schedule.is_some()) {
                *routine += 1;
            } else if !once.iter().any(|(r, _)| r.task_id == run.task_id) {
                once.push((run, title));
            }
        }
        if scopes.is_empty() {
            blocks.push(Block::Line(self.pick("Nothing.", "Nichts.").into()));
        }
        let left = scopes.len().saturating_sub(self.most(SCOPES));
        // The scopes where the most was done first, and last the ones that
        // are one line: where only a schedule ran, or that may only be
        // counted.
        let is_line = |scope: &str, once: usize| once == 0 || self.is_reduced(Some(scope));
        let mut order: Vec<_> = scopes.into_iter().collect();
        order.sort_by_key(|(name, (once, routine))| (is_line(name, once.len()), std::cmp::Reverse(once.len()), std::cmp::Reverse(*routine), *name));
        let mut others = order.iter().any(|(name, (once, _))| !is_line(name, once.len()));
        for (scope, (once, routine)) in order.into_iter().take(self.most(SCOPES)) {
            let name = if scope.is_empty() { self.pick("Without a scope", "Ohne Scope") } else { scope };
            let routine = (routine > 0).then(|| self.count(routine, ("scheduled run", "scheduled runs"), ("geplanter Lauf", "geplante Läufe")));
            if is_line(scope, once.len()) {
                if std::mem::take(&mut others) {
                    blocks.push(Block::Head(self.pick("Other scopes", "Andere Scopes").into()));
                }
                let tasks = (!once.is_empty()).then(|| self.count(once.len(), ("task", "tasks"), ("Aufgabe", "Aufgaben")));
                let said = tasks.into_iter().chain(routine).collect::<Vec<_>>().join(", ");
                blocks.push(Block::Entry(Entry { title: format!("{name}: {said}"), link: self.page(Some(scope), "proc/tasks"), lines: Vec::new() }));
                continue;
            }
            blocks.push(Block::Head(format!("{name}: {}", self.count(once.len(), ("task", "tasks"), ("Aufgabe", "Aufgaben")))));
            for (run, title) in once.iter().take(self.most(FINISHED_PER_SCOPE)) {
                blocks.push(Block::Entry(Entry { title: short(title, TITLE), link: self.link(&task_href(Some(scope), &run.task_id)), lines: Vec::new() }));
            }
            blocks.extend(self.more(once.len().saturating_sub(self.most(FINISHED_PER_SCOPE)), self.page(Some(scope), "proc/tasks")));
            blocks.extend(routine.map(|r| Block::Line(format!("{} {r}.", self.pick("Also", "Dazu")))));
        }
        blocks.extend(self.more_scopes(left, self.page(None, "proc/tasks")));
        blocks.extend(self.pulls(pulls));
        Section { title, blocks }
    }

    /// Factory reads in a result that there is a pull request, and hears
    /// nothing of it after that.
    fn pulls(&self, pulls: Vec<Pull>) -> Vec<Block> {
        let mut once = BTreeSet::new();
        let pulls: Vec<Pull> = pulls.into_iter().filter(|p| once.insert(p.url.clone())).collect();
        if pulls.is_empty() {
            return Vec::new();
        }
        let (open, hidden) = self.split(pulls, |p| Some(p.scope.as_str()));
        let left = open.len().saturating_sub(self.most(PULLS));
        let mut blocks = vec![Block::Head(
            self.pick(
                "Pull requests these runs named. Factory does not know which are merged already:",
                "Pull Requests, die diese Läufe nennen. Welche davon schon gemergt sind, weiß Factory nicht:",
            )
            .into(),
        )];
        blocks.extend(open.into_iter().take(self.most(PULLS)).map(|p| {
            let title = format!("{}: {}", pull_name(&p.url), short(&p.title, TITLE));
            Block::Entry(Entry { title, link: Some(p.url), lines: Vec::new() })
        }));
        blocks.extend(self.more(left, None));
        blocks.extend(self.hidden(&hidden, "proc/tasks", ("pull request", "pull requests"), ("Pull Request", "Pull Requests")));
        blocks
    }

    // ---------------------------------------- 5. what moved, and what is due

    fn control_state(&self, kind: StatusKind) -> &'a str {
        match kind {
            StatusKind::Satisfied => self.pick("met", "erfüllt"),
            StatusKind::Attested => self.pick("signed off", "bestätigt"),
            StatusKind::Stale => self.pick("out of date", "veraltet"),
            StatusKind::Open => self.pick("open", "offen"),
            StatusKind::NotApplicable => self.pick("does not apply", "trifft nicht zu"),
        }
    }

    fn goal_state(&self, band: Option<Band>) -> &'a str {
        match band {
            Some(Band::Green) => self.pick("green", "grün"),
            Some(Band::Yellow) => self.pick("yellow", "gelb"),
            Some(Band::Red) => self.pick("red", "rot"),
            None => self.pick("no figure", "ohne Wert"),
        }
    }

    fn moved(&self) -> Section {
        let title = self.pick("Policies, goals and deadlines", "Policies, Ziele und Termine").to_string();
        let mut blocks = Vec::new();
        let (policies, goals) = (&self.day.records.policies, &self.day.records.goals);
        let mut changes: Vec<(Option<String>, Entry)> = Vec::new();
        if let (Some(report), Some(before)) = (policies, self.day.seen.and_then(|s| s.controls.as_ref())) {
            for row in &report.rows {
                for s in &row.statuses {
                    let now = s.status.kind();
                    let Some(was) = before.get(&control_key(&row.scope, &s.control)).filter(|was| **was != now) else { continue };
                    let title = format!("{} {}: {}", s.control.framework.to_uppercase(), s.control.id, s.title);
                    let lines = vec![format!("{} → {}", self.control_state(*was), self.control_state(now))];
                    changes.push((Some(row.scope.clone()), Entry { title: self.named(&title, Some(&row.scope)), link: self.page(Some(&row.scope), "dir/policy"), lines }));
                }
            }
        }
        if let (Some(cycle), Some(before)) = (goals, self.day.seen.and_then(|s| s.goals.as_ref())) {
            for o in &cycle.objectives {
                for r in &o.key_results {
                    let Some(was) = before.get(&goal_key(&cycle.cycle_id, &r.kr)).filter(|was| **was != r.band) else { continue };
                    let title = format!("{}: {}", self.pick("Goal", "Ziel"), r.title);
                    let lines = vec![format!("{} → {}", self.goal_state(*was), self.goal_state(r.band))];
                    changes.push((o.scope.clone(), Entry { title: self.named(&title, o.scope.as_deref()), link: self.page(o.scope.as_deref(), "dir/goals"), lines }));
                }
            }
        }
        let (open, hidden) = self.split(changes, |(scope, _)| scope.as_deref());
        let left = open.len().saturating_sub(self.most(CHANGES));
        if policies.is_none() {
            blocks.push(Block::Line(self.pick("The policies could not be read just now.", "Die Policies ließen sich gerade nicht lesen.").into()));
        } else if self.day.seen.is_none() {
            blocks.push(Block::Line(self.pick("There is no earlier report to compare the policies and goals with.", "Es gibt keinen früheren Bericht, mit dem sich Policies und Ziele vergleichen ließen.").into()));
        } else if open.is_empty() && hidden.is_empty() {
            blocks.push(Block::Line(self.pick("No policy and no goal changed its state.", "Keine Policy und kein Ziel hat den Stand gewechselt.").into()));
        }
        blocks.extend(open.into_iter().take(self.most(CHANGES)).map(|(_, e)| Block::Entry(e)));
        blocks.extend(self.more(left, self.page(None, "dir/policy")));
        blocks.extend(self.hidden(&hidden, "dir/policy", ("change", "changes"), ("Änderung", "Änderungen")));
        blocks.extend(self.dates());
        Section { title, blocks }
    }

    /// The deadlines that are near, the nearest first: those to tell of, and
    /// those to count. `None` when they could not be read.
    fn due(&self) -> Option<(Vec<(DateTime<Utc>, &'a ImportantDateEntry)>, BTreeMap<String, usize>)> {
        let until = self.day.now + Duration::days(AHEAD_DAYS);
        let near = |d: &'a ImportantDateEntry| Some((d.observation.expires_at.filter(|at| *at <= until)?, d));
        let mut due: Vec<_> = self.day.records.dates.as_ref()?.iter().filter(|d| !d.resolved).filter_map(near).collect();
        due.sort_by(|a, b| (a.0, &a.1.observation.id).cmp(&(b.0, &b.1.observation.id)));
        // A date of no scope is of those it is for.
        Some(self.split(due, |(_, d)| {
            let o = &d.observation;
            o.scope.as_deref().or_else(|| o.affects.iter().filter_map(|a| a.scope.as_deref()).find(|s| self.is_reduced(Some(s))))
        }))
    }

    fn dates(&self) -> Vec<Block> {
        let Some((open, hidden)) = self.due() else {
            return vec![Block::Line(self.pick("The deadlines could not be read just now.", "Die Termine ließen sich gerade nicht lesen.").into())];
        };
        if open.is_empty() && hidden.is_empty() {
            return vec![Block::Line(self.pick("No deadline in the next 14 days.", "Kein Termin in den nächsten 14 Tagen.").into())];
        }
        let left = open.len().saturating_sub(self.most(DATES));
        let mut blocks = vec![Block::Head(self.pick("Deadlines in the next 14 days", "Termine in den nächsten 14 Tagen").into())];
        blocks.extend(open.into_iter().take(self.most(DATES)).map(|(at, d)| {
            let o = &d.observation;
            // What is reported to the authorities is not named in a mail.
            let name = if o.source == DateSource::CraDeadline { self.pick("A CRA report", "Eine CRA-Meldung") } else { o.name.as_str() };
            let when = format!("{} {}", self.weekday(at), self.date(at));
            let title = if at <= self.day.now {
                format!("{} {when}: {}", self.pick("Overdue since", "Überfällig seit"), self.named(name, o.scope.as_deref()))
            } else {
                format!("{when}: {}", self.named(name, o.scope.as_deref()))
            };
            Block::Entry(Entry { title, link: self.link(&d.href), lines: Vec::new() })
        }));
        blocks.extend(self.more(left, self.page(None, "infra/dates")));
        blocks.extend(self.hidden(&hidden, "infra/dates", ("deadline", "deadlines"), ("Termin", "Termine")));
        blocks
    }

    // ------------------------------------------------- 6. cost and usage

    /// What `spend` comes to without the scopes that are only counted: a
    /// total with them in it would be their figure, taken apart once.
    fn total(&self, spend: &CostReport) -> Spent {
        let mut total = Spent::default();
        for row in spend.rows.iter().filter(|r| !self.is_reduced(Some(&r.key))) {
            total.usd += row.cost_usd;
            total.runs += row.runs as usize;
            total.unknown += (row.runs_unknown + row.runs_cost_unknown) as usize;
            total.tokens += row.tokens.input + row.tokens.output + row.tokens.cache_read + row.tokens.cache_write;
        }
        total
    }

    fn cost(&self) -> Section {
        let title = self.pick("Cost and usage", "Kosten und Nutzung").to_string();
        let mut blocks = Vec::new();
        match &self.day.records.spend {
            None => blocks.push(self.unread()),
            Some(spend) => {
                let total = self.total(spend);
                let (open, mut hidden) = self.split(spend.rows.iter().filter(|r| r.runs > 0).collect(), |r| Some(r.key.as_str()));
                // How many runs, where the others count what has a row.
                for (scope, n) in &mut hidden {
                    *n = spend.rows.iter().filter(|r| r.key == *scope).map(|r| r.runs as usize).sum();
                }
                if total.runs == 0 && !hidden.is_empty() {
                    // Each of them says its own number below.
                } else if total.runs == 0 {
                    blocks.push(Block::Line(format!("{}: {}", self.since(), self.pick("no run, no cost.", "kein Lauf, keine Kosten."))));
                } else if total.unknown == total.runs {
                    let runs = self.count(total.runs, ("run", "runs"), ("Lauf", "Läufe"));
                    blocks.push(Block::Line(format!("{}: {runs}. {}", self.since(), self.pick("What that cost is not known.", "Was das gekostet hat, ist nicht bekannt."))));
                } else {
                    let runs = self.count(total.runs, ("run", "runs"), ("Lauf", "Läufen"));
                    let (money, tokens) = (self.money(total.usd), self.millions(total.tokens));
                    blocks.push(Block::Line(format!("{}: {money} in {runs}, {tokens} {}.", self.since(), self.pick("tokens", "Tokens"))));
                }
                if total.unknown > 0 && total.unknown < total.runs {
                    let runs = self.count(total.unknown, ("run", "runs"), ("Lauf", "Läufen"));
                    blocks.push(Block::Line(match self.day.frame.language {
                        Language::En => format!("The cost of {runs} is not known and not in it."),
                        Language::De => format!("Die Kosten von {runs} sind nicht bekannt und nicht enthalten."),
                    }));
                }
                let mut paid: Vec<_> = open.into_iter().filter(|r| r.cost_usd >= 0.005).collect();
                paid.sort_by(|a, b| b.cost_usd.total_cmp(&a.cost_usd).then_with(|| a.key.cmp(&b.key)));
                let left = paid.len().saturating_sub(self.most(COSTS));
                blocks.extend(paid.into_iter().take(self.most(COSTS)).map(|r| {
                    let runs = self.count(r.runs as usize, ("run", "runs"), ("Lauf", "Läufe"));
                    let title = format!("{}: {}, {runs}", clean(r.label.as_deref().unwrap_or(&r.key)), self.money(r.cost_usd));
                    Block::Entry(Entry { title, link: self.page(Some(&r.key), "dir/budget"), lines: Vec::new() })
                }));
                blocks.extend(self.more_scopes(left, self.page(None, "dir/budget")));
                blocks.extend(self.hidden(&hidden, "dir/budget", ("run", "runs"), ("Lauf", "Läufe")));
            }
        }
        if let Some(report) = &self.day.records.budgets {
            blocks.push(Block::Line(format!("{}: {}.", self.pick("This month so far", "Diesen Monat bisher"), self.money(self.total(&report.spend).usd))));
            let counted: Vec<&str> = report.budgets.iter().filter(|b| self.is_reduced(Some(&b.scope))).map(|b| b.path.as_str()).collect();
            let is_over = |b: &budget::ScopeBudget| b.assessment.state == budget::State::Over;
            let mut limits: Vec<_> = report.budgets.iter().filter(|b| !self.is_reduced(Some(&b.scope))).filter_map(|b| Some((b, b.monthly_usd?))).collect();
            limits.sort_by_key(|(b, _)| !is_over(b));
            let left = limits.len().saturating_sub(self.most(LIMITS));
            for (b, limit) in limits.into_iter().take(self.most(LIMITS)) {
                let over = is_over(b);
                let title = if counted.iter().any(|path| is_below(path, &b.path)) {
                    let state = if over { self.pick("over its monthly limit", "über dem Monatslimit") } else { self.pick("within its monthly limit", "im Monatslimit") };
                    format!("{}: {state}", b.scope)
                } else {
                    let over = if over { self.pick(", over the limit", ", über dem Limit") } else { "" };
                    let part = if limit > 0.0 { format!(" ({:.0}{})", b.spent.cost_usd / limit * 100.0, self.pick("%", " %")) } else { String::new() };
                    let least = if b.assessment.lower_bound { self.pick("at least ", "mindestens ") } else { "" };
                    format!("{}: {least}{} {} {}{part}{over}", b.scope, self.money(b.spent.cost_usd), self.pick("of", "von"), self.money(limit))
                };
                let held = b.hold.as_ref().is_some_and(|hold| hold.released.is_none());
                let held = if held { self.pick("; no new run starts", "; es startet kein neuer Lauf") } else { "" };
                let title = format!("{title}{held}");
                blocks.push(Block::Entry(Entry { title, link: self.page(Some(&b.scope), "dir/budget"), lines: Vec::new() }));
            }
            blocks.extend(self.more(left, self.page(None, "dir/budget")));
        }
        Section { title, blocks }
    }

    // ------------------------------------------------- what waited for this

    /// Whether a section above tells of `message` already: a run that failed,
    /// or a date that is near.
    fn is_told(&self, message: &OwnerMessage, failures: &[Failure<'_>]) -> bool {
        let (item, runs) = (&message.item, self.day.records.runs.iter().flatten());
        match item.source.as_str() {
            om::SOURCE_OPERATIONS => {
                let failed = runs.filter(|r| r.status == RunStatus::Failed).find(|r| item.run_id.as_ref() == Some(&r.id));
                let told = failures.iter().filter(|f| !self.is_reduced(f.task.map(|t| t.scope.as_str()))).take(self.most(FAILED));
                failed.is_some_and(|run| told.into_iter().any(|f| f.run.task_id == run.task_id))
            }
            om::SOURCE_DATES => {
                let told = self.due().into_iter().flat_map(|(open, _)| open).take(self.most(DATES));
                let is_of = |id: &str| item.key.strip_prefix("date:").and_then(|k| k.strip_prefix(id)).is_some_and(|k| k.starts_with(':'));
                told.into_iter().any(|(_, d)| is_of(&d.observation.id))
            }
            _ => false,
        }
    }

    fn noted(&self, failures: &[Failure<'_>]) -> Option<Section> {
        // What the manager left to the owner is in the first section.
        let noted = self.day.records.noted.iter().filter(|m| !report::needs_the_owner(m) && !self.is_told(m, failures)).collect();
        let (open, hidden) = self.split(noted, |m| self.told_of_item(&m.item));
        let mut blocks: Vec<Block> = open
            .into_iter()
            .map(|m| {
                // Nothing else has the words of `factory notify owner`.
                let lines = if m.item.source == SOURCE_NOTIFY { lines(&m.item.text) } else { vec![short(&m.item.text, TEXT)] };
                let title = self.named(&m.item.title, m.item.scope.as_deref());
                Block::Entry(Entry { title, link: self.link(&m.item.href), lines: lines.into_iter().filter(|l| !l.is_empty()).collect() })
            })
            .collect();
        blocks.extend(self.hidden(&hidden, "dash/inbox", ("entry", "entries"), ("Eintrag", "Einträge")));
        let later = self.day.records.noted_later;
        blocks.extend((later > 0).then(|| {
            Block::Line(match self.day.frame.language {
                Language::En => format!("{later} more will be in the next report."),
                Language::De => format!("{later} weitere stehen im nächsten Bericht."),
            })
        }));
        (!blocks.is_empty()).then(|| Section { title: self.pick("For the record", "Zur Kenntnis").into(), blocks })
    }
}

/// The addresses of pull and merge requests in what a run said, each once.
pub fn pull_requests(text: &str) -> Vec<String> {
    let mut found: Vec<String> = Vec::new();
    for (at, _) in text.match_indices("https://") {
        let rest = &text[at + "https://".len()..];
        let plain = |c: char| c.is_ascii_alphanumeric() || "._-/:".contains(c);
        let path = &rest[..rest.find(|c| !plain(c)).unwrap_or(rest.len())];
        let parts: Vec<&str> = path.split('/').collect();
        let Some(kind) = parts.iter().position(|p| matches!(*p, "pull" | "pulls" | "merge_requests")).filter(|n| *n >= 3) else { continue };
        let number: String = parts.get(kind + 1).map(|n| n.chars().take_while(char::is_ascii_digit).collect()).unwrap_or_default();
        if number.is_empty() || parts[..kind].iter().any(|p| p.is_empty()) {
            continue;
        }
        let url = format!("https://{}/{number}", parts[..=kind].join("/"));
        if !found.contains(&url) {
            found.push(url);
        }
    }
    found
}

/// `owner/repository#12`, from its address.
fn pull_name(url: &str) -> String {
    let parts: Vec<&str> = url.trim_start_matches("https://").split('/').collect();
    match parts.as_slice() {
        [_, owner, repository, .., number] => format!("{owner}/{repository}#{number}"),
        _ => url.to_string(),
    }
}

#[cfg(test)]
mod tests;
