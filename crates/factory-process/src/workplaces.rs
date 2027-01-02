//! In which folder of its scope each session works (#493), for the site plan.
//!
//! Worked out from facts only: the folders a session and its programs are in
//! (L2's observation), when it was at work, and what git says changed in the
//! checkouts it works in. In this order, the first one that is known:
//!
//! 1. the folder that changed last in such a checkout,
//! 2. the folder the session is in, below its scope's own,
//! 3. the last place known for it, with its age.
//!
//! A worktree Factory made belongs to its run, and so does all that changed
//! in it. In any other checkout several may be at work, and a person too. A
//! change there is a session's own only when it happened while that session
//! worked, and no other session could have made it. Otherwise it is nobody's,
//! and everybody stays at the last place known.
//!
//! In memory only, like what L2 remembers of the sessions: after a restart a
//! place is not known until it is seen again.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use chrono::{DateTime, TimeDelta, Utc};
use serde::{Deserialize, Serialize};

/// A session: its runtime and that runtime's handle. A run that has none yet
/// is `run` and its id.
pub type Who = (String, String);

/// How far a file's time and a session's state may be apart.
const SLACK: TimeDelta = TimeDelta::seconds(2);
/// How long after a program was seen in somebody else's checkout its session
/// may still have changed something there.
const LATELY: TimeDelta = TimeDelta::minutes(15);
/// How long a checkout a program was seen in counts at all.
const VISIT: TimeDelta = TimeDelta::days(1);

/// What a session was doing when it was looked at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Doing {
    Working,
    Resting,
    /// Nobody says, so it may have been working.
    Unknown,
}

/// Any session on this host, at one look.
#[derive(Debug, Clone)]
pub struct Seen {
    pub who: Who,
    pub folder: Option<PathBuf>,
    /// Where its programs are, the newest first.
    pub programs: Vec<PathBuf>,
    pub doing: Doing,
    pub since: Option<DateTime<Utc>>,
}

/// A session of an agent Factory knows, whose place is wanted.
#[derive(Debug, Clone)]
pub struct Subject {
    pub who: Who,
    /// The folder of its scope, absolute and without links in it.
    pub scope: PathBuf,
    /// The worktree Factory made for its run, and its branch.
    pub worktree: Option<(PathBuf, String)>,
}

/// One checkout of a repository.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Checkout {
    pub root: PathBuf,
    /// What all checkouts of one repository share.
    pub repository: PathBuf,
    /// A worktree beside the repository's own checkout.
    pub linked: bool,
}

impl Checkout {
    /// The checkout `folder` is in, read from the `.git` above it.
    pub fn of(folder: &Path) -> Option<Self> {
        let root = folder.ancestors().find(|dir| dir.join(".git").exists())?;
        let git = root.join(".git");
        let (repository, linked) = if git.is_dir() {
            (git, false)
        } else {
            let text = std::fs::read_to_string(&git).ok()?;
            let own = root.join(
                text.lines()
                    .find_map(|line| line.strip_prefix("gitdir:"))?
                    .trim(),
            );
            // A linked worktree names the repository's own folder; a
            // submodule is its own repository.
            match std::fs::read_to_string(own.join("commondir")) {
                Ok(shared) => (own.join(shared.trim()), true),
                Err(_) => (own, false),
            }
        };
        Some(Self {
            root: root.to_path_buf(),
            repository: repository.canonicalize().ok()?,
            linked,
        })
    }
}

/// A top-level folder of a scope with something changed in it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChangedFolder {
    pub name: String,
    /// The newest modification time among its changed files; absent when every
    /// one of them was deleted.
    pub changed_at: Option<DateTime<Utc>>,
}

/// What git has to be asked: what changed in the `scope` folder of `checkout`.
/// Once for a checkout, however many sessions are at work in it.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Question {
    pub checkout: PathBuf,
    pub scope: PathBuf,
    /// Since this branch was cut, for a worktree Factory made. Otherwise since
    /// whatever branch is checked out there was.
    pub branch: Option<String>,
    /// The repository's own checkout has no beginning: what is not committed
    /// is what changed.
    pub linked: bool,
}

/// Where a session works.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Workplace {
    /// A top-level folder of its scope.
    pub folder: String,
    /// When it was last seen at work there: the change, or the look.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<DateTime<Utc>>,
    /// Nothing shows it there any more: it is the last place known.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub last: bool,
}

