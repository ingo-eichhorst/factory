use super::store::StandingUsageStore;
use super::*;
use crate::usage::{SessionUsage, SubagentUsage};
use factory_kernel::Observed;

/// Booking began at 10:00; everything below is minutes after that.
fn at(minute: i64) -> DateTime<Utc> {
    "2027-01-05T10:00:00Z".parse::<DateTime<Utc>>().unwrap() + TimeDelta::minutes(minute)
}

fn tokens(input: u64) -> TokenCounts {
    TokenCounts { input: Some(input), output: Some(0), cache_read: Some(0), cache_write: Some(0) }
}

fn cost(usd: f64) -> UsageCost {
    UsageCost { usd: Some(usd), pricing_source: Some("prices@1".into()) }
}

fn used(conversation: &str, input: u64, usd: f64) -> HarnessUsage {
    HarnessUsage {
        session_id: conversation.into(),
        adapter: Some("claude-code".into()),
        model: Some("a-model".into()),
        tokens: tokens(input),
        cost: cost(usd),
        elapsed_seconds: None,
        active_seconds: None,
        subagents: Vec::new(),
        rate_limit: None,
        digest: None,
        unavailable: Default::default(),
    }
}

fn with_subagent(mut of: HarnessUsage, id: &str, input: u64, usd: f64) -> HarnessUsage {
    of.subagents.push(SubagentUsage { session_id: id.into(), tokens: tokens(input), cost: cost(usd) });
    of
}

/// A reading of `demo/keeper`'s session, started a minute after booking began.
fn reading(minute: i64, sessions: Vec<HarnessUsage>) -> StandingAgentUsage {
    let usage = SessionUsage { sessions, ..SessionUsage::nothing() };
    StandingAgentUsage {
        subject: "demo/keeper".into(),
        scope: "demo".into(),
        agent: "keeper".into(),
        adapter: "claude-code".into(),
        provider_account: Some("plan".into()),
        started_at: at(1),
        resumed: None,
        at: at(minute),
        ended: false,
        usage: Observed::known("stub", usage),
    }
}

fn silent(minute: i64) -> StandingAgentUsage {
    StandingAgentUsage { usage: Observed::unknown("stub", "it is not running"), ..reading(minute, Vec::new()) }
}

fn ended(reading: StandingAgentUsage) -> StandingAgentUsage {
    StandingAgentUsage { ended: true, ..reading }
}

/// The ledger as the daemon keeps it: every step through the store.
struct Books(StandingUsageStore);

impl Books {
    fn new() -> Self {
        Self(StandingUsageStore::in_memory().unwrap())
    }

    async fn read(&self, reading: StandingAgentUsage) {
        self.read_beside(reading, Vec::new()).await;
    }

    /// `runs` is what runs read of the conversation `shared`.
    async fn read_beside(&self, reading: StandingAgentUsage, runs: Vec<RunReading>) {
        let ledger = Ledger { origin: at(0), ..self.0.ledger(&reading, Some("plan")).await.unwrap() };
        let runs = [("shared".to_string(), runs)].into();
        let (row, marks) = book(&reading, Some("plan"), &runs, ledger);
        self.0.keep(row, marks).await.unwrap();
    }

    async fn rows(&self) -> Vec<StandingUsage> {
        self.0.between(at(-60), at(100_000)).await.unwrap()
    }

    async fn sum(&self) -> CostRow {
        let mut sum = CostRow::new("total", None);
        add_standing(&mut sum, &self.rows().await);
        sum
    }

    /// Cost, tokens, and how many agents are unknown, partial, short of tokens.
    async fn says(&self) -> (f64, u64, [u32; 3]) {
        let sum = self.sum().await;
        let standing = &sum.standing;
        assert_eq!(standing.cost_usd, sum.cost_usd);
        let cents = (sum.cost_usd * 100.0).round() / 100.0;
        (cents, sum.tokens.input, [standing.unknown, standing.partial, standing.tokens_incomplete])
    }
}

const MEASURED: [u32; 3] = [0, 0, 0];
const AT_LEAST: [u32; 3] = [0, 1, 1];

#[tokio::test]
async fn a_conversation_is_booked_by_what_it_grew_and_never_twice() {
    let books = Books::new();
    books.read(reading(5, vec![used("a", 100, 1.0)])).await;
    books.read(reading(15, vec![used("a", 250, 2.5)])).await;
    for _ in 0..2 {
        // The same reading again, and an idle hour: nothing.
        books.read(reading(65, vec![used("a", 400, 4.0)])).await;
        books.read(reading(70, vec![used("a", 400, 4.0)])).await;
    }
    assert_eq!(books.says().await, (4.0, 400, MEASURED));
    let rows = books.rows().await;
    assert_eq!(rows.iter().map(|row| row.cost_usd.unwrap()).collect::<Vec<_>>(), [2.5, 1.5], "one row an hour");
    assert_eq!(rows[0].provider_account.as_deref(), Some("plan"));
    assert!(rows[0].models.contains("a-model") && rows[0].pricing_sources.contains("prices@1"));
    assert_eq!(books.sum().await.standing.agents, 1);
}

