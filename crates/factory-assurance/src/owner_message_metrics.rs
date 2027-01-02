//! How the messages to the owner went, as metrics (`#463`): worked out from
//! L4's `OwnerMessagesFact`, which holds counts and times and no message.
//!
//! A number over days nobody wrote anything down for would look small and
//! mean nothing. So a window that was asked for and is not wholly on record
//! has no value, and the default one says how much of it is.

use crate::metrics::{fixed, instance_wide, Better, MetricDef, MetricId, MetricValue, MetricsWindow, Unit};
use chrono::{DateTime, Duration, Utc};
use factory_kernel::OwnerMessagesFact;
use factory_process::owner_messages::counts::Span;
use factory_process::owner_messages::Class;

/// Without a window: four weeks, or as much of them as there is.
const DEFAULT_DAYS: i64 = 28;
const PER_DAY: &str = "owner_messages_per_day";
const MANAGER_SHARE: &str = "owner_manager_share";
const ASKED_TWICE: &str = "owner_questions_twice";
const ANSWER_TIME: &str = "owner_answer_time_p50";
const GAPS: &str = "owner_delivery_gaps";
const SOURCE: &str = "The outbox's own rows (OwnerMessagesFact): counts and times, kept for 90 days";

/// Every one of them there is a value for: one of each class, and the rest.
pub fn ids() -> Vec<MetricId> {
    let classes = Class::ALL.map(|class| format!("{PER_DAY}.{class}"));
    classes.iter().map(String::as_str).chain([MANAGER_SHARE, ASKED_TWICE, ANSWER_TIME, GAPS]).map(|id| MetricId::new(id).expect("an id written here")).collect()
}

pub(crate) fn is_one(id: &str) -> bool {
    ids().iter().any(|known| known.as_str() == id)
}

fn per_day(class: &str) -> MetricDef {
    let (title, what) = match class {
        "urgent" => ("Urgent messages per day", "Urgent messages"),
        "question" => ("Questions per day to the owner", "Questions"),
        "update" => ("Updates per day to the owner", "Updates"),
        "report" => ("Report messages per day to the owner", "Messages of the class report, with the daily report or on their own,"),
        _ => ("Messages per day to the owner", "Messages of one class"),
    };
    let description = format!(
        "{what} that reached one of the owner's channels, per day. Each counts once, on its first arrival: a reminder is no second one. \
         What the manager settled before the owner heard of it is not in it, nor is the daily report itself."
    );
    instance_wide(fixed(&format!("{PER_DAY}.{class}"), title, &description, Unit::PerDay, Better::Lower, SOURCE))
}

pub(crate) fn registry() -> Vec<MetricDef> {
    let mut defs = vec![per_day("<class>")];
    defs.extend([MANAGER_SHARE, ASKED_TWICE, ANSWER_TIME, GAPS].map(|id| define(id).expect("defined below")));
    defs
}

pub(crate) fn define(id: &str) -> Option<MetricDef> {
    if let Some(class) = id.strip_prefix(PER_DAY).and_then(|rest| rest.strip_prefix('.')) {
        return class.parse::<Class>().ok().map(|class| per_day(class.as_str()));
    }
    let (title, description, unit, better) = match id {
        MANAGER_SHARE => (
            "Settled by the manager",
            "Of the messages the manager had first, the share it answered or settled itself, so that the owner never had to. \
             The others it passed on, or its time was up. One whose source settled it meanwhile counts on neither side.",
            Unit::Ratio,
            Better::Higher,
        ),
        ASKED_TWICE => (
            "Questions asked twice",
            "Questions that reached the owner although the same question, in the same words about the same thing, had reached them as \
             another message within the seven days before. Reminders are not counted.",
            Unit::Count,
            Better::Lower,
        ),
        ANSWER_TIME => (
            "Time to the owner's answer",
            "The median time from the first send of a message to the owner's answer. Nights and quiet hours are in it. \
             What the manager answered is not, nor what nobody has answered yet.",
            Unit::Seconds,
            Better::Lower,
        ),
        GAPS => (
            "Gaps on the way to the owner",
            "Sends that did not go as their route says: the channel failed and another one stood in, every try failed, or it lay longer \
             with a silent bridge than the route allows. And days without the daily report, because every try failed or Factory was down. \
             A try that failed and worked a few minutes later is no gap.",
            Unit::Count,
            Better::Lower,
        ),
        _ => return None,
    };
    Some(instance_wide(fixed(id, title, description, unit, better, SOURCE)))
}