/// Why the place of a session is not known.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NoPlace {
    /// It has a worktree of its own, and nothing is changed in it yet.
    NothingChanged,
    /// No change was seen that is its own.
    NoneSeen,
    /// Something changed, and another session could have done it.
    Shared,
    /// Nobody says which folder it is in, or its scope is in no repository.
    NotObserved,
}

#[derive(Debug, Default)]
struct Session {
    /// Its last stretch of work, as far as it was seen.
    began: Option<DateTime<Utc>>,
    ended: Option<DateTime<Utc>>,
    /// Nobody said what it was doing at the last look.
    unsaid: bool,
    /// The root of the checkout its own folder is in, since when, and that
    /// folder.
    base: Option<PathBuf>,
    arrived: Option<DateTime<Utc>>,
    folder: Option<PathBuf>,
    /// The other checkouts its programs were seen in, or itself before it went
    /// where it is now: first and last.
    visited: BTreeMap<PathBuf, (DateTime<Utc>, DateTime<Utc>)>,
    /// What it changed and is still to be seen, by checkout.
    changed: BTreeMap<PathBuf, BTreeMap<String, Option<DateTime<Utc>>>>,
    /// The folder of its scope it is in right now.
    inside: Option<String>,
    last: Option<(String, Option<DateTime<Utc>>)>,
    shared: bool,
    worktree: bool,
}

/// When a question was last put, and up to when it has been answered.
#[derive(Debug, Clone, Copy)]
struct Told {
    asked: DateTime<Utc>,
    upto: Option<DateTime<Utc>>,
}

impl Session {
    /// Whether it may have been at work at `from` or at any moment since.
    fn may_have_worked(&self, from: DateTime<Utc>) -> bool {
        self.unsaid
            || (self.began.is_some() && self.ended.is_none_or(|ended| ended >= from - SLACK))
    }

    /// Whether it was at work at `moment`.
    fn worked_at(&self, moment: DateTime<Utc>) -> bool {
        self.began.is_some_and(|began| began - SLACK <= moment)
            && self.ended.is_none_or(|ended| moment <= ended + SLACK)
    }

    /// Whether what it does may be in the `scope` folder of `checkout`: it is
    /// in that part of it, or had a program there lately.
    fn may_reach(&self, checkout: &Path, scope: &Path, now: DateTime<Utc>) -> bool {
        let part = checkout.join(scope);
        let inside = self.base.as_deref() == Some(checkout)
            && self
                .folder
                .as_ref()
                .is_some_and(|own| own.starts_with(&part) || part.starts_with(own));
        inside
            || self
                .visited
                .get(checkout)
                .is_some_and(|(_, last)| now - *last < LATELY)
    }

    /// The folder that changed last, and when.
    fn newest(&self) -> Option<(String, Option<DateTime<Utc>>)> {
        let all = self.changed.values().flatten();
        all.max_by(|a, b| a.1.cmp(b.1).then_with(|| b.0.cmp(a.0)))
            .map(|(name, at)| (name.clone(), *at))
    }
}

/// What is remembered of everybody between two looks.
#[derive(Debug, Default)]
pub struct Workplaces {
    sessions: BTreeMap<Who, Session>,
    questions: BTreeMap<Question, Told>,
    first_look: Option<DateTime<Utc>>,
    last_look: Option<DateTime<Utc>>,
}

/// A question, for whom it is, and when it was put.
#[derive(Debug, Clone)]
pub struct Asked {
    pub question: Question,
    who: Vec<Who>,
    at: DateTime<Utc>,
}

