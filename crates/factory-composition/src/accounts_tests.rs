use super::*;
use chrono::TimeDelta;
use factory_kernel::session_usage::RateLimitWindow;

fn now() -> DateTime<Utc> {
    "2027-01-02T12:00:00Z".parse().unwrap()
}

fn infrastructure(providers: &str) -> Infrastructure {
    serde_yaml_ng::from_str(&format!("providers:\n{providers}")).unwrap()
}

const TWO: &str = "  - {name: plan, vendor: example, kind: subscription, plan: Max, wait_at_percent: 90, observer_account: account-0123456789ab}
  - {name: key, vendor: other, kind: api-key}\n";

fn window(minutes: u32, used: f64, resets: i64, read: i64) -> AccountWindow {
    AccountWindow {
        window_minutes: Some(minutes),
        used_percent: Some(used),
        resets_at: Some(now() + TimeDelta::minutes(resets)),
        read_at: Some(now() + TimeDelta::minutes(read)),
    }
}

fn seen(account: &str, used: f64) -> AccountStanding {
    AccountStanding {
        account: account.into(),
        provider: Some("Example".into()),
        plan_type: Some("max".into()),
        windows: vec![RateLimitWindow {
            window_minutes: Some(300),
            used_percent: Some(used),
            resets_at: Some((now() + TimeDelta::minutes(60)).to_rfc3339()),
        }],
        read_at: Some(now()),
    }
}

fn user(account: &str, scope: &str) -> (String, AccountAgent) {
    (
        account.into(),
        AccountAgent {
            scope: scope.into(),
            agent: "builder".into(),
            harness: "h".into(),
        },
    )
}

fn given<'a>(
    infrastructure: &'a Infrastructure,
    told: Observed<Vec<AccountStanding>>,
    last: &'a [AccountReadings],
) -> Given<'a> {
    Given {
        at: now(),
        infrastructure,
        agents: vec![user("plan", "demo")],
        whole: true,
        told,
        last,
    }
}

fn nobody() -> Observed<Vec<AccountStanding>> {
    Observed::unknown("herdr", "the herdr observer has no source for accounts")
}

#[test]
fn a_declared_account_has_its_windows_their_age_and_who_uses_it() {
    let infrastructure = infrastructure(TWO);
    let last = [AccountReadings {
        account: "plan".into(),
        windows: vec![window(10_080, 40.0, 4_000, -1_500), window(300, 95.0, 30, -5)],
        waiting: 2,
    }];
    let report = report(given(&infrastructure, nobody(), &last));
    let [plan, key] = report.accounts.as_slice() else {
        panic!("{report:?}")
    };
    let states: Vec<_> = plan
        .windows
        .iter()
        .map(|w| (w.window.window_minutes, w.state))
        .collect();
    assert_eq!(
        states,
        [
            (Some(300), WindowState::Current),
            (Some(10_080), WindowState::Old)
        ],
        "the shorter first"
    );
    assert_eq!(
        (plan.windows[0].from, &plan.note, plan.agents.len()),
        (LimitsFrom::Usage, &None, 1)
    );
    let wait = plan.wait.as_ref().unwrap();
    assert_eq!((wait.at_percent, wait.waiting), (90.0, 2));
    assert_eq!(
        wait.full.as_ref().unwrap().until,
        now() + TimeDelta::minutes(30)
    );
    assert!(
        key.note.as_ref().unwrap().contains("Paid by use")
            && key.wait.is_none()
            && key.agents.is_empty()
    );
    assert!(report.missing[0].why.contains("no source for accounts"));
}

#[test]
fn an_account_that_was_only_seen_is_listed_as_such_and_matched_by_nobody_but_a_person() {
    let infrastructure = infrastructure(
        "  - {name: plan, vendor: example, kind: subscription, wait_at_percent: 50}\n",
    );
    let told = Observed::known("stub", vec![seen("account-aaaaaaaaaaaa", 99.0)]);
    let report = report(given(&infrastructure, told, &[]));
    let [plan, other] = report.accounts.as_slice() else {
        panic!("{report:?}")
    };
    assert_eq!(
        (&other.name, other.windows[0].from),
        (&None, LimitsFrom::Observer)
    );
    let note = other.note.as_ref().unwrap();
    assert!(
        note.contains("not declared")
            && note.contains("If it is plan")
            && note.contains("observer_account: account-aaaaaaaaaaaa"),
        "{note}"
    );
    assert!(
        plan.windows.is_empty() && plan.wait.as_ref().unwrap().full.is_none(),
        "a like vendor is no proof"
    );
    assert!(plan.note.as_ref().unwrap().contains("never seen"));
    assert!(report.missing.is_empty());
}

#[test]
fn a_declared_account_the_observer_knows_goes_by_its_word_and_is_listed_once() {
    let infrastructure = infrastructure(TWO);
    let last = [AccountReadings {
        account: "plan".into(),
        windows: vec![window(300, 10.0, 60, -1)],
        waiting: 0,
    }];
    let report = |account: &str| {
        let told = Observed::known("stub", vec![seen(account, 99.0)]);
        report(given(&infrastructure, told, &last))
    };
    let known = report("account-0123456789ab");
    assert_eq!(known.accounts.len(), 2);
    let plan = &known.accounts[0];
    assert_eq!(
        (plan.windows[0].from, plan.windows[0].window.used_percent),
        (LimitsFrom::Observer, Some(99.0))
    );
    assert!(plan.wait.as_ref().unwrap().full.is_some());
    // It knows another one only, so what was told here counts.
    let other = report("account-bbbbbbbbbbbb");
    assert_eq!(
        (other.accounts.len(), other.accounts[0].windows[0].from),
        (3, LimitsFrom::Usage)
    );
}

#[test]
fn a_part_of_the_instance_shows_only_what_its_agents_use() {
    let infrastructure = infrastructure(TWO);
    let told = Observed::known("stub", vec![seen("account-aaaaaaaaaaaa", 1.0)]);
    let part = report(Given {
        whole: false,
        ..given(&infrastructure, told, &[])
    });
    assert_eq!(
        part.accounts
            .iter()
            .map(|row| row.name.as_deref())
            .collect::<Vec<_>>(),
        [Some("plan")]
    );
    let note = part.accounts[0].note.as_ref().unwrap();
    assert!(
        note.contains("knows no account account-0123456789ab"),
        "{note}"
    );
}
