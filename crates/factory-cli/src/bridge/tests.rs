//! The bridge against a daemon that is a list of answers, a fake send command
//! and a database built here. Time is an argument; nothing here waits for a
//! clock. Bridge, daemon and a real process together are in
//! `factory-daemon/tests/imessage_bridge_e2e.rs`.

use super::messages::testing::Fake;
use super::*;
use factory_core::channel_queue::ChannelQueue;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

const TO: &str = "owner@example.com";

fn at(seconds: i64) -> DateTime<Utc> {
    "2026-11-02T09:00:00Z".parse::<DateTime<Utc>>().unwrap() + Duration::seconds(seconds)
}

/// A daemon with the real queue behind it, which can be switched off.
struct Desk {
    queue: ChannelQueue,
    now: Cell<DateTime<Utc>>,
    down: Cell<bool>,
    /// The daemon goes down after this many more requests.
    down_after: Cell<Option<u32>>,
    asked: RefCell<Vec<Request>>,
    /// What a reply comes to.
    outcome: Cell<ReplyOutcome>,
    fails_on_replies: Cell<bool>,
}

impl Daemon for Rc<Desk> {
    async fn ask(&self, request: Request) -> Result<Response> {
        if let Some(left) = self.down_after.get() {
            self.down.set(left == 0);
            self.down_after.set(left.checked_sub(1));
        }
        if self.down.get() {
            return Err(anyhow!("no daemon"));
        }
        self.asked.borrow_mut().push(request.clone());
        let now = self.now.get();
        let data = match request {
            Request::ChannelClaim { channel, bridge, problem } => {
                let only_new = problem == Some(BridgeProblem::CannotRead);
                let message = self.queue.claim(&channel, &bridge, only_new, now).await?;
                Payload::ChannelClaimed { claim: ChannelClaim { to: TO.into(), message, watch: self.queue.watched(&channel, now).await? } }
            }
            Request::ChannelReport { channel, id, state, channel_id, error } => {
                self.queue.report(&channel, &id, state, channel_id, error, now).await?;
                Payload::Ok
            }
            Request::ChannelReply { .. } if self.fails_on_replies.get() => {
                return Ok(Response::Error { code: "internal".into(), message: "the disk is full".into() });
            }
            Request::ChannelReply { .. } => Payload::ChannelReplied { outcome: self.outcome.get() },
            other => panic!("{other:?}"),
        };
        Ok(Response::Ok { data })
    }
}

impl Desk {
    async fn put(&self, text: &str) -> String {
        let message = factory_core::channel_queue::NewMessage { channel: "mac".into(), digest: text.into(), text: text.into(), run: None, task: None };
        self.queue.put(message, self.now.get()).await.unwrap()
    }

    async fn state(&self, id: &str) -> (DeliveryState, Option<String>, Option<String>) {
        let all = self.queue.deliveries(self.now.get()).await.unwrap();
        let one = all.into_iter().find(|d| d.id == id).unwrap();
        (one.state, one.channel_id, one.error)
    }

    fn replies(&self) -> Vec<(String, Option<String>, String)> {
        let asked = self.asked.borrow();
        asked
            .iter()
            .filter_map(|r| match r {
                Request::ChannelReply { text, in_reply_to, channel_id, .. } => Some((text.clone(), in_reply_to.clone(), channel_id.clone())),
                _ => None,
            })
            .collect()
    }
}

struct Rig {
    dir: PathBuf,
    desk: Rc<Desk>,
    messages: Fake,
}

