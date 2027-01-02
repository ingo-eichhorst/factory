//! What the daily report is made of, gathered across the levels (`#463`).
//!
//! **Page (D5).** What waits for the owner, what ran and what was decided is
//! L4's; the deadlines come from L1, L2 and L6, the policies, goals and
//! limits from L6, the cost from L4's ledger. This reads them, has
//! `factory_composition::daily_report` write the letter, and hands it to
//! L4's outbox, which knows when one is due and sends it
//! (`outbox_report.rs`). No state, no model and no call to anybody outside:
//! only what Factory has on record.
//!
//! What cannot be read is a sentence in the report, never a reason to send
//! none.

use crate::engine::Engine;
use crate::outbox_report::{Coming, Due, Job};
use chrono::{DateTime, Utc};
use factory_core::daily_report::{self as report, Day, DecisionKinds, Frame, Pull, Records, Seen};
use factory_core::error::Result;
use factory_core::protocol::{LastReport, NotificationsPreview, ReportPreview};
use factory_core::usage::SpendQuery;
use factory_kernel::{CostGroupBy, CostReport, People};
use factory_process::owner_messages::report::{Letter, State};

const KINDS: DecisionKinds = DecisionKinds {
    decided: crate::escalation::ORCHESTRATOR_DECIDED_KIND,
    decision: crate::escalation::DECISION_KIND,
    labels: &crate::outbox_manager::DECISION_LABELS,
};

impl Engine {
    /// Send the daily report when it is due. Does nothing without a
    /// `daily_report:`.
    pub(crate) async fn send_daily_report(&self, now: DateTime<Utc>) -> Result<()> {
        let l4 = self.l4_service();
        match l4.report_due(now).await? {
            None => Ok(()),
            Some(Due::Start(day)) => {
                let mut records = Records::default();
                self.add_standing(&mut records).await;
                l4.report_started(day, seen(&records, None), now).await
            }
            Some(Due::Write(job)) => {
                let (letter, seen) = self.write_daily_report(&job).await;
                l4.report_send(*job, letter, seen).await
            }
        }
    }

    /// The letter for `job`, and how things stand in it for the next one.
    async fn write_daily_report(&self, job: &Job) -> (Letter, serde_json::Value) {
        let l4 = self.l4_service();
        let line = l4.report_line(job.since, job.now, &[KINDS.decided, KINDS.decision]).await;
        let pulls = line.workflows.iter().filter_map(|w| {
            let url = w.integration.as_ref()?.pr_url.as_deref()?;
            Some(Pull { scope: w.scope.clone(), title: w.definition.name.clone(), url: report::pull_requests(url).pop()? })
        });
        let mut records = Records {
            needs: Some(job.needs.clone()),
            with_manager: job.with_manager,
            titles: job.titles.clone(),
            dealt_with: job.dealt_with.clone(),
            noted: job.noted.clone(),
            noted_later: job.noted_later,
            pulls: pulls.collect(),
            runs: line.runs,
            tasks: line.tasks,
            decisions: line.decisions,
            dates: read("the dates", self.important_dates(None).await).map(|d| d.entries),
            budgets: read("the limits", self.l6_service().budget_report(None, CostGroupBy::Scope, job.now).await),
            ..Default::default()
        };
        let query = SpendQuery { from: Some(job.since), to: Some(job.now), group_by: CostGroupBy::Scope, ..Default::default() };
        records.spend = read("the cost", crate::facts::Facts::<People>::new(self).get::<CostReport>(&query).await);
        self.add_standing(&mut records).await;

        let before: Option<Seen> = serde_json::from_value(job.seen.clone()).unwrap_or_default();
        let frame = Frame { language: job.language, tz: job.tz, link_base: job.link_base.clone(), reduced: job.reduced.clone() };
        let day = Day { since: job.since, now: job.now, before: job.before, seen: before.as_ref(), frame: &frame, kinds: KINDS, records: &records, limit: job.limit };
        (report::write(&day), seen(&records, before.as_ref()))
    }

    /// The policies and the goals as they stand.
    async fn add_standing(&self, records: &mut Records) {
        let l6 = self.l6_service();
        records.policies = read("the policies", l6.policy_report(None).await);
        records.goals = read("the goals", l6.goals_report(None, None).await).and_then(|g| g.report);
    }

    /// `Request::NotificationsPreview`: the next bundles, and the next report
    /// as it would read now.
    pub(crate) async fn notifications_preview(&self, now: DateTime<Utc>) -> Result<NotificationsPreview> {
        let l4 = self.l4_service();
        let mut preview = l4.notifications_preview(now).await?;
        if let Some(Coming { at, last, job }) = l4.report_coming(now).await? {
            let (letter, _) = self.write_daily_report(&job).await;
            let last = last.filter(|r| matches!(r.state, State::Waiting | State::Failed | State::Unconfirmed | State::Queued));
            preview.report = ReportPreview {
                built: true,
                waiting: preview.report.waiting,
                last: last.clone().map(|r| LastReport { day: r.day, state: r.state, channel: r.channel, error: r.error }),
                note: last.map(|r| {
                    let said = match r.state {
                        State::Queued => {
                            return format!("the last report, of {}, still waits for the bridge of {}", r.day, r.channel.unwrap_or_default());
                        }
                        State::Unconfirmed => "was sent and not confirmed",
                        _ => "was not sent",
                    };
                    format!("the last report, of {}, {said}: {}", r.day, r.error.as_deref().unwrap_or("the channel did not say why"))
                }),
                at: Some(at),
                channel: Some(job.channel),
                subject: Some(letter.subject),
                text: Some(letter.text),
                html: Some(letter.html),
            };
        }
        Ok(preview)
    }
}

fn seen(records: &Records, before: Option<&Seen>) -> serde_json::Value {
    serde_json::to_value(Seen::now(records, before)).unwrap_or_default()
}

fn read<T>(what: &str, found: Result<T>) -> Option<T> {
    found.inspect_err(|e| tracing::warn!("the daily report: could not read {what}: {e}")).ok()
}
