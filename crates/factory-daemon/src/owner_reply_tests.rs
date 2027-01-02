//! What the owner replies to a message no run had asked about (`#463`): the
//! manager escalated it, or the owner has it beside the manager, and what the
//! owner says is carried out. Over a bridge and over Telegram, on the rig of
//! the manager's own tests.

use super::*;
use crate::interfaces::telegram::engine_tests::{press, Call, OWNER as PRESSER};
use crate::outbox_manager::CARRIES_OUT;
use crate::outbox_tests::manager::{escalate, managed_with, settle};
use crate::owner_reply::{OwnerReply, Written};
use factory_core::protocol::Decision;
use factory_process::owner_messages::{OwnerItem, OwnerMessage};

/// Everything to the Mac, with the phone behind it, and the manager first.
/// The manager is not told of `private`; the Mac may be.
const MANAGED_MAC: &str = "\
- { name: mac, kind: imessage, to: { from: command, run: 'printf owner@example.com' } }
notifications:
  link_base: https://factory.example.net
  sensitive: [secretive]
  manager_first: { max_wait: 1h, batch: 15m }
  routes:
    urgent: { channel: mac, fallback: phone, fallback_after: 10m, repeat: { every: 1h, max: 2 } }
    question: { channel: mac, fallback: phone }
    update: { channel: mac, send: now }
";

fn offers(options: &[&str], multi: bool) -> Decision {
    let mut decision = escalate("It is down for the third time.");
    if let Decision::Escalate { choice, .. } = &mut decision {
        *choice = Some(Choice { options: options.iter().map(|o| o.to_string()).collect(), multi, ..Default::default() });
    }
    decision
}

const TWO: [&str; 2] = ["restart it", "leave it"];

impl Rig {
    /// What the manager was given to carry out.
    async fn carried(&self) -> Vec<Task> {
        self.tasks().await.into_iter().filter(|t| t.labels.contains_key(CARRIES_OUT)).collect()
    }

    /// The one such task, as far as it says what the owner decided.
    async fn decided(&self) -> String {
        let tasks = self.carried().await;
        assert_eq!(tasks.len(), 1, "{tasks:?}");
        let (_, decided) = tasks[0].instructions.split_once("The owner decided:\n\n").unwrap();
        decided.split_once("\n\n").unwrap().0.to_string()
    }

    /// `thing`, escalated with `decision` and on the Mac as `guid-1`.
    async fn escalated(&self, thing: &OwnerItem, decision: Decision) -> OwnerMessage {
        self.pass_at(std::slice::from_ref(thing), Utc::now()).await;
        self.decides(&self.decider().await, decision).await.unwrap();
        self.pass_at(std::slice::from_ref(thing), Utc::now()).await;
        assert_eq!(self.carry(1).await.len(), 1);
        self.message(&thing.key).await
    }

    /// What the owner's message on the channel `name` was called there.
    async fn named_on(&self, name: &str, message: &str) -> String {
        let sends = self.engine.l4.outbox.store.sends(name, Utc::now() - Duration::days(1)).await.unwrap();
        sends.iter().find(|s| s.line.is_none() && s.message_ids == [message]).expect("it was sent").channel_ids[0].clone()
    }
}

fn shop(class: Class) -> OwnerItem {
    item("server:shop", class, "2026-11-02T09:00:00Z")
}

