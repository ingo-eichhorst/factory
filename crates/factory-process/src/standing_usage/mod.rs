//! What standing agents used (#467), booked beside the runs.
//!
//! A standing agent has no run that brackets its work, so its usage is
//! followed by harness conversation: an observer's figures are cumulative per
//! conversation, a [`Mark`] remembers what has been counted of one, and a
//! reading books what it grew by. The rows are one per agent, provider account and hour.
//!
//! Nothing is counted twice, whoever reads it:
//!
//! * A conversation has one mark, however many agents and sessions show it.
//! * What a run read of a conversation is the run's. Nothing of it is booked
//!   while that run is open, and the mark moves past it once it has ended.
//! * What a conversation had used before booking began is never booked.
//!
//! And nothing is left out in silence. What the newest reading could not say
//! is an open gap ([`StandingUsage::unknown`], [`StandingUsage::open`]): the
//! figures are cumulative, so the next answer closes it. What no later
//! reading can bring back is [`StandingUsage::lost`], and the row is a lower
//! bound from then on.
pub mod store;

use crate::usage::{HarnessUsage, RunReading, TokenCounts, UsageCost};
use chrono::{DateTime, DurationRound, TimeDelta, Utc};
use factory_kernel::{CostRow, StandingAgentUsage};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// Which figures something is missing from.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Gaps {
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub tokens: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub cost: bool,
}

impl Gaps {
    const BOTH: Self = Self { tokens: true, cost: true };

    fn is_none(&self) -> bool {
        *self == Self::default()
    }

    fn join(&mut self, other: Self) {
        self.tokens |= other.tokens;
        self.cost |= other.cost;
    }
}

/// What one standing agent used in one hour (UTC), on one provider account.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StandingUsage {
    /// The instance's own id: `scope/name`, `scope/name#2`.
    pub agent: String,
    pub scope: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_account: Option<String>,
    pub hour: DateTime<Utc>,
    /// The newest reading in it.
    pub at: DateTime<Utc>,
    /// Who was asked.
    pub source: String,
    /// What was booked in this hour. A count nobody could say is `None`.
    #[serde(default)]
    pub tokens: TokenCounts,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_usd: Option<f64>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub pricing_sources: BTreeSet<String>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub models: BTreeSet<String>,
    /// Why the newest reading had no answer, when it had none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unknown: Option<String>,
    /// What the newest reading left out. A later one may still bring it.
    #[serde(default, skip_serializing_if = "Gaps::is_none")]
    pub open: Gaps,
    /// What was used and will never be counted.
    #[serde(default, skip_serializing_if = "Gaps::is_none")]
    pub lost: Gaps,
    /// Why, in fixed words.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub notes: BTreeSet<String>,
    /// The processes the newest answer listed in place of a conversation,
    /// with figures that are in no count yet.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub unnamed: BTreeSet<String>,
    /// The conversations an open run already had beside them. They have no
    /// mark to be known by, and none of them is what a process turns out to be.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub beside: BTreeSet<String>,
}

impl StandingUsage {
    fn empty(reading: &StandingAgentUsage, provider_account: Option<&str>) -> Self {
        Self {
            agent: reading.subject.clone(),
            scope: reading.scope.clone(),
            name: reading.agent.clone(),
            provider_account: provider_account.map(String::from),
            hour: hour_of(reading.at),
            at: reading.at,
            source: reading.usage.source.clone(),
            tokens: TokenCounts::default(),
            cost_usd: None,
            pricing_sources: BTreeSet::new(),
            models: BTreeSet::new(),
            unknown: None,
            open: Gaps::default(),
            lost: Gaps::default(),
            notes: BTreeSet::new(),
            unnamed: BTreeSet::new(),
            beside: BTreeSet::new(),
        }
    }

    /// Something was used that is not in here, and will not be.
    fn lose(&mut self, what: Gaps, note: &str) {
        if !what.is_none() {
            self.lost.join(what);
            self.notes.insert(note.into());
        }
    }
}

