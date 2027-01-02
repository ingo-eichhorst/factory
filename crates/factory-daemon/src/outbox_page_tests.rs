//! What the Notifications page reads and writes (`#463`), over HTTP as it does:
//! a changed block that is used at once, one that somebody else changed first,
//! what a refusal says, the messages and their metrics. The outbox's own rig,
//! so time is an argument and nothing leaves this machine.

use crate::interfaces::http::tests::request;
use crate::outbox_tests::{item, rig, rig_changed, rig_with, Rig};
use chrono::{DateTime, Duration, Utc};
use factory_process::operations::Action;
use factory_process::owner_messages::manager::{Outcome, Undecided};
use factory_process::owner_messages::{report, Class, State};
use serde_json::{json, Value};

/// No quiet hours and no set times: what is due is due at any hour, so these
/// tests may run on the real day, which the metrics read.
const ROUTES: &str = "\
notifications:
  routes:
    urgent: { channel: phone, fallback: spare }
    question: { channel: phone }
    update: { channel: phone, send: now }
";

impl Rig {
    async fn get(&self, path: &str) -> Value {
        let (status, answer) = request(self.engine.clone(), "GET", path, None).await;
        assert_eq!(status, 200, "{path}: {answer}");
        answer["data"].clone()
    }

    async fn put(&self, notifications: &Value, replaces: &str) -> (u16, Value) {
        let body = json!({ "notifications": notifications, "replaces": replaces }).to_string();
        request(self.engine.clone(), "PUT", "/api/notifications", Some(&body)).await
    }

    /// The block as the page has it, and the version it began from.
    async fn block(&self) -> (Value, String) {
        let view = self.get("/api/notifications").await["notifications"].clone();
        (view["notifications"].clone(), view["version"].as_str().unwrap().to_string())
    }
}

/// Acceptance 7, as the page does it: another channel for questions, saved, and
/// the next question goes there. Nothing is restarted.
#[tokio::test]
async fn a_channel_picked_on_the_page_has_the_next_question() {
    let rig = rig(ROUTES);
    let question = |key: &str| item(key, Class::Question, "2026-11-02T09:00:00Z");
    rig.pass(&[question("one")], "2026-11-02T09:00:00Z").await;
    assert_eq!((rig.phone().len(), rig.spare().len()), (1, 0));

    let (mut block, version) = rig.block().await;
    block["routes"]["question"]["channel"] = json!("spare");
    let (status, answer) = rig.put(&block, &version).await;
    assert_eq!(status, 200, "{answer}");
    let view = &answer["data"]["notifications"];
    assert_eq!(view["notifications"], block);
    assert_ne!(view["version"].as_str().unwrap(), version, "another block has another name");

    rig.pass(&[question("one"), question("two")], "2026-11-02T10:00:00Z").await;
    assert_eq!((rig.phone().len(), rig.spare().len()), (1, 1));
}

#[tokio::test]
async fn a_block_somebody_else_changed_since_is_not_overwritten() {
    let rig = rig(ROUTES);
    let (block, version) = rig.block().await;
    let mut theirs = block.clone();
    theirs["language"] = json!("de");
    assert_eq!(rig.put(&theirs, &version).await.0, 200);

    let written = rig.config_text();
    let mut mine = block.clone();
    mine["timezone"] = json!("Europe/Berlin");
    let (status, answer) = rig.put(&mine, &version).await;
    assert_eq!((status, answer["message"].as_str()), (400, Some("invalid request: notifications: was changed by somebody else meanwhile; nothing was written")));
    // Nor is it switched off over their heads.
    assert_eq!(rig.put(&Value::Null, &version).await.0, 400);
    assert_eq!(rig.config_text(), written);
    assert_eq!(rig.block().await.0, theirs);

    // From what is there now it goes.
    let now = rig.block().await.1;
    assert_eq!(rig.put(&mine, &now).await.0, 200);
    assert_eq!(rig.block().await.0["timezone"], "Europe/Berlin");
}