/// An update the manager leaves to the owner: `2` back, and the manager is
/// told exactly that, once.
#[tokio::test]
async fn an_escalated_update_is_answered_by_its_number_and_the_manager_carries_out_exactly_that() {
    let rig = managed_with(MANAGED_MAC);
    let (now, late) = (Utc::now(), shop(Class::Update));
    let items = std::slice::from_ref(&late);
    for minutes in [0, 15] {
        rig.pass_at(items, now + Duration::minutes(minutes)).await;
    }
    rig.decides(&rig.decider().await, offers(&TWO, false)).await.unwrap();
    rig.pass_at(items, now + Duration::minutes(16)).await;
    let sent = rig.carry(1).await;
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert!(sent[0].contains("1. restart it\n2. leave it") && sent[0].contains("with a number or in your own words. The manager carries it out."), "{}", sent[0]);

    assert_eq!(rig.write("in-1", "2", Some("guid-1")).await, ReplyOutcome::Taken);
    assert_eq!(rig.line("guid-2").await, "✓ title of server:shop: 2 taken; the manager carries it out.");
    assert_eq!(rig.decided().await, "leave it");
    let task = rig.carried().await.remove(0);
    let message = rig.message("server:shop").await;
    assert_eq!((task.agent.as_str(), task.labels[CARRIES_OUT].as_str()), ("boss", message.id.as_str()));
    assert_eq!((message.state, message.settled_by.as_deref(), message.is_open()), (State::Answered, Some("the owner on mac"), true));

    // The bridge says it again, the owner says something else, and the source
    // goes on reporting it: nothing more comes of any of it.
    assert_eq!(rig.write("in-1", "2", Some("guid-1")).await, ReplyOutcome::Taken);
    assert_eq!(rig.write("in-2", "1", Some("guid-1")).await, ReplyOutcome::Taken);
    assert_eq!(rig.line("guid-3").await, "That has been settled already; nothing was done with this.");
    for hours in 1..50 {
        rig.pass_at(items, now + Duration::hours(hours)).await;
    }
    assert_eq!((rig.carried().await.len(), rig.claim().await.message), (1, None));
    assert!(rig.on_the_phone().is_empty());
}

/// The urgent is on the phone while the manager is at it, and the owner may
/// be the quicker one.
#[tokio::test]
async fn words_in_reply_to_something_urgent_are_what_the_manager_is_to_do() {
    let rig = managed_with(MANAGED_MAC);
    let down = shop(Class::Urgent);
    rig.pass_at(std::slice::from_ref(&down), Utc::now()).await;
    let decider = rig.decider().await;
    let sent = rig.carry(1).await;
    assert!(sent[0].contains("Reply to this message with what is to be done, and the manager carries it out."), "{}", sent[0]);

    // On their own they are for whoever the owner talks to there, and a
    // number says nothing where nothing was offered.
    assert_eq!(rig.write_after("in-1", "restart it", "guid-1").await, ReplyOutcome::NotAnAnswer);
    assert_eq!(rig.write_after("in-2", "1", "guid-1").await, ReplyOutcome::NotAnAnswer);
    assert_eq!(rig.write("in-3", "1", Some("guid-1")).await, ReplyOutcome::Taken);
    assert!(rig.line("guid-2").await.ends_with("still open: say in words what is to be done."));
    assert!(rig.carried().await.is_empty());

    // To the line about it is to the message itself.
    assert_eq!(rig.write("in-4", "MARKER, restart it", Some("guid-2")).await, ReplyOutcome::Taken);
    assert_eq!(rig.line("guid-3").await, "✓ title of server:shop: the manager carries out what you wrote.");
    assert_eq!(rig.decided().await, "MARKER, restart it");
    assert!(rig.engine.l4.store.get(&decider.id).await.unwrap().unwrap().status.is_terminal(), "there is nothing left to decide");
    assert!(rig.decides(&decider, settle(None, "waited")).await.unwrap().contains("dropped"));
    rig.pass_at(std::slice::from_ref(&down), Utc::now() + Duration::hours(3)).await;
    assert_eq!(rig.claim().await.message, None, "no reminder");
    let written = serde_json::to_string(&rig.journal(OUTBOX_JOURNAL).await).unwrap();
    assert!(written.contains("owner_message_answered") && !written.contains("MARKER"), "{written}");
}