/// The hour a reading falls in.
pub fn hour_of(at: DateTime<Utc>) -> DateTime<Utc> {
    at.duration_trunc(TimeDelta::hours(1)).unwrap_or(at)
}

/// How much has been counted of one counter: a conversation's own, or one of
/// its subagents'.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
struct Counter {
    #[serde(default)]
    tokens: TokenCounts,
    #[serde(default)]
    cost: Option<f64>,
    /// Followed from its beginning, so a figure that is known for the first
    /// time is all still to be counted.
    #[serde(default)]
    whole: bool,
    /// The last reading found it where the one before had.
    #[serde(default)]
    still: bool,
    /// What the last reading could not say of it.
    #[serde(default, skip_serializing_if = "Gaps::is_none")]
    behind: Gaps,
    /// No longer listed.
    #[serde(default)]
    gone: bool,
}

/// What has been counted of one harness conversation so far.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Mark {
    pub conversation: String,
    /// The standing agent last seen in it.
    pub agent: String,
    /// When the session it was seen in was started.
    session: DateTime<Utc>,
    /// The reading it has been counted up to.
    pub at: DateTime<Utc>,
    /// Still in that session, as far as anybody knows.
    pub in_session: bool,
    /// What its last reading left out.
    #[serde(default)]
    behind: Gaps,
    counters: BTreeMap<String, Counter>,
}

/// What the ledger already holds that bears on one reading.
#[derive(Debug, Clone, Default)]
pub struct Ledger {
    /// When booking began on this instance.
    pub origin: DateTime<Utc>,
    /// The marks of the conversations in the reading, and of every one the
    /// agent was last seen in.
    pub marks: BTreeMap<String, Mark>,
    /// The row this reading belongs in, if it has been started.
    pub row: Option<StandingUsage>,
    /// The agent's newest row.
    pub newest: Option<StandingUsage>,
}

/// A conversation's figure is as old as the event it was read from, and
/// clocks differ: this much older than the session it is in is not older.
const BEGAN_SLACK_SECONDS: f64 = 60.0;

const PAST: &str = "a conversation had already been used when it was first seen; only what came after is counted";
const WENT_BACK: &str = "a cumulative figure went backwards; what was used in between is not counted";
const SUBAGENT_GONE: &str = "a subagent dropped out of view while it was still working";
const LEFT: &str = "a conversation left its session unread; what was used after its last reading is not counted";
const NEVER_READ: &str = "a session ended before anybody could say what it had used";
const UNNAMED: &str = "a process was gone before anybody could say which conversation its use belonged to";
const NEVER_KNOWN: &str = "a conversation ended with figures nobody could say";

