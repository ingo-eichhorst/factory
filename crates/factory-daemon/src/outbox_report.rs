//! The outbox's daily report (`#463`): when it goes, and what became of it.
//!
//! L4's half, over its own rows. The words come from `daily_report.rs`, a
//! page that reads across the levels: this tells it what to write
//! ([`L4Service::report_due`]), takes the letter back and hands it down to
//! its channel ([`L4Service::report_send`]). When one is due is
//! `factory_process::owner_messages::report`, pure.
//!
//! The day's row is written before the send and again after it. Whatever
//! happens in between, a day that has a row of a send gets no second one: a
//! report that may not have arrived is said in the next, and two that did
//! would teach the owner to read neither.

use crate::l4_service::L4Service;
use crate::outbox::{fields, Setup};
use chrono::{DateTime, NaiveDate, Utc};
use chrono_tz::Tz;
use factory_core::error::{FactoryError, Result};
use factory_core::run::Run;
use factory_core::task::{Task, TaskEntry, TaskFilter};
use factory_core::workflow::WorkflowRun;
use factory_environment::channels::{self as ch, Receipt};
use factory_process::owner_messages::config::{DailyReport, Language};
use factory_process::owner_messages::report::{self, Before, Letter, Row, Step};
use factory_process::owner_messages::{route, sha256_hex, Class, OwnerMessage, State};
use std::collections::BTreeSet;

/// How many of the last days' rows are looked at.
const ROWS: u32 = 30;
/// How much of what waits for the report one report takes along: as many
/// messages, and as much of their text. The rest waits for the next; a
/// channel has a longest message.
const NOTED: usize = 40;
const NOTED_CHARS: usize = 8_000;
/// How many workflow runs are looked at for the pull requests they opened.
const WORKFLOWS: u32 = 200;

/// What to do about the report now.
pub(crate) enum Due {
    /// It was switched on: note how things stand.
    Start(NaiveDate),
    Write(Box<Job>),
}

/// One report to write: for whom, from when on, and the messages in it.
pub(crate) struct Job {
    pub(crate) day: NaiveDate,
    pub(crate) since: DateTime<Utc>,
    pub(crate) now: DateTime<Utc>,
    pub(crate) before: Before,
    /// How things stood in the last one, as its writer left it.
    pub(crate) seen: serde_json::Value,
    pub(crate) channel: String,
    pub(crate) language: Language,
    pub(crate) tz: Tz,
    pub(crate) link_base: Option<String>,
    /// The scopes this channel may only count.
    pub(crate) reduced: BTreeSet<String>,
    /// What waits for the owner.
    pub(crate) needs: Vec<OwnerMessage>,
    /// What waits for this report, and how much more for the next.
    pub(crate) noted: Vec<OwnerMessage>,
    pub(crate) noted_later: usize,
}

/// The next report, for somebody who wants to see it before it goes.
pub(crate) struct Coming {
    pub(crate) at: DateTime<Utc>,
    /// The newest report there was.
    pub(crate) last: Option<Row>,
    pub(crate) job: Job,
}

/// What L4's own records hold of the time a report is about. `None` is what
/// could not be read.
pub(crate) struct Line {
    pub(crate) runs: Option<Vec<Run>>,
    pub(crate) tasks: Option<Vec<Task>>,
    pub(crate) decisions: Option<Vec<(String, TaskEntry)>>,
    pub(crate) workflows: Vec<WorkflowRun>,
}