/// What a number sets off may not be undone, and somebody else may have
/// asked for it in that conversation.
#[tokio::test]
async fn a_number_on_its_own_sets_the_manager_off_only_right_after_it_was_asked_for() {
    for (text, after) in [("2", Some("the assistant's")), ("2", None), ("A 2", Some("the assistant's"))] {
        let rig = managed_with(MANAGED_MAC);
        rig.escalated(&shop(Class::Question), offers(&TWO, false)).await;
        if text == "A 2" {
            assert_eq!(rig.write("in-0", "2", None).await, ReplyOutcome::AskedBack);
            rig.line("guid-0").await;
        }
        assert_eq!(rig.written("in-1", text, None, after, None).await, ReplyOutcome::AskedBack, "{text} after {after:?}");
        assert_eq!(rig.line("guid-2").await, "Did you mean this?\nA  title of server:shop (demo)\nReply with A and your answer, such as A 1.");
        assert!(rig.carried().await.is_empty(), "{text} after {after:?}");
        // In words, a letter names nothing either: they may be anybody's.
        assert_eq!(rig.write_after("in-2", "A leave it", "guid-2").await, ReplyOutcome::NotAnAnswer);
        assert_eq!(rig.write_after("in-3", "A 2", "guid-2").await, ReplyOutcome::Taken);
        assert_eq!(rig.decided().await, "leave it");
        rig.line("guid-3").await;
        assert_eq!(rig.write_after("in-4", "1", "guid-3").await, ReplyOutcome::NotAnAnswer, "it is over");
    }

    let rig = managed_with(MANAGED_MAC);
    rig.escalated(&shop(Class::Question), offers(&TWO, false)).await;
    assert_eq!(rig.write_after("in-1", "leave it", "guid-1").await, ReplyOutcome::NotAnAnswer);
    assert_eq!(rig.write_after("in-2", "2", "guid-1").await, ReplyOutcome::Taken);
    assert_eq!(rig.decided().await, "leave it");
}

/// The message went out before the manager had put any options to it. A number
/// under it cannot be about them.
#[tokio::test]
async fn a_number_picks_nothing_that_its_message_did_not_offer() {
    let rig = managed_with(MANAGED_MAC);
    let down = shop(Class::Urgent);
    rig.pass_at(std::slice::from_ref(&down), Utc::now()).await;
    rig.carry(1).await;
    rig.decides(&rig.decider().await, offers(&TWO, false)).await.unwrap();
    assert_eq!(rig.write("in-1", "1", Some("guid-1")).await, ReplyOutcome::Taken);
    let line = rig.line("guid-2").await;
    assert!(line.starts_with("It asks for something else by now; open it in Factory: https://factory.example.net/#demo"), "{line}");
    assert!(rig.carried().await.is_empty());
    rig.pass_at(std::slice::from_ref(&down), Utc::now() + Duration::minutes(61)).await;
    let reminder = rig.carry(3).await;
    assert!(reminder[0].contains("1. restart it"), "{reminder:?}");
    assert_eq!(rig.write("in-2", "1", Some("guid-3")).await, ReplyOutcome::Taken);
    assert_eq!(rig.decided().await, "restart it");

    // A run's question the same: its agent offered other ones.
    let rig = managed_with(&format!("{MANAGED_MAC}  rules:\n  - {{ match: {{ kind: blocked }}, class: urgent }}\n"));
    let task = rig.task("demo", "Tidy up", |_| {}).await;
    rig.asks_with(&task, "Where to?", Choice::one_of(vec!["eu".into(), "us".into()]).as_ref()).await;
    rig.look_and_carry(1).await;
    rig.decides(&rig.decider().await, offers(&["nowhere", "everywhere"], false)).await.unwrap();
    assert_eq!(rig.write("in-1", "2", Some("guid-1")).await, ReplyOutcome::Taken);
    assert!(rig.line("guid-2").await.starts_with("It asks for something else by now"));
    assert!(rig.answers(&task).await.is_empty());
    assert_eq!(rig.write("in-2", "to the eu", Some("guid-1")).await, ReplyOutcome::Taken);
    assert_eq!(rig.answers(&task).await.len(), 1, "words are words");
}