impl Workplaces {
    /// Look at everybody, and say what git has to be asked now: about each
    /// checkout somebody worked in since it was last asked about. `skip` are
    /// folders that are never a place.
    ///
    /// `seen` is every session on this host, or `None` when nobody can say.
    /// Then only the worktrees Factory made are asked about: whose a change
    /// in another checkout is cannot be told without knowing who is there.
    pub fn look(
        &mut self,
        seen: Option<&[Seen]>,
        subjects: &[Subject],
        skip: &[&str],
        now: DateTime<Utc>,
    ) -> Vec<Asked> {
        let (blind, seen) = (seen.is_none(), seen.unwrap_or_default());
        let before = self.last_look;
        if !blind {
            self.first_look.get_or_insert(now);
            self.last_look = Some(now);
        }
        // Who cannot be seen for a moment is not gone.
        if !blind || before.is_none() {
            let there: BTreeSet<&Who> = seen
                .iter()
                .map(|s| &s.who)
                .chain(subjects.iter().map(|s| &s.who))
                .collect();
            self.sessions.retain(|who, _| there.contains(who));
        }
        for one in seen {
            self.sessions
                .entry(one.who.clone())
                .or_default()
                .note(one, before, now);
        }
        let taken: BTreeMap<&Path, &Who> = subjects
            .iter()
            .filter_map(|s| Some((s.worktree.as_ref()?.0.as_path(), &s.who)))
            .collect();
        let mut asked: BTreeMap<Question, Vec<Who>> = BTreeMap::new();
        for subject in subjects {
            let session = self.sessions.entry(subject.who.clone()).or_default();
            session.worktree = subject.worktree.is_some();
            session.forget_gone(subject.worktree.as_ref().map(|(root, _)| root.as_path()));
            let one = seen.iter().find(|s| s.who == subject.who);
            let home = Checkout::of(&subject.scope);
            let scope = home
                .as_ref()
                .and_then(|home| subject.scope.strip_prefix(&home.root).ok())
                .map(Path::to_path_buf);
            session.inside = one
                .filter(|_| !blind)
                .and_then(|one| inside(one, subject, home.as_ref(), scope.as_deref(), skip));
            let (Some(home), Some(scope)) = (home, scope) else {
                session.remember(now);
                continue;
            };
            let mut ask = |checkout: &Path, branch: Option<String>| {
                let question = Question {
                    linked: branch.is_some()
                        || Checkout::of(checkout).is_some_and(|checkout| checkout.linked),
                    checkout: checkout.to_path_buf(),
                    scope: scope.clone(),
                    branch,
                };
                let told = self.questions.get(&question);
                let due = blind
                    || told.is_none_or(|told| {
                        told.upto != Some(told.asked) || session.may_have_worked(told.asked)
                    });
                if due {
                    asked.entry(question).or_default().push(subject.who.clone());
                }
            };
            if let Some((worktree, branch)) = &subject.worktree {
                ask(worktree, Some(branch.clone()));
            }
            if blind {
                continue;
            }
            let own = subject.worktree.as_ref().map(|(root, _)| root.as_path());
            let free = |root: &Path| {
                Some(root) != own && taken.get(root).is_none_or(|who| **who == subject.who)
            };
            if let Some(base) = session
                .base
                .as_ref()
                .filter(|base| free(base) && is_of(base, &home))
            {
                ask(base, None);
            }
            // One look may be somebody passing by.
            for root in session
                .visited
                .iter()
                .filter(|(_, (first, last))| first < last)
                .map(|(root, _)| root)
            {
                if free(root) && is_of(root, &home) {
                    ask(root, None);
                }
            }
            session.remember(now);
        }
        for question in asked.keys() {
            self.questions
                .entry(question.clone())
                .or_insert(Told {
                    asked: now,
                    upto: None,
                })
                .asked = now;
        }
        let out: Vec<Asked> = asked
            .into_iter()
            .map(|(question, who)| Asked {
                question,
                who,
                at: now,
            })
            .collect();
        let (sessions, asked): (_, BTreeSet<&Question>) =
            (&self.sessions, out.iter().map(|a| &a.question).collect());
        // What nobody is in any more is asked about afresh if somebody returns.
        self.questions.retain(|question, _| {
            asked.contains(question)
                || sessions.values().any(|s| {
                    s.base.as_ref() == Some(&question.checkout)
                        || s.visited.contains_key(&question.checkout)
                        || s.changed.contains_key(&question.checkout)
                })
        });
        out
    }