impl L4Service<'_> {
    /// Whether there is a report to write now. `None` without `daily_report:`.
    pub(crate) async fn report_due(&self, now: DateTime<Utc>) -> Result<Option<Due>> {
        let (setup, daily) = match self.setup().map(|s| (s.config.daily_report.clone(), s)) {
            Some((Some(daily), setup)) => (setup, daily),
            _ => return self.report_off().await.map(|()| None),
        };
        let _pass = self.state.outbox.pass.lock().await;
        let mut rows = self.state.outbox.store.reports(ROWS).await?;
        if let Some(last) = rows.first_mut() {
            if report::put_right(last, &daily, &setup.config, now) {
                self.state.outbox.store.write_report(last.clone()).await?;
                self.journal_report(last, serde_json::json!({})).await;
            }
        }
        Ok(match report::step(&daily, &setup.config, &rows, now) {
            Step::Nothing => None,
            Step::Start(day) => Some(Due::Start(day)),
            Step::Write(day) => Some(Due::Write(Box::new(self.report_job(&setup, &daily, &rows, day, now).await?))),
        })
    }

    async fn report_job(&self, setup: &Setup, daily: &DailyReport, rows: &[Row], day: NaiveDate, now: DateTime<Utc>) -> Result<Job> {
        let channel = ch::find(&setup.channels, &daily.channel);
        let reduced = setup.scopes.scopes.iter().map(|s| s.name.clone()).chain(setup.sensitive.clone());
        let open = self.state.outbox.store.known(now).await?;
        let (waiting, others): (Vec<_>, Vec<_>) =
            open.into_iter().filter(OwnerMessage::is_open).partition(|m| report::waits_for_it(m, &setup.config));
        let mut chars = 0;
        let mut noted = waiting.clone();
        noted.sort_by(|a, b| (a.created_at, &a.id).cmp(&(b.created_at, &b.id)));
        let fits = noted
            .iter()
            .take_while(|m| {
                let first = chars == 0;
                chars += m.item.title.chars().count() + m.item.text.chars().count();
                first || chars <= NOTED_CHARS
            })
            .count();
        noted.truncate(fits.min(NOTED));
        let (since, before) = report::since(rows, day, now);
        Ok(Job {
            day,
            since,
            now,
            before,
            seen: report::seen(rows, day),
            channel: daily.channel.clone(),
            language: setup.config.language,
            tz: setup.config.timezone().parse().unwrap_or(Tz::UTC),
            link_base: setup.config.link_base.clone(),
            reduced: reduced.filter(|s| setup.counts_only(Some(s), channel)).collect(),
            // What the manager has is not the owner's yet.
            needs: others.into_iter().filter(|m| matches!(m.class, Class::Urgent | Class::Question) && m.state != State::WithManager).collect(),
            noted_later: waiting.len() - noted.len(),
            noted,
        })
    }

    /// The report was switched on: `seen` is what the first one is compared
    /// with.
    pub(crate) async fn report_started(&self, day: NaiveDate, seen: serde_json::Value, now: DateTime<Utc>) -> Result<()> {
        let _pass = self.state.outbox.pass.lock().await;
        if self.state.outbox.store.reports(1).await?.is_empty() {
            let row = Row { day, state: report::State::Started, until: now, attempts: 0, channel: None, seen, error: None };
            self.state.outbox.store.write_report(row).await?;
        }
        Ok(())
    }

    /// There is no report any more. Once it is switched on again it starts
    /// over, and does not make up for the days between.
    pub(crate) async fn report_off(&self) -> Result<()> {
        let _pass = self.state.outbox.pass.lock().await;
        if !self.state.outbox.store.reports(1).await?.is_empty() {
            self.state.outbox.store.forget_reports().await?;
        }
        Ok(())
    }

    /// Send what was written for `job`; `seen` is what the next one is
    /// compared with.
    pub(crate) async fn report_send(&self, job: Job, letter: Letter, seen: serde_json::Value) -> Result<()> {
        let Some(setup) = self.setup() else { return Ok(()) };
        let Some(daily) = setup.config.daily_report.clone() else { return Ok(()) };
        let _pass = self.state.outbox.pass.lock().await;
        let rows = self.state.outbox.store.reports(ROWS).await?;
        // While it was being written the block may have changed.
        if daily.channel != job.channel || report::step(&daily, &setup.config, &rows, job.now) != Step::Write(job.day) {
            return Ok(());
        }
        let attempts = rows.first().filter(|r| r.day == job.day).map_or(0, |r| r.attempts);
        let mut row = Row { day: job.day, state: report::State::Sending, until: job.now, attempts, channel: Some(job.channel.clone()), seen, error: None };
        self.state.outbox.store.write_report(row.clone()).await?;

        let sizes = serde_json::json!({
            "text": { "bytes": letter.text.len(), "sha256": sha256_hex(letter.text.as_bytes()) },
            "html": { "bytes": letter.html.len() },
            "messages": job.noted.iter().map(fields).collect::<Vec<_>>(),
        });
        let outgoing = ch::Outgoing {
            subject: Some(letter.subject),
            html: Some(letter.html),
            ..crate::outbox::plain(&job.channel, letter.text, format!("report:{}", job.day))
        };
        let receipt = self.hand_down(outgoing).await;
        match &receipt {
            Ok(Receipt::Unconfirmed { .. }) => row.state = report::State::Unconfirmed,
            Ok(_) => row.state = report::State::Sent,
            Err(e) => {
                report::did_not_go(&mut row, &e.to_string());
                tracing::warn!(channel = job.channel, "the daily report was not sent; `factory notifications preview` says why");
            }
        }
        self.state.outbox.store.write_report(row.clone()).await?;
        self.journal_report(&row, sizes).await;
        if receipt.is_ok() {
            let members: Vec<&OwnerMessage> = job.noted.iter().collect();
            let told = |m: &OwnerMessage| !setup.reduced(m, ch::find(&setup.channels, &job.channel));
            self.after_send(&setup, &members, job.now, |m| route::went(m, &job.channel, told(m), job.now)).await?;
        }
        Ok(())
    }

    /// The day and what became of it, with sizes and keys: never a word of
    /// it, and not why it failed either, which is in its row.
    async fn journal_report(&self, row: &Row, more: serde_json::Value) {
        let mut data = serde_json::json!({ "day": row.day, "channel": row.channel, "state": row.state, "attempts": row.attempts });
        if let (Some(data), Some(more)) = (data.as_object_mut(), more.as_object()) {
            data.extend(more.clone());
        }
        let channel = row.channel.as_deref().unwrap_or_default();
        let (kind, said) = match row.state {
            report::State::Sent => ("daily_report_sent", format!("the report of {} went to {channel}", row.day)),
            report::State::Unconfirmed => ("daily_report_sent", format!("the report of {} went to {channel}, which did not confirm it", row.day)),
            report::State::Failed => ("daily_report_failed", format!("{channel} did not take the report of {}; it is given up", row.day)),
            _ => ("daily_report_failed", format!("{channel} did not take the report of {}; it is tried again", row.day)),
        };
        self.outbox_entry(kind, said, data).await;
    }

    /// The block was written anew: one that was given up is tried again.
    pub(crate) async fn report_again(&self) -> Result<()> {
        let _pass = self.state.outbox.pass.lock().await;
        if let Some(mut last) = self.state.outbox.store.reports(1).await?.pop() {
            if report::try_again(&mut last) {
                self.state.outbox.store.write_report(last).await?;
            }
        }
        Ok(())
    }

    /// The next report as it stands now. Nothing is written down for it.
    pub(crate) async fn report_coming(&self, now: DateTime<Utc>) -> Result<Option<Coming>> {
        let Some(setup) = self.setup() else { return Ok(None) };
        let Some(daily) = setup.config.daily_report.clone() else { return Ok(None) };
        let rows = self.state.outbox.store.reports(ROWS).await?;
        let at = report::next_at(&daily, &setup.config, &rows, now);
        let tz: Tz = setup.config.timezone().parse().unwrap_or(Tz::UTC);
        // One that is tried again is still its own day's.
        let day = rows.first().filter(|r| r.state == report::State::Waiting).map_or(at.with_timezone(&tz).date_naive(), |r| r.day);
        let job = self.report_job(&setup, &daily, &rows, day, now).await?;
        Ok(Some(Coming { at, last: rows.into_iter().next(), job }))
    }

    /// What L4 knows of the time from `since` to `now`.
    pub(crate) async fn report_line(&self, since: DateTime<Utc>, now: DateTime<Utc>, decisions: &[&str]) -> Line {
        fn read<T>(what: &str, found: Result<T>) -> Option<T> {
            found.inspect_err(|e: &FactoryError| tracing::warn!("the daily report: could not read {what}: {e}")).ok()
        }
        let store = &self.state.store;
        let workflows = read("the workflow runs", self.state.workflows.runs(None, None, WORKFLOWS).await).unwrap_or_default();
        Line {
            runs: read("the runs", store.runs_between(since, now).await),
            tasks: read("the tasks", store.list(&TaskFilter::default()).await),
            decisions: read("the decisions", store.entries_of_kinds(decisions, since).await),
            workflows: workflows.into_iter().filter(|w| w.updated_at > since).collect(),
        }
    }
}
