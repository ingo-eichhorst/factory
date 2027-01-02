//! A channel with a bridge (`#463`), from the outbox to the bridge's three
//! requests and back: what it is handed, what its reports do to a message,
//! and what an answer on it settles. The bridge here is the test itself; the
//! real one has its own (`factory-cli`), and both together have
//! `tests/imessage_bridge_e2e.rs`. Time is an argument.

use crate::interfaces::telegram::engine_tests::{reply, wait_for};
use crate::outbox_tests::{at, item, rig, rig_with, texts, Log, Rig};
use chrono::{DateTime, Duration, Utc};
use factory_core::choice::Choice;
use factory_core::protocol::{NotifyOutcome, Payload, ReplyOutcome, Request, Response};
use factory_core::run::{BlockSource, Run, RunPatch, RunStatus};
use factory_core::task::{Task, TaskEntry};
use factory_environment::channel_queue::{ChannelClaim, ClaimedMessage};
use factory_kernel::DeliveryState;
use factory_process::owner_messages::{self as om, Class, State, OUTBOX_JOURNAL};

/// Telegram's side of these: the fallback.
const PHONE: i64 = crate::outbox_tests::PHONE;
const OWNER: &str = "owner@example.com";

/// The channel `mac`, whose messages a bridge fetches, for every class, with
/// the phone behind it.
const ROUTES: &str = "\
- { name: mac, kind: imessage, to: { from: command, run: 'printf owner@example.com' } }
notifications:
  timezone: Europe/Berlin
  link_base: https://factory.example.net
  sensitive: [private]
  routes:
    urgent: { channel: mac, fallback: phone, fallback_after: 10m, repeat: { every: 1h, max: 2 } }
    question: { channel: mac, fallback: phone }
    update: { channel: mac, send: { at: [\"12:00\"] } }
";

impl Rig {
    /// One call of the bridge.
    async fn claim(&self) -> ChannelClaim {
        match self.owner(Request::ChannelClaim { channel: "mac".into(), bridge: "b1".into(), problem: None }).await {
            Payload::ChannelClaimed { claim } => claim,
            other => panic!("{other:?}"),
        }
    }

    /// Everything that waits for the bridge, each sent as `guid-<n>` from `first` on.
    async fn carry(&self, first: usize) -> Vec<String> {
        let mut texts = Vec::new();
        while let Some(message) = self.claim().await.message {
            self.report(&message, DeliveryState::Sent, Some(&format!("guid-{}", first + texts.len()))).await;
            texts.push(message.text);
        }
        texts
    }

    async fn report(&self, message: &ClaimedMessage, state: DeliveryState, guid: Option<&str>) {
        let error = (state == DeliveryState::Failed).then(|| "the send command ended with exit status 1".to_string());
        self.owner(Request::ChannelReport { channel: "mac".into(), id: message.id.clone(), state, channel_id: guid.map(Into::into), error }).await;
    }

    fn on_the_phone(&self) -> Vec<String> {
        texts(&self.bot.sent(), PHONE)
    }
}

fn later(from: &str, minutes: i64) -> DateTime<Utc> {
    at(from) + Duration::minutes(minutes)
}

#[tokio::test]
async fn what_the_bridge_reports_is_what_the_message_says_and_read_ends_the_reminders() {
    let rig = rig(ROUTES);
    const NOW: &str = "2026-11-02T09:00:00Z";
    let down = item("server:web:prod", Class::Urgent, NOW);
    let pass = |minutes: i64| rig.pass_at(std::slice::from_ref(&down), later(NOW, minutes));
    pass(0).await;
    let waiting = rig.message("server:").await;
    assert_eq!((waiting.state, waiting.sends), (State::Waiting, 0), "queued is not sent");
    let claim = rig.claim().await;
    assert_eq!(claim.to, OWNER);
    let message = claim.message.unwrap();
    assert!(message.text.contains("title of server:web:prod") && message.text.ends_with("https://factory.example.net/#demo/proc/environments"), "{}", message.text);

    for (minutes, report, state, guid) in [
        (1, DeliveryState::Sent, State::Sent, None),
        (2, DeliveryState::Delivered, State::Delivered, Some("guid-1")),
        (3, DeliveryState::Read, State::Read, Some("guid-1")),
    ] {
        rig.report(&message, report, guid).await;
        pass(minutes).await;
        assert_eq!(rig.message("server:").await.state, state);
    }
    for minutes in [61, 121, 181] {
        pass(minutes).await;
    }
    assert_eq!(rig.claim().await.message, None, "read: no reminder");
    assert!(rig.on_the_phone().is_empty());
    assert_eq!(
        rig.kinds(OUTBOX_JOURNAL).await,
        ["owner_message_queued", "owner_message_handed", "owner_message_sent", "owner_message_arrived", "owner_message_arrived"]
    );
}

/// What the Notifications page and the metrics say of it later: when it first
/// went, was read and answered, and that the bridge was late with one.
#[tokio::test]
async fn when_it_went_was_read_and_was_late_is_written_down_as_it_happens() {
    let rig = rig(ROUTES);
    const NOW: &str = "2026-11-02T09:00:00Z";
    let (one, two) = (item("server:one:prod", Class::Urgent, NOW), item("server:two:prod", Class::Question, NOW));
    let pass = |minutes: i64, items: Vec<om::OwnerItem>| {
        let rig = &rig;
        async move { rig.pass_at(&items, later(NOW, minutes)).await }
    };
    pass(0, vec![one.clone()]).await;
    assert_eq!(rig.message("server:one").await.first_sent_at, None, "queued is not sent");
    let message = rig.claim().await.message.unwrap();
    rig.report(&message, DeliveryState::Sent, Some("guid-1")).await;
    pass(1, vec![one.clone()]).await;
    let sent = rig.message("server:one").await.first_sent_at;
    assert!(sent.is_some());
    rig.report(&message, DeliveryState::Read, Some("guid-1")).await;
    pass(2, vec![one.clone(), two.clone()]).await;
    let read = rig.message("server:one").await;
    assert!(read.read_at.is_some() && read.first_sent_at == sent, "{read:?}");

    // Nobody fetches the second.
    for minutes in [11, 12, 13] {
        pass(minutes, vec![one.clone(), two.clone()]).await;
    }
    let late = rig.message("server:two").await;
    let Payload::OwnerMessage { sends, .. } = rig.owner(Request::OwnerMessage { id: late.id.clone() }).await else { panic!() };
    let on = |channel: &str| sends.iter().find(|s| s.channel == channel).unwrap_or_else(|| panic!("{channel}: {sends:?}"));
    assert_eq!(on("mac").late_at, Some(later(NOW, 12)));
    assert_eq!((on("phone").instead_of.as_deref(), late.first_sent_at), (Some("mac"), Some(on("phone").at)));
}

/// A test on a channel with a bridge is not sent when it is asked for; the
/// page asks what became of it.
#[tokio::test]
async fn a_test_says_later_what_became_of_it() {
    let rig = rig(ROUTES);
    let Payload::NotificationsTest { test } = rig.owner(Request::NotificationsTest { class: Class::Update, channel: Some("mac".into()) }).await else { panic!() };
    let id = test.delivery.clone().expect("a queued test has a name");
    let asked = || async {
        let Payload::NotificationsTested { delivery } = rig.owner(Request::NotificationsTested { delivery: id.clone() }).await else { panic!() };
        delivery.map(|d| d.state)
    };
    assert_eq!(asked().await, Some(DeliveryState::Queued));
    let message = rig.claim().await.message.unwrap();
    rig.report(&message, DeliveryState::Sent, Some("guid-1")).await;
    assert_eq!(asked().await, Some(DeliveryState::Sent));
    rig.report(&message, DeliveryState::Delivered, Some("guid-1")).await;
    assert_eq!(asked().await, Some(DeliveryState::Delivered));
    let Payload::NotificationsTested { delivery } = rig.owner(Request::NotificationsTested { delivery: "another".into() }).await else { panic!() };
    assert_eq!(delivery, None);
    // The page shows whether the bridge is there.
    let Payload::Notifications { notifications } = rig.owner(Request::Notifications).await else { panic!() };
    let bridge = |name: &str| notifications.channels.iter().find(|c| c.name == name).unwrap().bridge.clone();
    assert!(bridge("mac").is_some() && bridge("phone").is_none());
}

#[tokio::test]
async fn with_no_bridge_the_fallback_has_it_after_ten_minutes_and_it_arrives_once() {
    let rig = rig(ROUTES);
    const NOW: &str = "2026-11-02T09:00:00Z";
    let down = item("server:web:prod", Class::Urgent, NOW);
    let pass = |minutes: i64| rig.pass_at(std::slice::from_ref(&down), later(NOW, minutes));
    for minutes in [0, 5, 9] {
        pass(minutes).await;
    }
    assert!(rig.on_the_phone().is_empty());
    for minutes in [10, 11, 30] {
        pass(minutes).await;
    }
    let there = rig.on_the_phone();
    assert_eq!(there.len(), 1, "{there:?}");
    assert!(there[0].contains("title of server:web:prod") && there[0].contains("The channel mac did not work"), "{}", there[0]);
    assert_eq!(rig.claim().await.message, None, "a bridge that comes back does not send it a second time");
    let message = rig.message("server:").await;
    assert_eq!((message.state, message.channel.as_deref(), message.sends), (State::Sent, Some("phone"), 1));

    // The reminder is a send of its own: the bridge first, and again.
    pass(71).await;
    assert!(rig.claim().await.message.unwrap().text.contains("Reminder 1"));
}

#[tokio::test]
async fn a_failed_send_goes_to_the_fallback_at_once_and_so_does_one_the_app_could_not_deliver() {
    let rig = rig(ROUTES);
    const NOW: &str = "2026-11-02T09:00:00Z";
    let items = [item("server:a:prod", Class::Urgent, NOW), item("server:b:prod", Class::Question, NOW)];
    let pass = |minutes: i64| rig.pass_at(&items, later(NOW, minutes));
    pass(0).await;
    let first = rig.claim().await.message.unwrap();
    rig.report(&first, DeliveryState::Failed, None).await;
    pass(1).await;
    assert_eq!(rig.on_the_phone().len(), 1);

    let second = rig.claim().await.message.unwrap();
    rig.report(&second, DeliveryState::Sent, Some("guid-2")).await;
    pass(2).await;
    assert_eq!(rig.message("server:b").await.state, State::Sent);
    rig.report(&second, DeliveryState::Failed, Some("guid-2")).await;
    pass(3).await;
    let there = rig.on_the_phone();
    assert_eq!(there.len(), 2, "{there:?}");
    assert!(!there[1].contains("Reminder"), "the first one never arrived: {}", there[1]);
    let message = rig.message("server:b").await;
    assert_eq!((message.sends, message.channel.as_deref()), (1, Some("phone")));
}

#[tokio::test]
async fn what_the_bridge_has_in_its_hands_is_waited_for_and_not_sent_twice() {
    let rig = rig(ROUTES);
    // The lease is the real clock's: what the bridge took a moment ago.
    let now = Utc::now();
    let down = item("server:web:prod", Class::Urgent, "2026-11-02T09:00:00Z");
    let pass = |minutes: i64| rig.pass_at(std::slice::from_ref(&down), now + Duration::minutes(minutes));
    pass(0).await;
    let message = rig.claim().await.message.unwrap();
    pass(11).await;
    assert!(rig.on_the_phone().is_empty(), "the bridge may be sending it this moment");
    rig.report(&message, DeliveryState::Sent, Some("guid-1")).await;
    pass(12).await;
    assert!(rig.on_the_phone().is_empty());
    assert_eq!(rig.message("server:").await.state, State::Sent);
}

#[tokio::test]
async fn what_was_settled_before_the_bridge_took_it_is_not_sent_any_more() {
    let rig = rig(ROUTES);
    let gone = item("server:a:prod", Class::Question, "2026-11-02T09:00:00Z");
    let stays = item("server:b:prod", Class::Question, "2026-11-02T09:00:00Z");
    rig.pass(&[gone, stays.clone()], "2026-11-02T09:00:00Z").await;
    rig.pass(&[stays], "2026-11-02T09:01:00Z").await;
    let sent = rig.carry(1).await;
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert!(sent[0].contains("title of server:b:prod"));
    assert!(rig.kinds(OUTBOX_JOURNAL).await.contains(&"owner_message_recalled".to_string()));
}

/// Acceptance 7: one change in the settings, and what the bridge had not
/// taken yet goes the new way as well.
#[tokio::test]
async fn another_channel_for_questions_is_used_from_the_next_look_on_without_a_restart() {
    let rig = rig(ROUTES);
    let first = item("server:a:prod", Class::Question, "2026-11-02T09:00:00Z");
    let second = item("server:b:prod", Class::Question, "2026-11-02T09:00:00Z");
    rig.pass(std::slice::from_ref(&first), "2026-11-02T09:00:00Z").await;
    assert_eq!(rig.carry(1).await.len(), 1);
    rig.pass(&[first.clone(), second.clone()], "2026-11-02T09:01:00Z").await;

    let Payload::Notifications { notifications: view } = rig.owner(Request::Notifications).await else { panic!() };
    let mac = view.channels.iter().find(|c| c.name == "mac").unwrap();
    assert!(mac.inbound && mac.sensitive == factory_environment::channels::Sensitive::Full, "{mac:?}");
    let mut block = view.notifications.unwrap();
    block.routes.question.channel = "phone".into();
    block.routes.question.fallback = None;
    rig.owner(Request::NotificationsSet { notifications: Some(block), replaces: None }).await;

    let third = item("server:c:prod", Class::Question, "2026-11-02T09:02:00Z");
    rig.pass(&[first, second, third], "2026-11-02T09:02:00Z").await;
    let there = rig.on_the_phone().join("\n");
    assert!(there.contains("server:b:prod") && there.contains("server:c:prod") && !there.contains("server:a:prod"), "{there}");
    assert!(!there.contains("did not work"), "it was changed, it did not fail: {there}");
    assert_eq!(rig.claim().await.message, None);
}

#[tokio::test]
async fn a_text_put_in_by_hand_is_kept_until_it_arrived_and_a_list_follows_as_one() {
    let rig = rig(ROUTES);
    rig.notify(None, "the import is through", Some(Class::Question), None).await.unwrap();
    let now = Utc::now();
    rig.pass_at(&[], now).await;
    let message = rig.claim().await.message.unwrap();
    rig.report(&message, DeliveryState::Sent, Some("guid-1")).await;
    rig.pass_at(&[], now + Duration::minutes(1)).await;
    let sent = rig.message("notify:").await;
    assert!(sent.is_open() && sent.item.title.contains("the import is through"), "it may still bounce");
    rig.report(&message, DeliveryState::Delivered, None).await;
    rig.pass_at(&[], now + Duration::minutes(2)).await;
    let over = rig.message("notify:").await;
    assert_eq!((over.is_open(), over.settled_by.as_deref(), over.item.title.as_str()), (false, Some("delivered"), ""));

    // A bundle is one message of the bridge's, and its report is every
    // member's.
    let updates = [item("server:a:prod", Class::Update, "2026-11-02T09:00:00Z"), item("server:b:prod", Class::Update, "2026-11-02T09:00:00Z")];
    rig.pass(&updates, "2026-11-02T09:00:00Z").await;
    rig.pass(&updates, "2026-11-02T11:00:00Z").await;
    let list = rig.carry(2).await;
    assert_eq!(list.len(), 1, "{list:?}");
    rig.pass(&updates, "2026-11-02T11:01:00Z").await;
    for key in ["server:a", "server:b"] {
        assert_eq!(rig.message(key).await.state, State::Sent);
    }
}

#[tokio::test]
async fn a_plain_notify_to_the_channel_is_queued_and_one_it_cannot_carry_is_refused() {
    let rig = rig(ROUTES);
    let send = |text: &str, buttons| Request::Notify { channel: "mac".into(), text: text.into(), files: vec![], reply_to: None, buttons };
    let Payload::Notified { notified } = rig.owner(send("hello", vec![])).await else { panic!() };
    assert_eq!((notified.outcome, notified.class), (NotifyOutcome::Queued, None));
    let Payload::Notified { notified } = rig.owner(send("hello", vec![])).await else { panic!() };
    assert_eq!(notified.outcome, NotifyOutcome::Skipped, "the same within the repeat window");
    let button = factory_environment::channels::Button { text: "ok".into(), data: "x".into(), row: false };
    assert!(matches!(rig.ask(send("hello again", vec![button]), None).await, Response::Error { .. }));
    assert_eq!(rig.carry(1).await, ["hello"]);

    let Payload::NotificationsTest { test } = rig.owner(Request::NotificationsTest { class: Class::Question, channel: None }).await else { panic!() };
    assert_eq!((test.sent, test.queued, test.error), (false, true, None));
}

#[tokio::test]
async fn the_bridges_requests_are_the_owners_and_a_channel_has_one_bridge() {
    let rig = rig(ROUTES);
    let task = rig.task("demo", "Some work", |_| {}).await;
    rig.run(&task, "agent-token", Default::default()).await;
    let claim = |channel: &str, bridge: &str| Request::ChannelClaim { channel: channel.into(), bridge: bridge.into(), problem: None };
    for request in [
        claim("mac", "b1"),
        Request::ChannelReport { channel: "mac".into(), id: "x".into(), state: DeliveryState::Sent, channel_id: None, error: None },
        Request::ChannelReply { channel: "mac".into(), text: "1".into(), in_reply_to: None, channel_id: "g".into(), at: None, after: None },
    ] {
        match rig.ask(request, Some("agent-token")).await {
            Response::Error { message, .. } => assert!(!message.contains(OWNER), "{message}"),
            other => panic!("an agent was let in: {other:?}"),
        }
    }
    rig.claim().await;
    for (request, says) in [
        (claim("mac", "b2"), "already has its one bridge"),
        (claim("phone", "b1"), "is of kind telegram, which has no bridge"),
        (claim("nowhere", "b1"), "no channel \"nowhere\""),
    ] {
        match rig.ask(request, None).await {
            Response::Error { message, .. } => assert!(message.contains(says), "{message}"),
            other => panic!("{other:?}"),
        }
    }
}

#[tokio::test]
async fn switched_off_nothing_of_it_is_left_for_the_bridge() {
    let rig = rig(ROUTES);
    rig.pass(&[item("server:a:prod", Class::Question, "2026-11-02T09:00:00Z")], "2026-11-02T09:00:00Z").await;
    rig.owner(Request::NotificationsSet { notifications: None, replaces: None }).await;
    assert_eq!(rig.claim().await.message, None);
    assert_eq!(rig.message("server:a").await.settled_by.as_deref(), Some("switched off"));
}

// ================================================================= replies

/// Three options of which several may be picked.
fn several() -> Choice {
    Choice { options: ["Docs", "Tests", "Version"].map(String::from).to_vec(), multi: true, ..Default::default() }
}

/// Without the secret that has expired in the outbox's rig: what is asked here
/// is all there is.
fn calm(block: &str) -> Rig {
    rig_with(block, unexpired)
}

fn unexpired(text: String) -> String {
    text.split_inclusive('\n').filter(|line| !line.contains("weather-key")).collect()
}

impl Rig {
    /// Look at the real sources now, and carry what is due to the phone; the
    /// texts, sent as `guid-<n>` from `first` on.
    async fn look_and_carry(&self, first: usize) -> Vec<String> {
        self.look(Utc::now()).await;
        self.carry(first).await
    }

    /// The owner writes `text`, as the message `id`.
    async fn write(&self, id: &str, text: &str, in_reply_to: Option<&str>) -> ReplyOutcome {
        self.written(id, text, in_reply_to, None, None).await
    }

    /// On its own, right after the message `after` in that conversation.
    async fn write_after(&self, id: &str, text: &str, after: &str) -> ReplyOutcome {
        self.written(id, text, None, Some(after), None).await
    }

    async fn written(&self, id: &str, text: &str, in_reply_to: Option<&str>, after: Option<&str>, at: Option<DateTime<Utc>>) -> ReplyOutcome {
        let request = Request::ChannelReply {
            channel: "mac".into(),
            text: text.into(),
            in_reply_to: in_reply_to.map(Into::into),
            channel_id: id.into(),
            at,
            after: after.map(Into::into),
        };
        match self.owner(request).await {
            Payload::ChannelReplied { outcome } => outcome,
            other => panic!("{other:?}"),
        }
    }

    /// The line that went back.
    async fn line(&self, guid: &str) -> String {
        let message = self.claim().await.message.expect("a line goes back");
        self.report(&message, DeliveryState::Sent, Some(guid)).await;
        message.text
    }

    /// A run held for an approval before it starts.
    async fn held(&self, title: &str) -> (Task, Run) {
        let task = self.task("demo", title, |_| {}).await;
        let step = serde_json::from_value(serde_json::json!({ "step": "sign-off", "kind": "approval", "by": "owner" }));
        let patch = RunPatch {
            status: Some(RunStatus::Blocked),
            blocked_since: Some(Utc::now()),
            blocked_source: Some(BlockSource::Verification),
            required_steps: Some(vec![step.unwrap()]),
            ..Default::default()
        };
        let run = self.run(&task, title, patch).await;
        (task, run)
    }

    /// A run held because a required step failed.
    async fn failed_a_gate(&self, title: &str) -> (Task, Run) {
        let task = self.task("demo", title, |_| {}).await;
        let patch = RunPatch {
            status: Some(RunStatus::Blocked),
            blocked_since: Some(Utc::now()),
            blocked_source: Some(BlockSource::Verification),
            ..Default::default()
        };
        let run = self.run(&task, title, patch).await;
        let said = TaskEntry::new("daemon", "blocked", "the required step tests failed: exit 1").in_run(&run.id);
        self.engine.l4_service().entry(&task.id, said).await;
        (task, run)
    }

    async fn answers(&self, task: &Task) -> Vec<TaskEntry> {
        self.journal(&task.id).await.into_iter().filter(|e| e.kind == crate::operations::ANSWER_KIND).collect()
    }
}

/// Acceptance 2, at the daemon: three options as a numbered list, `1 3` back,
/// and the run has exactly those two.
#[tokio::test]
async fn a_number_or_several_on_their_own_answer_the_only_open_question() {
    for (text, picked, taken) in [("1 3", vec![0, 2], "1 and 3 taken"), ("1 und 3", vec![0, 2], "1 and 3 taken"), ("alle", vec![0, 1, 2], "1, 2 and 3 taken"), ("keine", vec![], "none of them taken")] {
        let rig = calm(ROUTES);
        let task = rig.task("demo", "Tidy up", |_| {}).await;
        let run = rig.asks_with(&task, "Which of these?", Some(&several())).await;
        let asked = rig.look_and_carry(1).await;
        assert_eq!(asked.len(), 1);
        assert!(asked[0].contains("1. Docs\n2. Tests\n3. Version") && asked[0].contains("reply to this message with their numbers, such as 1 3"), "{}", asked[0]);

        // Before the outbox looked again: the owner is quicker than that.
        assert_eq!(rig.write("in-1", text, None).await, ReplyOutcome::Taken, "{text}");
        let answers = rig.answers(&task).await;
        assert_eq!(answers.len(), 1);
        let said = answers[0].data.clone().unwrap();
        assert_eq!((&said["picked"], &said["reason"]), (&serde_json::json!(picked), &"replied on mac".into()));
        assert_eq!(rig.line("guid-2").await, format!("✓ Tidy up: {taken}."));

        rig.look(Utc::now()).await;
        let message = rig.message(&format!("blocked:{}", run.id)).await;
        assert_eq!((message.state, message.settled_by.as_deref()), (State::Answered, Some("the owner on mac")));
        // The bridge did not hear that it was taken, and says it again.
        assert_eq!(rig.write("in-1", text, None).await, ReplyOutcome::Taken);
        assert_eq!((rig.answers(&task).await.len(), rig.claim().await.message), (1, None));
        // Nothing is open any more: a number is somebody else's again.
        assert_eq!(rig.write("in-2", "2", None).await, ReplyOutcome::NotAnAnswer);
    }
}

/// The bridge was away for an hour, and hands in what was written before the
/// question was asked.
#[tokio::test]
async fn a_number_from_before_the_question_is_no_answer_to_it() {
    let rig = calm(ROUTES);
    let task = rig.task("demo", "Tidy up", |_| {}).await;
    rig.asks_with(&task, "Which of these?", Some(&several())).await;
    rig.look_and_carry(1).await;
    for (id, at, outcome) in [("in-1", Utc::now() - Duration::hours(1), ReplyOutcome::NotAnAnswer), ("in-2", Utc::now(), ReplyOutcome::Taken)] {
        assert_eq!(rig.written(id, "2", None, None, Some(at)).await, outcome);
    }
    assert_eq!(rig.answers(&task).await.len(), 1);
}

#[tokio::test]
async fn with_several_open_it_asks_which_and_a_reply_to_one_needs_no_asking() {
    let rig = calm(ROUTES);
    let mut tasks = Vec::new();
    for (n, title) in ["Tidy up", "Release", "Import"].into_iter().enumerate() {
        let task = rig.task("demo", title, |_| {}).await;
        rig.asks_with(&task, &format!("Which of these, for {title}?"), Some(&several())).await;
        assert_eq!(rig.look_and_carry(n + 1).await.len(), 1);
        tasks.push(task);
    }
    assert_eq!(rig.write("in-1", "1 3", None).await, ReplyOutcome::AskedBack);
    let back = rig.line("guid-10").await;
    assert!(back.starts_with("Which one?") && back.contains("\nA  Tidy up (demo)\nB  Release (demo)\nC  Import (demo)\n"), "{back}");
    for task in &tasks {
        assert!(rig.answers(task).await.is_empty(), "it does not guess");
    }

    // The old question by name, whatever came after it.
    assert_eq!(rig.write("in-2", "2", Some("guid-1")).await, ReplyOutcome::Taken);
    assert_eq!(rig.answers(&tasks[0]).await[0].data.as_ref().unwrap()["picked"], serde_json::json!([1]));
    rig.line("guid-11").await;
    // The letters stay what they were.
    assert_eq!(rig.write_after("in-3", "b 1 3", "guid-11").await, ReplyOutcome::Taken);
    assert_eq!(rig.answers(&tasks[1]).await[0].data.as_ref().unwrap()["picked"], serde_json::json!([0, 2]));
    assert_eq!(rig.line("guid-12").await, "✓ Release: 1 and 3 taken.");
    // To the line that asked, and one is left: no letter needed. In words,
    // because it is a reply.
    assert_eq!(rig.write("in-4", "the docs, but not today", Some("guid-10")).await, ReplyOutcome::Taken);
    assert_eq!(rig.answers(&tasks[2]).await.len(), 1);
    rig.line("guid-13").await;
    assert_eq!(rig.write_after("in-5", "A 1", "guid-13").await, ReplyOutcome::Taken);
    assert_eq!(rig.line("guid-14").await, "That has been settled already; nothing was done with this.");
    assert_eq!(rig.answers(&tasks[0]).await.len(), 1);
}

#[tokio::test]
async fn what_is_not_for_factory_is_left_alone_and_leaves_no_trace() {
    let rig = calm(ROUTES);
    let task = rig.task("demo", "Tidy up", |_| {}).await;
    rig.asks_with(&task, "Which of these?", Some(&several())).await;
    rig.notify(None, "the import is through", Some(Class::Question), None).await.unwrap();
    assert_eq!(rig.look_and_carry(1).await.len(), 2);
    for (text, to) in [
        ("see you at 7", None),
        ("what is the weather", None),
        ("A 1", None),
        ("1", Some("a message of somebody else's")),
    ] {
        assert_eq!(rig.write("in-1", text, to).await, ReplyOutcome::NotAnAnswer, "{text}");
    }
    let note = rig.messages().await.into_iter().find(|m| m.item.source == om::SOURCE_NOTIFY).unwrap();
    let sends = rig.engine.l4.outbox.store.sends("mac", Utc::now() - Duration::days(1)).await.unwrap();
    let told = sends.iter().find(|s| s.message_ids == [note.id.clone()]).unwrap();
    assert_eq!(rig.write("in-2", "thanks!", Some(&told.channel_ids[0])).await, ReplyOutcome::NotAnAnswer, "a text asked nothing");
    assert!(rig.answers(&task).await.is_empty());
    assert_eq!(rig.claim().await.message, None, "and nothing is said about it");

    // A number that is none of its options is for it, and is not guessed at.
    assert_eq!(rig.write("in-3", "7", None).await, ReplyOutcome::Taken);
    let line = rig.line("guid-9").await;
    assert!(line.contains("still open: there are the options 1 to 3"), "{line}");
    assert!(rig.answers(&task).await.is_empty());
    // A reply to that line is one to the question.
    assert_eq!(rig.write("in-4", "3", Some("guid-9")).await, ReplyOutcome::Taken);
    assert_eq!(rig.answers(&task).await.len(), 1);
}

#[tokio::test]
async fn an_approval_says_its_numbers_and_takes_them() {
    let rig = calm(ROUTES);
    let (task, run) = rig.held("Release 2").await;
    let asked = rig.look_and_carry(1).await;
    assert!(asked[0].contains("waiting for your approval") && asked[0].contains("with 1 to approve or 2 to reject"), "{}", asked[0]);
    assert_eq!(rig.write("in-1", "yes, but later", Some("guid-1")).await, ReplyOutcome::Taken);
    assert!(rig.line("guid-2").await.contains("reply 1 to approve or 2 to reject"));
    assert!(!rig.kinds(&task.id).await.contains(&"approved".to_string()));
    // Under the line that was about it.
    assert_eq!(rig.write_after("in-2", "1", "guid-2").await, ReplyOutcome::Taken);
    assert_eq!(rig.line("guid-3").await, "✓ Release 2: approved.");
    let approved = rig.journal(&task.id).await.into_iter().find(|e| e.kind == "approved").unwrap();
    assert_eq!((approved.message.as_str(), approved.run_id.as_deref()), ("replied on mac", Some(run.id.as_str())));

    // Under the message itself, and nothing between them.
    let (direct, _) = rig.held("Release 3").await;
    rig.look_and_carry(4).await;
    assert_eq!(rig.write_after("in-3", "1", "guid-4").await, ReplyOutcome::Taken);
    assert_eq!(rig.line("guid-5").await, "✓ Release 3: approved.");
    assert!(rig.kinds(&direct.id).await.contains(&"approved".to_string()));

    let (other, _) = rig.held("Release 4").await;
    rig.look_and_carry(6).await;
    assert_eq!(rig.write("in-4", "2", Some("guid-6")).await, ReplyOutcome::Taken);
    assert_eq!(rig.line("guid-7").await, "✓ Release 4: rejected.");
    assert!(rig.kinds(&other.id).await.contains(&"rejected".to_string()));
    // Rejected, it is still held, and a number under that line is no second thought.
    assert_eq!(rig.write_after("in-5", "1", "guid-7").await, ReplyOutcome::AskedBack);
    assert!(rig.line("guid-8").await.starts_with("Did you mean this?\nA  Release 4 (demo)\n"));
    assert!(!rig.kinds(&other.id).await.contains(&"approved".to_string()));
}

/// The owner's assistant writes in the same conversation and may have asked
/// for that number, and what an approval lets go may not be undone.
#[tokio::test]
async fn a_number_that_may_be_for_somebody_else_approves_nothing_and_accepts_no_rework() {
    for (kind, title, how) in [("approved", "Release 2", "Reply A 1 to approve or A 2 to reject."), ("rework_accepted", "Import", "Reply A 1 to accept the rework.")] {
        let rig = calm(ROUTES);
        // Settled by now, and its message is one of ours about another thing.
        rig.held("Release 1").await;
        rig.look_and_carry(1).await;
        rig.write("in-0", "1", Some("guid-1")).await;
        rig.line("guid-2").await;
        let (task, _) = if kind == "approved" { rig.held(title).await } else { rig.failed_a_gate(title).await };
        assert_eq!(rig.look_and_carry(3).await.len(), 1);

        let mut n = 0;
        for (text, after) in [("1", Some("the assistant's")), ("1", None), ("1", Some("guid-1")), ("A 1", Some("the assistant's")), ("A 1", None)] {
            n += 1;
            assert_eq!(rig.written(&format!("in-{n}"), text, None, after, None).await, ReplyOutcome::AskedBack, "{text} after {after:?}");
            let line = rig.line(&format!("line-{n}")).await;
            assert_eq!(line, format!("Did you mean this?\nA  {title} (demo)\n{how}"));
            assert!(!rig.kinds(&task.id).await.contains(&kind.to_string()), "{text} after {after:?}");
        }
        assert_eq!(rig.write_after("in-9", "A 1", "line-5").await, ReplyOutcome::Taken);
        assert!(rig.line("guid-9").await.starts_with(&format!("✓ {title}: ")));
        assert!(rig.kinds(&task.id).await.contains(&kind.to_string()));
        // It is over, and a letter after somebody else's words is theirs.
        assert_eq!(rig.write_after("in-10", "A 1", "the assistant's").await, ReplyOutcome::NotAnAnswer);
    }
}

/// The last thing of ours about it, a reminder, was not delivered: what the
/// owner saw last is not known.
#[tokio::test]
async fn a_number_after_a_reminder_that_never_arrived_approves_nothing() {
    let rig = calm(&ROUTES.replace("question: { channel: mac, fallback: phone }", "question: { channel: mac, fallback: phone, repeat: { every: 24h, max: 3 } }"));
    let (task, _) = rig.held("Release 2").await;
    rig.look_and_carry(1).await;
    // The outbox hears that it went, and counts from there.
    rig.look(Utc::now()).await;
    let tomorrow = Utc::now() + Duration::hours(25);
    rig.look(tomorrow).await;
    let reminder = rig.claim().await.message.expect("it is reminded of");
    rig.report(&reminder, DeliveryState::Sent, Some("guid-2")).await;
    rig.report(&reminder, DeliveryState::Failed, Some("guid-2")).await;
    let later = tomorrow + Duration::minutes(1);
    assert_eq!(rig.written("in-1", "1", None, Some("guid-2"), Some(later)).await, ReplyOutcome::AskedBack);
    assert!(!rig.kinds(&task.id).await.contains(&"approved".to_string()));
    assert_eq!(rig.written("in-2", "1", None, Some("guid-1"), Some(later)).await, ReplyOutcome::Taken, "the message itself had arrived");
}

/// The only open question takes its number whatever was written in between. A
/// letter is the answer to the line that gave it, here as well.
#[tokio::test]
async fn a_question_takes_its_number_with_somebody_elses_message_in_between() {
    let rig = calm(ROUTES);
    let task = rig.task("demo", "Tidy up", |_| {}).await;
    rig.asks_with(&task, "Which of these?", Some(&several())).await;
    rig.look_and_carry(1).await;
    assert_eq!(rig.write_after("in-1", "1 3", "the assistant's").await, ReplyOutcome::Taken);
    assert_eq!(rig.answers(&task).await[0].data.as_ref().unwrap()["picked"], serde_json::json!([0, 2]));
    rig.line("guid-2").await;
    rig.look(Utc::now()).await;

    let mut tasks = Vec::new();
    for (n, title) in ["Release", "Import"].into_iter().enumerate() {
        let task = rig.task("demo", title, |_| {}).await;
        rig.asks_with(&task, &format!("Which of these, for {title}?"), Some(&several())).await;
        rig.look_and_carry(n + 3).await;
        tasks.push(task);
    }
    assert_eq!(rig.write_after("in-2", "2", "guid-4").await, ReplyOutcome::AskedBack);
    rig.line("guid-5").await;
    assert_eq!(rig.write_after("in-3", "B 2", "the assistant's").await, ReplyOutcome::AskedBack);
    assert!(rig.line("guid-6").await.starts_with("Which one?"));
    assert!(rig.answers(&tasks[1]).await.is_empty());
    assert_eq!(rig.write_after("in-4", "B 2", "guid-6").await, ReplyOutcome::Taken);
    assert_eq!(rig.answers(&tasks[1]).await.len(), 1);
}

/// An approval under another text than the one that was sent is not given by
/// a number typed under the old one.
#[tokio::test]
async fn an_approval_that_changed_since_is_not_given_by_a_reply_to_what_it_was() {
    let rig = calm(ROUTES);
    let (task, run) = rig.held("Release 2").await;
    rig.look_and_carry(1).await;
    let said = TaskEntry::new("daemon", "blocked", "waiting for the second approval: budget").in_run(&run.id);
    rig.engine.l4_service().entry(&task.id, said).await;
    rig.look(Utc::now()).await;
    assert_eq!(rig.write_after("in-1", "1", "guid-1").await, ReplyOutcome::Taken);
    let line = rig.line("guid-2").await;
    assert!(line.contains("something else by now") && line.contains("https://factory.example.net/#demo/proc/tasks/task/"), "{line}");
    assert!(!rig.kinds(&task.id).await.contains(&"approved".to_string()));
}

#[tokio::test]
async fn what_has_no_question_says_where_it_is_dealt_with() {
    let rig = calm(ROUTES);
    let now = Utc::now();
    let down = item("server:web:prod", Class::Urgent, "2026-11-02T09:00:00Z");
    let updates = [item("server:a:prod", Class::Update, "2026-11-02T09:00:00Z"), item("server:b:prod", Class::Update, "2026-11-02T09:00:00Z")];
    let all = [down, updates[0].clone(), updates[1].clone()];
    rig.pass_at(&all, now).await;
    assert_eq!(rig.carry(1).await.len(), 1);
    rig.pass_at(&all, now + Duration::hours(24)).await;
    // What went before is the daemon's to remember, not the clock's.
    assert!(rig.carry(2).await.iter().any(|t| t.contains("2 updates")));
    assert_eq!(rig.write("in-1", "restart it", Some("guid-1")).await, ReplyOutcome::Taken);
    let line = rig.line("guid-8").await;
    assert_eq!(line, "That cannot be answered here; open it in Factory: https://factory.example.net/#demo/proc/environments");
    let sends = rig.engine.l4.outbox.store.sends("mac", now - Duration::days(1)).await.unwrap();
    let list = sends.iter().find(|s| s.message_ids.len() == 2).unwrap();
    assert_eq!(rig.write("in-2", "1", Some(&list.channel_ids[0])).await, ReplyOutcome::Taken);
    assert!(rig.line("guid-9").await.starts_with("That was a list"));
}

/// The other side of the same file: what Telegram's gateway does with a reply
/// to something the channel was told nothing of.
#[tokio::test]
async fn on_telegram_a_reply_to_a_reduced_message_is_told_where_and_reaches_no_agent() {
    let routes = "notifications:\n  link_base: https://factory.example.net\n  sensitive: [private]\n  routes: { question: { channel: phone } }\n";
    // `phone`, as a channel whose provider may not know.
    let rig = rig_with(routes, |text| unexpired(text).replacen("kind: telegram,", "kind: telegram, sensitive: reduced,", 1));
    let secret = rig.task("private", "Diagnosis", |_| {}).await;
    rig.asks_with(&secret, "Which of these?", Some(&several())).await;
    rig.look(Utc::now()).await;
    let told = rig.on_the_phone();
    assert!(told.len() == 1 && !told[0].contains("Diagnosis"), "{told:?}");
    let sends = rig.engine.l4.outbox.store.sends("phone", Utc::now() - Duration::days(1)).await.unwrap();
    let id: i64 = sends[0].channel_ids[0].parse().unwrap();

    let _gateway = rig.serve();
    rig.bot.push(reply(1, 500, id, "the MARKER one"));
    let back = wait_for("the line", || rig.bot.sent().into_iter().find(|c| c.replies_to() == Some(500))).await.text();
    assert!(back.contains("only told that something waits") && back.contains(&format!("#private/proc/tasks/task/{}", secret.id)), "{back}");
    assert!(rig.answers(&secret).await.is_empty());
    let Payload::Tasks { tasks, .. } = rig.owner(Request::TaskList(Default::default())).await else { panic!() };
    assert!(tasks.iter().all(|t| !t.instructions.contains("MARKER")), "its words became a task");
}

/// A bridged round -- handed over, sent, read, answered in words, refused,
/// failed -- and then the journal and the log.
#[tokio::test]
async fn neither_the_journal_nor_the_log_says_what_went_over_the_bridge_or_came_back() {
    let log = Log::default();
    let writer = log.clone();
    let subscriber = tracing_subscriber::fmt().with_max_level(tracing::Level::TRACE).with_writer(move || writer.clone()).finish();
    let _second = tracing::Dispatch::new(tracing::subscriber::NoSubscriber::default());
    let _here = tracing::subscriber::set_default(subscriber);

    let rig = calm(ROUTES);
    let now = Utc::now();
    let mut alarm = item("server:web:prod", Class::Urgent, "2026-11-02T09:00:00Z");
    (alarm.title, alarm.text) = ("MARKERTITLE".into(), "MARKERTEXT".into());
    rig.pass_at(std::slice::from_ref(&alarm), now).await;
    let message = rig.claim().await.message.unwrap();
    assert!(message.text.contains("MARKERTITLE"));
    rig.report(&message, DeliveryState::Sent, Some("guid-1")).await;
    assert_eq!(rig.write("in-1", "MARKERREPLY", Some("guid-1")).await, ReplyOutcome::Taken);
    assert_eq!(rig.write("in-2", "MARKERELSE", None).await, ReplyOutcome::NotAnAnswer);
    rig.carry(2).await;
    rig.report(&message, DeliveryState::Failed, None).await;
    rig.pass_at(std::slice::from_ref(&alarm), now + Duration::minutes(1)).await;
    rig.pass_at(&[], now + Duration::minutes(2)).await;

    let mut written = serde_json::to_string(&rig.journal(OUTBOX_JOURNAL).await).unwrap();
    written.push_str(&serde_json::to_string(&rig.journal(crate::notify::CHANNELS_JOURNAL).await).unwrap());
    for kind in ["queued", "handed", "sent", "failed", "settled"] {
        assert!(written.contains(&format!("owner_message_{kind}")), "no {kind} entry: {written}");
    }
    let log = String::from_utf8_lossy(&log.0.lock().unwrap()).into_owned();
    assert!(log.contains("a message to the owner was not sent"), "this listens to nothing: {log}");
    for (name, text) in [("the journal", &written), ("the log", &log)] {
        for secret in ["MARKER", OWNER] {
            assert!(!text.contains(secret), "{secret} is in {name}");
        }
    }
}

#[test]
fn the_rig_writes_to_nobody_real() {
    assert!(OWNER.ends_with("@example.com") && om::OWNER == "owner");
}

/// The line that says what an answer did is a send of its own and nobody's
/// message: the report has neither it nor the question it settled, and what
/// was put in for the report once.
#[tokio::test]
async fn the_daily_report_says_nothing_of_the_lines_that_went_back_and_a_note_once() {
    let rig = calm(&format!("{ROUTES}  daily_report: {{ channel: mac, at: \"07:30\" }}\n"));
    let now = Utc::now();
    rig.engine.send_daily_report(now - Duration::days(2)).await.unwrap();
    let task = rig.task("demo", "Tidy up", |_| {}).await;
    rig.asks_with(&task, "Which of these?", Some(&several())).await;
    rig.look_and_carry(1).await;
    assert_eq!(rig.write("in-1", "1 3", None).await, ReplyOutcome::Taken);
    let line = rig.line("guid-2").await;
    assert!(line.contains("1 and 3 taken"));
    rig.notify(None, "A fact for the morning", Some(Class::Report), None).await.unwrap();
    assert!(rig.look_and_carry(3).await.is_empty(), "it waits for the report");

    rig.engine.send_daily_report(now + Duration::days(1)).await.unwrap();
    let report = rig.claim().await.message.unwrap();
    assert!(report.text.contains("nothing needs you"), "{}", report.text);
    assert_eq!(report.text.matches("A fact for the morning").count(), 1, "{}", report.text);
    assert!(!report.text.contains("taken") && !report.text.contains("Which of these?"), "{}", report.text);
    rig.report(&report, DeliveryState::Delivered, Some("guid-4")).await;
    rig.engine.send_daily_report(now + Duration::days(1) + Duration::minutes(1)).await.unwrap();
    assert!(!rig.message("notify:").await.is_open(), "and it is over with the report");
    assert!(rig.look_and_carry(5).await.is_empty());
}

// With the manager behind it: what a reply to something nobody asked does.
#[path = "owner_reply_tests.rs"]
mod manager;
