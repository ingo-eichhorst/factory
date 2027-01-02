//! The daily report as it arrives (`#463`): against the mail server and the
//! instance of `mail_tests.rs`. What it says of which record is tested where
//! it is written (`factory_composition::daily_report`), and when one is due
//! in `factory_process::owner_messages::report`; here it is that the two
//! meet, once a day.

use crate::access::Caller;
use crate::mail_tests::{at, item, rig, Mode, Rig, FROM, MAC, TO};
use chrono::{DateTime, Duration, Utc};
use factory_core::protocol::{NotificationsPreview, Payload, Request};
use factory_core::run::{NewRun, RunPatch, RunStatus, Trigger};
use factory_core::task::{NewTask, Task, TaskEntry};
use factory_kernel::DeliveryState;
use factory_process::owner_messages::{self as om, Class, State};
use std::sync::{Arc, Mutex};

const BLOCK: &str = "\
notifications:
  timezone: Europe/Berlin
  link_base: https://factory.example.net
  quiet_hours: { from: \"21:00\", until: \"07:00\" }
  sensitive: [private]
  routes:
    question: { channel: phone }
  daily_report: { channel: mail, at: \"07:30\" }
";

/// The report of 1 November is there: the next is due on the 2nd at 07:30.
async fn running(block: &str) -> Rig {
    let rig = rig("", block);
    rig.report("2026-11-01T12:00:00Z").await;
    assert!(rig.server.mails().is_empty(), "switched on at noon, the first one comes the next morning");
    rig
}

impl Rig {
    /// What the worker does about the report at `now`.
    async fn report(&self, now: &str) {
        self.engine.send_daily_report(at(now)).await.unwrap();
    }

    async fn note(&self, text: &str, class: Class, now: &str) {
        self.engine.l4_service().notify_owner(&Caller::Owner, text.into(), Some(class), None, at(now)).await.unwrap();
    }

    fn reports(&self) -> Vec<String> {
        self.server.mails().iter().map(|m| m.text()).collect()
    }

    async fn preview(&self, now: DateTime<Utc>) -> NotificationsPreview {
        self.engine.notifications_preview(now).await.unwrap()
    }

    async fn task(&self, scope: &str, title: &str) -> Task {
        let new = NewTask { title: title.into(), instructions: "true".into(), scope: Some(scope.into()), agent: Some("shell".into()), worktree: Some(false), estimate_seconds: Some(600), ..Default::default() };
        match self.owner(Request::TaskCreate(new)).await {
            Payload::Task { task } => task,
            other => panic!("{other:?}"),
        }
    }

    /// A run of `task` that just ended as `patch` says.
    async fn ran(&self, task: &Task, patch: RunPatch) {
        let run = NewRun {
            task_id: task.id.clone(),
            trigger: Trigger::Manual,
            agent: "shell".into(),
            adapter: "shell".into(),
            runtime: "quiet".into(),
            token: uuid::Uuid::new_v4().to_string(),
            queued_at: None,
            scheduled_for: None,
        };
        let run = self.engine.l4.store.create_run(&run).await.unwrap();
        self.engine.l4.store.update_run(&run.id, &RunPatch { ended_at: Some(Utc::now()), ..patch }).await.unwrap();
    }
}

/// The lines under `title`, until the next section.
fn section<'a>(text: &'a str, title: &str) -> &'a str {
    let rest = &text[text.find(&format!("\n{title}\n")).unwrap_or_else(|| panic!("no {title} in\n{text}"))..];
    &rest[..rest[1..].find("\n\n\n").map_or(rest.len(), |end| end + 1)]
}

#[tokio::test]
async fn it_arrives_once_a_day_also_when_nothing_happened() {
    let mut rig = running(BLOCK).await;
    for now in ["2026-11-02T06:29:00Z", "2026-11-02T06:30:05Z", "2026-11-02T06:30:20Z", "2026-11-02T18:00:00Z"] {
        rig.report(now).await;
    }
    rig.restart();
    rig.report("2026-11-02T19:00:00Z").await;
    let [mail] = rig.server.mails().try_into().unwrap_or_else(|m: Vec<_>| panic!("{} mails", m.len()));
    assert_eq!(mail.envelope, (FROM.to_string(), TO.to_string()));
    assert_eq!(mail.subject(), "Daily report 2 Nov: nothing needs you");
    assert!(mail.text().starts_with("Since yesterday 13:00: nothing needs you, nothing was finished and nothing failed."), "{}", mail.text());
    let html = mail.html().unwrap();
    assert!(html.starts_with("<!DOCTYPE html>") && html.contains("Cost and usage"), "{html}");

    // The next morning, and after three days without a daemon: one each.
    rig.report("2026-11-03T06:30:05Z").await;
    rig.restart();
    rig.report("2026-11-06T10:00:00Z").await;
    rig.report("2026-11-06T10:00:15Z").await;
    let reports = rig.reports();
    assert_eq!(reports.len(), 3);
    assert!(reports[1].starts_with("Since yesterday 07:30:") && reports[2].starts_with("Since Tue 3 Nov, 07:30:"), "{}", reports[2]);
}