/// An edit of the file is somebody's too, and the daemon has not read it.
#[tokio::test]
async fn a_block_edited_in_the_file_since_the_start_is_not_overwritten() {
    let rig = rig(ROUTES);
    let (mut block, version) = rig.block().await;
    let edited = rig.config_text().replace("question: { channel: phone }", "question: { channel: spare }");
    std::fs::write(rig.root.join(".factory/config.yaml"), &edited).unwrap();
    block["language"] = json!("de");
    let (status, answer) = rig.put(&block, &version).await;
    let message = answer["message"].as_str().unwrap();
    assert!(status == 400 && message.contains("the file was edited since the daemon started") && message.contains("Restart"), "{answer}");
    assert_eq!(rig.config_text(), edited);
}

/// What the form is told about a block that cannot hold. The same cases tell
/// `ui/tests/notifications.test.js` which field each of them stands at: a
/// changed wording fails here first, and then there.
#[tokio::test]
async fn a_refusal_says_what_the_form_reads_from_it() {
    let rig = rig(ROUTES);
    let before = rig.config_text();
    let version = rig.block().await.1;
    let cases: Vec<Value> = serde_json::from_str(include_str!("../../../ui/tests/fixtures/notification-refusals.json")).unwrap();
    let mut wrong = Vec::new();
    for case in &cases {
        let (status, answer) = rig.put(&case["notifications"], &version).await;
        assert_eq!(status, 400, "{case} was taken: {answer}");
        if answer["message"] != case["says"] {
            wrong.push(format!("{}: {}", case["what"], answer["message"]));
        }
    }
    assert!(wrong.is_empty(), "the daemon says something else now; put it into the fixture:\n{}", wrong.join("\n"));
    assert_eq!(rig.config_text(), before);
}

#[tokio::test]
async fn the_page_has_what_a_form_needs_and_says_what_is_default() {
    let manager = "daemon: { power_assertion: false, orchestrator: { enabled: true, agent: manager, exclude: [private] } }\nscope: { id: company-id, name: company, agent: { harness: shell, name: manager } }";
    let rig = rig_with(ROUTES, |text| text.replace("daemon: { power_assertion: false }", manager));
    let view = rig.get("/api/notifications").await["notifications"].clone();
    let choices = &view["choices"];
    assert_eq!((choices["burst"].clone(), choices["batch"].clone(), choices["sensitive"].clone()), (json!(3), json!("15m"), json!(["private"])));
    let of = |class: &str| choices["defaults"].as_array().unwrap().iter().find(|d| d["class"] == class).unwrap().clone();
    assert_eq!((of("urgent")["quiet_hours"].clone(), of("urgent")["repeat"].clone()), (json!("ignore"), json!({ "every": "1h", "max": 3 })));
    assert_eq!((of("update")["send"].clone(), of("question")["repeat"].clone()), (json!({ "at": ["12:00", "18:00"] }), Value::Null));
    assert!(choices["kinds"].as_array().unwrap().contains(&json!("failed_exhausted")) && choices["sources"].as_array().unwrap().contains(&json!("notify")));
    let phone = &view["channels"][0];
    assert_eq!((phone["name"].as_str(), phone["inbound"].as_bool(), phone["buttons"].as_bool(), phone["files"].as_bool()), (Some("phone"), Some(true), Some(true), Some(true)));
    assert_eq!((view["channels"][1]["buttons"].as_bool(), view["channels"][1]["sensitive"].as_str()), (Some(false), Some("reduced")), "{view}");
    assert!(!view.to_string().contains(&crate::outbox_tests::PHONE.to_string()), "nobody is told whose it is");
}