/// Book one reading. `runs` is what runs read of the same conversations.
/// Answers the row to keep, when it changed, and the marks to keep.
pub fn book(
    reading: &StandingAgentUsage,
    provider_account: Option<&str>,
    runs: &BTreeMap<String, Vec<RunReading>>,
    ledger: Ledger,
) -> (Option<StandingUsage>, Vec<Mark>) {
    let Ledger { origin, mut marks, row, newest } = ledger;
    if newest.as_ref().is_some_and(|newest| newest.at > reading.at) {
        return (None, Vec::new());
    }
    let before = row.unwrap_or_else(|| StandingUsage::empty(reading, provider_account));
    let mut row = before.clone();
    row.at = reading.at;
    row.source = reading.usage.source.clone();
    // The agent's newest word on what it could not say.
    let (said, unnamed, beside) = newest
        .map(|newest| ((newest.hour, newest.unknown.is_some(), newest.open), newest.unnamed, newest.beside))
        .unwrap_or_default();

    let Some(usage) = &reading.usage.value else {
        row.unknown = Some(reading.usage.unknown.clone().unwrap_or_else(|| "no reason given".into()));
        // Ended, and no conversation of its is known: none can come back.
        if reading.ended && !marks.values().any(|mark| mark.in_session && mark.session == reading.started_at) {
            row.lose(Gaps::BOTH, NEVER_READ);
        }
        (row.unnamed, row.beside) = (unnamed.clone(), beside);
        if reading.ended && !std::mem::take(&mut row.unnamed).is_empty() {
            row.beside.clear();
            row.lose(Gaps::BOTH, UNNAMED);
        }
        // Said once an hour while it lasts, so that every window somebody
        // asks for has it.
        let already = said.0 == row.hour && said.1;
        let keep = !already || row.lost != before.lost || row.unnamed != unnamed;
        return (keep.then_some(row), Vec::new());
    };
    row.unknown = None;
    row.open = Gaps::default();
    row.unnamed.clear();
    row.beside.clear();

    let mut listed = BTreeSet::new();
    let mut appeared = 0;
    for now in &usage.sessions {
        // A process, not a conversation: what it used has no name to be
        // followed by, and comes with the conversation once that is known.
        if now.is_process_placeholder() {
            if counters_of(now).any(|(_, tokens, cost)| has_figures(tokens, cost)) {
                row.open.join(Gaps::BOTH);
                row.unnamed.insert(now.session_id.clone());
            }
            continue;
        }
        listed.insert(now.session_id.as_str());
        let followed = marks.get(&now.session_id).is_some_and(|mark| mark.in_session && mark.agent == reading.subject);
        appeared += usize::from(!followed && !beside.contains(&now.session_id));
        let read_by_runs = runs.get(&now.session_id).map(Vec::as_slice).unwrap_or_default();
        if read_by_runs.iter().any(|run| run.open) {
            // The run books it, up to its own end.
            row.beside.insert(now.session_id.clone());
            continue;
        }
        let mark = marks.entry(now.session_id.clone()).or_insert_with(|| Mark {
            conversation: now.session_id.clone(),
            agent: reading.subject.clone(),
            session: reading.started_at,
            at: DateTime::UNIX_EPOCH,
            in_session: true,
            behind: Gaps::default(),
            counters: BTreeMap::new(),
        });
        if mark.at >= reading.at {
            continue;
        }
        for run in read_by_runs {
            if run.last.0 <= mark.at {
                continue;
            }
            // What it grew by before the run had it is the agent's own.
            if let Some((at, first)) = run.first.as_ref().filter(|(at, _)| *at > mark.at) {
                mark.take(first, *at, reading, origin, &mut row);
            }
            mark.pass(&run.last.1, run.last.0);
        }
        mark.take(now, reading.at, reading, origin, &mut row);
        mark.agent = reading.subject.clone();
        mark.session = reading.started_at;
        mark.in_session = true;
        row.open.join(mark.behind);
        row.models.extend(now.model.clone());
    }

    // A process that went without a conversation taking its place took what it
    // had used with it.
    if unnamed.difference(&row.unnamed).count() > appeared {
        row.lose(Gaps::BOTH, UNNAMED);
    }
    for mark in marks.values_mut().filter(|mark| mark.in_session && mark.agent == reading.subject) {
        let here = listed.contains(mark.conversation.as_str());
        if here && !reading.ended {
            continue;
        }
        mark.in_session = false;
        if !here || mark.at < reading.at {
            row.lose(Gaps::BOTH, LEFT);
        }
    }
    if reading.ended {
        let open = std::mem::take(&mut row.open);
        row.lose(open, NEVER_KNOWN);
        row.unnamed.clear();
    }
    if row.unnamed.is_empty() {
        row.beside.clear();
    }

    let keep = grew(&before, &row)
        || row.lost != before.lost
        || (said.1, said.2) != (false, row.open)
        || row.unnamed != unnamed
        || row.beside != beside;
    (keep.then_some(row), marks.into_values().collect())
}

fn grew(before: &StandingUsage, now: &StandingUsage) -> bool {
    let sum = |t: &TokenCounts| fields(t).into_iter().flatten().sum::<u64>();
    sum(&now.tokens) > sum(&before.tokens) || now.cost_usd.unwrap_or(0.0) > before.cost_usd.unwrap_or(0.0)
}