#[tokio::test]
async fn one_missed_by_night_waits_for_the_morning() {
    let rig = running(BLOCK).await;
    rig.report("2026-11-02T22:00:00Z").await;
    assert!(rig.reports().is_empty(), "23:00 in Berlin");
    rig.report("2026-11-03T06:30:00Z").await;
    assert_eq!(rig.reports().len(), 1);
}

/// Acceptance 3, the report's half: what is for the report is one mail with
/// the report, and what waits for a bundle stays with its bundle.
#[tokio::test]
async fn what_waited_for_it_is_in_it_and_settled_and_an_update_stays_with_its_bundle() {
    let rig = running(BLOCK).await;
    for n in 1..=3 {
        rig.note(&format!("Fact number {n}\nwith a second line"), Class::Report, "2026-11-01T15:00:00Z").await;
    }
    rig.note("An update", Class::Update, "2026-11-01T19:00:00Z").await;
    rig.report("2026-11-02T06:30:00Z").await;
    let [report] = rig.reports().try_into().unwrap_or_else(|m: Vec<_>| panic!("{} mails", m.len()));
    let noted = section(&report, "FOR THE RECORD");
    for n in 1..=3 {
        assert!(noted.contains(&format!("• Fact number {n}")), "{noted}");
    }
    assert!(!report.contains("An update"), "{report}");
    for message in rig.messages().await {
        let settled = message.class == Class::Report;
        assert_eq!(message.state == State::Settled, settled, "{} {:?}", message.class, message.state);
        assert_eq!(message.channel.as_deref() == Some("mail"), settled);
    }
    // And never again.
    rig.report("2026-11-03T06:30:00Z").await;
    assert!(!rig.reports()[1].contains("FOR THE RECORD"), "{}", rig.reports()[1]);
}

/// Acceptance 4, the report's half: what the manager settled is in it with
/// its reason. The entry is as the manager's side writes it.
#[tokio::test]
async fn the_day_is_in_it_as_factory_recorded_it() {
    let rig = rig("", BLOCK);
    let started = Utc::now() - Duration::hours(2);
    rig.engine.send_daily_report(started).await.unwrap();
    let renew = rig.task("demo", "Renew the weather key").await;
    let decides = rig.task("demo", "Decide what becomes of the key").await;
    let settled = TaskEntry::new("agent", crate::escalation::DECISION_KIND, "settled").with_data(serde_json::json!({
        "decision": "settle", "reason": "The key was renewed already.",
        "items": [{ "id": "m1", "key": "date:weather-key:lead", "kind": "date", "scope": "demo", "task_id": renew.id }],
    }));
    let l4 = rig.engine.l4_service();
    l4.entry(&decides.id, settled).await;
    let asked = rig.task("demo", "Deploy the site").await;
    let answered = TaskEntry::new("agent", crate::escalation::ORCHESTRATOR_DECIDED_KIND, "answered")
        .with_data(serde_json::json!({ "decision_task": "d1", "answer": "eu-west", "reason": "The plan names it." }));
    l4.entry(&asked.id, answered).await;
    let broken = rig.task("demo", "Nightly import").await;
    rig.ran(&broken, RunPatch { status: Some(RunStatus::Failed), error: Some("the disk is full".into()), ..Default::default() }).await;
    let done = rig.task("demo", "Write the page").await;
    let said = "It is in https://github.com/acme/site/pull/12 now.";
    rig.ran(&done, RunPatch { status: Some(RunStatus::Done), result: Some(said.into()), ..Default::default() }).await;
    let secret = rig.task("private", "The merger").await;
    rig.ran(&secret, RunPatch { status: Some(RunStatus::Done), result: Some("https://github.com/acme/merger/pull/1".into()), ..Default::default() }).await;
    let now = Utc::now();
    l4.outbox_pass(om::sync::Gathered { items: vec![item("ask", Class::Question, "demo"), item("hidden", Class::Question, "private")], ..Default::default() }, now).await.unwrap();

    let due = rig.preview(now).await.report.at.unwrap();
    let preview = rig.preview(due).await.report;
    assert!(preview.built && preview.channel.as_deref() == Some("mail") && preview.note.is_none());
    rig.engine.send_daily_report(due).await.unwrap();
    let [mail] = rig.server.mails().try_into().unwrap_or_else(|m: Vec<_>| panic!("{} mails", m.len()));
    assert_eq!((preview.subject.unwrap(), preview.text.unwrap().trim_end(), preview.html.unwrap().trim_end()), (mail.subject(), mail.text().as_str(), mail.html().unwrap().as_str()), "the preview is what arrives");
    let text = mail.text();
    assert!(text.lines().next().unwrap().ends_with("2 things need you, 2 tasks were finished and 1 task failed."), "{text}");
    assert!(section(&text, "WHAT NEEDS YOU").contains("• Größe of ask (demo)"), "{text}");
    let decided = section(&text, "WHAT THE MANAGER DECIDED FOR YOU");
    assert!(decided.contains("Renew the weather key (demo)\n  Dealt with.\n  Why: The key was renewed already."), "{decided}");
    assert!(decided.contains("Deploy the site (demo)\n  Answer: eu-west\n  Why: The plan names it."), "{decided}");
    assert!(section(&text, "WHAT FAILED").contains("Nightly import (demo)") && text.contains("the disk is full"), "{text}");
    let finished = section(&text, "WHAT WAS FINISHED");
    assert!(finished.contains("• Write the page") && finished.contains("https://github.com/acme/site/pull/12"), "{finished}");
    assert!(finished.contains(&format!("https://factory.example.net/#demo/proc/tasks/task/{}", done.id)), "{finished}");
    // Of the sensitive scope it counts.
    assert!(finished.contains("• private: 1 task"), "{finished}");
    for body in [&text, &mail.html().unwrap(), &mail.subject()] {
        assert!(!body.contains("merger") && !body.contains("hidden"), "{body}");
    }
}