impl Drop for Rig {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn rig() -> Rig {
    let dir = std::env::temp_dir().join(format!("factory-bridge-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let desk = Rc::new(Desk {
        queue: ChannelQueue::in_memory().unwrap(),
        now: Cell::new(at(0)),
        down: Cell::new(false),
        down_after: Cell::new(None),
        asked: RefCell::default(),
        outcome: Cell::new(ReplyOutcome::NotAnAnswer),
        fails_on_replies: Cell::new(false),
    });
    Rig { messages: Fake::new(&dir), desk, dir }
}

impl Rig {
    /// A bridge that began at `seconds`; its send command appends what it
    /// was given to the file `sent` and ends with `exit`.
    fn bridge(&self, seconds: i64, exit: &str) -> Bridge<Rc<Desk>> {
        let file = TakenFile::open(&self.dir.join("taken.json"), "mac", self.newest(), at(seconds)).unwrap();
        let command = format!("cat >> '{0}/sent'; echo --- >> '{0}/sent'; {exit}", self.dir.display());
        Bridge::new(self.desk.clone(), "mac", Some(command), self.messages.path.clone(), file, at(seconds))
    }

    fn newest(&self) -> i64 {
        Messages::open(&self.messages.path).and_then(|m| m.newest()).unwrap_or(i64::MAX)
    }

    async fn turn(&self, bridge: &mut Bridge<Rc<Desk>>, seconds: i64) -> Next {
        self.desk.now.set(at(seconds));
        bridge.turn(at(seconds)).await.unwrap()
    }

    /// What the send command was given, one entry a call.
    fn sent(&self) -> Vec<String> {
        let all = std::fs::read_to_string(self.dir.join("sent")).unwrap_or_default();
        all.split("---\n").filter(|t| !t.is_empty()).map(|t| t.trim_end().to_string()).collect()
    }