    /// What git answered: every folder of the scope with something changed in
    /// it. What a question without an answer would have said is looked for in
    /// the next one.
    pub fn answer(&mut self, asked: &Asked, folders: &[ChangedFolder]) {
        let Asked {
            question,
            who,
            at: now,
        } = asked;
        let told = self.questions.entry(question.clone()).or_insert(Told {
            asked: *now,
            upto: None,
        });
        let from = told.upto.replace(*now).or(self.first_look).unwrap_or(*now);
        let visible: BTreeMap<String, Option<DateTime<Utc>>> = folders
            .iter()
            .map(|folder| (folder.name.clone(), folder.changed_at))
            .collect();
        for who in who {
            // Somebody else who could have changed something there at `moment`.
            let rival = |moment: DateTime<Utc>| {
                self.sessions.iter().any(|(other, session)| {
                    other != who
                        && session.may_have_worked(moment)
                        && session.may_reach(&question.checkout, &question.scope, *now)
                })
            };
            let Some(session) = self.sessions.get(who) else {
                continue;
            };
            // Its own worktree: all of it, whenever it was.
            let (mine, shared) = if question.branch.is_some() {
                (visible.clone(), false)
            } else {
                let arrived = session.came_to(&question.checkout);
                let new = visible.iter().filter(|(_, at)| {
                    at.is_some_and(|at| {
                        at > from - SLACK
                            && session.worked_at(at)
                            && arrived.is_none_or(|first| at >= first)
                    })
                });
                let (others, new): (Vec<_>, Vec<_>) =
                    new.partition(|(_, at)| at.is_some_and(rival));
                let known = session
                    .changed
                    .get(&question.checkout)
                    .into_iter()
                    .flatten();
                let still = known.filter(|(name, _)| visible.contains_key(*name));
                let mine: BTreeMap<_, _> = still
                    .chain(new)
                    .map(|(name, at)| (name.clone(), *at))
                    .collect();
                let shared = mine.is_empty() && (session.shared || !others.is_empty());
                (mine, shared)
            };
            let session = self
                .sessions
                .get_mut(who)
                .expect("it was there a moment ago");
            session.changed.insert(question.checkout.clone(), mine);
            session.shared = shared;
            session.remember(*now);
        }
    }

    /// Where a session works, or why that is not known.
    pub fn place(&self, who: &Who) -> Result<Workplace, NoPlace> {
        let session = self.sessions.get(who).ok_or(NoPlace::NotObserved)?;
        if let Some((folder, at)) = session.now(self.last_look) {
            return Ok(Workplace {
                folder,
                at,
                last: false,
            });
        }
        if let Some((folder, at)) = session.last.clone() {
            return Ok(Workplace {
                folder,
                at,
                last: true,
            });
        }
        Err(match session {
            Session { shared: true, .. } => NoPlace::Shared,
            Session {
                worktree: true,
                changed,
                ..
            } if !changed.is_empty() => NoPlace::NothingChanged,
            Session { base: Some(_), .. } => NoPlace::NoneSeen,
            _ => NoPlace::NotObserved,
        })
    }

    /// The other folders it has changed, the newest first.
    pub fn touched(&self, who: &Who) -> Vec<String> {
        let Some(session) = self.sessions.get(who) else {
            return Vec::new();
        };
        let mut all: Vec<_> = session
            .changed
            .values()
            .flatten()
            .map(|(name, at)| (at, name))
            .collect();
        all.sort_by(|a, b| b.0.cmp(a.0).then_with(|| a.1.cmp(b.1)));
        let mut seen = BTreeSet::new();
        let names = all.into_iter().filter(|(_, name)| seen.insert(*name));
        names.skip(1).map(|(_, name)| name.clone()).collect()
    }
}

