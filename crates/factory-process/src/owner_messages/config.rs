//! The root config's `notifications:` block (`#463`): which class goes where
//! and when, and the owner's exceptions.
//!
//! ```yaml
//! notifications:
//!   language: de
//!   timezone: Europe/Berlin
//!   quiet_hours: { from: "21:00", until: "08:00" }
//!   link_base: https://factory.example.net
//!   routes:
//!     urgent:   { channel: phone, fallback: backup, repeat: { every: 1h, max: 3 } }
//!     question: { channel: phone, repeat: { every: 24h, max: 3 } }
//!     update:   { channel: phone, send: { at: ["12:00", "18:00"] } }
//!   rules:
//!     - match: { kind: failed_exhausted, scope: my-project }
//!       class: urgent
//! ```
//!
//! Strict: a misspelt key is refused by name. What a route leaves out is its
//! class's own default ([`Notifications::route`]), so an `urgent` route that
//! names only a channel still gets through at night.

use super::Class;
use chrono::NaiveTime;
use factory_kernel::Span;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

/// The language of the outbox's own words. What a source says stays in the
/// language it was said in.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Language {
    #[default]
    En,
    De,
}

/// A time on a wall clock, `HH:MM`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct ClockTime(NaiveTime);

impl ClockTime {
    pub fn time(self) -> NaiveTime {
        self.0
    }

    pub(super) fn from_minutes(minutes: u32) -> Option<Self> {
        NaiveTime::from_hms_opt(minutes / 60, minutes % 60, 0).map(Self)
    }
}

impl std::str::FromStr for ClockTime {
    type Err = String;

    fn from_str(s: &str) -> std::result::Result<Self, String> {
        // Two digits each: "8:00" and "24:00" are somebody's typing error
        // more often than somebody's wish.
        let digits = s.len() == 5 && s.bytes().enumerate().all(|(i, b)| if i == 2 { b == b':' } else { b.is_ascii_digit() });
        digits
            .then(|| NaiveTime::parse_from_str(s, "%H:%M").ok())
            .flatten()
            .map(Self)
            .ok_or_else(|| format!("{s:?} is not a time of day; write it as \"08:00\""))
    }
}

impl TryFrom<String> for ClockTime {
    type Error = String;
    fn try_from(s: String) -> std::result::Result<Self, String> {
        s.parse()
    }
}

impl std::fmt::Display for ClockTime {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0.format("%H:%M"))
    }
}

impl From<ClockTime> for String {
    fn from(t: ClockTime) -> String {
        t.to_string()
    }
}

/// From one time of day until another, over midnight when it has to be.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QuietHours {
    pub from: ClockTime,
    pub until: ClockTime,
}

/// What a route does with the quiet hours.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Quiet {
    Respect,
    Ignore,
}

/// When a class goes out: `now`, `daily_report`, `{ at: ["12:00"] }` or
/// `{ every: 4h }`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SendTiming {
    Now,
    DailyReport,
    At(Vec<ClockTime>),
    Every(Span),
}

const SEND_FORMS: &str = "now, daily_report, { at: [\"12:00\", \"18:00\"] } or { every: 4h }";

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Times {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    at: Option<Vec<ClockTime>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    every: Option<Span>,
}

impl Serialize for SendTiming {
    fn serialize<S: serde::Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        match self {
            Self::Now => s.serialize_str("now"),
            Self::DailyReport => s.serialize_str("daily_report"),
            Self::At(at) => Times { at: Some(at.clone()), every: None }.serialize(s),
            Self::Every(every) => Times { at: None, every: Some(every.clone()) }.serialize(s),
        }
    }
}