    fn kept(&self) -> serde_json::Value {
        serde_json::from_slice(&std::fs::read(self.dir.join("taken.json")).unwrap()).unwrap()
    }
}

#[tokio::test]
async fn a_message_is_sent_named_delivered_and_read() {
    let rig = rig();
    let id = rig.desk.put("PRIVATE words").await;
    let mut bridge = rig.bridge(0, "exit 0");
    assert_eq!(rig.turn(&mut bridge, 1).await, Next::AtOnce, "there may be more waiting");
    assert_eq!(rig.sent(), ["owner@example.com\nPRIVATE words"]);
    assert_eq!(rig.desk.state(&id).await, (DeliveryState::Sent, None, None), "said at once, before its row is there");

    let guid = rig.messages.sent("PRIVATE words", at(1));
    assert_eq!(rig.turn(&mut bridge, 3).await, Next::Pause);
    assert_eq!(rig.desk.state(&id).await, (DeliveryState::Sent, Some(guid.clone()), None));
    for (what, state) in [("is_delivered = 1", DeliveryState::Delivered), ("date_read = 5", DeliveryState::Read)] {
        rig.messages.set(&guid, what);
        rig.turn(&mut bridge, 5).await;
        assert_eq!(rig.desk.state(&id).await.0, state);
    }
    assert_eq!(rig.sent().len(), 1);
    let said = bridge.said.join("\n");
    assert!(said.contains(&format!("{} sent", &id[..8])) && said.contains("read"), "{said}");
    assert!(!said.contains("PRIVATE") && !said.contains(TO), "{said}");
    assert!(!rig.kept().to_string().contains("PRIVATE"));
}

/// Killed after Messages took it and before it said so.
#[tokio::test]
async fn what_went_before_the_bridge_was_killed_is_not_sent_again() {
    let rig = rig();
    let id = rig.desk.put("hello").await;
    let bridge = rig.bridge(0, "exit 0");
    // As far as the claim and the send; no report.
    rig.desk.now.set(at(1));
    let name = bridge.file.kept.bridge.clone();
    rig.desk.queue.claim("mac", &name, false, at(1)).await.unwrap().unwrap();
    let guid = rig.messages.sent("hello", at(2));
    drop(bridge);

    let mut again = rig.bridge(5, "exit 0");
    assert_eq!(again.file.kept.bridge, name, "the same bridge: it need not wait for its own lease");
    rig.turn(&mut again, 6).await;
    assert!(rig.sent().is_empty());
    assert_eq!(rig.desk.state(&id).await, (DeliveryState::Sent, Some(guid), None));
}

#[tokio::test]
async fn what_had_not_gone_is_sent_once_that_is_certain() {
    let rig = rig();
    let id = rig.desk.put("hello").await;
    let bridge = rig.bridge(0, "exit 0");
    let name = bridge.file.kept.bridge.clone();
    rig.desk.queue.claim("mac", &name, false, at(1)).await.unwrap().unwrap();
    drop(bridge);
    let mut again = rig.bridge(5, "exit 0");
    for seconds in [6, 60, 94] {
        rig.turn(&mut again, seconds).await;
        assert!(rig.sent().is_empty(), "the one before may still be at it");
    }
    rig.turn(&mut again, 95).await;
    assert_eq!(rig.sent().len(), 1);
    assert_eq!(rig.desk.state(&id).await.0, DeliveryState::Sent);
}

#[tokio::test]
async fn without_the_database_it_sends_what_is_new_never_what_may_have_gone_and_says_so() {
    let rig = rig();
    let old = rig.desk.put("may have gone").await;
    let mut bridge = rig.bridge(0, "exit 0");
    let name = bridge.file.kept.bridge.clone();
    rig.desk.queue.claim("mac", &name, false, at(0)).await.unwrap().unwrap();
    bridge.db = rig.dir.join("refused.db");
    for turn in 1..=3 {
        rig.turn(&mut bridge, turn).await;
    }
    let new = rig.desk.put("new").await;
    rig.turn(&mut bridge, 4).await;
    assert_eq!(rig.sent(), ["owner@example.com\nnew"]);
    assert_eq!(rig.desk.state(&new).await.0, DeliveryState::Sent);
    let problems: Vec<_> = rig
        .desk
        .asked
        .borrow()
        .iter()
        .filter_map(|r| match r {
            Request::ChannelClaim { problem, .. } => Some(*problem),
            _ => None,
        })
        .collect();
    assert_eq!(problems, [None, None, Some(BridgeProblem::CannotRead), Some(BridgeProblem::CannotRead)], "one hiccup is not told");
    assert_eq!(bridge.said.iter().filter(|l| l.contains("cannot be read")).count(), 1, "said once: {:?}", bridge.said);
    // Long out of its hands: the daemon may take it back for the fallback.
    assert!(rig.desk.queue.withdraw("mac", &old, at(130)).await.unwrap());

    bridge.db = rig.messages.path.clone();
    rig.turn(&mut bridge, 140).await;
    assert_eq!(bridge.problem(), None);
}

#[tokio::test]
async fn a_daemon_that_is_away_hears_what_happened_when_it_is_back() {
    let rig = rig();
    let id = rig.desk.put("hello").await;
    let mut bridge = rig.bridge(0, "exit 0");
    // The claim is answered, the report is not.
    rig.desk.down_after.set(Some(1));
    rig.turn(&mut bridge, 1).await;
    let guid = rig.messages.sent("hello", at(1));
    let reply = rig.messages.writes("1 3", at(60), Some(&guid));
    for seconds in [3, 600, 1200] {
        assert_eq!(rig.turn(&mut bridge, seconds).await, Next::Pause);
    }
    assert!(rig.desk.replies().is_empty());
    rig.desk.down.set(false);
    rig.desk.outcome.set(ReplyOutcome::Taken);
    rig.turn(&mut bridge, 1300).await;
    assert_eq!(rig.sent().len(), 1, "sent once");
    assert_eq!(rig.desk.state(&id).await, (DeliveryState::Sent, Some(guid.clone()), None));
    let sent = guid.clone();
    assert_eq!(rig.desk.replies(), [("1 3".to_string(), Some(guid), reply.clone())]);
    let asked = rig.desk.asked.borrow();
    assert!(asked.iter().any(|r| matches!(r, Request::ChannelReply { after: Some(after), .. } if *after == sent)), "and what it stands after");
    let named = asked.iter().position(|r| matches!(r, Request::ChannelReport { channel_id: Some(_), .. })).unwrap();
    let replied = asked.iter().position(|r| matches!(r, Request::ChannelReply { .. })).unwrap();
    assert!(named < replied, "a reply names the message by the id that is reported");
    let kept = rig.kept();
    assert_eq!((&kept["taken"][0]["guid"], &kept["looked_until"], &kept["version"]), (&serde_json::json!(reply), &serde_json::json!(2), &serde_json::json!(1)));
}

#[tokio::test]
async fn what_the_daemon_does_not_take_is_not_in_the_file_and_is_not_asked_about_twice() {
    let rig = rig();
    rig.messages.writes("long before the first start", at(-5000), None);
    let mut bridge = rig.bridge(0, "exit 0");
    rig.messages.writes("what is the weather", at(1), None);
    rig.messages.somebody_else_writes("1", at(1));
    rig.messages.writes_in_the_group("1", at(1));
    let tapback = rig.messages.writes("Liked “hello”", at(1), None);
    rig.messages.set(&tapback, "associated_message_type = 2001");
    for seconds in [2, 4] {
        rig.turn(&mut bridge, seconds).await;
    }
    assert_eq!(rig.desk.replies().into_iter().map(|r| r.0).collect::<Vec<_>>(), ["what is the weather"]);
    let kept = rig.kept();
    assert_eq!((&kept["taken"], &kept["looked_until"]), (&serde_json::json!([]), &serde_json::json!(5)));
    assert!(!kept.to_string().contains("weather") && !bridge.said.join("\n").contains("weather"));

    // It goes on after a restart where it was.
    drop(bridge);
    rig.messages.writes("2", at(5), None);
    rig.desk.outcome.set(ReplyOutcome::AskedBack);
    let mut bridge = rig.bridge(100, "exit 0");
    rig.turn(&mut bridge, 101).await;
    assert_eq!(rig.desk.replies().len(), 2);
    assert_eq!(rig.kept()["taken"][0]["rowid"], 6);
}

#[tokio::test]
async fn a_reply_the_daemon_fails_on_is_tried_again_and_does_not_block_the_next_for_ever() {
    let rig = rig();
    let mut bridge = rig.bridge(0, "exit 0");
    rig.messages.writes("first", at(1), None);
    rig.messages.writes("second", at(1), None);
    rig.desk.fails_on_replies.set(true);
    for seconds in 2..6 {
        rig.turn(&mut bridge, seconds).await;
    }
    assert_eq!(rig.desk.replies().len(), 4);
    assert!(rig.desk.replies().iter().all(|r| r.0 == "first"), "in order, none passed over");
    rig.turn(&mut bridge, 7).await;
    rig.desk.fails_on_replies.set(false);
    rig.turn(&mut bridge, 8).await;
    assert_eq!(rig.desk.replies().last().unwrap().0, "second");
}

#[tokio::test]
async fn a_failed_send_says_why_without_what_the_command_printed() {
    let rig = rig();
    let first = rig.desk.put("PRIVATE").await;
    let second = rig.desk.put("PRIVATE two").await;
    let mut bridge = rig.bridge(0, "echo 'PRIVATE went wrong (-1728)' >&2; exit 1");
    rig.turn(&mut bridge, 1).await;
    assert_eq!(rig.desk.state(&first).await, (DeliveryState::Failed, None, Some("the send command ended with exit status 1 (-1728)".into())));
    assert_eq!(bridge.problem(), None);
    rig.turn(&mut bridge, 2).await;
    assert_eq!(rig.desk.state(&second).await.0, DeliveryState::Failed);
    assert_eq!(bridge.problem(), Some(BridgeProblem::CannotSend), "two in a row");
    assert!(!bridge.said.join("\n").contains("PRIVATE"));
    assert_eq!(why(Some(1), "execution error: Not authorized to send Apple events to Messages. (-1743)\n"), "this terminal may not control Messages (-1743)");
    assert_eq!(why(None, "PRIVATE (see above)"), "the send command ended with a signal");

    // One that Messages took and could not deliver.
    let third = rig.desk.put("hello").await;
    bridge.send_command = Some("exit 0".into());
    rig.turn(&mut bridge, 3).await;
    let guid = rig.messages.sent("hello", at(3));
    rig.turn(&mut bridge, 4).await;
    rig.messages.set(&guid, "error = 22");
    rig.turn(&mut bridge, 5).await;
    assert_eq!(rig.desk.state(&third).await, (DeliveryState::Failed, Some(guid), Some("Messages could not deliver it (error 22)".into())));
}

/// Messages hangs, for one that it took nevertheless, and for one it did not.
#[tokio::test]
async fn a_send_that_hangs_is_looked_for_tried_once_more_and_then_given_to_the_fallback() {
    let rig = rig();
    let took = rig.desk.put("took it").await;
    let mut bridge = rig.bridge(0, "sleep 30");
    bridge.send_timeout = std::time::Duration::from_millis(300);
    assert_eq!(rig.turn(&mut bridge, 1).await, Next::Pause);
    rig.messages.sent("took it", at(2));
    rig.turn(&mut bridge, 62).await;
    assert_eq!((rig.desk.state(&took).await.0, rig.sent().len()), (DeliveryState::Sent, 1));

    let id = rig.desk.put("hello").await;
    for (seconds, sent) in [(100, 2), (161, 2), (189, 2), (190, 3)] {
        assert_eq!(rig.desk.state(&id).await.0, DeliveryState::Queued);
        rig.turn(&mut bridge, seconds).await;
        assert_eq!(rig.sent().len(), sent, "at {seconds}");
    }
    let (state, _, why) = rig.desk.state(&id).await;
    assert_eq!((state, why.as_deref()), (DeliveryState::Failed, Some("the send command took longer than 60 seconds and was stopped")));
    assert_eq!(bridge.problem(), Some(BridgeProblem::CannotSend));
    // It was only slow: then the daemon hears that it went.
    let guid = rig.messages.sent("hello", at(200));
    rig.turn(&mut bridge, 201).await;
    assert_eq!(rig.desk.state(&id).await, (DeliveryState::Sent, Some(guid), None));
}

/// It opens, and then a table is not what it was: after an update of macOS.
#[tokio::test]
async fn a_database_it_opens_and_cannot_make_sense_of_is_told_as_well() {
    let rig = rig();
    let mut bridge = rig.bridge(0, "exit 0");
    rig.messages.break_it();
    for seconds in 1..=4 {
        rig.turn(&mut bridge, seconds).await;
    }
    assert_eq!(bridge.problem(), Some(BridgeProblem::CannotRead));
    assert_eq!(bridge.said.len(), 1, "{:?}", bridge.said);
}

#[tokio::test]
async fn two_messages_with_the_same_words_have_a_row_each() {
    let rig = rig();
    let first = rig.desk.put("test").await;
    let second = rig.desk.put("test").await;
    let mut bridge = rig.bridge(0, "exit 0");
    rig.turn(&mut bridge, 1).await;
    rig.turn(&mut bridge, 2).await;
    let guids = [rig.messages.sent("test", at(1)), rig.messages.sent("test", at(2))];
    rig.messages.sent("somebody else's with this account", at(2));
    rig.turn(&mut bridge, 3).await;
    assert_eq!([rig.desk.state(&first).await.1.unwrap(), rig.desk.state(&second).await.1.unwrap()], guids);
}

#[test]
fn one_bridge_has_the_file_and_another_channel_needs_its_own() {
    let rig = rig();
    let path = rig.dir.join("taken.json");
    let file = TakenFile::open(&path, "mac", 7, at(0)).unwrap();
    let error = |channel: &str| TakenFile::open(&path, channel, 7, at(0)).map(|_| ()).unwrap_err().to_string();
    assert!(error("mac").contains("another bridge is running"));
    drop(file);
    assert!(error("other").contains("--taken-file"));
    use std::os::unix::fs::PermissionsExt;
    assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
    std::fs::write(&path, "{}").unwrap();
    assert!(error("mac").contains("is not a bridge's file"));
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "{}", "it is not overwritten");
}
