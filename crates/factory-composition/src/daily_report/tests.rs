use super::*;
use factory_kernel::{ControlRef, CostRow, Status};
use factory_process::owner_messages::{OwnerItem, SOURCE_OPERATIONS};
use factory_process::task::{CronSchedule, Schedule, TaskStatus};
use serde_json::json;

const KINDS: DecisionKinds = DecisionKinds { decided: "orchestrator_decided", decision: "decision", labels: &["decides.run", "decides.items"] };

fn at(text: &str) -> DateTime<Utc> {
    text.parse().unwrap()
}

/// Monday, 07:30 in Berlin.
fn now() -> DateTime<Utc> {
    at("2026-11-02T06:30:00Z")
}

fn ago(minutes: i64) -> DateTime<Utc> {
    now() - Duration::minutes(minutes)
}

fn message(id: &str, class: Class, scope: &str, title: &str) -> OwnerMessage {
    let item = OwnerItem {
        key: format!("key {id}"),
        kind: "blocked".into(),
        source: SOURCE_OPERATIONS.into(),
        class,
        severity: None,
        scope: Some(scope.into()),
        task_id: Some(id.into()),
        run_id: None,
        agent: None,
        title: title.into(),
        text: format!("text of {id}"),
        href: task_href(Some(scope), id),
        since: ago(300),
        asked: None,
        choice: None,
        actions: Vec::new(),
        recommendation: None,
        tried: None,
        why_owner: None,
        also_of: Vec::new(),
    };
    OwnerMessage::new(item, class, ago(300))
}

fn task(id: &str, scope: &str, title: &str) -> Task {
    Task {
        after: None,
        after_condition: None,
        id: id.into(),
        title: title.into(),
        instructions: String::new(),
        scope: scope.into(),
        agent: "shell".into(),
        runtime: "herdr".into(),
        status: TaskStatus::Done,
        schedule: None,
        estimate_seconds: None,
        estimate: None,
        estimate_origin: None,
        result: None,
        routed_to: None,
        error: None,
        runs: 1,
        ack_timeout_seconds: None,
        timeout_seconds: None,
        blocked_timeout_seconds: None,
        labels: Default::default(),
        created_at: ago(9000),
        updated_at: ago(10),
        last_run_at: None,
        next_run_at: None,
        worktree: false,
        knowledge_hints: false,
        workflow_origin: None,
        parent_task_id: None,
        decomposition_part: None,
        depends_on: Vec::new(),
        bench_origin: None,
        retry: None,
        pending_retry: None,
        schedule_paused: false,
        category: None,
        intake: None,
        failure: None,
        closure: None,
        slot_wait: None,
        deliver: None,
        created_from: None,
        direct: None,
    }
}

fn daily(id: &str, scope: &str, title: &str) -> Task {
    let schedule = Schedule::Cron(CronSchedule { expr: "0 3 * * *".into(), timezone: None });
    Task { schedule: Some(schedule), next_run_at: Some(at("2026-11-03T03:00:00Z")), status: TaskStatus::Pending, ..task(id, scope, title) }
}

fn run(id: &str, task: &str, status: RunStatus, ended: i64) -> Run {
    let ended_at = status.is_terminal().then(|| ago(ended));
    serde_json::from_value(json!({
        "id": id, "task_id": task, "attempt": 1, "status": status, "trigger": "manual", "agent": "shell", "runtime": "herdr",
        "started_at": ago(ended + 20), "ended_at": ended_at,
    }))
    .unwrap()
}

fn says(mut run: Run, result: &str) -> Run {
    run.result = Some(result.into());
    run
}

fn because(mut run: Run, error: &str) -> Run {
    run.error = Some(error.into());
    run
}

fn journal(task: &str, kind: &str, data: serde_json::Value) -> (String, TaskEntry) {
    let mut entry = TaskEntry::new("manager", kind, String::new()).with_data(data);
    entry.at = ago(200);
    (task.into(), entry)
}

fn control(id: &str, title: &str, status: Status) -> factory_direction::policy::ControlStatus {
    factory_direction::policy::ControlStatus {
        control: ControlRef { framework: "cra".into(), id: id.into() },
        title: title.into(),
        kind: serde_json::from_value(json!("regulation")).unwrap(),
        refs: Vec::new(),
        status,
    }
}

fn policies(scope: &str, statuses: Vec<factory_direction::policy::ControlStatus>) -> PolicyReport {
    serde_json::from_value(json!({
        "rows": [{ "scope": scope, "statuses": statuses, "rollup": [] }], "rollup": [], "not_applicable": [], "findings": [], "catalogues": [],
    }))
    .unwrap()
}

fn goals(scope: &str, band: Option<&str>) -> CycleReport {
    serde_json::from_value(json!({
        "cycle_id": "2026-q4", "status": "current", "elapsed": 0.3,
        "objectives": [{ "objective": "o1", "title": "O", "scope": scope, "score": null, "key_results": [{
            "kr": "o1/k1", "title": "40 subscribers", "kind": "committed", "manual": false,
            "baseline": 0.0, "target": 40.0, "value": 3.0, "score": 0.1, "band": band, "on_pace": false, "source": "", "reasons": [], "confidence": null,
        }] }],
    }))
    .unwrap()
}

fn date(id: &str, scope: Option<&str>, due: DateTime<Utc>) -> ImportantDateEntry {
    serde_json::from_value(json!({
        "observation": {
            "id": id, "name": format!("name of {id}"), "kind": "other", "scope": scope, "expires_at": due, "no_expiry": false,
            "basis": "declared", "source": "declaration", "detail": "", "observed_at": null, "attempted_at": now(), "issue": null,
            "affects": [], "lead_seconds": 0, "renew": "", "owner": "",
        },
        "declared_expires_at": null, "declared_no_expiry": false, "conflict": false, "state": "due_soon", "milestone": null,
        "scheduled_risks": [], "href": format!("#all/infra/dates/date/{id}"), "resolved": false,
    }))
    .unwrap()
}

fn row(scope: &str, runs: u32, usd: f64) -> CostRow {
    CostRow { key: scope.into(), runs, cost_usd: usd, tokens: factory_kernel::TokenSums { input: 1_000_000, ..Default::default() }, ..Default::default() }
}

fn spend(rows: Vec<CostRow>) -> CostReport {
    let total = CostRow { runs: rows.iter().map(|r| r.runs).sum(), cost_usd: rows.iter().map(|r| r.cost_usd).sum(), ..Default::default() };
    serde_json::from_value(json!({ "group_by": "scope", "from": ago(1440), "to": now(), "rows": rows, "total": total, "unattributed_runs": 0, "daily": [] })).unwrap()
}