// By hand rather than `untagged`, which answers every mistake inside the
// block with "did not match any variant" and not with the time it could not
// read.
impl<'de> Deserialize<'de> for SendTiming {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
        struct Form;
        impl<'de> serde::de::Visitor<'de> for Form {
            type Value = SendTiming;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                write!(f, "send: to be {SEND_FORMS}")
            }
            fn visit_str<E: serde::de::Error>(self, word: &str) -> std::result::Result<SendTiming, E> {
                match word {
                    "now" => Ok(SendTiming::Now),
                    "daily_report" => Ok(SendTiming::DailyReport),
                    _ => Err(E::custom(format!("send: {word:?} is not {SEND_FORMS}"))),
                }
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(self, map: A) -> std::result::Result<SendTiming, A::Error> {
                match Times::deserialize(serde::de::value::MapAccessDeserializer::new(map))? {
                    Times { at: Some(at), every: None } => Ok(SendTiming::At(at)),
                    Times { at: None, every: Some(every) } => Ok(SendTiming::Every(every)),
                    _ => Err(serde::de::Error::custom(format!("send: is {SEND_FORMS}"))),
                }
            }
        }
        d.deserialize_any(Form)
    }
}

/// Say it again while it is open and nobody has read or answered it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Repeat {
    pub every: Span,
    /// How many reminders at most; 0 is none.
    pub max: u32,
}

/// One class's route, as written.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RouteDecl {
    /// An entry of `channels:`.
    pub channel: String,
    /// The channel used when the first one does not work.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback: Option<String>,
    /// How long a channel that reports its sends later may stay silent
    /// before the fallback is used. Telegram answers each send at once, so
    /// for it only a failed send does.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback_after: Option<Span>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub send: Option<SendTiming>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quiet_hours: Option<Quiet>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repeat: Option<Repeat>,
}

/// The routes, by class. `question` must be there: a class without a route
/// of its own goes out on its channel.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Routes {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub urgent: Option<RouteDecl>,
    pub question: RouteDecl,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub update: Option<RouteDecl>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub report: Option<RouteDecl>,
}

/// What a rule looks at. Everything given must match.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Match {
    /// One of `owner_messages::kinds`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    /// A scope, with every scope nested below it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
    /// One of `owner_messages::SOURCES`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
}

/// An exception of the owner's. The first that matches wins, and it may
/// raise a class as well as lower it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Rule {
    #[serde(rename = "match")]
    pub matches: Match,
    pub class: Class,
}

/// The orchestrator has every message first that is not urgent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ManagerFirst {
    /// How long it has before the owner is told anyway.
    pub max_wait: Span,
    /// How long updates and reports are collected before they are handed to
    /// it together. 15 minutes, or half of a shorter `max_wait`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub batch: Option<Span>,
}

/// How long updates are collected for the manager when `batch` is left out.
pub const DEFAULT_BATCH: &str = "15m";

fn seconds(span: u64) -> chrono::Duration {
    chrono::Duration::seconds(span.min(i64::MAX as u64 / 2_000) as i64)
}

impl ManagerFirst {
    pub fn max_wait(&self) -> chrono::Duration {
        seconds(self.max_wait.seconds())
    }

    pub fn batch(&self) -> chrono::Duration {
        seconds(self.batch.as_ref().map_or(span(DEFAULT_BATCH).seconds().min(self.max_wait.seconds() / 2), Span::seconds))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DailyReport {
    pub channel: String,
    pub at: ClockTime,
}

/// How many messages due at once may still go out one by one.
pub const DEFAULT_BURST: u32 = 3;

const DEFAULT_FALLBACK_AFTER: &str = "10m";

/// `notifications:`, whole.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Notifications {
    #[serde(default)]
    pub language: Language,
    /// The zone every time of day here is read in. UTC without one, like a
    /// schedule.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timezone: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quiet_hours: Option<QuietHours>,
    /// `https://host:port` of this instance's UI, in front of every link.
    /// Without it no link is written.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link_base: Option<String>,
    /// Scopes, with those nested below, whose words a channel marked
    /// `sensitive: reduced` does not carry. Absent: the scopes the
    /// orchestrator is kept out of.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sensitive: Option<Vec<String>>,
    /// More than this many due on one channel at once go as one list.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub burst: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manager_first: Option<ManagerFirst>,
    pub routes: Routes,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rules: Vec<Rule>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub daily_report: Option<DailyReport>,
}

/// One class's route with nothing left open.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Route {
    pub channel: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback: Option<String>,
    pub fallback_after: Span,
    pub send: SendTiming,
    pub quiet_hours: Quiet,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repeat: Option<Repeat>,
}