#[tokio::test]
async fn a_new_conversation_counts_whole_and_the_one_it_left_unread_is_a_lower_bound() {
    let books = Books::new();
    books.read(reading(5, vec![used("a", 100, 1.0)])).await;
    books.read(reading(15, vec![used("b", 30, 0.3)])).await;
    assert_eq!(books.says().await, (1.3, 130, AT_LEAST), "a's last minutes were never read");

    // Read right before its session was ended, nothing of it is missing.
    let books = Books::new();
    books.read(reading(5, vec![used("a", 100, 1.0)])).await;
    books.read(ended(reading(15, vec![used("a", 120, 1.2)]))).await;
    let next = StandingAgentUsage { started_at: at(16), ..reading(20, vec![used("b", 30, 0.3)]) };
    books.read(next).await;
    assert_eq!(books.says().await, (1.5, 150, MEASURED));
}

#[tokio::test]
async fn what_was_used_before_anybody_looked_is_not_booked_and_said_to_be_missing() {
    let old = HarnessUsage { elapsed_seconds: Some(86_400.0), ..used("a", 9_000, 90.0) };
    let resumed = StandingAgentUsage { resumed: Some("a".into()), ..reading(5, vec![used("a", 9_000, 90.0)]) };
    let up_before = StandingAgentUsage { started_at: at(-600), ..reading(5, vec![used("a", 9_000, 90.0)]) };
    for first in [reading(5, vec![old]), resumed, up_before] {
        let books = Books::new();
        books.read(first).await;
        books.read(reading(15, vec![used("a", 9_100, 91.0)])).await;
        assert_eq!(books.says().await, (1.0, 100, AT_LEAST));
    }
    // One with a life before that had used nothing is missing nothing.
    let books = Books::new();
    let fresh = StandingAgentUsage { started_at: at(-600), ..reading(5, vec![used("a", 0, 0.0)]) };
    books.read(fresh).await;
    books.read(reading(15, vec![used("a", 100, 1.0)])).await;
    assert_eq!(books.says().await, (1.0, 100, MEASURED));
}

#[tokio::test]
async fn silence_is_unknown_with_its_reason_until_the_next_answer_makes_up_for_it() {
    let books = Books::new();
    books.read(silent(5)).await;
    books.read(silent(15)).await;
    assert_eq!(books.says().await, (0.0, 0, [1, 0, 1]), "one agent, unknown");
    assert_eq!(books.rows().await[0].unknown.as_deref(), Some("it is not running"));
    books.read(silent(75)).await;
    assert_eq!(books.rows().await.len(), 2, "said again in the next hour");

    books.read(reading(85, vec![used("a", 100, 1.0)])).await;
    assert_eq!(books.says().await, (1.0, 100, MEASURED));
    books.read(silent(130)).await;
    assert_eq!(books.says().await, (1.0, 100, AT_LEAST), "what came after the last answer is open again");
    // It answers, and nothing was used meanwhile: that closes it as well.
    books.read(reading(140, vec![used("a", 100, 1.0)])).await;
    assert_eq!(books.says().await, (1.0, 100, MEASURED));
}

#[tokio::test]
async fn a_session_that_died_unread_is_made_up_for_only_if_its_conversation_comes_back() {
    for (next, says) in [("a", (2.0, 200, MEASURED)), ("b", (3.0, 300, AT_LEAST))] {
        let books = Books::new();
        books.read(reading(5, vec![used("a", 100, 1.0)])).await;
        books.read(ended(silent(9))).await;
        assert_eq!(books.says().await, (1.0, 100, AT_LEAST), "nobody knows yet");
        books.read(StandingAgentUsage { started_at: at(10), ..reading(15, vec![used(next, 200, 2.0)]) }).await;
        assert_eq!(books.says().await, says);
    }
}

#[tokio::test]
async fn a_session_nobody_ever_read_is_not_forgotten_when_the_next_one_answers() {
    let books = Books::new();
    books.read(silent(5)).await;
    books.read(ended(silent(9))).await;
    books.read(StandingAgentUsage { started_at: at(10), ..reading(15, vec![used("b", 200, 2.0)]) }).await;
    assert_eq!(books.says().await, (2.0, 200, AT_LEAST));
    assert!(books.rows().await[0].notes.iter().any(|note| note.contains("before anybody could say")));
}

