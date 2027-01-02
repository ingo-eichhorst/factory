//! The one subscription this daemon has to herdr's events (#468), shared by
//! the runtime, which wants to know when a session of its own changed state,
//! and the session observer, which wants to know about every session.
//!
//! An event is only ever a hint to look. What is true comes from `pane.list`,
//! asked at most once per `SETTLE`, and what is passed on is what differs from
//! the list before. That is what makes herdr's own habits harmless -- all
//! measured on 0.8.0:
//! - `pane.updated` also comes for a new terminal title, which a working
//!   harness changes all day long. It is compared first and dropped here:
//!   nobody is woken for it, and herdr is not asked anything.
//! - It does not come for an agent's state. That is
//!   `pane.agent_status_changed`, which is asked for pane by pane, so a new
//!   pane means a new subscription.
//! - Every subscription begins with the last twenty or so events again.
//! - A closed tab says `tab.closed` and nothing about its panes.
//!
//! Losing the connection costs nothing but time: it is opened again, and the
//! first list after that shows what was missed. Until then the daemon's polls
//! are what they always were.

use super::herdr_api::{HerdrApi, Subscription};
use factory_core::error::{FactoryError, Result};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::broadcast;

/// How long events are gathered before herdr is asked what is true.
const SETTLE: Duration = Duration::from_millis(250);
/// How long to leave herdr alone after a connection that failed: this at
/// first, twice as long each time, up to `RETRY_MOST`.
const RETRY: Duration = Duration::from_secs(1);
const RETRY_MOST: Duration = Duration::from_secs(30);

/// How often to look again at once when a pane was gone before its events
/// were asked for.
const TRIES: usize = 5;

/// The events that concern a pane as a whole.
const PANES: &[&str] = &[
    "pane.created",
    "pane.updated",
    "pane.agent_detected",
    "pane.moved",
    "pane.exited",
    "pane.closed",
    "tab.closed",
    "workspace.closed",
];

/// What changed about one pane.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct PaneChange {
    pub(super) pane: String,
    pub(super) what: Changed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Changed {
    /// herdr sees its agent in another state.
    State,
    /// It is new, or its agent, its owner or what it says it is doing is.
    Session,
    /// Only figures on its labels: cost, tokens, quota.
    Figures,
    Gone,
}

pub(super) struct HerdrEvents {
    api: Arc<HerdrApi>,
    changes: broadcast::Sender<PaneChange>,
    listening: Arc<AtomicBool>,
}

impl HerdrEvents {
    pub(super) fn new(api: Arc<HerdrApi>) -> Arc<Self> {
        Arc::new(Self {
            api,
            changes: broadcast::channel(256).0,
            listening: Default::default(),
        })
    }

    pub(super) fn api(&self) -> &Arc<HerdrApi> {
        &self.api
    }

    /// Changes from now on. The first caller opens the subscription.
    pub(super) fn listen(self: &Arc<Self>) -> broadcast::Receiver<PaneChange> {
        let changes = self.changes.subscribe();
        if !self.listening.swap(true, Ordering::SeqCst) {
            let (api, out, listening) = (
                self.api.clone(),
                self.changes.clone(),
                self.listening.clone(),
            );
            tokio::spawn(async move {
                loop {
                    tokio::select! {
                        _ = follow(&api, &out) => {}
                        _ = out.closed() => {}
                    }
                    listening.store(false, Ordering::SeqCst);
                    // Somebody may have come while this was ending.
                    if out.receiver_count() == 0 || listening.swap(true, Ordering::SeqCst) {
                        return;
                    }
                }
            });
        }
        changes
    }
}

async fn follow(api: &HerdrApi, out: &broadcast::Sender<PaneChange>) {
    let mut panes = Panes::default();
    let mut retry = RETRY;
    let mut said = false;
    loop {
        let opened = connect(api, out, &mut panes).await;
        match opened {
            Ok(mut subscription) => {
                if said {
                    tracing::info!("herdr's events are back");
                }
                (said, retry) = (false, RETRY);
                match read(api, out, &mut panes, &mut subscription).await {
                    // New panes: subscribe to theirs as well.
                    Ok(Ended::NewPanes) => continue,
                    Ok(Ended::Closed) => tracing::debug!("herdr ended the event subscription"),
                    Err(e) => tracing::debug!("herdr's events stopped: {e}"),
                }
            }
            Err(e) => {
                // Once, not every half minute for as long as herdr is down.
                if !said {
                    tracing::warn!("no events from herdr, only the polls: {e}");
                }
                said = true;
            }
        }
        tokio::time::sleep(retry).await;
        retry = (retry * 2).min(RETRY_MOST);
    }
}