/// What of the outbox a metric over `window` is worked out from.
pub(crate) fn span(now: DateTime<Utc>, window: Option<MetricsWindow>) -> Span {
    Span { from: now - Duration::days(window.map_or(DEFAULT_DAYS, MetricsWindow::days)), until: now }
}

fn number(days: f64) -> String {
    match days.floor() {
        1.0 => "1 day".into(),
        days => format!("{days} days"),
    }
}

/// The value of `id`, or why there is none.
pub(crate) fn value(id: &MetricId, fact: &OwnerMessagesFact, now: DateTime<Utc>, window: Option<MetricsWindow>) -> MetricValue {
    let answer = |value: Option<f64>, reason: Option<String>| MetricValue { id: id.clone(), value, as_of: now, reason };
    let unknown = |why: &str| answer(None, Some(why.to_string()));
    let Some(known_from) = fact.known_from else {
        return unknown("there is no outbox: the root config has no notifications: block, or nothing has looked at it yet");
    };
    let asked = span(now, window);
    let from = asked.from.max(known_from);
    let days = (now - from).num_seconds() as f64 / 86_400.0;
    if from > asked.from && (window.is_some() || days < 1.0) {
        let on = if days < 1.0 { "less than a day".to_string() } else { number(days) };
        return unknown(&format!("the outbox has been on for {on}; what was before is not known"));
    }
    let partly = (from > asked.from).then(|| format!("over the {} since the outbox was switched on", number(days)));
    if let Some(class) = id.as_str().strip_prefix(PER_DAY).and_then(|rest| rest.strip_prefix('.')) {
        return answer(Some(fact.reached.get(class).copied().unwrap_or_default() as f64 / days), partly);
    }
    match id.as_str() {
        MANAGER_SHARE if fact.manager_turns == 0 => unknown("the manager was given no message in this time"),
        MANAGER_SHARE => answer(Some(fact.manager_settled as f64 / fact.manager_turns as f64), partly),
        ASKED_TWICE => answer(Some(fact.asked_twice as f64), partly),
        ANSWER_TIME => match median(&fact.answer_seconds) {
            Some(seconds) => answer(Some(seconds), partly),
            None => unknown("the owner answered no message in this time"),
        },
        GAPS => answer(Some(fact.gaps.total() as f64), partly),
        _ => unknown("no computation wired for this metric yet"),
    }
}