#[tokio::test]
async fn a_figure_the_observer_cannot_say_yet_is_booked_once_it_can() {
    let unpriced = |input| HarnessUsage { cost: UsageCost::default(), ..used("a", input, 0.0) };
    let books = Books::new();
    books.read(reading(5, vec![unpriced(100)])).await;
    assert_eq!(books.says().await, (0.0, 100, [1, 0, 0]), "tokens, and a cost nobody can say");
    books.read(reading(15, vec![used("a", 200, 2.0)])).await;
    assert_eq!(books.says().await, (2.0, 200, MEASURED));

    // It ends without ever being priced again: that part stays missing.
    books.read(ended(reading(25, vec![unpriced(300)]))).await;
    assert_eq!(books.says().await, (2.0, 300, [0, 1, 0]));
}

#[tokio::test]
async fn a_figure_that_went_backwards_is_counted_from_where_it_fell_to() {
    let books = Books::new();
    books.read(reading(5, vec![used("a", 100, 1.0)])).await;
    books.read(reading(15, vec![used("a", 40, 0.4)])).await;
    books.read(reading(25, vec![used("a", 50, 0.5)])).await;
    assert_eq!(books.says().await, (1.1, 110, AT_LEAST));
}

#[tokio::test]
async fn subagents_are_counted_beside_their_parent_and_only_once() {
    let books = Books::new();
    books.read(reading(5, vec![with_subagent(used("a", 100, 1.0), "s", 10, 0.1)])).await;
    books.read(reading(15, vec![with_subagent(used("a", 200, 2.0), "s", 50, 0.5)])).await;
    books.read(reading(25, vec![with_subagent(used("a", 200, 2.0), "s", 50, 0.5)])).await;
    books.read(reading(35, vec![used("a", 300, 3.0)])).await;
    assert_eq!(books.says().await, (3.5, 350, MEASURED), "it had finished before it was no longer listed");
    books.read(reading(45, vec![with_subagent(used("a", 300, 3.0), "s", 50, 0.5)])).await;
    assert_eq!(books.says().await, (3.5, 350, MEASURED), "listed again is not used again");

    books.read(reading(55, vec![with_subagent(used("a", 300, 3.0), "s", 60, 0.6)])).await;
    books.read(reading(58, vec![used("a", 300, 3.0)])).await;
    assert_eq!(books.says().await, (3.6, 360, AT_LEAST), "gone while it was still working");
}

#[tokio::test]
async fn a_subagent_nobody_could_price_leaves_a_gap_when_it_is_no_longer_listed() {
    let unpriced = || {
        let mut of = with_subagent(used("a", 100, 1.0), "s", 10, 0.0);
        of.subagents[0].cost = UsageCost::default();
        of
    };
    let books = Books::new();
    books.read(reading(5, vec![unpriced()])).await;
    books.read(reading(15, vec![unpriced()])).await;
    assert_eq!(books.says().await, (1.0, 110, [0, 1, 0]), "listed, and its cost still open");
    books.read(reading(25, vec![used("a", 100, 1.0)])).await;
    assert_eq!(books.says().await, (1.0, 110, [0, 1, 0]), "its tokens are counted, its cost never will be");
}

#[tokio::test]
async fn what_a_run_read_of_the_same_conversation_is_the_runs_alone() {
    let run = |last: (i64, u64, f64), open| RunReading {
        first: Some((at(10), used("shared", 150, 1.5))),
        last: (at(last.0), used("shared", last.1, last.2)),
        open,
    };
    let books = Books::new();
    books.read(reading(5, vec![used("shared", 100, 1.0)])).await;
    // While the run is open nothing of it is booked here, grown or not.
    books.read_beside(reading(15, vec![used("shared", 300, 3.0)]), vec![run((10, 150, 1.5), true)]).await;
    assert_eq!(books.says().await, (1.0, 100, MEASURED));
    // The run booked 1.5 to 4.0. Before and after that are the agent's.
    books.read_beside(reading(35, vec![used("shared", 420, 4.2)]), vec![run((30, 400, 4.0), false)]).await;
    assert_eq!(books.says().await, (1.7, 170, MEASURED));
    books.read_beside(reading(45, vec![used("shared", 430, 4.3)]), vec![run((30, 400, 4.0), false)]).await;
    assert_eq!(books.says().await, (1.8, 180, MEASURED));

    // One the run read before anybody here did: what it had used by then is
    // the agent's if it began in this session, and said to be missing if not.
    let first = || reading(35, vec![used("shared", 420, 4.2)]);
    for (reading, says) in [
        (first(), (1.7, 170, MEASURED)),
        (StandingAgentUsage { resumed: Some("shared".into()), ..first() }, (0.2, 20, AT_LEAST)),
        (StandingAgentUsage { started_at: at(20), ..first() }, (0.2, 20, AT_LEAST)),
    ] {
        let books = Books::new();
        books.read_beside(reading, vec![run((30, 400, 4.0), false)]).await;
        assert_eq!(books.says().await, says);
    }
    // And one that began in the run is the run's whole.
    let books = Books::new();
    books.read_beside(first(), vec![RunReading { first: None, ..run((30, 400, 4.0), false) }]).await;
    assert_eq!(books.says().await, (0.2, 20, MEASURED));
}