fn budgets(rows: Vec<CostRow>, limits: &[(&str, &str, f64, f64)]) -> budget::Report {
    let of = |(scope, path, limit, spent): &(&str, &str, f64, f64)| {
        json!({
            "id": scope, "scope": scope, "path": path, "relation": "self", "monthly_usd": limit, "spent": row(scope, 1, *spent), "unattributed_runs": 0, "daily": [],
            "assessment": { "state": if spent > limit { "over" } else { "within" }, "reason": "" },
        })
    };
    serde_json::from_value(json!({
        "catalogue": "", "month": { "from": ago(2000), "until": now(), "as_of": now() }, "group_by": "scope",
        "spend": spend(rows), "budgets": limits.iter().map(of).collect::<Vec<_>>(), "findings": [],
    }))
    .unwrap()
}

fn frame() -> Frame {
    Frame { language: Language::En, tz: chrono_tz::Europe::Berlin, link_base: Some("https://factory.example/".into()), reduced: BTreeSet::new() }
}

/// A day on which nothing happened, and all of it could be read.
fn quiet() -> Records {
    Records {
        needs: Some(Vec::new()),
        runs: Some(Vec::new()),
        tasks: Some(Vec::new()),
        decisions: Some(Vec::new()),
        policies: Some(policies("site", Vec::new())),
        goals: Some(goals("site", Some("green"))),
        dates: Some(Vec::new()),
        spend: Some(spend(Vec::new())),
        budgets: Some(budgets(Vec::new(), &[])),
        ..Default::default()
    }
}

/// One with something in every section, all of it of `scope`.
fn busy(scope: &str) -> Records {
    let mut asks = message("t-ask", Class::Question, scope, "Secret ask title");
    asks.item.recommendation = Some("Secret recommendation".into());
    let mut note = message("t-note", Class::Report, scope, "Secret note title");
    note.item.source = SOURCE_NOTIFY.into();
    note.item.text = "Secret note line one\nSecret note line two".into();
    let mut owed = task("t-failed", scope, "Secret failed title");
    owed.status = TaskStatus::Pending;
    Records {
        needs: Some(vec![asks]),
        noted: vec![note],
        runs: Some(vec![
            because(run("r1", "t-failed", RunStatus::Failed, 100), "Secret error"),
            says(run("r2", "t-done", RunStatus::Done, 90), "Secret result, https://github.com/acme/secret/pull/12."),
        ]),
        tasks: Some(vec![owed, task("t-done", scope, "Secret done title"), task("t-asked", scope, "Secret decided title")]),
        decisions: Some(vec![journal("t-asked", KINDS.decided, json!({ "decision_task": "d1", "answer": "Secret answer", "reason": "Secret reason" }))]),
        policies: Some(policies(scope, vec![control("art-13", "Secret control", Status::Open { reasons: Vec::new() })])),
        goals: Some(goals(scope, Some("red"))),
        dates: Some(vec![ImportantDateEntry { ..date("secret-date", Some(scope), now() + Duration::days(3)) }]),
        spend: Some(spend(vec![row(scope, 2, 7.77)])),
        budgets: Some(budgets(vec![row(scope, 9, 77.7)], &[(scope, scope, 100.0, 77.7)])),
        ..Default::default()
    }
}

fn earlier(scope: &str) -> Seen {
    let was = Records {
        policies: Some(policies(scope, vec![control("art-13", "", Status::Satisfied { reasons: Vec::new() })])),
        goals: Some(goals(scope, Some("green"))),
        ..Default::default()
    };
    Seen::now(&was, None)
}

fn day<'a>(records: &'a Records, seen: Option<&'a Seen>, frame: &'a Frame) -> Day<'a> {
    Day { since: ago(1440), now: now(), before: Before::Fine, seen, frame, kinds: KINDS, records, limit: None }
}

fn written(records: &Records, seen: Option<&Seen>, frame: &Frame) -> Letter {
    write(&day(records, seen, frame))
}

/// The lines under one heading of the plain text.
fn section(letter: &Letter, title: &str) -> String {
    let from = letter.text.find(&format!("\n{}\n", title.to_uppercase())).unwrap_or_else(|| panic!("no {title} in\n{}", letter.text));
    let rest = &letter.text[from + title.len() + 2..];
    rest[..rest.find("\n\n\n").unwrap_or(rest.len())].trim().to_string()
}