#[tokio::test]
async fn where_nobody_would_carry_it_out_the_line_says_where_to_do_it() {
    let rig = managed_with(MANAGED_MAC);
    let mut kept = shop(Class::Question);
    kept.scope = Some("private".into());
    rig.pass_at(std::slice::from_ref(&kept), Utc::now()).await;
    let sent = rig.carry(1).await;
    assert!(sent[0].contains("title of server:shop") && !sent[0].contains("manager"), "{}", sent[0]);
    let elsewhere = "That cannot be answered here; open it in Factory: https://factory.example.net/#demo/proc/environments";
    assert_eq!(rig.write("in-1", "restart it", Some("guid-1")).await, ReplyOutcome::Taken);
    assert_eq!(rig.line("guid-2").await, elsewhere);

    let rig = managed_with(MANAGED_MAC);
    rig.escalated(&shop(Class::Question), offers(&TWO, false)).await;
    rig.without_orchestrator();
    assert_eq!(rig.write("in-1", "2", Some("guid-1")).await, ReplyOutcome::Taken);
    assert_eq!(rig.line("guid-2").await, elsewhere);

    // Nor may an agent release a budget (#471).
    let mut used_up = item("budget:b:2026-11:100", Class::Question, "2026-11-02T09:00:00Z");
    (used_up.source, used_up.kind) = (om::SOURCE_BUDGET.into(), om::KIND_BUDGET.into());
    let rig = managed_with(MANAGED_MAC);
    rig.pass_at(std::slice::from_ref(&used_up), Utc::now()).await;
    assert_eq!(rig.carry(1).await.len(), 1, "it does not wait for the manager");
    let message = rig.message(&used_up.key).await;
    let refused = rig.says(&message.id, "go on", &[], false).await.unwrap_err();
    assert!(refused.contains("only you can release a budget"), "{refused}");
    assert_eq!(rig.write("in-1", "go on", Some("guid-1")).await, ReplyOutcome::Taken);
    assert_eq!(rig.line("guid-2").await, elsewhere);
    assert!(rig.carried().await.is_empty());

    // That a bridge is silent is on the phone, and no agent can start one.
    let mut silent = item("bridge:mac", Class::Urgent, "2026-11-02T09:00:00Z");
    (silent.source, silent.kind, silent.scope) = (om::SOURCE_BRIDGE.into(), om::KIND_BRIDGE.into(), None);
    let rig = managed_with(MANAGED_MAC);
    rig.pass_at(&[silent], Utc::now()).await;
    assert_eq!(rig.on_the_phone().len(), 1);
    let message = rig.message("bridge:mac").await;
    assert!(rig.says(&message.id, "start it", &[], false).await.unwrap_err().contains("only you can start a bridge"));
    let to = rig.named_on("phone", &message.id).await;
    let written = Written { text: "start it", in_reply_to: Some(&to), at: Utc::now(), after: None };
    let OwnerReply::Taken { line, .. } = rig.engine.owner_reply("phone", written).await.unwrap() else { panic!() };
    assert!(line.starts_with("That cannot be answered here; open it in Factory"), "{line}");
    assert!(rig.carried().await.is_empty());
}

/// The manager settled it, or the owner answered it at the desk, before the
/// bridge came for it.
#[tokio::test]
async fn what_was_dealt_with_before_the_bridge_took_it_is_not_sent_any_more() {
    for by_the_manager in [true, false] {
        let rig = managed_with(MANAGED_MAC);
        let down = shop(Class::Urgent);
        let (items, now) = (std::slice::from_ref(&down), Utc::now());
        rig.pass_at(items, now).await;
        match by_the_manager {
            true => drop(rig.decides(&rig.decider().await, settle(None, "restarted it")).await.unwrap()),
            false => drop(rig.says(&rig.message("server:shop").await.id, "restart it", &[], false).await.unwrap()),
        }
        for minutes in [0, 11, 61, 200] {
            rig.pass_at(items, now + Duration::minutes(minutes)).await;
        }
        assert_eq!(rig.claim().await.message, None);
        assert!(rig.on_the_phone().is_empty(), "nor by the fallback");
        assert!(rig.kinds(OUTBOX_JOURNAL).await.contains(&"owner_message_recalled".to_string()));
    }
}