#[tokio::test]
async fn two_agents_in_one_conversation_book_it_once_between_them() {
    let books = Books::new();
    let other = |minute, usage| StandingAgentUsage { subject: "demo/keeper#2".into(), ..reading(minute, vec![usage]) };
    books.read(reading(5, vec![used("a", 100, 1.0)])).await;
    books.read(other(6, used("a", 110, 1.1))).await;
    books.read(reading(15, vec![used("a", 200, 2.0)])).await;
    books.read(other(16, used("a", 200, 2.0))).await;
    assert_eq!(books.says().await, (2.0, 200, MEASURED));
    assert_eq!(books.sum().await.standing.agents, 2);
}

#[tokio::test]
async fn use_listed_by_process_only_is_open_until_it_has_a_conversation() {
    let books = Books::new();
    books.read(reading(5, vec![used("a", 100, 1.0), used("proc-42", 50, 0.5)])).await;
    assert_eq!(books.says().await, (1.0, 100, AT_LEAST));
    books.read(reading(15, vec![used("a", 100, 1.0), used("b", 60, 0.6)])).await;
    assert_eq!(books.says().await, (1.6, 160, MEASURED));
}

#[tokio::test]
async fn use_of_a_process_that_goes_without_a_conversation_is_missing_for_good() {
    let last = [
        reading(75, vec![used("a", 120, 1.2)]),
        ended(reading(75, vec![used("a", 120, 1.2)])),
        ended(silent(75)),
    ];
    for (last, cents) in last.into_iter().zip([(1.2, 120), (1.2, 120), (1.0, 100)]) {
        let books = Books::new();
        books.read(reading(5, vec![used("a", 100, 1.0), used("proc-42", 50, 0.5)])).await;
        // Nobody answers in between, in the next hour too: still not settled.
        books.read(silent(15)).await;
        books.read(silent(65)).await;
        books.read(last).await;
        books.read(StandingAgentUsage { started_at: at(76), ..reading(80, vec![used("a", 120, 1.2)]) }).await;
        let (usd, tokens, gaps) = books.says().await;
        assert!(usd >= cents.0 && tokens >= cents.1);
        assert_eq!(gaps, AT_LEAST, "{:?}", books.rows().await);
        assert!(books.rows().await.iter().any(|row| row.notes.contains(UNNAMED)));
        assert!(books.rows().await.last().unwrap().unnamed.is_empty(), "said once");
    }
}

#[tokio::test]
async fn a_conversation_of_a_run_is_what_a_process_was_only_when_it_was_not_there_before() {
    let run = |from, to| {
        vec![RunReading {
            first: Some((at(from), used("shared", 10, 0.1))),
            last: (at(to), used("shared", 20, 0.2)),
            open: true,
        }]
    };
    let shared = || used("shared", 20, 0.2);

    // Listed beside it from the start, so what the process used is gone.
    let books = Books::new();
    books.read_beside(reading(5, vec![shared(), used("proc-42", 50, 0.5)]), run(3, 5)).await;
    books.read_beside(silent(15), run(3, 15)).await;
    books.read_beside(reading(25, vec![shared()]), run(3, 25)).await;
    let notes = |rows: Vec<StandingUsage>| rows.iter().any(|row| row.notes.contains(UNNAMED));
    assert!(notes(books.rows().await), "{:?}", books.rows().await);

    // Listed in its place, it is the run's now.
    let books = Books::new();
    books.read(reading(5, vec![used("proc-42", 50, 0.5)])).await;
    books.read_beside(reading(25, vec![shared()]), run(6, 25)).await;
    assert!(!notes(books.rows().await), "{:?}", books.rows().await);
}

#[tokio::test]
async fn booking_begins_once_and_an_older_reading_changes_nothing() {
    let dir = std::env::temp_dir().join(format!("factory-standing-usage-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("f.sqlite");
    let origin = |store: StandingUsageStore| async move { store.ledger(&silent(1), None).await.unwrap().origin };
    let first = origin(StandingUsageStore::open(&path).unwrap()).await;
    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    assert_eq!(origin(StandingUsageStore::open(&path).unwrap()).await, first, "a restart is not a new beginning");
    std::fs::remove_dir_all(dir).ok();

    let books = Books::new();
    books.read(reading(15, vec![used("a", 200, 2.0)])).await;
    books.read(reading(5, vec![used("a", 100, 1.0)])).await;
    books.read(silent(6)).await;
    assert_eq!(books.says().await, (2.0, 200, MEASURED));
}