fn span(text: &str) -> Span {
    Span::try_from(text.to_string()).expect("a span written here")
}

/// The bundle times of a class that names none.
fn noon_and_evening() -> SendTiming {
    SendTiming::At(["12:00", "18:00"].iter().map(|t| t.parse().expect("a time written here")).collect())
}

impl Notifications {
    fn declared(&self, class: Class) -> Option<&RouteDecl> {
        match class {
            Class::Urgent => self.routes.urgent.as_ref(),
            Class::Question => Some(&self.routes.question),
            Class::Update => self.routes.update.as_ref(),
            Class::Report => self.routes.report.as_ref(),
        }
    }

    /// What a route of `class` comes to that names a channel and nothing else:
    ///
    /// | | send | quiet hours | repeat |
    /// |---|---|---|---|
    /// | urgent | now | ignored | every hour, three times |
    /// | question | now | respected | never |
    /// | update | 12:00 and 18:00 | respected | never |
    /// | report | with the daily report | respected | never |
    pub fn default_route(class: Class, channel: &str) -> Route {
        let (send, quiet_hours, repeat) = match class {
            Class::Urgent => (SendTiming::Now, Quiet::Ignore, Some(Repeat { every: span("1h"), max: 3 })),
            Class::Question => (SendTiming::Now, Quiet::Respect, None),
            Class::Update => (noon_and_evening(), Quiet::Respect, None),
            Class::Report => (SendTiming::DailyReport, Quiet::Respect, None),
        };
        Route { channel: channel.to_string(), fallback: None, fallback_after: span(DEFAULT_FALLBACK_AFTER), send, quiet_hours, repeat }
    }

    /// Where and when `class` goes, its default filled in for whatever its
    /// route leaves out.
    pub fn route(&self, class: Class) -> Route {
        let declared = self.declared(class);
        // Without a route of its own a class borrows where a question goes,
        // and not when.
        let place = declared.unwrap_or(&self.routes.question);
        let default = Self::default_route(class, &place.channel);
        Route {
            fallback: place.fallback.clone(),
            fallback_after: place.fallback_after.clone().unwrap_or(default.fallback_after),
            send: declared.and_then(|d| d.send.clone()).unwrap_or(default.send),
            quiet_hours: declared.and_then(|d| d.quiet_hours).unwrap_or(default.quiet_hours),
            repeat: declared.and_then(|d| d.repeat.clone()).or(default.repeat).filter(|r| r.max > 0),
            channel: default.channel,
        }
    }

    pub fn burst(&self) -> usize {
        self.burst.unwrap_or(DEFAULT_BURST) as usize
    }

    pub fn timezone(&self) -> &str {
        self.timezone.as_deref().unwrap_or("UTC")
    }