/// Subscribe for the panes there are now.
async fn connect(
    api: &HerdrApi,
    out: &broadcast::Sender<PaneChange>,
    panes: &mut Panes,
) -> Result<Subscription> {
    for _ in 0..TRIES {
        panes.look(api, out).await?;
        let whole = PANES.iter().map(|kind| json!({ "type": kind }));
        let states = panes
            .known
            .keys()
            .map(|pane| json!({ "type": "pane.agent_status_changed", "pane_id": pane }));
        if let Some(subscription) = api.subscribe(whole.chain(states).collect()).await? {
            panes.subscribed = panes.known.keys().cloned().collect();
            return Ok(subscription);
        }
        // One of them went away in between.
        tokio::time::sleep(SETTLE).await;
    }
    Err(FactoryError::adapter(
        "herdr",
        "it keeps refusing events for a pane it lists",
    ))
}

enum Ended {
    NewPanes,
    Closed,
}

async fn read(
    api: &HerdrApi,
    out: &broadcast::Sender<PaneChange>,
    panes: &mut Panes,
    subscription: &mut Subscription,
) -> Result<Ended> {
    // What happened between the list and the subscription is in neither.
    let mut look = true;
    loop {
        if look {
            let settled = tokio::time::sleep(SETTLE);
            tokio::pin!(settled);
            loop {
                tokio::select! {
                    _ = &mut settled => break,
                    event = subscription.next() => if event.is_none() { return Ok(Ended::Closed) },
                }
            }
            panes.look(api, out).await?;
            if panes.any_unsubscribed() {
                return Ok(Ended::NewPanes);
            }
        }
        match subscription.next().await {
            Some(event) => look = panes.concerns(&event),
            None => return Ok(Ended::Closed),
        }
    }
}

/// What one pane was when it was last looked at, as far as anybody asks.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Pane {
    state: String,
    session: String,
    figures: String,
}

impl Pane {
    fn of(pane: &Value) -> Self {
        let text = |key: &str| {
            pane.get(key)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string()
        };
        let (mut figures, mut labels) = (BTreeMap::new(), BTreeMap::new());
        for (name, value) in pane
            .get("tokens")
            .and_then(Value::as_object)
            .into_iter()
            .flatten()
        {
            match name.as_str() {
                "irr_cost_usd" | "irr_tokens" | "irr_quota" | "irr_quota_reset" => {
                    figures.insert(name, value)
                }
                name_ if name_.starts_with("owner_") || name_.starts_with("irr_") => {
                    labels.insert(name, value)
                }
                // Somebody else's, for somebody else.
                _ => None,
            };
        }
        let cwd = ["foreground_cwd", "cwd"].map(text);
        Self {
            state: one_state(&text("agent_status")).to_string(),
            session: json!([text("agent"), cwd, labels]).to_string(),
            figures: json!(figures).to_string(),
        }
    }
}

/// herdr says `done` of an agent whose turn is over and that nobody has looked
/// at since. To everybody here that is `idle`, so it is no change from it.
fn one_state(raw: &str) -> &str {
    if raw == "done" {
        "idle"
    } else {
        raw
    }
}

#[derive(Default)]
struct Panes {
    known: BTreeMap<String, Pane>,
    subscribed: std::collections::BTreeSet<String>,
    /// Whether `known` was ever read. What is there at the start is no change.
    begun: bool,
}

impl Panes {
    async fn look(&mut self, api: &HerdrApi, out: &broadcast::Sender<PaneChange>) -> Result<()> {
        let listed = api.panes().await?;
        for change in self.compare(&listed) {
            // Nobody listening is no failure.
            let _ = out.send(change);
        }
        Ok(())
    }

    fn any_unsubscribed(&self) -> bool {
        self.known
            .keys()
            .any(|pane| !self.subscribed.contains(pane))
    }

