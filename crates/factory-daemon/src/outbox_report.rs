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
//! would teach the owner to read neither. So it is with one that a channel's
//! bridge has in its queue, too: each look at whether a report is due first
//! asks what became of that one ([`L4Service::follow_report`]).
//!
//! The send itself holds nothing up. A mail server may take minutes to say
//! no, and the outbox's pass goes on beside it: one report is under way at a
//! time, because one worker sends them.

use crate::l4_service::L4Service;
use crate::outbox::{facts, Setup};
use chrono::{DateTime, NaiveDate, Utc};
use chrono_tz::Tz;
use factory_agents::dispatch::Channels;
use factory_core::error::{FactoryError, Result};
use factory_core::run::Run;
use factory_core::task::{Task, TaskEntry, TaskFilter};
use factory_core::workflow::WorkflowRun;
use factory_environment::channel_queue;
use factory_environment::channels::{self as ch, Receipt};
use factory_kernel::ChannelDeliveriesFact;
use factory_process::owner_messages::config::{DailyReport, Language};
use factory_process::owner_messages::report::{self, Before, Heard, Letter, Row, Step};
use factory_process::owner_messages::{route, sha256_hex, OwnerMessage, State};
use std::collections::{BTreeMap, BTreeSet};

/// How many of the last days' rows are looked at.
const ROWS: u32 = 30;
/// How much of what waits for the report one report takes along: as many
/// messages, and as many characters of them. The rest waits for the next.
const NOTED: usize = 40;
const NOTED_CHARS: usize = 8_000;
/// The longest report on a chat, and how much of it is for those messages.
/// It is all that a bridge takes at once, and two messages on Telegram:
/// more than that nobody reads there. A mail has no such end.
const CHAT_LIMIT: usize = channel_queue::TEXT_LIMIT;
const CHAT_NOTED_CHARS: usize = 3_000;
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
    /// How much the manager has and has not decided yet.
    pub(crate) with_manager: usize,
    /// The titles of the open messages, by id.
    pub(crate) titles: BTreeMap<String, String>,
    /// The failed runs that the owner or the manager has dealt with.
    pub(crate) dealt_with: BTreeMap<String, report::DealtWith>,
    /// What waits for this report, and how much more for the next. What of
    /// it the manager left to the owner is in `needs` as well.
    pub(crate) noted: Vec<OwnerMessage>,
    pub(crate) noted_later: usize,
    /// How many characters it may have on this channel.
    pub(crate) limit: Option<usize>,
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
            _ => return self.report_off(now).await.map(|()| None),
        };
        let _edit = self.state.outbox.report.lock().await;
        let mut rows = self.state.outbox.store.reports(ROWS).await?;
        if let Some(last) = rows.first_mut() {
            let was = last.clone();
            let heard = self.follow_report(&setup, &daily, last, now).await?;
            report::put_right(last, &daily, &setup.config, now);
            if *last != was {
                self.state.outbox.store.write_report(last.clone()).await?;
            }
            if last.state != was.state {
                self.journal_report(last, serde_json::json!({})).await;
            }
            if heard == Heard::Arrived {
                let channel = last.channel.as_deref().unwrap_or_default();
                let data = serde_json::json!({ "day": last.day, "channel": channel });
                self.outbox_entry("daily_report_arrived", format!("the report of {} arrived on {channel}", last.day), data).await;
            }
        }
        Ok(match report::step(&daily, &setup.config, &rows, now) {
            Step::Nothing => None,
            Step::Start(day) => Some(Due::Start(day)),
            Step::Write(day) => Some(Due::Write(Box::new(self.report_job(&setup, &daily, &rows, day, now).await?))),
        })
    }

    /// What the bridge that has the last report says of it, in `last` and on
    /// the messages in it. One that still waits when the next is due, or when
    /// the report goes to another channel now, is taken back first.
    async fn follow_report(&self, setup: &Setup, daily: &DailyReport, last: &mut Row, now: DateTime<Utc>) -> Result<Heard> {
        let Some((channel, delivery)) = last.channel.clone().zip(last.delivery.clone()) else { return Ok(Heard::Nothing) };
        let is_over = report::is_over(last, daily, &setup.config, now);
        if last.state == report::State::Queued && (is_over || channel != daily.channel) {
            // Not while the bridge has it in its hands. Then it is asked
            // again in a moment, and the next one waits for the answer.
            self.wiring.l3().port().withdraw(&channel, &delivery).await?;
        }
        let deliveries = self.wiring.facts().get::<ChannelDeliveriesFact>(&now).await?.deliveries;
        let heard = report::follow(last, deliveries.iter().find(|d| d.id == delivery));
        // One that went and of which nothing more was heard by now: the phone
        // is off, or says nothing. It is as good as there.
        if heard == Heard::Arrived || is_over && last.state == report::State::Sent {
            // The messages before the row: a daemon that goes down in between
            // finds the same answer again.
            self.report_arrived(setup, last, now).await?;
            last.settle();
        }
        Ok(heard)
    }

    /// The owner has the report in `row`, and with it the messages in it.
    async fn report_arrived(&self, setup: &Setup, row: &Row, now: DateTime<Utc>) -> Result<()> {
        let ids: Vec<String> = row.carries.keys().cloned().collect();
        let members = self.state.outbox.store.get(&ids).await?;
        let members: Vec<&OwnerMessage> = members.iter().filter(|m| row.has(m)).collect();
        self.report_has(setup, row.channel.as_deref().unwrap_or_default(), &members, now).await
    }

    /// `members` went to the owner with the report on `channel`.
    async fn report_has(&self, setup: &Setup, channel: &str, members: &[&OwnerMessage], now: DateTime<Utc>) -> Result<()> {
        let told = |m: &OwnerMessage| !setup.reduced(m, ch::find(&setup.channels, channel));
        self.after_send(setup, members, now, |m| route::went(m, channel, told(m), now)).await
    }

    async fn report_job(&self, setup: &Setup, daily: &DailyReport, rows: &[Row], day: NaiveDate, now: DateTime<Utc>) -> Result<Job> {
        let channel = ch::find(&setup.channels, &daily.channel);
        let reduced = setup.scopes.scopes.iter().map(|s| s.name.clone()).chain(setup.sensitive.clone());
        // What is in a report that is still under way is not in this one, too.
        let under_way = |m: &OwnerMessage| rows.first().is_some_and(|last| last.has(m));
        let mut open = self.state.outbox.store.known(now).await?;
        open.retain(OwnerMessage::is_open);
        let titles = open.iter().map(|m| (m.id.clone(), m.item.title.clone())).collect();
        // Settled by it, a thing is open for as long as its source reports it.
        let with_manager = open.iter().filter(|m| m.state == State::WithManager && m.awaits_manager()).count();
        let dealt_with = open.iter().filter_map(report::failure_dealt_with).collect();
        let needs = open.iter().filter(|m| report::needs_the_owner(m) && !under_way(m)).cloned().collect();
        open.retain(|m| report::waits_for_it(m, &setup.config) && !under_way(m));
        // What needs the owner is told of with that, and takes no room here.
        let (left_to_them, waiting): (Vec<_>, Vec<_>) = open.into_iter().partition(report::needs_the_owner);
        let limit = channel.filter(|c| c.kind != ch::ChannelKind::Email).map(|_| CHAT_LIMIT);
        let room = if limit.is_some() { CHAT_NOTED_CHARS } else { NOTED_CHARS };
        let mut chars = 0;
        let mut noted = waiting.clone();
        noted.sort_by(|a, b| (a.created_at, &a.id).cmp(&(b.created_at, &b.id)));
        let fits = noted
            .iter()
            .take_while(|m| {
                let first = chars == 0;
                let link = setup.link(&m.item.href).unwrap_or_default();
                chars += [&m.item.title, &m.item.text, &link].iter().map(|s| s.chars().count()).sum::<usize>();
                first || chars <= room
            })
            .count();
        noted.truncate(fits.min(NOTED));
        let noted_later = waiting.len() - noted.len();
        noted.extend(left_to_them);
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
            needs,
            with_manager,
            titles,
            dealt_with,
            noted,
            noted_later,
            limit,
        })
    }

    /// The report was switched on: `seen` is what the first one is compared
    /// with.
    pub(crate) async fn report_started(&self, day: NaiveDate, seen: serde_json::Value, now: DateTime<Utc>) -> Result<()> {
        let _edit = self.state.outbox.report.lock().await;
        if self.state.outbox.store.reports(1).await?.is_empty() {
            self.state.outbox.store.write_report(Row::new(day, report::State::Started, now, seen)).await?;
        }
        Ok(())
    }

    /// There is no report any more. Once it is switched on again it starts
    /// over, and does not make up for the days between.
    pub(crate) async fn report_off(&self, now: DateTime<Utc>) -> Result<()> {
        let _edit = self.state.outbox.report.lock().await;
        let Some(last) = self.state.outbox.store.reports(1).await?.pop() else { return Ok(()) };
        if let Some((channel, delivery)) = last.channel.as_ref().zip(last.delivery.as_ref()) {
            match (last.state, self.setup()) {
                (report::State::Sent, Some(setup)) => self.report_arrived(&setup, &last, now).await?,
                // What a bridge has in its hands this moment still goes.
                _ => drop(self.wiring.l3().port().withdraw(channel, delivery).await?),
            }
        }
        self.state.outbox.store.forget_reports().await
    }

    /// Send what was written for `job`; `seen` is what the next one is
    /// compared with. Nothing is held while the channel takes its time.
    pub(crate) async fn report_send(&self, job: Job, letter: Letter, seen: serde_json::Value) -> Result<()> {
        let Some(setup) = self.setup() else { return Ok(()) };
        let Some(daily) = setup.config.daily_report.clone() else { return Ok(()) };
        let edit = self.state.outbox.report.lock().await;
        let rows = self.state.outbox.store.reports(ROWS).await?;
        // While it was being written the block may have changed.
        if daily.channel != job.channel || report::step(&daily, &setup.config, &rows, job.now) != Step::Write(job.day) {
            return Ok(());
        }
        let attempts = rows.first().filter(|r| r.day == job.day).map_or(0, |r| r.attempts);
        let mut row = Row { attempts, channel: Some(job.channel.clone()), ..Row::new(job.day, report::State::Sending, job.now, seen) };
        self.state.outbox.store.write_report(row.clone()).await?;
        drop(edit);

        let sizes = serde_json::json!({
            "text": { "bytes": letter.text.len(), "sha256": sha256_hex(letter.text.as_bytes()) },
            "html": { "bytes": letter.html.len() },
            "messages": job.noted.iter().map(facts).collect::<Vec<_>>(),
        });
        let outgoing = ch::Outgoing {
            subject: Some(letter.subject),
            html: Some(letter.html),
            ..crate::outbox::plain(&job.channel, letter.text, format!("report:{}", job.day))
        };
        let receipt = self.hand_down(outgoing).await;
        let _edit = self.state.outbox.report.lock().await;
        match &receipt {
            // Nothing of it went yet, and the messages in it wait on.
            Ok(Receipt::Queued { id }) => {
                row.state = report::State::Queued;
                row.delivery = Some(id.clone());
                row.carries = job.noted.iter().map(|m| (m.id.clone(), m.digest.clone())).collect();
            }
            Ok(Receipt::Unconfirmed { .. }) => row.state = report::State::Unconfirmed,
            Ok(Receipt::Sent { .. } | Receipt::Repeat { .. }) => row.state = report::State::Sent,
            Err(e) => report::did_not_go(&mut row, &e.to_string()),
        }
        let is_there = |r: &Row| r.day == row.day && r.state == report::State::Sending;
        if self.state.outbox.store.reports(1).await?.first().is_some_and(is_there) {
            self.state.outbox.store.write_report(row.clone()).await?;
        } else if let Some(delivery) = &row.delivery {
            // Switched off in the meantime: nobody would follow it.
            self.wiring.l3().port().withdraw(&job.channel, delivery).await?;
        }
        self.journal_report(&row, sizes).await;
        if receipt.is_ok() && row.delivery.is_none() {
            self.report_has(&setup, &job.channel, &job.noted.iter().collect::<Vec<_>>(), job.now).await?;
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
            report::State::Queued => ("daily_report_handed", format!("the report of {} was handed to the bridge of {channel}", row.day)),
            report::State::Sent => ("daily_report_sent", format!("the report of {} went to {channel}", row.day)),
            report::State::Unconfirmed => ("daily_report_sent", format!("the report of {} went to {channel}, which did not confirm it", row.day)),
            report::State::Failed => ("daily_report_failed", format!("{channel} did not take the report of {}; it is given up", row.day)),
            _ => ("daily_report_failed", format!("{channel} did not take the report of {}; it is tried again", row.day)),
        };
        self.outbox_entry(kind, said, data).await;
        if kind == "daily_report_failed" {
            tracing::warn!(channel, "the daily report was not sent; `factory notifications preview` says why");
        }
    }

    /// The block was written anew: one that was given up is tried again.
    pub(crate) async fn report_again(&self) -> Result<()> {
        let _edit = self.state.outbox.report.lock().await;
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