#[tokio::test]
async fn a_failed_one_is_tried_again_and_the_next_says_that_it_did_not_arrive() {
    let rig = running(BLOCK).await;
    rig.note("A fact", Class::Report, "2026-11-01T15:00:00Z").await;
    rig.server.mode(Mode::RefusesTheText);
    // At its time, and after 1, 5 and 15 minutes. Then it is given up.
    for now in ["06:30:00", "06:30:30", "06:31:00", "06:36:00", "06:51:00"] {
        rig.report(&format!("2026-11-02T{now}Z")).await;
    }
    let failed = |journal: Vec<TaskEntry>| journal.iter().filter(|e| e.kind == "daily_report_failed").count();
    assert_eq!(failed(rig.outbox_journal().await), 4);
    let preview = rig.preview(at("2026-11-02T07:00:00Z")).await.report;
    let note = preview.note.unwrap();
    assert!(note.contains("2026-11-02, was not sent") && note.contains("554"), "{note}");
    // The same for the page, which has words of its own.
    let last = preview.last.unwrap();
    assert_eq!((last.day.to_string().as_str(), last.state, last.channel.as_deref(), preview.waiting), ("2026-11-02", om::report::State::Failed, Some("mail"), 1));
    assert!(last.error.unwrap().contains("554"));
    rig.server.mode(Mode::Takes);
    rig.report("2026-11-02T12:00:00Z").await;
    assert!(rig.reports().is_empty(), "given up is given up until the next morning");
    assert_eq!(rig.messages().await[0].state, State::Waiting, "what was for it waits for the next");

    rig.report("2026-11-03T06:30:00Z").await;
    let [next] = rig.reports().try_into().unwrap_or_else(|m: Vec<_>| panic!("{} mails", m.len()));
    assert!(next.contains("The last report, of 2 Nov, did not arrive."), "{next}");
    assert!(next.starts_with("Since Sun 1 Nov, 13:00:") && next.contains("• A fact"), "what it would have said is in this one: {next}");
    rig.report("2026-11-04T06:30:00Z").await;
    assert!(!rig.reports()[1].contains("did not arrive"), "{}", rig.reports()[1]);
}

#[tokio::test]
async fn the_second_try_is_the_one_that_arrives() {
    let rig = running(BLOCK).await;
    rig.server.mode(Mode::RefusesTheLogin);
    rig.report("2026-11-02T06:30:00Z").await;
    rig.server.mode(Mode::Takes);
    for now in ["06:30:15", "06:31:00", "06:31:15", "06:40:00"] {
        rig.report(&format!("2026-11-02T{now}Z")).await;
    }
    assert_eq!(rig.reports().len(), 1);
    assert!(!rig.reports()[0].contains("did not arrive"), "{}", rig.reports()[0]);
}