    /// Take `listed` for what is true now, and say what is different.
    fn compare(&mut self, listed: &[Value]) -> Vec<PaneChange> {
        let now: BTreeMap<String, Pane> = listed
            .iter()
            .filter_map(|pane| Some((pane.get("pane_id")?.as_str()?.to_string(), Pane::of(pane))))
            .collect();
        let before = std::mem::replace(&mut self.known, now);
        if !std::mem::replace(&mut self.begun, true) {
            return Vec::new();
        }
        let mut changes = Vec::new();
        let mut say = |pane: &str, what| {
            changes.push(PaneChange {
                pane: pane.to_string(),
                what,
            })
        };
        for (id, pane) in &self.known {
            match before.get(id) {
                None => say(id, Changed::Session),
                Some(was) => {
                    if was.state != pane.state {
                        say(id, Changed::State);
                    }
                    if was.session != pane.session {
                        say(id, Changed::Session);
                    }
                    if was.figures != pane.figures {
                        say(id, Changed::Figures);
                    }
                }
            }
        }
        for id in before.keys().filter(|id| !self.known.contains_key(*id)) {
            say(id, Changed::Gone);
        }
        changes
    }

    /// Whether an event is a reason to look. One that carries a whole pane is
    /// not when that pane is as it was.
    fn concerns(&self, event: &Value) -> bool {
        let data = event.get("data").unwrap_or(&Value::Null);
        if let Some(pane) = data.get("pane") {
            let id = pane
                .get("pane_id")
                .and_then(Value::as_str)
                .unwrap_or_default();
            return self.known.get(id) != Some(&Pane::of(pane));
        }
        let known = data
            .get("pane_id")
            .and_then(Value::as_str)
            .and_then(|id| self.known.get(id));
        match (event.get("event").and_then(Value::as_str), known) {
            (Some("pane.agent_status_changed"), Some(pane)) => {
                data.get("agent_status")
                    .and_then(Value::as_str)
                    .map(one_state)
                    != Some(pane.state.as_str())
            }
            (None, _) => false,
            _ => true,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::Mutex;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio::net::UnixListener;

    fn pane(id: &str, state: &str, labels: Value) -> Value {
        json!({ "pane_id": id, "agent": "claude", "agent_status": state, "cwd": "/a", "tokens": labels })
    }

    fn change(pane: &str, what: Changed) -> PaneChange {
        PaneChange {
            pane: pane.into(),
            what,
        }
    }

    fn known(listed: &[Value]) -> Panes {
        let mut panes = Panes::default();
        assert_eq!(
            panes.compare(listed),
            [],
            "what is there at the start is no change"
        );
        panes
    }

    #[test]
    fn what_differs_from_the_list_before_is_said_once_and_by_kind() {
        let mut panes = known(&[
            pane("a", "working", json!({})),
            pane("b", "idle", json!({})),
            pane("c", "idle", json!({})),
        ]);
        let now = [
            pane("a", "blocked", json!({ "irr_cost_usd": "1" })),
            pane(
                "c",
                "done",
                json!({ "owner_run": "r1", "note": "somebody else's" }),
            ),
            pane("d", "idle", json!({})),
        ];
        assert_eq!(
            panes.compare(&now),
            [
                change("a", Changed::State),
                change("a", Changed::Figures),
                change("c", Changed::Session),
                change("d", Changed::Session),
                change("b", Changed::Gone),
            ]
        );
        assert_eq!(
            panes.compare(&now),
            [],
            "`done` is `idle`, and nothing is said twice"
        );
    }

    #[test]
    fn a_new_title_or_another_programs_label_is_no_reason_to_look() {
        let panes = known(&[pane("a", "working", json!({ "irr_state": "working" }))]);
        let mut same = pane(
            "a",
            "working",
            json!({ "irr_state": "working", "theirs": "7" }),
        );
        same["terminal_title"] = json!("a spinner");
        same["revision"] = json!(99);
        let updated = |pane: &Value| json!({ "event": "pane_updated", "data": { "pane": pane } });
        assert!(!panes.concerns(&updated(&same)));
        same["tokens"]["irr_state"] = json!("waiting");
        assert!(panes.concerns(&updated(&same)));

        let status = |state: &str| json!({ "event": "pane.agent_status_changed", "data": { "pane_id": "a", "agent_status": state } });
        assert!(!panes.concerns(&status("working")), "it is known already");
        assert!(panes.concerns(&status("idle")));
        assert!(panes.concerns(&json!({ "event": "tab_closed", "data": { "tab_id": "t" } })));
        assert!(panes.concerns(&updated(&pane("new", "idle", json!({})))));
        assert!(!panes.concerns(&Value::Null), "a line nobody can read");
    }

    /// A herdr with panes the test sets and events the test sends. It refuses
    /// a subscription for a pane it does not have, as the real one does.
    struct FakeHerdr {
        socket: PathBuf,
        panes: Arc<Mutex<Vec<Value>>>,
        /// The methods asked for, and the panes each subscription named.
        asked: Arc<Mutex<Vec<String>>>,
        events: broadcast::Sender<Option<Value>>,
    }

    impl Drop for FakeHerdr {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.socket);
        }
    }