#[tokio::test]
async fn the_messages_are_newest_first_by_page_and_one_has_all_that_was_sent_of_it() {
    let rig = rig(ROUTES);
    let first = item("first", Class::Question, "2026-11-02T09:00:00Z");
    let second = item("second", Class::Urgent, "2026-11-02T10:00:00Z");
    let third = item("third", Class::Update, "2026-11-02T11:00:00Z");
    rig.pass(std::slice::from_ref(&first), "2026-11-02T09:00:00Z").await;
    rig.pass(&[first.clone(), second.clone()], "2026-11-02T10:00:00Z").await;
    // The urgent one is said again an hour later, on the other channel: the
    // first does not take it.
    rig.bot.close(&[crate::outbox_tests::PHONE]);
    rig.pass(&[second.clone(), third.clone()], "2026-11-02T11:00:00Z").await;
    let keys = |answer: &Value| answer["messages"].as_array().unwrap().iter().map(|m| m["item"]["key"].as_str().unwrap().to_string()).collect::<Vec<_>>();
    let all = rig.get("/api/owner-messages?show=all").await;
    assert_eq!((keys(&all), all["total"].as_u64()), (vec!["third".into(), "second".into(), "first".into()], Some(3)));
    let page = rig.get("/api/owner-messages?show=all&limit=1").await;
    assert_eq!((keys(&page), page["total"].as_u64()), (vec!["third".to_string()], Some(3)));
    assert_eq!(keys(&rig.get("/api/owner-messages?show=settled").await), ["first"]);
    assert_eq!(keys(&rig.get("/api/owner-messages?show=open&class=urgent").await), ["second"]);

    let id = all["messages"][1]["id"].as_str().unwrap();
    let one = rig.get(&format!("/api/owner-messages/{id}")).await;
    assert_eq!(one["message"]["item"]["key"], "second");
    let mut sends: Vec<_> = one["sends"].as_array().unwrap().iter().map(|s| (s["reminder"].as_u64().unwrap(), s["channel"].as_str().unwrap(), s["state"].as_str().unwrap(), s["instead_of"].as_str())).collect();
    sends.sort();
    assert_eq!(sends, [(0, "phone", "sent", None), (1, "phone", "failed", None), (1, "spare", "sent", Some("phone"))], "{one}");

    let (status, answer) = request(rig.engine.clone(), "GET", "/api/owner-messages/nothing", None).await;
    assert!(status == 400 && answer["message"].as_str().unwrap().contains("no message"), "{answer}");
    let (status, _) = request(rig.engine.clone(), "GET", "/api/owner-messages?show=loud", None).await;
    assert_eq!(status, 400);
}

/// The page sorts nothing itself: what the manager had first was reported
/// before the one that came meanwhile, and stands below it.
#[tokio::test]
async fn a_message_the_manager_had_stands_where_it_was_reported() {
    let rig = rig(ROUTES);
    rig.pass(&[item("meanwhile", Class::Urgent, "2026-11-02T09:30:00Z")], "2026-11-02T09:30:00Z").await;
    let mut escalated = rig.message("meanwhile").await;
    (escalated.id, escalated.item.key, escalated.created_at) = ("escalated".into(), "escalated".into(), "2026-11-02T09:00:00Z".parse().unwrap());
    escalated.give_to_manager(escalated.created_at);
    let over: DateTime<Utc> = "2026-11-02T10:00:00Z".parse().unwrap();
    escalated.end_turn(Outcome::Undecided { at: over, because: Undecided::TimeUp }, over);
    rig.engine.l4.outbox.store.write(vec![escalated]).await.unwrap();
    let all = rig.get("/api/owner-messages?show=all").await;
    let listed: Vec<_> = all["messages"].as_array().unwrap().iter().map(|m| (m["item"]["key"].as_str().unwrap(), m["created_at"].as_str().unwrap())).collect();
    assert_eq!(listed, [("meanwhile", "2026-11-02T09:30:00Z"), ("escalated", "2026-11-02T10:00:00Z")]);
}

#[tokio::test]
async fn a_test_goes_to_the_channel_that_was_picked() {
    let rig = rig(ROUTES);
    let body = json!({ "class": "question", "channel": "spare" }).to_string();
    let (status, answer) = request(rig.engine.clone(), "POST", "/api/notifications/test", Some(&body)).await;
    assert!(status == 200 && answer["data"]["test"]["sent"] == true && answer["data"]["test"]["channel"] == "spare", "{answer}");
    assert_eq!((rig.phone().len(), rig.spare().len()), (0, 1));
    let (status, answer) = request(rig.engine.clone(), "POST", "/api/notifications/test", Some(&body.replace("spare", "pager"))).await;
    assert!(status == 400 && answer["message"].as_str().unwrap().contains("pager"), "{answer}");
}