/// It was in the bridge's hands by then, and goes. The answer stands.
#[tokio::test]
async fn what_the_bridge_sent_after_the_answer_reopens_nothing() {
    let rig = managed_with(MANAGED_MAC);
    let down = shop(Class::Urgent);
    let (items, now) = (std::slice::from_ref(&down), Utc::now());
    rig.pass_at(items, now).await;
    let message = rig.claim().await.message.unwrap();
    rig.says(&rig.message("server:shop").await.id, "restart it", &[], false).await.unwrap();
    rig.pass_at(items, now).await;
    rig.report(&message, DeliveryState::Sent, Some("guid-1")).await;
    for minutes in [1, 11, 61, 200] {
        rig.pass_at(items, now + Duration::minutes(minutes)).await;
    }
    assert_eq!(rig.message("server:shop").await.state, State::Answered);
    assert_eq!(rig.claim().await.message, None, "no reminder");
    assert!(rig.on_the_phone().is_empty());
}

/// A later attempt asks the same before the bridge came for the first: one
/// message, as it reads by now, and its answer is for the run that waits.
#[tokio::test]
async fn a_question_asked_again_before_it_was_sent_arrives_once() {
    for renamed in [false, true] {
        let rig = managed_with(MANAGED_MAC);
        let task = rig.task("demo", "PR 2097", |_| {}).await;
        let first = rig.asks(&task, "merge as it is?").await;
        rig.look(Utc::now()).await;
        rig.decides(&rig.decider().await, escalate("It goes against the rule.")).await.unwrap();
        rig.look(Utc::now()).await;
        let lost = RunPatch { status: Some(RunStatus::Cancelled), ended_at: Some(Utc::now()), ..Default::default() };
        rig.engine.l4.store.update_run(&first.id, &lost).await.unwrap();
        if renamed {
            let title = factory_core::task::TaskPatch { title: Some("PR 2097, squashed".into()), ..Default::default() };
            rig.engine.l4.store.update(&task.id, &title).await.unwrap();
        }
        let second = rig.asks(&task, "merge as it is?").await;
        rig.look(Utc::now()).await;
        let sent = rig.carry(1).await;
        assert_eq!(sent.len(), 1, "{sent:?}");
        assert_eq!(sent[0].contains("squashed"), renamed, "{sent:?}");
        rig.look(Utc::now()).await;
        assert_eq!(rig.claim().await.message, None);
        assert_eq!(rig.write("in-1", "yes", Some("guid-1")).await, ReplyOutcome::Taken);
        assert_eq!(rig.answers(&task).await[0].run_id.as_deref(), Some(second.id.as_str()));
    }
}

/// The owner approves with 1. An option of the manager's would stand under
/// the same number.
#[tokio::test]
async fn an_approval_takes_no_options_of_the_managers() {
    let rig = managed_with(MANAGED_MAC);
    let (task, _) = rig.held("Release 2").await;
    rig.look(Utc::now()).await;
    let decider = rig.decider().await;
    assert!(decider.instructions.contains("leave --option out"), "{}", decider.instructions);
    let refused = rig.decides(&decider, offers(&["wait a week", "release it"], false)).await.unwrap_err();
    assert!(refused.contains("takes no options of its own"), "{refused}");
    rig.decides(&decider, escalate("It goes to every customer.")).await.unwrap();
    let asked = rig.look_and_carry(1).await;
    assert!(asked[0].contains("with 1 to approve or 2 to reject") && asked[0].contains("It goes to every customer."), "{}", asked[0]);
    assert!(!asked[0].contains("carries it out"), "{}", asked[0]);
    assert_eq!(rig.write("in-1", "1", Some("guid-1")).await, ReplyOutcome::Taken);
    assert!(rig.kinds(&task.id).await.contains(&"approved".to_string()));
    assert!(rig.carried().await.is_empty());
}

// ================================================================ on Telegram

const MANAGED_PHONE: &str = "\
notifications:
  sensitive: [secretive]
  manager_first: { max_wait: 1h }
  routes: { question: { channel: phone } }