    impl FakeHerdr {
        fn start(panes: Vec<Value>) -> Self {
            let socket = PathBuf::from(format!(
                "/tmp/fe-{}.sock",
                &uuid::Uuid::new_v4().simple().to_string()[..12]
            ));
            let listener = UnixListener::bind(&socket).unwrap();
            let fake = Self {
                socket,
                panes: Arc::new(Mutex::new(panes)),
                asked: Arc::default(),
                events: broadcast::channel(64).0,
            };
            let (panes, asked, events) =
                (fake.panes.clone(), fake.asked.clone(), fake.events.clone());
            tokio::spawn(async move {
                while let Ok((stream, _)) = listener.accept().await {
                    let (panes, asked, mut events) =
                        (panes.clone(), asked.clone(), events.subscribe());
                    tokio::spawn(async move {
                        let (read, mut write) = stream.into_split();
                        let mut line = String::new();
                        BufReader::new(read).read_line(&mut line).await.unwrap();
                        let request: Value = serde_json::from_str(&line).unwrap();
                        let there = panes.lock().unwrap().clone();
                        if request["method"] == "pane.list" {
                            asked.lock().unwrap().push("list".into());
                            let _ = write
                                .write_all(
                                    format!("{}\n", json!({ "result": { "panes": there } }))
                                        .as_bytes(),
                                )
                                .await;
                            return;
                        }
                        let wanted: Vec<String> = request["params"]["subscriptions"]
                            .as_array()
                            .unwrap()
                            .iter()
                            .filter_map(|s| s["pane_id"].as_str().map(String::from))
                            .collect();
                        asked
                            .lock()
                            .unwrap()
                            .push(format!("subscribe {}", wanted.join(",")));
                        if wanted
                            .iter()
                            .any(|w| !there.iter().any(|p| p["pane_id"] == w.as_str()))
                        {
                            let _ = write
                                .write_all(
                                    b"{\"error\":{\"code\":\"pane_not_found\",\"message\":\"\"}}\n",
                                )
                                .await;
                            return;
                        }
                        let _ = write
                            .write_all(b"{\"result\":{\"type\":\"subscription_started\"}}\n")
                            .await;
                        while let Ok(Some(event)) = events.recv().await {
                            if write
                                .write_all(format!("{event}\n").as_bytes())
                                .await
                                .is_err()
                            {
                                return;
                            }
                        }
                    });
                }
            });
            fake
        }

        fn set(&self, panes: Vec<Value>) {
            *self.panes.lock().unwrap() = panes;
        }

        fn asked(&self, what: &str) -> usize {
            self.asked
                .lock()
                .unwrap()
                .iter()
                .filter(|a| a.starts_with(what))
                .count()
        }

        async fn until(&self, what: &str, times: usize) {
            let all = async {
                while self.asked(what) < times {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            };
            let waited = tokio::time::timeout(Duration::from_secs(10), all).await;
            waited.unwrap_or_else(|_| {
                panic!(
                    "{what} was not asked {times} times: {:?}",
                    self.asked.lock().unwrap()
                )
            });
        }

        fn hub(&self) -> Arc<HerdrEvents> {
            let api = HerdrApi::new("/nonexistent/herdr");
            api.set_socket(Some(self.socket.clone()));
            HerdrEvents::new(Arc::new(api))
        }
    }

    async fn next(changes: &mut broadcast::Receiver<PaneChange>) -> PaneChange {
        tokio::time::timeout(Duration::from_secs(10), changes.recv())
            .await
            .expect("a change")
            .unwrap()
    }