    /// Parts of the block that are read and checked, and that nothing acts
    /// on yet: said wherever the block is shown, so a setting without an
    /// effect never looks like one that has it.
    pub fn without_effect(&self) -> Vec<&'static str> {
        let mut parts = Vec::new();
        if self.daily_report.is_some() || Class::ALL.iter().any(|c| self.route(*c).send == SendTiming::DailyReport) {
            parts.push("daily_report");
        }
        parts
    }

    /// Why this block cannot be used, if it cannot. `channels` and `scopes`
    /// are the names the instance declares.
    pub fn check(&self, channels: &[&str], scopes: &[&str]) -> std::result::Result<(), String> {
        let named = |list: &[&str]| if list.is_empty() { "none".to_string() } else { list.join(", ") };
        let is_channel = |at: &str, name: &str| match channels.contains(&name) {
            true => Ok(()),
            false => Err(format!("{at} names the channel {name:?}, which channels: does not declare (it declares: {})", named(channels))),
        };
        let is_scope = |at: &str, name: &str| match scopes.contains(&name) {
            true => Ok(()),
            false => Err(format!("{at} names the scope {name:?}, which this instance does not have (it has: {})", named(scopes))),
        };
        factory_kernel::schedule_grid::timezone(self.timezone()).map_err(|e| format!("timezone: {e}"))?;
        if let Some(quiet) = &self.quiet_hours {
            if quiet.from == quiet.until {
                return Err("quiet_hours: from and until are the same time; leave the block out for none".into());
            }
        }
        if let Some(base) = &self.link_base {
            let host = base.split_once("://").filter(|(scheme, _)| matches!(*scheme, "http" | "https")).map(|(_, rest)| rest);
            if host.is_none_or(|h| h.trim_end_matches('/').is_empty()) || base.contains(['#', '?', '@']) || base.chars().any(|c| c.is_whitespace() || c.is_control()) {
                return Err(format!("link_base: {base:?} is not the address of a web page; give scheme, host and port, like https://factory.example.net"));
            }
        }
        for scope in self.sensitive.iter().flatten() {
            is_scope("sensitive:", scope)?;
        }
        for class in Class::ALL {
            let Some(route) = self.declared(class) else { continue };
            let at = format!("routes.{class}");
            is_channel(&at, &route.channel)?;
            if let Some(fallback) = &route.fallback {
                is_channel(&format!("{at}.fallback"), fallback)?;
                if *fallback == route.channel {
                    return Err(format!("{at}: the fallback is the channel itself, which would not work either"));
                }
            }
            match &route.send {
                Some(SendTiming::At(times)) if times.is_empty() => return Err(format!("{at}.send: at: names no time")),
                Some(SendTiming::Every(every)) if every.seconds() % 60 != 0 || every.seconds() > 24 * 3600 => {
                    return Err(format!("{at}.send: every: is a whole number of minutes, at most 24h"));
                }
                // Something that needs the owner would reach them a day
                // late, in a report they read over coffee.
                Some(SendTiming::DailyReport) if matches!(class, Class::Urgent | Class::Question) => {
                    return Err(format!("{at}.send: {class} cannot wait for the daily report; use now, at: or every:"));
                }
                _ => {}
            }
            if route.repeat.as_ref().is_some_and(|r| r.every.seconds() < 60) {
                return Err(format!("{at}.repeat: every: is at least one minute"));
            }
        }
        let kinds = super::kinds();
        for (n, rule) in self.rules.iter().enumerate() {
            let at = format!("rules, number {}:", n + 1);
            if rule.matches == Match::default() {
                return Err(format!("{at} match: is empty; name a kind, a scope or a source"));
            }
            if let Some(kind) = rule.matches.kind.as_deref().filter(|k| !kinds.contains(k)) {
                return Err(format!("{at} {kind:?} is not a kind of message (there are: {})", named(&kinds)));
            }
            if let Some(source) = rule.matches.source.as_deref().filter(|s| !super::SOURCES.contains(s)) {
                return Err(format!("{at} {source:?} is not a source (there are: {})", named(&super::SOURCES)));
            }
            if let Some(scope) = &rule.matches.scope {
                is_scope(&at, scope)?;
            }
        }
        if let Some(report) = &self.daily_report {
            is_channel("daily_report", &report.channel)?;
        }
        if let Some(first) = &self.manager_first {
            if first.max_wait.seconds() < 60 {
                return Err("manager_first.max_wait is at least one minute".into());
            }
            if first.batch.as_ref().is_some_and(|b| b.seconds() >= first.max_wait.seconds()) {
                return Err("manager_first.batch must be shorter than max_wait: otherwise every update reaches the owner before the orchestrator has seen it".into());
            }
        }
        Ok(())
    }

    /// Every channel this block sends on, once each.
    pub fn channels(&self) -> BTreeSet<&str> {
        let routes = [self.routes.urgent.as_ref(), Some(&self.routes.question), self.routes.update.as_ref(), self.routes.report.as_ref()];
        let of_routes = routes.into_iter().flatten().flat_map(|r| [Some(r.channel.as_str()), r.fallback.as_deref()]);
        of_routes.flatten().chain(self.daily_report.as_ref().map(|d| d.channel.as_str())).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ISSUE: &str = r#"
language: de
timezone: Europe/Berlin
quiet_hours: { from: "21:00", until: "08:00" }
manager_first: { max_wait: 30m }
routes:
  urgent:   { channel: phone, fallback: mail, send: now, quiet_hours: ignore, repeat: { every: 1h, max: 3 } }
  question: { channel: phone, send: now, repeat: { every: 24h, max: 3 } }
  update:   { channel: phone, send: { at: ["12:00", "18:00"] } }
  report:   { channel: mail, send: daily_report }
rules:
  - match: { kind: failed_exhausted, scope: my-project }
    class: urgent
  - match: { kind: aging }
    class: report
daily_report: { channel: mail, at: "07:30" }
"#;

    fn read(yaml: &str) -> std::result::Result<Notifications, String> {
        serde_yaml_ng::from_str(yaml).map_err(|e| e.to_string())
    }

    fn check(yaml: &str) -> std::result::Result<(), String> {
        read(yaml)?.check(&["phone", "mail"], &["my-project", "other"])
    }

    #[test]
    fn the_issues_own_example_is_read_as_written() {
        let block = read(ISSUE).unwrap();
        block.check(&["phone", "mail"], &["my-project"]).unwrap();
        assert_eq!(block.language, Language::De);
        let urgent = block.route(Class::Urgent);
        assert_eq!((urgent.channel.as_str(), urgent.fallback.as_deref(), urgent.quiet_hours), ("phone", Some("mail"), Quiet::Ignore));
        assert_eq!(block.route(Class::Report).send, SendTiming::DailyReport);
        assert_eq!(block.route(Class::Question).repeat.unwrap().max, 3);
        assert_eq!(block.channels().into_iter().collect::<Vec<_>>(), ["mail", "phone"]);
        // Written back it reads the same, in YAML and over the wire.
        assert_eq!(read(&serde_yaml_ng::to_string(&block).unwrap()).unwrap(), block);
        assert_eq!(serde_json::from_value::<Notifications>(serde_json::to_value(&block).unwrap()).unwrap(), block);
    }

    #[test]
    fn a_class_without_a_route_has_its_own_times_on_the_questions_channel() {
        let block = read("routes: { question: { channel: phone, fallback: mail, quiet_hours: ignore, repeat: { every: 5h, max: 9 } } }").unwrap();
        let update = block.route(Class::Update);
        assert_eq!((update.channel.as_str(), update.fallback.as_deref()), ("phone", Some("mail")));
        assert_eq!(update.send, noon_and_evening());
        assert_eq!((update.quiet_hours, update.repeat), (Quiet::Respect, None), "when a question goes is not when an update does");
        assert_eq!(block.route(Class::Urgent).send, SendTiming::Now);
        assert_eq!(block.route(Class::Report).send, SendTiming::DailyReport);
    }

    #[test]
    fn an_urgent_route_that_names_only_a_channel_still_gets_through_at_night_and_is_repeated() {
        let block = read("routes: { question: { channel: phone }, urgent: { channel: mail } }").unwrap();
        let urgent = block.route(Class::Urgent);
        assert_eq!((urgent.channel.as_str(), urgent.quiet_hours), ("mail", Quiet::Ignore));
        assert_eq!(urgent.repeat.unwrap().max, 3);
        let quiet = read("routes: { question: { channel: phone }, urgent: { channel: mail, repeat: { every: 1h, max: 0 } } }").unwrap();
        assert_eq!(quiet.route(Class::Urgent).repeat, None, "0 is how a default reminder is switched off");
    }

    #[test]
    fn what_cannot_work_is_refused_with_what_to_write_instead() {
        let route = "routes: { question: { channel: phone } }";
        for (yaml, says) in [
            ("routes: { update: { channel: phone } }".to_string(), "question"),
            ("routes: { question: { channel: pager } }".into(), "\"pager\", which channels: does not declare (it declares: phone, mail)"),
            ("routes: { question: { channel: phone, fallback: pager } }".into(), "routes.question.fallback"),
            ("routes: { question: { channel: phone, fallback: phone } }".into(), "the fallback is the channel itself"),
            ("routes: { question: { channel: phone, send: later } }".into(), "send: \"later\" is not now, daily_report"),
            ("routes: { question: { channel: phone, send: { at: [\"25:00\"] } } }".into(), "\"25:00\" is not a time of day"),
            ("routes: { question: { channel: phone, send: { at: [\"12:00\"], every: 4h } } }".into(), "send: is now, daily_report"),
            ("routes: { question: { channel: phone, send: { at: [] } } }".into(), "names no time"),
            ("routes: { question: { channel: phone, send: daily_report } }".into(), "cannot wait for the daily report"),
            ("routes: { question: { channel: phone, send: { every: 90s } } }".into(), "whole number of minutes"),
            ("routes: { question: { channel: phone, send: { every: 2d } } }".into(), "at most 24h"),
            ("routes: { question: { channel: phone, repeat: { every: 5s, max: 1 } } }".into(), "at least one minute"),
            ("routes: { question: { channel: phone, chanel: x } }".into(), "chanel"),
            (format!("{route}\ntimezone: Mars/Olympus"), "Mars/Olympus"),
            (format!("{route}\nquiet_hours: {{ from: \"8:00\", until: \"09:00\" }}"), "\"8:00\" is not a time of day"),
            (format!("{route}\nquiet_hours: {{ from: \"08:00\", until: \"08:00\" }}"), "the same time"),
            (format!("{route}\nsensitive: [nowhere]"), "\"nowhere\", which this instance does not have"),
            (format!("{route}\nlink_base: factory.example.net"), "is not the address of a web page"),
            (format!("{route}\nrules: [{{ match: {{ kind: failed }}, class: urgent }}]"), "\"failed\" is not a kind of message"),
            (format!("{route}\nrules: [{{ match: {{ source: gossip }}, class: urgent }}]"), "\"gossip\" is not a source"),
            (format!("{route}\nrules: [{{ match: {{ scope: nowhere }}, class: urgent }}]"), "\"nowhere\", which this instance does not have"),
            (format!("{route}\nrules: [{{ match: {{}}, class: urgent }}]"), "match: is empty"),
            (format!("{route}\nrules: [{{ match: {{ kind: aging }}, class: loud }}]"), "loud"),
            (format!("{route}\ndaily_report: {{ channel: pager, at: \"07:30\" }}"), "daily_report names the channel"),
            (format!("{route}\nmanager_first: {{ max_wait: 30s }}"), "at least one minute"),
            (format!("{route}\nmanager_first: {{ max_wait: 30m, batch: 30m }}"), "shorter than max_wait"),
            (format!("{route}\nmanager_first: {{}}"), "max_wait"),
        ] {
            let said = check(&yaml).expect_err(&yaml);
            assert!(said.contains(says), "{yaml}\nsaid: {said}\nnot: {says}");
        }
        check(route).unwrap();
    }

    #[test]
    fn updates_are_collected_for_a_quarter_of_an_hour_or_half_of_a_shorter_wait() {
        let batch = |first: &str| read(&format!("routes: {{ question: {{ channel: phone }} }}\nmanager_first: {first}")).unwrap().manager_first.unwrap().batch().num_minutes();
        assert_eq!((batch("{ max_wait: 2h }"), batch("{ max_wait: 10m }"), batch("{ max_wait: 2h, batch: 1h }")), (15, 5, 60));
    }

    #[test]
    fn what_nothing_acts_on_yet_is_said() {
        assert_eq!(read(ISSUE).unwrap().without_effect(), ["daily_report"]);
        let plain = read("routes: { question: { channel: phone }, report: { channel: phone, send: { at: [\"07:00\"] } } }").unwrap();
        assert!(plain.without_effect().is_empty());
    }
}