/// From what happened to the numbers on Improvement > Metrics: two questions
/// that arrived, one of them answered after twenty minutes, and a channel that
/// did not work once.
#[tokio::test]
async fn what_happened_to_the_messages_is_what_the_metrics_say() {
    let rig = rig_changed(ROUTES, |text| text, |_, config| {
        config.scopes.push(serde_yaml_ng::from_str("id: company-id\nname: company\npath: .\nruntime: quiet\n").unwrap());
    });
    let start = Utc::now() - Duration::days(4);
    let later = |minutes: i64| start + Duration::minutes(minutes);
    let asked = |key: &str, class: Class, since: DateTime<Utc>| {
        let mut asked = item(key, class, "2026-11-02T09:00:00Z");
        asked.since = since;
        asked.actions = vec![Action::Answer];
        asked
    };
    let one = asked("one", Class::Question, start);
    let two = asked("two", Class::Question, start);
    rig.pass_at(&[one.clone(), two.clone()], start).await;
    let mut answered = rig.message("one").await;
    answered.state = State::Answered;
    answered.settled_by = Some("the owner".into());
    answered.answered_at = Some(later(20));
    rig.engine.l4.outbox.store.write(vec![answered]).await.unwrap();
    rig.bot.close(&[crate::outbox_tests::PHONE]);
    rig.pass_at(&[one, two, asked("three", Class::Urgent, start)], later(30)).await;
    // And a daily report that was given up, the day after one that went.
    for (day, state) in [(0, report::State::Sent), (1, report::State::Failed)] {
        let at = start + Duration::days(day);
        rig.engine.l4.outbox.store.write_report(report::Row::new(at.date_naive(), state, at, json!({}))).await.unwrap();
    }

    let ids = "owner_messages_per_day.question,owner_messages_per_day.urgent,owner_answer_time_p50,owner_delivery_gaps,owner_manager_share";
    let answer = rig.get(&format!("/api/metrics?ids={ids}")).await;
    let value = |id: &str| answer["values"].as_array().unwrap().iter().find(|v| v["id"] == id).unwrap().clone();
    let per_day = value("owner_messages_per_day.question");
    assert!((per_day["value"].as_f64().unwrap() - 0.5).abs() < 0.01 && per_day["reason"].as_str().unwrap().contains("4 days"), "{per_day}");
    assert!((value("owner_messages_per_day.urgent")["value"].as_f64().unwrap() - 0.25).abs() < 0.01);
    assert_eq!(value("owner_answer_time_p50")["value"], json!(1200.0));
    assert_eq!(value("owner_delivery_gaps")["value"], json!(2.0), "the channel, and the report");
    assert!(value("owner_manager_share")["value"].is_null(), "nobody gave the manager anything");
    // Two weeks are not on record: unknown, and not two questions in them.
    let fortnight = rig.get("/api/metrics?ids=owner_delivery_gaps&window=14d").await;
    assert!(fortnight["values"][0]["value"].is_null() && fortnight["values"][0]["reason"].as_str().unwrap().contains("not known"), "{fortnight}");

    // And on the company's page of them, without the page knowing them.
    let listed = |answer: &Value| answer["rows"].as_array().into_iter().flatten().filter(|r| r["id"].as_str().unwrap().starts_with("owner_")).count();
    assert_eq!(listed(&rig.get("/api/metrics?scope=company").await), 8);
    assert_eq!(listed(&rig.get("/api/metrics?scope=demo").await), 0, "there is one outbox, and it is the company's");
    let (_, version) = rig.block().await;
    assert_eq!(rig.put(&Value::Null, &version).await.0, 200);
    assert_eq!(listed(&rig.get("/api/metrics?scope=company").await), 0);
}