    #[tokio::test]
    async fn two_listeners_share_one_subscription_and_a_title_asks_herdr_nothing() {
        let fake = FakeHerdr::start(vec![pane("a", "working", json!({}))]);
        let hub = fake.hub();
        let (mut one, mut two) = (hub.listen(), hub.listen());
        // Before the subscription, and once after it.
        fake.until("list", 2).await;
        for n in 0..50 {
            let mut titled = pane("a", "working", json!({}));
            titled["terminal_title"] = json!(format!("spinner {n}"));
            fake.events
                .send(Some(
                    json!({ "event": "pane_updated", "data": { "pane": titled } }),
                ))
                .unwrap();
        }
        tokio::time::sleep(SETTLE * 2).await;
        assert_eq!((fake.asked("list"), fake.asked("subscribe")), (2, 1));
        assert!(one.try_recv().is_err(), "nobody is told of a title");

        fake.set(vec![pane("a", "idle", json!({}))]);
        fake.events.send(Some(json!({ "event": "pane.agent_status_changed", "data": { "pane_id": "a", "agent_status": "idle" } }))).unwrap();
        assert_eq!(next(&mut one).await, change("a", Changed::State));
        assert_eq!(next(&mut two).await, change("a", Changed::State));
        assert_eq!(fake.asked("subscribe"), 1);
    }

    #[tokio::test]
    async fn a_new_pane_is_subscribed_to_and_a_closed_tab_shows_as_gone() {
        let fake = FakeHerdr::start(vec![pane("a", "idle", json!({}))]);
        let mut changes = fake.hub().listen();
        fake.until("list", 2).await;
        let b = pane("b", "working", json!({}));
        fake.set(vec![pane("a", "idle", json!({})), b.clone()]);
        fake.events
            .send(Some(
                json!({ "event": "pane_created", "data": { "pane": b } }),
            ))
            .unwrap();
        assert_eq!(next(&mut changes).await, change("b", Changed::Session));
        fake.until("subscribe a,b", 1).await;
        let lists = fake.asked("list");
        fake.until("list", lists + 1).await;
        fake.set(vec![b]);
        fake.events
            .send(Some(
                json!({ "event": "tab_closed", "data": { "tab_id": "t1" } }),
            ))
            .unwrap();
        assert_eq!(next(&mut changes).await, change("a", Changed::Gone));
    }

    #[tokio::test]
    async fn a_lost_connection_is_opened_again_and_what_was_missed_is_said() {
        let fake = FakeHerdr::start(vec![pane("a", "working", json!({}))]);
        let mut changes = fake.hub().listen();
        fake.until("list", 2).await;
        fake.set(vec![pane("a", "blocked", json!({}))]);
        fake.events.send(None).unwrap();
        assert_eq!(next(&mut changes).await, change("a", Changed::State));
        fake.until("subscribe", 2).await;
    }

    #[tokio::test]
    async fn a_pane_gone_between_the_list_and_the_subscription_is_looked_for_again() {
        let fake = FakeHerdr::start(vec![
            pane("a", "idle", json!({})),
            pane("b", "idle", json!({})),
        ]);
        let api = HerdrApi::new("/nonexistent/herdr");
        api.set_socket(Some(fake.socket.clone()));
        let whole = vec![json!({ "type": "pane.agent_status_changed", "pane_id": "gone" })];
        assert!(
            api.subscribe(whole).await.unwrap().is_none(),
            "no error: look again"
        );
        let (out, mut changes) = broadcast::channel(8);
        let mut panes = known(&[
            pane("a", "idle", json!({})),
            pane("b", "idle", json!({})),
            pane("gone", "idle", json!({})),
        ]);
        connect(&api, &out, &mut panes).await.unwrap();
        assert_eq!(changes.try_recv().unwrap(), change("gone", Changed::Gone));
        assert_eq!(
            panes
                .subscribed
                .iter()
                .map(String::as_str)
                .collect::<Vec<_>>(),
            ["a", "b"]
        );
    }

    #[tokio::test]
    async fn with_nobody_left_to_tell_it_ends_and_starts_again_for_the_next() {
        let fake = FakeHerdr::start(vec![pane("a", "idle", json!({}))]);
        let hub = fake.hub();
        drop(hub.listen());
        let ended = async {
            while hub.listening.load(Ordering::SeqCst) {
                tokio::time::sleep(Duration::from_millis(5)).await
            }
        };
        tokio::time::timeout(Duration::from_secs(10), ended)
            .await
            .expect("it ends");
        let mut changes = hub.listen();
        let lists = fake.asked("list");
        fake.until("list", lists + 2).await;
        fake.set(vec![]);
        fake.events
            .send(Some(json!({ "event": "workspace_closed", "data": {} })))
            .unwrap();
        assert_eq!(next(&mut changes).await, change("a", Changed::Gone));
    }
}