/// What a reader sees of the HTML: its text without the elements.
fn seen_of(html: &str) -> String {
    let body = &html[html.find("<body").unwrap()..];
    let mut out = String::new();
    let mut inside = false;
    for c in body.chars() {
        match c {
            '<' => inside = true,
            '>' => (inside, _) = (false, out.push(' ')),
            c if !inside => out.push(c),
            _ => {}
        }
    }
    let plain = out.replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&#39;", "'").replace("&amp;", "&");
    plain.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[test]
fn a_quiet_day_has_every_section_and_says_that_nothing_was() {
    let letter = written(&quiet(), Some(&earlier("site")), &frame());
    assert!(letter.text.starts_with("Since yesterday 07:30: nothing needs you, nothing was finished and nothing failed.\n"), "{}", letter.text);
    assert_eq!(letter.subject, "Daily report 2 Nov: nothing needs you");
    for title in ["What needs you", "What the manager decided for you", "What failed", "What was finished"] {
        assert_eq!(section(&letter, title), "Nothing.", "{title}");
    }
    let moved = section(&letter, "Policies, goals and deadlines");
    assert_eq!(moved, "No policy and no goal changed its state.\nNo deadline in the next 14 days.");
    assert_eq!(section(&letter, "Cost and usage"), "Since yesterday 07:30: no run, no cost.\nThis month so far: $0.00.");
    assert!(!letter.text.contains("FOR THE RECORD"), "only when there is something: {}", letter.text);
}

#[test]
fn a_busy_day_has_its_six_sections_in_the_order_of_the_issue() {
    let records = busy("site");
    let letter = written(&records, Some(&earlier("site")), &frame());
    assert!(letter.text.starts_with("Since yesterday 07:30: 1 thing needs you, 1 task was finished and 1 task failed.\n"), "{}", letter.text);
    let order = ["What needs you", "What the manager decided for you", "What failed", "What was finished", "Policies, goals and deadlines", "Cost and usage", "For the record"];
    let places: Vec<usize> = order.iter().map(|t| letter.text.find(&t.to_uppercase()).unwrap()).collect();
    assert!(places.is_sorted(), "{places:?}");

    let link = "https://factory.example/#site/proc/tasks/task/";
    assert_eq!(section(&letter, order[0]), format!("• Secret ask title (site)\n  text of t-ask\n  Recommended: Secret recommendation\n  {link}t-ask"));
    assert_eq!(section(&letter, order[1]), format!("• Secret decided title (site)\n  Answer: Secret answer\n  Why: Secret reason\n  {link}t-asked"));
    assert_eq!(
        section(&letter, order[2]),
        format!("• Secret failed title (site)\n  Failed today 05:50: Secret error\n  Not fixed, and no further run is planned.\n  {link}t-failed")
    );
    let finished = section(&letter, order[3]);
    assert!(finished.starts_with(&format!("site: 1 task\n• Secret done title\n  {link}t-done")), "{finished}");
    assert!(finished.ends_with("• acme/secret#12: Secret done title\n  https://github.com/acme/secret/pull/12"), "{finished}");
    assert!(finished.contains("Factory does not know which are merged"), "{finished}");
    let moved = section(&letter, order[4]);
    for said in ["CRA art-13: Secret control (site)\n  met → open", "Goal: 40 subscribers (site)\n  green → red", "Thu 5 Nov: name of secret-date (site)"] {
        assert!(moved.contains(said), "{said} in {moved}");
    }
    assert!(section(&letter, order[5]).contains("$7.77 in 2 runs, 1.0 million tokens."));
    assert!(section(&letter, order[5]).contains("• site: $77.70 of $100.00 (78%)"));
    assert_eq!(section(&letter, order[6]), format!("• Secret note title (site)\n  Secret note line one\n  Secret note line two\n  {link}t-note"));
}

#[test]
fn both_bodies_say_the_same_and_the_html_loads_nothing() {
    let records = busy("site");
    for (language, lang) in [(Language::En, "en"), (Language::De, "de")] {
        let letter = written(&records, Some(&earlier("site")), &Frame { language, ..frame() });
        let shown = seen_of(&letter.html).to_lowercase();
        for line in letter.text.lines().map(str::trim).filter(|l| !l.is_empty()) {
            let line = line.trim_start_matches("• ").trim_start_matches("… ").to_lowercase();
            let there = if line.starts_with("https://") { letter.html.to_lowercase().contains(&format!("href=\"{line}\"")) } else { shown.contains(&line) };
            assert!(there, "{line}\nis not in\n{shown}");
        }
        assert!(letter.html.contains(&format!("<html lang=\"{lang}\">")));
        for loads in ["<img", "<script", "<link", "src=", "url(", "@import", "<style", "<iframe"] {
            assert!(!letter.html.contains(loads), "{loads}");
        }
        // No colour of its own for the text or what is behind it.
        for fixed in [";color:#", "\"color:#", "background"] {
            assert!(!letter.html.contains(fixed), "{fixed}");
        }
    }
}

#[test]
fn the_days_language_is_the_blocks() {
    let letter = written(&busy("site"), Some(&earlier("site")), &Frame { language: Language::De, ..frame() });
    assert!(letter.text.starts_with("Seit gestern 07:30 Uhr: 1 Sache braucht dich, 1 Aufgabe wurde fertig und 1 Aufgabe schlug fehl.\n"), "{}", letter.text);
    assert_eq!(letter.subject, "Tagesbericht 2.11.: 1 Sache braucht dich");
    for said in ["WAS DICH BRAUCHT", "Empfohlen: Secret recommendation", "WAS DER MANAGER FÜR DICH ENTSCHIEDEN HAT", "erfüllt → offen", "7,77 $ in 2 Läufen, 1,0 Mio. Tokens", "Do 5.11.: name"] {
        assert!(letter.text.contains(said), "{said} in\n{}", letter.text);
    }
    for english in ["Nothing", " more", "Recommended", "Failed"] {
        assert!(!letter.text.contains(english), "{english}");
    }
}

#[test]
fn of_a_sensitive_scope_every_section_has_counts_and_links_only() {
    let records = busy("books");
    let reduced = Frame { reduced: BTreeSet::from(["books".to_string()]), ..frame() };
    let letter = written(&records, Some(&earlier("books")), &reduced);
    for body in [&letter.text, &letter.html, &letter.subject] {
        for private in ["Secret", "secret", "text of", "77", "t-ask", "t-done", "t-failed", "art-13", "subscribers", "5 Nov", "github"] {
            assert!(!body.contains(private), "{private} in\n{body}");
        }
    }
    let to = |page: &str| format!("https://factory.example/#books/{page}");
    let expected = [
        ("What needs you", format!("• books: 1 thing is waiting\n  {}", to("dash/inbox"))),
        ("What the manager decided for you", format!("• books: 1 decision\n  {}", to("proc/tasks"))),
        ("What failed", format!("• books: 1 task failed\n  {}", to("proc/tasks"))),
        ("For the record", format!("• books: 1 entry\n  {}", to("dash/inbox"))),
    ];
    for (title, said) in expected {
        assert_eq!(section(&letter, title), said);
    }
    let finished = section(&letter, "What was finished");
    assert!(finished.contains("• books: 1 task\n") && finished.contains("• books: 1 pull request\n"), "{finished}");
    let moved = section(&letter, "Policies, goals and deadlines");
    assert!(moved.contains("• books: 2 changes\n") && moved.contains("• books: 1 deadline\n"), "{moved}");
    let cost = section(&letter, "Cost and usage");
    assert!(cost.starts_with("• books: 2 runs\n") && cost.contains("This month so far: $0.00."), "{cost}");
    // The day's sentence counts, and that is all it does.
    assert!(letter.text.starts_with("Since yesterday 07:30: 1 thing needs you, 1 task was finished and 1 task failed."));
}

#[test]
fn the_money_of_a_counted_scope_is_in_no_total_and_in_no_limit_above_it() {
    let rows = || vec![row("books", 1, 40.0), row("site", 1, 2.5)];
    let records = Records {
        spend: Some(spend(rows())),
        budgets: Some(budgets(rows(), &[("root", ".", 50.0, 42.5), ("books", "company/books", 50.0, 40.0), ("site", "projects/site", 2.0, 2.5)])),
        ..quiet()
    };
    let reduced = Frame { reduced: BTreeSet::from(["books".to_string()]), ..frame() };
    let cost = section(&written(&records, None, &reduced), "Cost and usage");
    assert!(cost.contains("$2.50 in 1 run,") && cost.contains("This month so far: $2.50."), "{cost}");
    assert!(cost.contains("• root: within its monthly limit") && cost.contains("• site: $2.50 of $2.00 (125%), over the limit"), "{cost}");
    assert!(!cost.contains("40.0") && !cost.contains("42.5"), "{cost}");
}

#[test]
fn a_cost_nobody_knows_is_not_nothing() {
    let unknown = |runs, unknown, usd| CostRow { runs_unknown: unknown, ..row("site", runs, usd) };
    let cost = |row| section(&written(&Records { spend: Some(spend(vec![row])), ..quiet() }, None, &frame()), "Cost and usage");
    assert!(cost(unknown(3, 3, 0.0)).starts_with("Since yesterday 07:30: 3 runs. What that cost is not known.\nThis month"), "{}", cost(unknown(3, 3, 0.0)));
    assert!(cost(unknown(3, 1, 2.0)).contains("$2.00 in 3 runs, 1.0 million tokens.\nThe cost of 1 run is not known and not in it."));
}

#[test]
fn a_run_of_a_task_that_is_gone_gives_nothing_away_where_something_may_not_be_said() {
    let mut records = busy("books");
    records.tasks = Some(Vec::new());
    records.decisions.as_mut().unwrap().push(journal("d2", KINDS.decision, json!({
        "decision": "settle", "reason": "Secret reason", "items": [{ "id": "m", "kind": "blocked", "task_id": "t-gone" }],
    })));
    let reduced = Frame { reduced: BTreeSet::from(["books".to_string()]), ..frame() };
    let letter = written(&records, None, &reduced);
    for private in ["Secret error", "Secret answer", "Secret reason", "github"] {
        assert!(!letter.text.contains(private), "{private} in\n{}", letter.text);
    }
    // And without any tasks at all nobody knows what is of which scope.
    let letter = written(&Records { tasks: None, ..records }, None, &reduced);
    for title in ["What the manager decided for you", "What failed", "What was finished"] {
        assert_eq!(section(&letter, title), "This could not be read just now. Look in Factory.");
    }
}

#[test]
fn a_failure_says_whether_a_later_run_of_the_task_succeeded() {
    let owed = |id: &str| Task { status: TaskStatus::Pending, ..task(id, "site", &format!("title {id}")) };
    let mut closed = task("closed", "site", "title closed");
    closed.status = TaskStatus::Cancelled;
    let mut again = run("r9", "again", RunStatus::Running, 5);
    again.started_at = ago(5);
    let records = Records {
        tasks: Some(vec![owed("fixed"), daily("waits", "site", "title waits"), closed, owed("again"), owed("before"), owed("old")]),
        runs: Some(vec![
            because(run("r1", "fixed", RunStatus::Failed, 300), "no space"),
            because(run("r2", "fixed", RunStatus::Failed, 200), "no space left"),
            run("r3", "fixed", RunStatus::Done, 90),
            run("r4", "waits", RunStatus::Failed, 80),
            run("r5", "closed", RunStatus::Failed, 70),
            run("r6", "again", RunStatus::Failed, 60),
            again,
            // A success from before the failure fixes nothing.
            run("r7", "before", RunStatus::Done, 120),
            run("r8", "before", RunStatus::Failed, 50),
            // Before this report's time.
            run("r0", "old", RunStatus::Failed, 1500),
        ]),
        ..quiet()
    };
    let letter = written(&records, None, &frame());
    assert!(letter.text.contains("5 tasks failed, 1 of them fixed since."), "{}", letter.text);
    let failed = section(&letter, "What failed");
    let of = |id: &str| {
        let from = failed.find(&format!("• title {id} ")).unwrap_or_else(|| panic!("no {id} in {failed}"));
        failed[from..].split("\n  https").next().unwrap().to_string()
    };
    assert_eq!(of("fixed"), "• title fixed (site)\n  Failed 2 times, last today 04:10: no space left\n  Fixed: a later run succeeded today 06:00.");
    assert!(of("waits").ends_with("Not fixed yet. The next run is due Tue 3 Nov 04:00."), "{}", of("waits"));
    assert!(of("closed").ends_with("No later run succeeded; the task is closed."));
    assert!(of("again").ends_with("Not fixed yet: it is being tried again right now."));
    assert!(of("before").ends_with("Not fixed, and no further run is planned."));
    assert!(!failed.contains("title old"), "{failed}");
    assert!(failed.trim_end().ends_with("task/fixed"), "what is fixed comes last: {failed}");
}

#[test]
fn what_the_manager_decided_is_in_it_once_from_either_record() {
    let items = |task: &str| json!([{ "id": "m1", "key": "blocked:r", "kind": "blocked", "scope": "site", "task_id": task }]);
    let records = Records {
        tasks: Some(vec![task("t1", "site", "Deploy the site"), task("t2", "site", "Renew the key"), task("t3", "site", "Pay"), task("t4", "site", "Late"), task("t5", "site", "Old way")]),
        decisions: Some(vec![
            // Answered: on the task that asked, and on the decision task.
            journal("t1", KINDS.decided, json!({ "decision_task": "d1", "answer": "EU", "reason": "the docs say so" })),
            journal("d1", KINDS.decision, json!({ "decision": "answer", "reason": "the docs say so", "items": items("t1") })),
            // Settled: there only.
            journal("d2", KINDS.decision, json!({ "decision": "settle", "reason": "renewed it", "items": items("t2") })),
            // The owner's: in the first section, not here.
            journal("d3", KINDS.decision, json!({ "decision": "escalate", "reason": "it costs money", "items": items("t3") })),
            // Too late: it decided nothing.
            journal("d4", KINDS.decision, json!({ "decision": "answer", "reason": "late reason", "items": items("t4"), "stale": true })),
            // Settled, and never of a task: its kind is all that is left.
            journal("d6", KINDS.decision, json!({ "decision": "settle", "reason": "it came back", "items": [{ "id": "m2", "kind": "server", "scope": "app" }] })),
            // What an entry was before it named its items.
            journal("d5", KINDS.decision, json!({ "decision": "answer" })),
        ]),
        ..quiet()
    };
    let decided = section(&written(&records, None, &frame()), "What the manager decided for you");
    assert_eq!(decided.matches("• ").count(), 3, "{decided}");
    assert!(decided.contains("• A server that did not answer (app)\n  Dealt with.\n  Why: it came back\n  https://factory.example/#app/dash/inbox"), "{decided}");
    assert!(decided.contains("• Deploy the site (site)\n  Answer: EU\n  Why: the docs say so\n"), "{decided}");
    assert!(decided.contains("• Renew the key (site)\n  Dealt with.\n  Why: renewed it\n"), "{decided}");
}

#[test]
fn one_reason_for_several_things_is_not_told_when_one_of_them_may_only_be_counted() {
    let of = |scope: &str, task: &str| json!({ "id": task, "kind": "task_failed", "scope": scope, "task_id": task });
    let records = Records {
        tasks: Some(vec![task("t1", "site", "Deploy the site"), task("t2", "books", "Secret invoice"), task("t3", "site", "Renew the key")]),
        decisions: Some(vec![
            journal("d1", KINDS.decision, json!({ "decision": "settle", "reason": "both failed on the secret invoice", "items": [of("site", "t1"), of("books", "t2")] })),
            journal("d2", KINDS.decision, json!({ "decision": "settle", "reason": "renewed it", "items": [of("site", "t3")] })),
        ]),
        ..quiet()
    };
    let decided = |frame: &Frame| section(&written(&records, None, frame), "What the manager decided for you");
    let reduced = decided(&Frame { reduced: BTreeSet::from(["books".to_string()]), ..frame() });
    assert!(!reduced.to_lowercase().contains("secret"), "{reduced}");
    assert!(reduced.contains("• Deploy the site (site)\n  Dealt with.\n  https://") && reduced.contains("  Why: renewed it\n"), "{reduced}");
    assert_eq!(decided(&frame()).matches("Why: both failed").count(), 2);
}

/// As the manager's side writes them: a decision task for several updates has
/// an entry for each, and what came too late is among them.
#[test]
fn several_updates_settled_in_one_task_each_have_their_reason_and_a_late_one_is_none() {
    let of = |id: &str, more: serde_json::Value| {
        let mut item = json!({ "id": id, "key": format!("server:{id}"), "kind": "server", "scope": "app", "task_id": null });
        item.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        item
    };
    let settled = |reason: &str, items: serde_json::Value| journal("d1", KINDS.decision, json!({ "decision": "settle", "reason": reason, "items": items }));
    let mut late = settled("too late", json!([of("m3", json!({}))]));
    late.1.data.as_mut().unwrap()["stale"] = true.into();
    let records = Records {
        decisions: Some(vec![
            settled("it answers again", json!([of("m1", json!({}))])),
            settled("one cable for both", json!([of("m2", json!({})), of("m4", json!({}))])),
            late,
            settled("the next one went through", json!([of("m5", json!({ "kind": "backup", "scope": null }))])),
            settled("a word of the books", json!([of("m6", json!({ "also_of": ["books"] }))])),
        ]),
        // Open still, because its source goes on reporting it.
        titles: BTreeMap::from([("m1".to_string(), "Shop is down".to_string()), ("m6".to_string(), "A key for the books".to_string())]),
        ..quiet()
    };
    let decided = |frame: &Frame| section(&written(&records, None, frame), "What the manager decided for you");
    let all = decided(&frame());
    assert_eq!((all.matches("• ").count(), all.matches("Why: one cable for both").count()), (5, 2), "{all}");
    assert!(all.contains("• Shop is down (app)\n  Dealt with.\n  Why: it answers again\n") && !all.contains("too late"), "{all}");

    // What is of no scope is nobody's secret. What also holds the words of one
    // that may only be counted is counted there.
    let reduced = decided(&Frame { reduced: BTreeSet::from(["books".to_string()]), ..frame() });
    assert!(reduced.contains("• A backup\n  Dealt with.\n  Why: the next one went through\n"), "{reduced}");
    assert!(reduced.contains("• books: 1 decision\n") && !reduced.contains("A key for") && !reduced.contains("a word of"), "{reduced}");
}

#[test]
fn what_the_manager_has_is_counted_in_one_line_and_is_no_need_of_the_owners() {
    let needs = |with_manager, needs: Vec<OwnerMessage>, language| {
        let records = Records { needs: Some(needs), with_manager, ..quiet() };
        let letter = written(&records, None, &Frame { language, ..frame() });
        (letter.subject.clone(), section(&letter, if language == Language::De { "Was dich braucht" } else { "What needs you" }))
    };
    let (subject, said) = needs(2, Vec::new(), Language::En);
    assert!(subject.ends_with("nothing needs you"), "{subject}");
    assert_eq!(said, "Nothing.\n\n2 things are with the manager. What is not settled there comes to you.");
    let asks = || vec![message("a", Class::Question, "site", "Which region?")];
    let (subject, said) = needs(1, asks(), Language::De);
    assert!(subject.ends_with("1 Sache braucht dich"), "{subject}");
    assert!(said.ends_with("\n\n1 Sache liegt beim Manager. Was dort nicht geklärt wird, kommt zu dir."), "{said}");
    assert!(!needs(0, asks(), Language::En).1.contains("manager"));
}

/// The manager's own work is in no section but its own, and there as a line.
#[test]
fn a_decision_task_that_failed_is_one_line_and_no_failure_of_the_owners() {
    let decides = |id: &str, label: &str| Task { labels: BTreeMap::from([(label.to_string(), "x".to_string())]), ..task(id, "root", "Decide: 3 updates") };
    let failed = |id: &str, task: &str, ended| because(run(id, task, RunStatus::Failed, ended), "the model is away");
    let mut records = Records {
        tasks: Some(vec![decides("d1", "decides.items"), decides("d2", "decides.run"), task("t1", "site", "Import")]),
        runs: Some(vec![failed("r1", "d1", 90), failed("r2", "d2", 80), failed("r3", "d2", 1500)]),
        ..quiet()
    };
    let letter = written(&records, None, &frame());
    assert!(letter.text.contains("nothing was finished and nothing failed."), "{}", letter.text);
    assert!(!letter.text.contains("Decide:") && !letter.text.contains("the model is away"), "{}", letter.text);
    let said = "2 runs of the manager failed. What was left undecided came to you.";
    assert_eq!(section(&letter, "What the manager decided for you"), format!("Nothing.\n\n{said}"));
    records.decisions = Some(vec![journal("t1", KINDS.decided, json!({ "decision_task": "d1", "answer": "EU", "reason": "the docs say so" }))]);
    assert!(section(&written(&records, None, &frame()), "What the manager decided for you").ends_with(&format!("\n\n{said}")));
}

/// Nobody has fixed it, and yet it is nobody's open matter.
#[test]
fn a_failure_somebody_dealt_with_is_not_told_as_an_open_thing() {
    let mut nightly = daily("t3", "app", "Rates");
    nightly.next_run_at = Some(at("2026-11-04T05:00:00Z"));
    let stands = |id: &str, title: &str| Task { status: TaskStatus::Blocked, ..task(id, "site", title) };
    let failed = |id: &str, task: &str, ended| because(run(id, task, RunStatus::Failed, ended), "exit 1");
    let records = Records {
        tasks: Some(vec![stands("t1", "Translate"), stands("t2", "Import"), nightly, stands("t4", "Shrink")]),
        runs: Some(vec![failed("r1", "t1", 10), failed("r2", "t2", 20), failed("r3", "t3", 30), failed("r4", "t4", 40)]),
        dealt_with: BTreeMap::from([("r1".to_string(), DealtWith::ByOwner), ("r2".to_string(), DealtWith::ByManager), ("r3".to_string(), DealtWith::ByManager)]),
        ..quiet()
    };
    let told = |language, title: &str| section(&written(&records, None, &Frame { language, ..frame() }), title);
    let said = told(Language::En, "What failed");
    let order: Vec<&str> = said.lines().filter(|l| l.starts_with('•')).collect();
    assert_eq!(order, ["• Shrink (site)", "• Translate (site)", "• Import (site)", "• Rates (app)"], "what is open first");
    assert_eq!(said.matches("Not fixed").count(), 1, "{said}");
    assert!(said.contains("\n  You have decided what is to be done.\n") && said.contains("\n  The manager has dealt with it.\n"), "{said}");
    assert!(said.contains("\n  The manager has dealt with it. The next run is due "), "{said}");
    let said = told(Language::De, "Was fehlgeschlagen ist");
    assert!(said.contains("Du hast entschieden, was zu tun ist.\n") && said.contains("Vom Manager erledigt. Der nächste Lauf ist geplant für "), "{said}");
}

/// Of class `report`, and the manager says that only the owner can decide it.
#[test]
fn what_the_manager_left_to_the_owner_is_what_needs_them_and_not_noted_as_well() {
    let left = |id: &str, scope: &str| {
        let mut left = message(id, Class::Report, scope, &format!("Run {id} takes long"));
        let handover = om::Handover { reason: "it costs money".into(), recommend: Some("let it run".into()), ..Default::default() };
        left.end_turn(om::Outcome::Escalated { at: ago(100), handover }, ago(100));
        left
    };
    let note = message("plain", Class::Report, "site", "A plain entry");
    let records = Records { needs: Some(vec![left("t1", "site")]), noted: vec![note.clone(), left("t1", "site")], ..quiet() };
    let letter = written(&records, None, &frame());
    assert!(section(&letter, "What needs you").contains("• Run t1 takes long (site)\n  text of t1\n  Recommended: let it run\n"), "{}", letter.text);
    let noted = section(&letter, "For the record");
    assert!(noted.contains("A plain entry") && !noted.contains("takes long"), "{noted}");

    // Words of another scope in it, which this channel may only count.
    let with_others = |mut m: OwnerMessage| {
        m.item.also_of = vec!["books".into()];
        m
    };
    let records = Records { needs: Some(vec![with_others(left("t2", "site"))]), noted: vec![with_others(note)], ..quiet() };
    let letter = written(&records, None, &Frame { reduced: BTreeSet::from(["books".to_string()]), ..frame() });
    assert!(section(&letter, "What needs you").starts_with("• books: 1 thing is waiting") && section(&letter, "For the record").starts_with("• books: 1 entry"), "{}", letter.text);
    assert!(!letter.text.contains("takes long") && !letter.text.contains("A plain entry"), "{}", letter.text);
}

#[test]
fn every_section_counts_what_does_not_fit() {
    let many = |n: usize, prefix: &str| (0..n).map(|i| task(&format!("{prefix}{i}"), "site", &format!("{prefix} {i}"))).collect::<Vec<_>>();
    let records = Records {
        needs: Some((0..NEEDS + 3).map(|i| message(&format!("n{i}"), Class::Question, "site", "ask")).collect()),
        tasks: Some([many(FAILED + 2, "f"), many(FINISHED_PER_SCOPE + 5, "d"), many(DECIDED + 1, "q")].concat()),
        runs: Some(
            (0..FAILED + 2)
                .map(|i| run(&format!("rf{i}"), &format!("f{i}"), RunStatus::Failed, 10 + i as i64))
                .chain((0..FINISHED_PER_SCOPE + 5).map(|i| run(&format!("rd{i}"), &format!("d{i}"), RunStatus::Done, 10 + i as i64)))
                .collect(),
        ),
        decisions: Some((0..DECIDED + 1).map(|i| journal(&format!("q{i}"), KINDS.decided, json!({ "answer": "yes" }))).collect()),
        dates: Some((0..DATES as i64 + 4).map(|i| date(&format!("x{i}"), None, now() + Duration::hours(i + 1))).collect()),
        spend: Some(spend((0..COSTS + 2).map(|i| row(&format!("s{i}"), 1, 1.0 + i as f64)).chain([row("free", 3, 0.0)]).collect())),
        ..quiet()
    };
    let letter = written(&records, None, &frame());
    for (title, left) in [
        ("What needs you", "… and 3 more\n  https://factory.example/#all/dash/inbox"),
        ("What the manager decided for you", "… and 1 more"),
        ("What failed", "… and 2 more"),
        ("What was finished", "… and 5 more\n  https://factory.example/#site/proc/tasks"),
        ("Policies, goals and deadlines", "… and 4 more\n  https://factory.example/#all/infra/dates"),
        ("Cost and usage", "… and 2 more scopes"),
    ] {
        assert!(section(&letter, title).contains(left), "{title}: {}", section(&letter, title));
    }
    assert!(letter.text.starts_with("Since yesterday 07:30: 13 things need you, 9 tasks were finished and 10 tasks failed."), "the sentence counts all of them");
}

#[test]
fn what_was_finished_is_by_scope_and_a_schedules_runs_are_only_counted() {
    let mut decides = task("d1", "site", "A decision");
    decides.labels.insert("decides.run".into(), "r0".into());
    let mut of_updates = task("d2", "site", "Another");
    of_updates.labels.insert("decides.items".into(), "m1,m2".into());
    let records = Records {
        tasks: Some(vec![task("a1", "app", "App work"), task("s1", "site", "Site work"), task("s2", "site", "More site work"), daily("n1", "site", "Nightly"), daily("n2", "ops", "Backup"), decides, of_updates]),
        runs: Some(vec![
            run("r1", "a1", RunStatus::Done, 50),
            run("r2", "s1", RunStatus::Done, 50),
            run("r3", "s2", RunStatus::Done, 40),
            run("r4", "n1", RunStatus::Done, 30),
            run("r5", "n1", RunStatus::Done, 20),
            run("r6", "n2", RunStatus::Done, 20),
            run("r7", "d1", RunStatus::Done, 20),
            run("r10", "d2", RunStatus::Done, 20),
            run("r8", "s1", RunStatus::Done, 10),
            run("r9", "s1", RunStatus::Done, 1441),
        ]),
        pulls: vec![Pull { scope: "site".into(), title: "Workflow".into(), url: "https://github.com/acme/site/pull/3".into() }],
        ..quiet()
    };
    let letter = written(&records, None, &frame());
    assert!(letter.text.contains("nothing needs you, 3 tasks were finished and nothing failed."), "{}", letter.text);
    let finished = section(&letter, "What was finished");
    let titles: Vec<&str> = finished.lines().filter(|l| !l.starts_with("  ") && !l.is_empty()).collect();
    assert_eq!(
        titles,
        [
            "site: 2 tasks",
            "• Site work",
            "• More site work",
            "Also 2 scheduled runs.",
            "app: 1 task",
            "• App work",
            "Other scopes",
            "• ops: 1 scheduled run",
            "Pull requests these runs named. Factory does not know which are merged already:",
            "• acme/site#3: Workflow",
        ]
    );
}

#[test]
fn only_what_was_known_before_can_have_changed() {
    let records = busy("site");
    let moved = |seen: Option<&Seen>| section(&written(&records, seen, &frame()), "Policies, goals and deadlines");
    assert!(moved(None).starts_with("There is no earlier report to compare the policies and goals with."));
    assert!(moved(Some(&Seen::default())).starts_with("No policy and no goal changed its state."), "a control that is new did not change");
    let now = Seen::now(&records, None);
    assert!(moved(Some(&now)).starts_with("No policy and no goal changed its state."));
    // What could not be read this time is compared with what was before.
    let kept = Seen::now(&Records::default(), Some(&now));
    assert_eq!(kept, now);
    assert_eq!(serde_json::from_value::<Seen>(serde_json::to_value(&now).unwrap()).unwrap(), now);
    // A goal that has a figure for the first time moved, and a policy that
    // could not be read says so.
    let first = Seen::now(&Records { goals: Some(goals("site", None)), ..Default::default() }, None);
    let letter = written(&Records { policies: None, ..records.clone() }, Some(&first), &frame());
    let moved = section(&letter, "Policies, goals and deadlines");
    assert!(moved.contains("The policies could not be read just now.") && moved.contains("no figure → red"), "{moved}");
}

#[test]
fn a_deadline_is_in_it_for_two_weeks_and_for_as_long_as_it_is_overdue() {
    let clock = ImportantDateEntry {
        observation: factory_kernel::ExpiryObservation { source: DateSource::CraDeadline, ..date("cra:advisory-7", Some("site"), now() + Duration::hours(5)).observation },
        ..date("cra", None, now())
    };
    let met = ImportantDateEntry { resolved: true, ..date("met", None, ago(5)) };
    let records = Records {
        dates: Some(vec![date("later", None, now() + Duration::days(13)), date("far", None, now() + Duration::days(15)), date("over", Some("site"), ago(2000)), clock, met]),
        ..quiet()
    };
    let moved = section(&written(&records, None, &frame()), "Policies, goals and deadlines");
    let titles: Vec<&str> = moved.lines().filter(|l| l.starts_with("• ")).collect();
    assert_eq!(titles, ["• Overdue since Sat 31 Oct: name of over (site)", "• Mon 2 Nov: A CRA report (site)", "• Sun 15 Nov: name of later"]);
}

#[test]
fn what_could_not_be_read_is_said_and_not_counted_as_nothing() {
    let letter = written(&Records::default(), None, &frame());
    assert_eq!(letter.subject, "Daily report 2 Nov: could not be read in full");
    assert!(letter.text.starts_with("Since yesterday 07:30: the records could not be read."), "{}", letter.text);
    assert!(!letter.text.contains("Nothing."), "{}", letter.text);
    assert!(letter.text.matches("could not be read just now").count() >= 7, "{}", letter.text);
}

#[test]
fn it_says_what_became_of_the_last_one() {
    let records = quiet();
    let frame = frame();
    let said = |before| write(&Day { before, ..day(&records, None, &frame) }).text;
    let of = "2026-11-01".parse().unwrap();
    assert!(said(Before::Failed(of)).contains("The last report, of 1 Nov, did not arrive. What it would have said is in this one."));
    assert!(said(Before::Unconfirmed(of)).contains("Nobody knows whether the last report, of 1 Nov, arrived"));
    assert!(!said(Before::Fine).contains("last report"));
    // And it then reaches back further than a day.
    let long = write(&Day { since: at("2026-10-30T06:30:00Z"), ..day(&records, None, &frame) }).text;
    assert!(long.starts_with("Since Fri 30 Oct, 07:30: "), "{long}");
}

#[test]
fn a_title_with_markup_and_line_breaks_is_a_title() {
    let nasty = "<b onmouseover=\"x()\">bold</b>\r\nBcc: other@example.com\u{202E}";
    let mut records = busy("site");
    for t in records.tasks.as_mut().unwrap() {
        t.title = nasty.into();
    }
    records.needs.as_mut().unwrap()[0].item.title = nasty.into();
    records.runs.as_mut().unwrap()[0].error = Some(nasty.into());
    let letter = written(&records, None, &frame());
    assert!(!letter.html.contains("<b ") && letter.html.contains("&lt;b onmouseover=&quot;x()&quot;&gt;bold&lt;/b&gt; Bcc: other@example.com"), "{}", letter.html);
    assert!(!letter.text.contains('\u{202E}') && !letter.text.contains('\r') && !letter.text.contains("\nBcc"), "{}", letter.text);
}

#[test]
fn without_an_address_there_is_no_link_of_factorys_own() {
    let letter = written(&busy("site"), None, &Frame { link_base: None, ..frame() });
    assert!(!letter.text.contains("#site/") && letter.text.contains("https://github.com/acme/secret/pull/12"));
}

#[test]
fn a_pull_request_is_read_from_its_address_alone() {
    let text = "Done: see https://github.com/acme/site/pull/12, (https://github.com/acme/site/pull/12/files) and \
                <https://gitlab.example/group/sub/app/-/merge_requests/7>. Not https://github.com/acme/site/issues/3, \
                https://github.com/pull/9, https://github.com/acme/site/pull/new or http://github.com/acme/site/pull/5.";
    assert_eq!(pull_requests(text), ["https://github.com/acme/site/pull/12", "https://gitlab.example/group/sub/app/-/merge_requests/7"]);
    assert_eq!(pull_name("https://github.com/acme/site/pull/12"), "acme/site#12");
}

/// More of everything than any section shows, in scopes that may be told of
/// and in some that may not.
fn too_much() -> Records {
    let of = |n: i64| format!("scope-{n}");
    let name = |what: &str, n: i64| format!("{what} {n} {}", "with a long name ".repeat(8));
    let words = "somebody's own words, and many of them, ".repeat(10);
    let needs = (0..30).map(|n| {
        let mut asks = message(&format!("ask-{n}"), Class::Question, &of(n), &name("Question", n));
        (asks.item.text, asks.item.recommendation) = (words.clone(), Some(words.clone()));
        asks
    });
    let mut note = message("note", Class::Report, "scope-1", "The note");
    (note.item.source, note.item.text) = (SOURCE_NOTIFY.into(), format!("{}the end of the note", "a line of it\n".repeat(200)));
    let tasks = (0..90).map(|n| task(&format!("t{n}"), &of(n % 30), &name("Task", n)));
    let said = |n: i64| format!("https://github.com/acme/a-repository-with-a-long-name/pull/{n}");
    let runs = (0..90).map(|n| match n % 3 {
        0 => because(run(&format!("r{n}"), &format!("t{n}"), RunStatus::Failed, n), &words),
        _ => says(run(&format!("r{n}"), &format!("t{n}"), RunStatus::Done, n), &said(n)),
    });
    let decided = |n: i64| journal(&format!("t{n}"), KINDS.decided, json!({ "decision_task": format!("d{n}"), "answer": words, "reason": words }));
    let rows = || (0..30).map(|n| row(&of(n), 2, 7.77)).collect::<Vec<_>>();
    let limits: Vec<String> = (0..30).map(of).collect();
    Records {
        needs: Some(needs.collect()),
        noted: vec![note],
        tasks: Some(tasks.collect()),
        runs: Some(runs.collect()),
        decisions: Some((0..30).map(decided).collect()),
        dates: Some((0..30).map(|n| date(&format!("d{n}"), Some(&of(n)), now() + Duration::days(3))).collect()),
        spend: Some(spend(rows())),
        budgets: Some(budgets(rows(), &limits.iter().map(|s| (s.as_str(), s.as_str(), 5.0, 7.77)).collect::<Vec<_>>())),
        ..quiet()
    }
}

#[test]
fn a_chat_gets_less_of_every_section_and_a_mail_all_of_it() {
    let records = too_much();
    let frame = Frame { reduced: (20..30).map(|n| format!("scope-{n}")).collect(), ..frame() };
    let whole = written(&records, None, &frame);
    let long = whole.text.chars().count();
    assert!(long > 16_000, "{long}");
    let on_a_chat = |limit| write(&Day { limit: Some(limit), ..day(&records, None, &frame) });
    assert_eq!(on_a_chat(long).text, whole.text, "what fits is left as it is");

    // Half the entries, a quarter, and then one: every section is there, says
    // how much more there is, and the note is whole.
    for (limit, more) in [(long - 1, "and 15 more"), (long / 2, "and 18 more"), (8_000, "and 19 more")] {
        let letter = on_a_chat(limit);
        let n = letter.text.chars().count();
        assert!(n <= limit, "{n} of {limit}");
        assert!(!letter.text.contains("Left out"), "{}", letter.text);
        for title in ["What needs you", "What the manager decided for you", "What failed", "What was finished", "Policies, goals and deadlines", "Cost and usage"] {
            assert!(section(&letter, title).contains("more"), "{title}: {}", letter.text);
        }
        assert!(section(&letter, "What needs you").contains(more), "{more}: {}", letter.text);
        assert!(section(&letter, "For the record").contains("the end of the note"));
        assert_eq!(letter.subject, whole.subject);
        assert!(section(&letter, "What was finished").contains("more scopes\n"), "{}", letter.text);
    }

    // No room for one of each either: what goes says so, what needs the
    // owner and what is said nowhere else stays.
    let least = on_a_chat(4_600);
    assert!(least.text.chars().count() <= 4_600);
    assert!(section(&least, "Cost and usage").trim_end().ends_with("Left out: the report would be too long for this channel. Look in Factory."), "{}", least.text);
    assert!(section(&least, "What needs you").contains("• Question ") && least.text.contains("the end of the note"));
    assert!(!on_a_chat(10).text.is_empty(), "the channel says that it is too long");
}

/// A rule can send a source's messages to the report, which has a section of
/// its own for some of them.
#[test]
fn what_a_section_tells_is_not_noted_a_second_time() {
    let failed = |id: &str, run: &str| {
        let mut m = message(id, Class::Report, "site", &format!("note of {id}"));
        m.item.run_id = Some(run.into());
        m
    };
    let mut due = message("near", Class::Report, "site", "note of near");
    (due.item.source, due.item.key, due.item.task_id) = (om::SOURCE_DATES.into(), "date:near:seven_days".into(), None);
    let mut far = due.clone();
    (far.item.key, far.item.title) = ("date:nearer:lead".into(), "note of far".into());
    let records = Records {
        noted: vec![failed("t1", "r1"), due, far, failed("t2", "r2")],
        tasks: Some(vec![task("t1", "site", "Import"), task("t2", "site", "Export")]),
        // Of the second it is a question that waits, not the failure.
        runs: Some(vec![because(run("r1", "t1", RunStatus::Failed, 90), "no room"), run("r2", "t2", RunStatus::Blocked, 10)]),
        dates: Some(vec![date("near", Some("site"), now() + Duration::days(3)), date("nearer", Some("site"), now() + Duration::days(60))]),
        ..quiet()
    };
    let letter = written(&records, None, &frame());
    let noted = section(&letter, "For the record");
    assert!(noted.contains("note of t2") && noted.contains("note of far"), "{noted}");
    assert!(!letter.text.contains("note of t1") && !letter.text.contains("note of near"), "{}", letter.text);
    assert!(section(&letter, "What failed").contains("Import") && letter.text.contains("name of near"));

    // With nothing else for it there is no such section.
    let one = Records { noted: records.noted[..1].to_vec(), ..records };
    assert!(!written(&one, None, &frame()).text.to_lowercase().contains("for the record"));
}

#[test]
fn a_bridge_that_is_silent_says_what_to_do_and_has_words_of_its_own_afterwards() {
    let mut silent = message("bridge", Class::Urgent, "site", "The bridge of mac is silent");
    (silent.item.source, silent.item.kind, silent.item.scope, silent.item.task_id) = (om::SOURCE_BRIDGE.into(), om::KIND_BRIDGE.into(), None, None);
    silent.item.text = "Nothing has been heard of it since Mon 2 Nov, 05:10, so nothing is sent on mac and no reply arrives. \
                        Start it in a terminal of your own session: factory bridge imessage --channel mac"
        .into();
    let settled = journal("d1", KINDS.decision, json!({ "decision": "settle", "reason": "It runs again.", "items": [{ "kind": om::KIND_BRIDGE }] }));
    let records = Records { needs: Some(vec![silent]), decisions: Some(vec![settled]), ..quiet() };
    let letter = written(&records, None, &frame());
    let needs = section(&letter, "What needs you");
    assert!(needs.contains("Urgent: The bridge of mac is silent") && needs.contains("factory bridge imessage --channel mac\n"), "whole, with what to do at its end: {needs}");
    assert!(section(&letter, "What the manager decided for you").contains("A channel's bridge that did not work\n  Dealt with."), "{}", letter.text);
    let german = written(&records, None, &Frame { language: Language::De, ..frame() });
    assert!(german.text.contains("Die Brücke eines Kanals, die nicht arbeitete"), "{}", german.text);
}