fn median(seconds: &[u64]) -> Option<f64> {
    let mut sorted = seconds.to_vec();
    sorted.sort_unstable();
    let middle = sorted.len() / 2;
    match sorted.len() {
        0 => None,
        n if n % 2 == 1 => Some(sorted[middle] as f64),
        _ => Some((sorted[middle - 1] + sorted[middle]) as f64 / 2.0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::metrics::{self, MetricCoverage};
    use factory_kernel::DeliveryGaps;

    fn at(text: &str) -> DateTime<Utc> {
        text.parse().unwrap()
    }

    fn now() -> DateTime<Utc> {
        at("2026-11-30T00:00:00Z")
    }

    /// On since `known_from`, with a bit of everything.
    fn fact(known_from: &str) -> OwnerMessagesFact {
        OwnerMessagesFact {
            known_from: Some(at(known_from)),
            reached: [("question".to_string(), 14), ("update".to_string(), 7)].into(),
            manager_turns: 8,
            manager_settled: 6,
            asked_twice: 2,
            answer_seconds: vec![600, 60, 7200],
            gaps: DeliveryGaps { fell_back: 1, given_up: 2, waited: 3, reports: 1 },
        }
    }

    fn of(id: &str, fact: &OwnerMessagesFact, window: Option<MetricsWindow>) -> (Option<f64>, Option<String>) {
        let value = value(&MetricId::new(id).unwrap(), fact, now(), window);
        (value.value, value.reason)
    }

    #[test]
    fn every_one_is_in_the_registry_and_says_what_it_leaves_out() {
        for id in ids() {
            let def = metrics::resolve(&id).unwrap();
            assert_eq!((def.id.as_str(), def.coverage), (id.as_str(), MetricCoverage::InstanceWide));
            assert!(def.description.len() > 60 && !def.title.contains('<'), "{def:?}");
            assert!(is_one(id.as_str()));
        }
        let listed: Vec<String> = metrics::registry().into_iter().map(|d| d.id).filter(|id| id.starts_with("owner_")).collect();
        assert_eq!(listed, [ANSWER_TIME, GAPS, MANAGER_SHARE, "owner_messages_per_day.<class>", ASKED_TWICE]);
        assert!(metrics::resolve(&MetricId::new("owner_messages_per_day.loud").unwrap()).is_err());
        assert!(metrics::resolve(&MetricId::new("owner_messages_per_day").unwrap()).is_err());
    }

    #[test]
    fn the_numbers_are_the_facts_over_the_days_they_cover() {
        let fact = fact("2026-10-01T00:00:00Z");
        for (id, expected) in [
            ("owner_messages_per_day.question", 0.5),
            ("owner_messages_per_day.update", 0.25),
            ("owner_messages_per_day.urgent", 0.0),
            (MANAGER_SHARE, 0.75),
            (ASKED_TWICE, 2.0),
            (ANSWER_TIME, 600.0),
            (GAPS, 7.0),
        ] {
            assert_eq!(of(id, &fact, None), (Some(expected), None), "{id}");
        }
        assert_eq!(of("owner_messages_per_day.question", &fact, Some(MetricsWindow::FourteenDays)).0, Some(1.0));
        assert_eq!(median(&[10, 20]), Some(15.0));
    }

    #[test]
    fn what_nobody_can_know_is_unknown_and_not_nothing() {
        for id in ids() {
            let (value, reason) = of(id.as_str(), &OwnerMessagesFact::default(), None);
            assert!(value.is_none() && reason.unwrap().contains("no outbox"), "{id}");
            let (value, reason) = of(id.as_str(), &fact("2026-11-29T12:00:00Z"), None);
            assert!(value.is_none() && reason.unwrap().contains("less than a day"), "{id}");
            // On for ten days and a half: ninety are not known, and the
            // default says what it covers.
            let young = fact("2026-11-19T12:00:00Z");
            let (value, reason) = of(id.as_str(), &young, Some(MetricsWindow::NinetyDays));
            assert!(value.is_none() && reason.unwrap().contains("on for 10 days"), "{id}");
            let (value, reason) = of(id.as_str(), &young, None);
            assert!(value.is_some() && reason.unwrap().contains("over the 10 days"), "{id}");
            assert!(of(id.as_str(), &young, Some(MetricsWindow::Day)).1.is_none(), "{id}");
        }
        let quiet = OwnerMessagesFact { known_from: Some(at("2026-10-01T00:00:00Z")), ..Default::default() };
        assert!(of(MANAGER_SHARE, &quiet, None).1.unwrap().contains("given no message"));
        assert!(of(ANSWER_TIME, &quiet, None).1.unwrap().contains("answered no message"));
        assert_eq!(of(GAPS, &quiet, None), (Some(0.0), None), "it is known that there was none");
        assert_eq!(of("owner_messages_per_day.question", &quiet, None), (Some(0.0), None));
    }
}