impl Session {
    fn note(&mut self, one: &Seen, before: Option<DateTime<Utc>>, now: DateTime<Utc>) {
        self.unsaid = one.doing == Doing::Unknown;
        let fresh = self.base.is_none() && self.began.is_none() && self.ended.is_none();
        let said = one.since.filter(|since| *since <= now);
        let since = said.unwrap_or(now);
        match one.doing {
            Doing::Working if self.began.is_none() || self.ended.is_some() => {
                (self.began, self.ended) = (Some(since), None)
            }
            Doing::Resting if self.began.is_some() && self.ended.is_none() => {
                self.ended = Some(since)
            }
            // It rested at the last look as well, but not all the time since.
            // Only a time that was said shows that.
            Doing::Resting
                if said.is_some()
                    && before.is_some_and(|before| since > before)
                    && self.ended.is_none_or(|ended| ended < since) =>
            {
                (self.began, self.ended) = (before, Some(since));
            }
            _ => {}
        }
        self.visited
            .retain(|root, (_, last)| now - *last < VISIT && root.join(".git").exists());
        self.folder = one.folder.clone();
        let base = one
            .folder
            .as_deref()
            .and_then(Checkout::of)
            .map(|checkout| checkout.root);
        if base != self.base {
            if let Some((left, came)) = self.base.take().zip(self.arrived.take()) {
                self.visited.insert(left, (came, before.unwrap_or(now)));
            }
            self.arrived = base.as_ref().map(|root| match self.visited.remove(root) {
                Some((first, _)) => first,
                // Where it is found at first, it was since it began.
                None if fresh => self.began.unwrap_or(now),
                None => self.first_in(root, now),
            });
            self.base = base;
        }
        for root in one
            .programs
            .iter()
            .filter_map(|folder| Checkout::of(folder))
            .map(|checkout| checkout.root)
        {
            if self.base.as_ref() != Some(&root) {
                let first = self.first_in(&root, now);
                self.visited
                    .entry(root)
                    .and_modify(|(_, last)| *last = now)
                    .or_insert((first, now));
            }
        }
    }

    /// Since when a session seen in `root` for the first time `now` may have
    /// been there: in a worktree made while it worked, from the start.
    fn first_in(&self, root: &Path, now: DateTime<Utc>) -> DateTime<Utc> {
        made_at(root)
            .filter(|made| *made <= now && self.worked_at(*made))
            .unwrap_or(now)
    }

    fn came_to(&self, checkout: &Path) -> Option<DateTime<Utc>> {
        if self.base.as_deref() == Some(checkout) {
            return self.arrived;
        }
        self.visited.get(checkout).map(|(first, _)| *first)
    }

    /// Nobody asks about a checkout again that it is no longer in, or that is
    /// gone. What it changed there is then only the last place known. `own` is
    /// the worktree Factory made for it.
    fn forget_gone(&mut self, own: Option<&Path>) {
        let Self {
            changed,
            visited,
            base,
            ..
        } = self;
        changed.retain(|root, _| {
            let here = base.as_ref() == Some(root)
                || visited.contains_key(root)
                || own == Some(root.as_path());
            here && root.join(".git").exists()
        });
    }

    /// What shows where it is right now.
    fn now(&self, look: Option<DateTime<Utc>>) -> Option<(String, Option<DateTime<Utc>>)> {
        self.newest()
            .or_else(|| self.inside.clone().map(|folder| (folder, look)))
    }

    fn remember(&mut self, now: DateTime<Utc>) {
        self.last = self.now(Some(now)).or(self.last.take());
    }
}

/// When the linked worktree at `root` was made: git writes its `.git` once.
fn made_at(root: &Path) -> Option<DateTime<Utc>> {
    let about = std::fs::metadata(root.join(".git")).ok()?;
    about
        .is_file()
        .then(|| about.modified().ok())?
        .map(DateTime::from)
}

/// Whether the checkout at `root` is one of the same repository as `home`.
fn is_of(root: &Path, home: &Checkout) -> bool {
    root == home.root
        || Checkout::of(root).is_some_and(|checkout| checkout.repository == home.repository)
}

/// The top-level folder of its scope a session is in: its own, or while it
/// works that of its newest program in one.
fn inside(
    one: &Seen,
    subject: &Subject,
    home: Option<&Checkout>,
    scope: Option<&Path>,
    skip: &[&str],
) -> Option<String> {
    let programs = one.programs.iter().filter(|_| one.doing != Doing::Resting);
    programs.chain(&one.folder).find_map(|folder| {
        // The scope's folder may be in this very checkout, or in another one
        // of its repository. A repository of its own may be below the scope.
        let below = match (Checkout::of(folder), home, scope) {
            (Some(checkout), Some(home), Some(scope)) if checkout.repository == home.repository => {
                folder
                    .strip_prefix(checkout.root.join(scope))
                    .ok()?
                    .to_path_buf()
            }
            _ => folder.strip_prefix(&subject.scope).ok()?.to_path_buf(),
        };
        let first = below
            .components()
            .next()?
            .as_os_str()
            .to_string_lossy()
            .into_owned();
        (!skip.contains(&first.as_str())).then_some(first)
    })
}

#[cfg(test)]
#[path = "workplaces_tests.rs"]
mod tests;