";

impl Rig {
    /// `thing`, escalated with `decision`: the message on the phone, and its
    /// number there.
    async fn escalated_there(&self, thing: &OwnerItem, decision: Decision) -> (Call, i64) {
        self.pass_at(std::slice::from_ref(thing), Utc::now()).await;
        self.decides(&self.decider().await, decision).await.unwrap();
        self.pass_at(std::slice::from_ref(thing), Utc::now()).await;
        let call = self.bot.sent().pop().unwrap();
        let id = self.named_on("phone", &self.message(&thing.key).await.id).await;
        (call, id.parse().unwrap())
    }

    /// The line that goes back under the owner's message, or the button's.
    async fn back(&self, to: i64) -> String {
        let mut lines = wait_for("the line", || {
            let lines: Vec<String> = self.bot.sent().into_iter().filter(|c| c.replies_to() == Some(to)).map(|c| c.text()).collect();
            (!lines.is_empty()).then_some(lines)
        })
        .await;
        lines.pop().unwrap()
    }
}

#[tokio::test]
async fn on_telegram_a_reply_and_a_button_do_the_same() {
    for by_button in [true, false] {
        let rig = managed_with(MANAGED_PHONE);
        let (asked, id) = rig.escalated_there(&shop(Class::Question), offers(&TWO, false)).await;
        assert!(asked.text().contains("Press a button, or reply to this message with a number or in your own words. The manager carries it out."), "{}", asked.text());
        let data = asked.button("leave it").unwrap();
        assert_eq!(data, format!("ans:{}:1", rig.message("server:shop").await.id));
        assert!(data.len() <= 64, "what Telegram takes");

        let _gateway = rig.serve();
        let (update, under) = if by_button { (press(1, PRESSER, &data, id), id) } else { (reply(1, 500, id, "2"), 500) };
        rig.bot.push(update);
        assert_eq!(rig.back(under).await, "✓ title of server:shop: 2 taken; the manager carries it out.");
        assert_eq!(rig.decided().await, "leave it");
        assert_eq!(rig.message("server:shop").await.settled_by.as_deref(), Some("the owner on phone"));
        // Pressed once more, in a chat that still shows the buttons.
        rig.bot.push(press(2, PRESSER, &asked.button("restart it").unwrap(), id));
        wait_for("the second line", || rig.phone().into_iter().find(|t| t.contains("settled already"))).await;
        assert_eq!(rig.carried().await.len(), 1);
        // A conversation with an agent is what it always was.
        assert!(rig.tasks().await.iter().all(|t| !t.title.starts_with("Telegram: ")));
    }
}

#[tokio::test]
async fn on_telegram_several_are_ticked_and_sent() {
    let rig = managed_with(MANAGED_PHONE);
    let (asked, id) = rig.escalated_there(&shop(Class::Question), offers(&["restart it", "clear the disk", "tell the customers"], true)).await;
    let about = rig.message("server:shop").await.id;
    assert!(asked.text().contains("and press Send, or reply to this message with their numbers"), "{}", asked.text());
    assert_eq!(asked.button("☐ 1. restart it").unwrap(), format!("tick:{about}:0:0"));

    let _gateway = rig.serve();
    rig.bot.push(press(1, PRESSER, &format!("tick:{about}:0:0"), id));
    rig.bot.push(press(2, PRESSER, &format!("tick:{about}:2:0"), id));
    rig.bot.push(press(3, PRESSER, &format!("tick:{about}:send:0"), id));
    assert_eq!(rig.back(id).await, "✓ title of server:shop: 1 and 3 taken; the manager carries it out.");
    assert_eq!(rig.decided().await, "Picked 2 of the 3 options: 1. \"restart it\"; 3. \"tell the customers\"");
    rig.bot.push(press(4, PRESSER, &format!("tick:{about}:1:5"), id));
    wait_for("that it is over", || rig.phone().into_iter().find(|t| t.contains("answered already"))).await;
    assert_eq!(rig.carried().await.len(), 1);
}