/// The owner sets the channel right at noon and wants this morning's report.
#[tokio::test]
async fn writing_the_block_again_sends_one_that_was_given_up() {
    let rig = running(BLOCK).await;
    rig.server.mode(Mode::RefusesTheText);
    for now in ["06:30:00", "06:31:00", "06:36:00", "06:51:00"] {
        rig.report(&format!("2026-11-02T{now}Z")).await;
    }
    rig.server.mode(Mode::Takes);
    rig.engine.l4_service().notifications_changed("the owner", at("2026-11-02T11:00:00Z")).await.unwrap();
    rig.report("2026-11-02T11:00:01Z").await;
    rig.report("2026-11-02T11:00:16Z").await;
    assert_eq!(rig.reports().len(), 1);
}

/// The daemon goes down after the server has the report and before anybody
/// could write so.
#[tokio::test]
async fn a_daemon_that_dies_between_the_send_and_its_record_sends_no_second_one() {
    let mut rig = running(BLOCK).await;
    rig.server.mode(Mode::Holds);
    let engine = rig.engine.clone();
    let sending = tokio::spawn(async move { engine.send_daily_report(at("2026-11-02T06:30:00Z")).await });
    while rig.server.mails().is_empty() {
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    sending.abort();
    assert!(sending.await.unwrap_err().is_cancelled());
    rig.server.mode(Mode::Takes);
    rig.restart();
    for now in ["2026-11-02T06:30:20Z", "2026-11-02T06:35:00Z", "2026-11-02T18:00:00Z"] {
        rig.report(now).await;
    }
    assert_eq!(rig.reports().len(), 1, "the one the server had");
    rig.report("2026-11-03T06:30:00Z").await;
    assert!(rig.reports()[1].contains("Nobody knows whether the last report, of 2 Nov, arrived"), "{}", rig.reports()[1]);
    assert!(rig.reports()[1].starts_with("Since yesterday 07:30:"));
}

#[tokio::test]
async fn one_the_server_had_and_did_not_confirm_is_not_sent_again() {
    let rig = running(BLOCK).await;
    rig.note("A fact", Class::Report, "2026-11-01T15:00:00Z").await;
    rig.server.mode(Mode::BreaksOff);
    rig.report("2026-11-02T06:30:00Z").await;
    rig.server.mode(Mode::Takes);
    rig.report("2026-11-02T06:40:00Z").await;
    assert_eq!(rig.reports().len(), 1);
    assert_eq!(rig.messages().await[0].state, State::Settled);
    rig.report("2026-11-03T06:30:00Z").await;
    assert!(rig.reports()[1].contains("Nobody knows whether the last report"), "{}", rig.reports()[1]);
}

#[tokio::test]
async fn a_sensitive_scopes_note_is_counted_and_stays_in_the_inbox() {
    let rig = running(BLOCK).await;
    let mut note = item("n", Class::Report, "private");
    note.source = om::SOURCE_NOTIFY.into();
    rig.engine.l4_service().queue(note, at("2026-11-01T15:00:00Z")).await.unwrap().unwrap();
    rig.report("2026-11-02T06:30:00Z").await;
    let report = rig.reports().remove(0);
    assert!(section(&report, "FOR THE RECORD").contains("• private: 1 entry"), "{report}");
    assert!(!report.contains("Größe"), "{report}");
    let message = rig.message("n").await;
    assert_eq!((message.state, message.sends), (State::Sent, 1), "its words are nowhere else");
    rig.report("2026-11-03T06:30:00Z").await;
    assert!(!rig.reports()[1].contains("FOR THE RECORD"), "but it is said once");
}

#[tokio::test]
async fn what_is_too_much_for_one_report_waits_for_the_next() {
    let rig = running(BLOCK).await;
    for n in 0..4 {
        rig.note(&format!("Long note {n}\n{}", "word ".repeat(590)), Class::Report, &format!("2026-11-01T15:0{n}:00Z")).await;
    }
    rig.report("2026-11-02T06:30:00Z").await;
    rig.report("2026-11-03T06:30:00Z").await;
    let reports = rig.reports();
    assert!(reports[0].contains("Long note 1") && !reports[0].contains("Long note 2") && reports[0].contains("2 more will be in the next report."));
    assert!(reports[1].contains("Long note 2") && reports[1].contains("Long note 3") && !reports[1].contains("Long note 1"));
}

#[tokio::test]
async fn on_a_chat_it_is_the_plain_text() {
    let rig = rig("", &BLOCK.replace("channel: mail", "channel: phone"));
    rig.report("2026-11-01T12:00:00Z").await;
    rig.report("2026-11-02T06:30:00Z").await;
    let sent = rig.bot.sent();
    assert_eq!(sent.len(), 1);
    assert!(sent[0].text().starts_with("Since yesterday 13:00:") && !sent[0].text().contains('<'), "{}", sent[0].text());
}

#[tokio::test]
async fn without_a_daily_report_in_the_block_there_is_none_and_switched_on_again_it_starts_over() {
    let none = rig("", "");
    none.report("2026-11-02T06:30:00Z").await;
    assert!(none.server.mails().is_empty() && none.outbox_journal().await.is_empty());

    let without = BLOCK.replace("  daily_report: { channel: mail, at: \"07:30\" }\n", "");
    let set = |rig: &Rig, text: &str| {
        #[derive(serde::Deserialize)]
        struct File {
            notifications: om::config::Notifications,
        }
        let request = Request::NotificationsSet { notifications: Some(serde_yaml_ng::from_str::<File>(text).unwrap().notifications), replaces: None };
        let engine = rig.engine.clone();
        async move { engine.handle(factory_core::protocol::Envelope { request, token: None }).await }
    };
    let rig = running(BLOCK).await;
    let _ = set(&rig, &without).await;
    rig.report("2026-11-02T06:30:00Z").await;
    let preview = rig.preview(at("2026-11-02T06:30:00Z")).await.report;
    assert!(!preview.built && preview.note.unwrap().contains("no daily_report:"));
    assert!(preview.last.is_none() && preview.waiting == 0);
    let _ = set(&rig, BLOCK).await;
    rig.report("2026-11-09T12:00:00Z").await;
    assert!(rig.reports().is_empty(), "not for the days between");
    rig.report("2026-11-10T06:30:00Z").await;
    assert_eq!(rig.reports().len(), 1);
    match rig.owner(Request::Notifications).await {
        Payload::Notifications { notifications } => assert!(!notifications.without_effect.contains(&"daily_report".to_string())),
        other => panic!("{other:?}"),
    }
}

/// The worker itself, once: the gathering, the pass and the report.
#[tokio::test]
async fn the_outboxs_worker_sends_it() {
    let now = Utc::now();
    let block = BLOCK.replace("  quiet_hours: { from: \"21:00\", until: \"07:00\" }\n", "");
    let rig = rig("", &block);
    rig.engine.send_daily_report(now - Duration::days(2)).await.unwrap();
    let (stop, stopped) = tokio::sync::watch::channel(false);
    let worker = tokio::spawn(crate::owner_items::run(rig.engine.clone(), stopped));
    for _ in 0..400 {
        if !rig.server.mails().is_empty() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    assert_eq!(rig.reports().len(), 1);
    stop.send(true).unwrap();
    worker.await.unwrap();
}

// ================================================================= a bridge

/// The report on a channel with a bridge, and a mail for what needs the owner.
fn on_the_mac() -> String {
    format!("{MAC}{}", BLOCK.replace("channel: mail, at", "channel: mac, at").replace("question: { channel: phone }", "question: { channel: mail }"))
}

impl Rig {
    async fn said(&self, kind: &str) -> usize {
        self.outbox_journal().await.iter().filter(|e| e.kind == kind).count()
    }

    async fn is_settled(&self, n: usize) -> bool {
        self.messages().await.iter().filter(|m| m.state == State::Settled).count() == n
    }
}

#[tokio::test]
async fn one_that_a_bridge_carries_has_gone_when_the_bridge_says_so() {
    let mut rig = running(&on_the_mac()).await;
    rig.note("A fact", Class::Report, "2026-11-01T15:00:00Z").await;
    rig.report("2026-11-02T06:30:00Z").await;
    assert_eq!((rig.said("daily_report_handed").await, rig.said("daily_report_sent").await), (1, 0), "in a queue is not sent");
    // It is in the one that waits, so the next will not have it.
    let coming = rig.preview(at("2026-11-02T06:31:00Z")).await.report;
    assert_eq!(coming.note.as_deref(), Some("the last report, of 2026-11-02, still waits for the bridge of mac"));
    assert!(!coming.text.unwrap().contains("A fact"));
    assert_eq!(coming.at, Some(at("2026-11-03T06:30:00Z")));

    rig.restart();
    rig.report("2026-11-02T06:40:00Z").await;
    let message = rig.claim().await.unwrap();
    assert!(message.text.starts_with("Since yesterday 13:00:") && message.text.contains("• A fact"), "{}", message.text);
    for (now, state, sent, settled) in [
        ("06:41:00", DeliveryState::Sent, 1, false),
        ("06:42:00", DeliveryState::Delivered, 1, true),
        ("06:43:00", DeliveryState::Read, 1, true),
    ] {
        rig.carried(&message, state).await;
        rig.report(&format!("2026-11-02T{now}Z")).await;
        assert_eq!(rig.said("daily_report_sent").await, sent, "{state:?}");
        assert!(rig.is_settled(usize::from(settled)).await, "{state:?}: its words are kept until they have arrived");
    }
    assert_eq!(rig.said("daily_report_arrived").await, 1);
    assert_eq!(rig.claim().await, None, "one a day");

    rig.report("2026-11-03T06:30:00Z").await;
    let next = rig.claim().await.unwrap().text;
    assert!(next.starts_with("Since yesterday 07:30:") && !next.contains("A fact") && !next.contains("last report"), "{next}");
}

/// The bridge was not there all day.
#[tokio::test]
async fn one_the_bridge_never_took_is_taken_back_and_said_in_the_next() {
    let rig = running(&on_the_mac()).await;
    rig.note("A fact", Class::Report, "2026-11-01T15:00:00Z").await;
    for now in ["2026-11-02T06:30:00Z", "2026-11-02T18:00:00Z", "2026-11-03T06:30:00Z", "2026-11-03T06:30:15Z"] {
        rig.report(now).await;
    }
    assert!(rig.is_settled(0).await);
    assert_eq!(rig.said("daily_report_failed").await, 1);
    let message = rig.claim().await.unwrap();
    assert!(message.text.contains("The last report, of 2 Nov, did not arrive. What it would have said is in this one."), "{}", message.text);
    assert!(message.text.starts_with("Since Sun 1 Nov, 13:00:") && message.text.contains("• A fact"), "{}", message.text);
    rig.carried(&message, DeliveryState::Delivered).await;
    assert_eq!(rig.claim().await, None, "the first does not go as well");
    rig.report("2026-11-03T06:31:00Z").await;
    assert!(rig.is_settled(1).await);
}

#[tokio::test]
async fn while_the_bridge_has_it_in_its_hands_there_is_no_second_one() {
    let rig = running(&on_the_mac()).await;
    rig.report("2026-11-02T06:30:00Z").await;
    let message = rig.claim().await.unwrap();
    rig.report("2026-11-03T06:30:00Z").await;
    assert_eq!(rig.said("daily_report_handed").await, 1, "it may be going this moment");
    rig.carried(&message, DeliveryState::Sent).await;
    // Nothing more was heard of it: the next is not held up by that.
    rig.report("2026-11-03T06:30:15Z").await;
    let next = rig.claim().await.unwrap().text;
    assert!(next.starts_with("Since yesterday 07:30:") && !next.contains("last report"), "{next}");
}

/// The bridge took it and was never heard of again.
#[tokio::test]
async fn one_the_bridge_may_have_sent_is_not_sent_again_and_the_next_says_that_nobody_knows() {
    let rig = running(&on_the_mac()).await;
    rig.report("2026-11-02T06:30:00Z").await;
    let long_ago = Utc::now() - Duration::minutes(10);
    rig.engine.l2.channels.bridged.queue.claim("mac", "b0", false, long_ago).await.unwrap().unwrap();
    rig.report("2026-11-03T06:30:00Z").await;
    let next = rig.claim().await.unwrap().text;
    assert!(next.contains("Nobody knows whether the last report, of 2 Nov, arrived"), "{next}");
    assert!(next.starts_with("Since yesterday 07:30:"), "{next}");
    assert_eq!(rig.claim().await.unwrap().text, next, "and there is only this one");
}

#[tokio::test]
async fn one_that_could_not_be_delivered_is_written_anew() {
    let rig = running(&on_the_mac()).await;
    rig.note("A fact", Class::Report, "2026-11-01T15:00:00Z").await;
    rig.report("2026-11-02T06:30:00Z").await;
    let first = rig.claim().await.unwrap();
    rig.carried(&first, DeliveryState::Sent).await;
    rig.report("2026-11-02T06:30:30Z").await;
    rig.carried(&first, DeliveryState::Failed).await;
    rig.report("2026-11-02T06:30:45Z").await;
    assert!(rig.claim().await.is_none() && rig.is_settled(0).await);
    let note = rig.preview(at("2026-11-02T06:30:50Z")).await.report.note.unwrap();
    assert!(note.contains("was not sent: the send command ended with exit status 1"), "{note}");

    rig.report("2026-11-02T06:31:00Z").await;
    let second = rig.claim().await.unwrap();
    assert!(second.id != first.id && second.text.contains("• A fact") && !second.text.contains("last report"), "{}", second.text);
    rig.carried(&second, DeliveryState::Delivered).await;
    rig.report("2026-11-02T06:32:00Z").await;
    assert!(rig.is_settled(1).await && rig.claim().await.is_none());
}

#[tokio::test]
async fn one_that_waits_for_a_bridge_goes_the_new_way_when_the_channel_is_changed() {
    let rig = running(&on_the_mac()).await;
    rig.report("2026-11-02T06:30:00Z").await;
    let Payload::Notifications { notifications } = rig.owner(Request::Notifications).await else { panic!() };
    let mut block = notifications.notifications.unwrap();
    block.daily_report.as_mut().unwrap().channel = "mail".into();
    rig.owner(Request::NotificationsSet { notifications: Some(block.clone()), replaces: None }).await;
    rig.report("2026-11-02T06:31:00Z").await;
    rig.report("2026-11-02T06:31:15Z").await;
    assert_eq!(rig.reports().len(), 1);
    assert!(rig.claim().await.is_none());

    // And switched off, nothing of it is left for the bridge.
    block.daily_report.as_mut().unwrap().channel = "mac".into();
    rig.owner(Request::NotificationsSet { notifications: Some(block.clone()), replaces: None }).await;
    rig.report("2026-11-03T06:30:00Z").await;
    block.daily_report = None;
    rig.owner(Request::NotificationsSet { notifications: Some(block), replaces: None }).await;
    rig.report("2026-11-03T06:30:15Z").await;
    assert!(rig.claim().await.is_none());
}

/// A bridge takes 8,000 characters, and refuses more.
#[tokio::test]
async fn on_a_bridge_a_long_day_is_cut_to_what_goes_there() {
    let rig = running(&on_the_mac()).await;
    for n in 0..3 {
        rig.note(&format!("Long note {n}\n{}", "word ".repeat(590)), Class::Report, &format!("2026-11-01T15:0{n}:00Z")).await;
    }
    let asks: Vec<_> = (0..12)
        .map(|n| {
            let mut asks = item(&format!("q{n}"), Class::Question, "demo");
            (asks.title, asks.text, asks.recommendation) = ("A long title ".repeat(9), "text ".repeat(60), Some("do it ".repeat(40)));
            asks
        })
        .collect();
    rig.pass(&asks, "2026-11-01T20:30:00Z").await;
    rig.report("2026-11-02T06:30:00Z").await;
    let text = rig.claim().await.expect("it is taken").text;
    assert!(text.chars().count() <= 8_000);
    assert!(text.contains("12 things need you") && section(&text, "WHAT NEEDS YOU").contains("and 7 more"), "{text}");
    assert!(text.contains("Long note 0") && text.contains("2 more will be in the next report."), "{text}");
}

/// Also when nothing but the report uses its channel.
#[tokio::test]
async fn a_bridge_that_is_silent_is_in_what_needs_the_owner() {
    let rig = running(&on_the_mac()).await;
    let started = at("2026-11-02T06:00:00Z");
    for minutes in 0..=16 {
        let now = started + Duration::minutes(minutes);
        let gathered = rig.engine.owner_items(false, now).await;
        rig.engine.l4_service().outbox_pass(gathered, now).await.unwrap();
    }
    assert_eq!(rig.message("bridge:").await.class, Class::Urgent);
    rig.report("2026-11-02T06:30:00Z").await;
    let text = rig.claim().await.unwrap().text;
    let needs = section(&text, "WHAT NEEDS YOU");
    assert!(needs.contains("• Urgent: The bridge of mac is silent") && needs.contains("factory bridge imessage --channel mac\n"), "{needs}");
}

// ======================================================= beside everything else

/// The worker itself, with a mail server that has the report and says
/// nothing: what is urgent arrives meanwhile.
#[tokio::test]
async fn a_mail_server_that_hangs_holds_up_nothing_but_the_report() {
    let block = BLOCK.replace("  quiet_hours: { from: \"21:00\", until: \"07:00\" }\n", "");
    let rig = rig("", &block);
    rig.engine.send_daily_report(Utc::now() - Duration::days(2)).await.unwrap();
    rig.server.mode(Mode::Holds);
    let (stop, stopped) = tokio::sync::watch::channel(false);
    let worker = tokio::spawn(crate::owner_items::run(rig.engine.clone(), stopped));
    let soon = || tokio::time::sleep(std::time::Duration::from_millis(25));
    for _ in 0..400 {
        if !rig.server.mails().is_empty() {
            break;
        }
        soon().await;
    }
    assert_eq!(rig.server.mails().len(), 1, "the report is under way");
    rig.engine.l4_service().notify_owner(&Caller::Owner, "The disk is full".into(), Some(Class::Urgent), None, Utc::now()).await.unwrap();
    for _ in 0..400 {
        if !rig.bot.sent().is_empty() {
            break;
        }
        soon().await;
    }
    assert!(rig.bot.sent()[0].text().contains("The disk is full"));
    assert_eq!((rig.server.mails().len(), rig.said("daily_report_sent").await), (1, 0), "and no second one was begun");
    stop.send(true).unwrap();
    worker.await.unwrap();
}

/// The report was switched off while the server had it.
#[tokio::test]
async fn one_that_ends_after_it_was_switched_off_leaves_no_row() {
    let rig = running(BLOCK).await;
    rig.server.mode(Mode::Holds);
    let engine = rig.engine.clone();
    let sending = tokio::spawn(async move { engine.send_daily_report(at("2026-11-02T06:30:00Z")).await });
    while rig.server.mails().is_empty() {
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    // As the settings do it, which do not wait for the server either.
    let Payload::Notifications { notifications } = rig.owner(Request::Notifications).await else { panic!() };
    let block = om::config::Notifications { daily_report: None, ..notifications.notifications.unwrap() };
    rig.owner(Request::NotificationsSet { notifications: Some(block), replaces: None }).await;
    rig.report("2026-11-02T06:30:30Z").await;
    assert!(!sending.is_finished());
    rig.server.hang_up();
    sending.await.unwrap().unwrap();
    assert!(rig.engine.l4.outbox.store.reports(5).await.unwrap().is_empty(), "switched on again it starts over");
}

// =============================================================== acceptance 9

#[derive(Clone, Default)]
struct Log(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for Log {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// A report refused, sent and not confirmed, and a message as a mail: then
/// everything that was written down, searched for what was said and for both
/// addresses and the login.
#[tokio::test]
async fn neither_the_journal_nor_the_log_says_what_a_mail_said_or_to_whom() {
    let log = Log::default();
    let writer = log.clone();
    let subscriber = tracing_subscriber::fmt().with_max_level(tracing::Level::TRACE).with_writer(move || writer.clone()).finish();
    // See `outbox_tests.rs`: with one subscriber only, another thread could
    // switch a line off for this one.
    let _second = tracing::Dispatch::new(tracing::subscriber::NoSubscriber::default());
    let _here = tracing::subscriber::set_default(subscriber);

    let rig = running(&BLOCK.replace("question: { channel: phone }", "question: { channel: mail }")).await;
    rig.note("MARKERNOTE\nMARKERLINE", Class::Report, "2026-11-01T15:00:00Z").await;
    let mut asked = item("q", Class::Question, "demo");
    asked.title = "MARKERTITLE".into();
    asked.text = "MARKERTEXT".into();
    for (mode, now) in [(Mode::RefusesTheAddress, "06:30"), (Mode::RefusesTheLogin, "06:31"), (Mode::BreaksOff, "06:36")] {
        rig.server.mode(mode);
        let now = format!("2026-11-02T{now}:00Z");
        rig.pass(std::slice::from_ref(&asked), &now).await;
        rig.report(&now).await;
    }
    rig.preview(at("2026-11-02T07:00:00Z")).await;
    let arrived = rig.reports().join("\n");
    assert!(arrived.contains("MARKERNOTE") && arrived.contains("MARKERTEXT"), "{arrived}");

    let journal = rig.journal_text();
    assert!(journal.contains("daily_report_sent") && journal.contains("daily_report_failed") && journal.contains("\"unconfirmed\":true"), "{journal}");
    let log = String::from_utf8_lossy(&log.0.lock().unwrap()).into_owned();
    assert!(log.contains("the daily report was not sent"), "this listens to nothing: {log}");
    for (name, text) in [("the journal", &journal), ("the log", &log)] {
        for secret in ["MARKER", "markerdomain", "factory-login", "nothing needs you", "things need you"] {
            let at = text.find(secret).map(|at| text[text.floor_char_boundary(at.saturating_sub(200))..].chars().take(300).collect::<String>());
            assert!(at.is_none(), "{secret} is in {name}: {at:?}");
        }
    }
}