/// Whether a conversation nobody has booked from yet, and which looked like
/// `now` at `at`, had a life before this reading's session, or before booking
/// began.
fn began_before(reading: &StandingAgentUsage, now: &HarnessUsage, at: DateTime<Utc>, origin: DateTime<Utc>) -> bool {
    if reading.resumed.as_ref() == Some(&now.session_id) {
        return true;
    }
    let since = reading.started_at.max(origin);
    match now.elapsed_seconds {
        Some(elapsed) => elapsed > (at - since).num_seconds() as f64 + BEGAN_SLACK_SECONDS,
        None => reading.started_at < origin || at < since,
    }
}

fn counters_of(usage: &HarnessUsage) -> impl Iterator<Item = (&str, &TokenCounts, &UsageCost)> {
    std::iter::once((usage.session_id.as_str(), &usage.tokens, &usage.cost))
        .chain(usage.subagents.iter().map(|sub| (sub.session_id.as_str(), &sub.tokens, &sub.cost)))
}

fn has_figures(tokens: &TokenCounts, cost: &UsageCost) -> bool {
    fields(tokens).into_iter().flatten().any(|count| count > 0) || dollars(cost).is_some_and(|usd| usd > 0.0)
}

fn fields(t: &TokenCounts) -> [Option<u64>; 4] {
    [t.input, t.output, t.cache_read, t.cache_write]
}

fn fields_mut(t: &mut TokenCounts) -> [&mut Option<u64>; 4] {
    [&mut t.input, &mut t.output, &mut t.cache_read, &mut t.cache_write]
}

/// A cost that is an amount of money.
fn dollars(cost: &UsageCost) -> Option<f64> {
    cost.usd.filter(|usd| usd.is_finite() && *usd >= 0.0)
}

enum Growth<T> {
    By(T),
    /// The reading does not say.
    Unknown,
    /// Something was used that cannot be told from what came before.
    Lost,
}

fn growth<T>(now: Option<T>, counted: &mut Option<T>, whole: bool, hair: T) -> Growth<T>
where
    T: Copy + Default + PartialOrd + std::ops::Add<Output = T> + std::ops::Sub<Output = T>,
{
    let Some(now) = now else { return Growth::Unknown };
    match counted.replace(now) {
        Some(before) if now >= before => Growth::By(now - before),
        // A float that went back by a rounding hair is not a reset.
        Some(before) if now + hair >= before => Growth::By(T::default()),
        None if whole || now == T::default() => Growth::By(now),
        _ => Growth::Lost,
    }
}

impl Mark {
    /// Take in what this conversation looked like at `at`: what it grew by,
    /// or, seen for the first time with a past, only where it stands.
    fn take(
        &mut self,
        now: &HarnessUsage,
        at: DateTime<Utc>,
        reading: &StandingAgentUsage,
        origin: DateTime<Utc>,
        row: &mut StandingUsage,
    ) {
        if self.at > DateTime::UNIX_EPOCH || !began_before(reading, now, at, origin) {
            return self.count(now, at, row);
        }
        self.pass(now, at);
        if counters_of(now).any(|(_, tokens, cost)| has_figures(tokens, cost)) {
            row.lose(Gaps::BOTH, PAST);
        }
    }

    /// Count what this conversation grew by since its mark into `row`.
    fn count(&mut self, now: &HarnessUsage, at: DateTime<Utc>, row: &mut StandingUsage) {
        self.at = at;
        self.behind = Gaps::default();
        let mut listed = BTreeSet::new();
        for (id, tokens, cost) in counters_of(now) {
            listed.insert(id.to_string());
            let counter = self.counters.entry(id.to_string()).or_insert_with(|| Counter { whole: true, ..Default::default() });
            counter.gone = false;
            counter.still = true;
            let whole = counter.whole;
            let (mut lost, mut behind) = (Gaps::default(), Gaps::default());
            let counted = fields_mut(&mut counter.tokens).into_iter().zip(fields(tokens));
            for ((counted, now), sum) in counted.zip(fields_mut(&mut row.tokens)) {
                match growth(now, counted, whole, 0) {
                    Growth::By(more) => {
                        counter.still &= more == 0;
                        *sum = Some(sum.unwrap_or(0).saturating_add(more));
                    }
                    Growth::Unknown => behind.tokens = true,
                    Growth::Lost => lost.tokens = true,
                }
            }
            match growth(dollars(cost), &mut counter.cost, whole, 1e-9) {
                Growth::By(more) => {
                    counter.still &= more == 0.0;
                    row.cost_usd = Some(row.cost_usd.unwrap_or(0.0) + more);
                    row.pricing_sources.extend(cost.pricing_source.clone());
                }
                Growth::Unknown => behind.cost = true,
                Growth::Lost => lost.cost = true,
            }
            counter.still &= lost.is_none();
            counter.behind = behind;
            self.behind.join(behind);
            row.lose(lost, if whole { WENT_BACK } else { PAST });
        }
        for (id, counter) in &mut self.counters {
            if listed.contains(id) || std::mem::replace(&mut counter.gone, true) {
                continue;
            }
            if counter.still {
                row.lose(counter.behind, NEVER_KNOWN);
            } else {
                row.lose(Gaps::BOTH, SUBAGENT_GONE);
            }
        }
    }

    /// Move past figures that are somebody else's, or nobody's, to count.
    fn pass(&mut self, now: &HarnessUsage, at: DateTime<Utc>) {
        self.at = at;
        self.behind = Gaps::default();
        for (id, tokens, cost) in counters_of(now) {
            let counter = self.counters.entry(id.to_string()).or_default();
            for (counted, now) in fields_mut(&mut counter.tokens).into_iter().zip(fields(tokens)) {
                *counted = now.or(*counted);
            }
            counter.cost = dollars(cost).or(counter.cost);
            // A figure that was not in what is passed over cannot be told
            // apart from what comes later.
            counter.whole = false;
            counter.behind = Gaps::default();
            counter.gone = false;
        }
    }
}

/// Add what standing agents used to a group's sums. `rows` in any order; each
/// agent is counted once, however many rows it has.
pub fn add_standing<'a>(into: &mut CostRow, rows: impl IntoIterator<Item = &'a StandingUsage>) {
    let mut by_agent: BTreeMap<&str, Vec<&StandingUsage>> = BTreeMap::new();
    for row in rows {
        by_agent.entry(&row.agent).or_default().push(row);
    }
    for mut rows in by_agent.into_values() {
        rows.sort_by_key(|row| row.at);
        let newest = rows[rows.len() - 1];
        // Only the newest word on a gap that can still close counts.
        let mut gaps = if newest.unknown.is_some() { Gaps::BOTH } else { newest.open };
        let mut cost: Option<f64> = None;
        for row in &rows {
            gaps.join(row.lost);
            let [input, output, cache_read, cache_write] = fields(&row.tokens).map(Option::unwrap_or_default);
            into.tokens.input += input;
            into.tokens.output += output;
            into.tokens.cache_read += cache_read;
            into.tokens.cache_write += cache_write;
            if let Some(usd) = row.cost_usd {
                cost = Some(cost.unwrap_or(0.0) + usd);
            }
            for source in &row.pricing_sources {
                if !into.pricing_sources.contains(source) {
                    into.pricing_sources.push(source.clone());
                }
            }
        }
        // A gap that closed on nothing used.
        if cost.is_none() && gaps.is_none() && rows.iter().all(|row| fields(&row.tokens).iter().all(Option::is_none)) {
            continue;
        }
        let standing = &mut into.standing;
        standing.agents += 1;
        standing.tokens_incomplete += u32::from(gaps.tokens);
        match cost {
            Some(usd) => {
                standing.partial += u32::from(gaps.cost);
                standing.cost_usd += usd;
                into.cost_usd += usd;
            }
            None => standing.unknown += u32::from(gaps.cost),
        }
    }
}

#[cfg(test)]
mod tests;
