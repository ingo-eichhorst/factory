//! Admission capacity (#179): how many slots a `(scope, agent)` already uses
//! against its own cap and its scope's. L4's decision, read at dispatch under
//! `admission_lock` and by the status page. The one L3 input, how many live
//! standing instances of the same name hold a slot each, is L3's `StandingAgentLiveFact`.

use factory_core::config::ScopeAgent;

// ============================================================== capacity

/// One (scope, agent)'s admission picture against its declared limits
/// (`#179`): how many of its own non-terminal runs already use a slot,
/// against its own cap, and the same for its scope as a whole. Pure -- the
/// caller does the store reads and hands over just the counted (scope,
/// agent) pairs of every run that uses a slot, plus how many live standing
/// instances of this name are themselves occupying one each (`#329`), so a
/// test can build the numbers directly rather than dispatching real runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Capacity {
    pub in_use: u32,
    pub max: Option<u32>,
    pub scope_in_use: u32,
    pub scope_max: Option<u32>,
    /// How many of `in_use` are live standing instances rather than runs.
    pub standing: u32,
}

impl Capacity {
    /// Whether admission should wait: the agent's own cap is already spent,
    /// or its scope's is. Checked in that order only for the message a
    /// caller builds from it -- both are enforced regardless of which is
    /// named.
    pub fn held(&self) -> bool {
        self.max.is_some_and(|m| self.in_use >= m) || self.scope_max.is_some_and(|m| self.scope_in_use >= m)
    }

    /// The `(in_use, max)` pair a held answer should report: the agent's own
    /// cap when that is the one that is full, otherwise the scope's.
    pub fn holding_pair(&self) -> (u32, u32) {
        if self.max.is_some_and(|m| self.in_use >= m) {
            (self.in_use, self.max.unwrap())
        } else {
            (self.scope_in_use, self.scope_max.unwrap_or(self.scope_in_use))
        }
    }

    /// Why this hold will not clear by itself: every instance `declared`
    /// keeps is up, and together they are all it or its scope may have.
    /// `None` when runs hold some of the slots, or an instance above the
    /// count does that is only draining after a scale-down: those end.
    /// `scope` is the declaring scope's name, for the way out it gives.
    pub fn stuck(&self, scope: &str, declared: &ScopeAgent) -> Option<String> {
        if self.standing < declared.instance_count() {
            return None;
        }
        declared.no_slot_for_runs(scope, self.scope_max)
    }
}

/// Whether a run counts as using a slot: still being dispatched, or already
/// holding a session. A run this daemon is holding open on someone's answer
/// with no session of its own (an approval hold, `Blocked` with nothing
/// dispatched) does not count -- it is not spending anything the harness or
/// the account is charged for.
pub fn run_uses_a_slot(status: factory_core::run::RunStatus, has_session: bool) -> bool {
    use factory_core::run::RunStatus;
    status == RunStatus::Dispatching || has_session
}

/// Build `Capacity` from the runs already known to use a slot -- each as
/// `(scope, agent)`, the same two strings admission is keyed on -- plus
/// how many live standing instances named `agent` are themselves among them.
pub fn capacity(
    scope: &str,
    agent: &str,
    agent_max: Option<u32>,
    scope_max: Option<u32>,
    counted: impl IntoIterator<Item = (String, String)>,
    standing_live: u32,
) -> Capacity {
    let mut in_use = standing_live;
    let mut scope_in_use = standing_live;
    for (s, a) in counted {
        if s != scope {
            continue;
        }
        scope_in_use += 1;
        if a == agent {
            in_use += 1;
        }
    }
    Capacity { in_use, max: agent_max, scope_in_use, scope_max, standing: standing_live }
}



#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capacity_is_unlimited_when_neither_the_agent_nor_the_scope_declares_one() {
        let cap = capacity("demo", "codex", None, None, [], 0);
        assert!(!cap.held());
    }

    #[test]
    fn capacity_holds_once_the_agents_own_cap_is_spent() {
        let counted = vec![("demo".to_string(), "codex".to_string()), ("demo".to_string(), "codex".to_string())];
        let cap = capacity("demo", "codex", Some(2), None, counted, 0);
        assert_eq!(cap.in_use, 2);
        assert!(cap.held());
        assert_eq!(cap.holding_pair(), (2, 2));
    }

    #[test]
    fn capacity_ignores_a_run_of_a_different_agent_or_scope() {
        let counted = vec![
            ("demo".to_string(), "other-agent".to_string()),
            ("other-scope".to_string(), "codex".to_string()),
        ];
        let cap = capacity("demo", "codex", Some(1), None, counted, 0);
        assert_eq!(cap.in_use, 0, "neither run is this (scope, agent)");
        assert!(!cap.held());
    }

    #[test]
    fn capacity_counts_a_live_permanent_agent_of_the_same_name_as_one_slot() {
        let cap = capacity("demo", "codex", Some(1), None, [], 1);
        assert_eq!(cap.in_use, 1);
        assert!(cap.held(), "the standing agent itself already spends the only slot");
    }

    #[test]
    fn capacity_counts_each_live_standing_instance_as_a_slot_of_its_own() {
        // `#329`: three standing instances of a `max_sessions: 5` agent leave
        // two slots for runs, and spend three of the scope's.
        let counted = vec![("demo".to_string(), "codex".to_string())];
        let cap = capacity("demo", "codex", Some(5), Some(10), counted.clone(), 3);
        assert_eq!((cap.in_use, cap.scope_in_use), (4, 4));
        assert!(!cap.held(), "one slot left");
        let full = capacity("demo", "codex", Some(5), None, [counted[0].clone(), counted[0].clone()], 3);
        assert!(full.held());
        assert_eq!(full.holding_pair(), (5, 5));
    }

    fn standing(max: Option<u32>, instances: u32) -> ScopeAgent {
        serde_json::from_value(serde_json::json!({
            "name": "codex", "harness": "codex", "lifetime": "permanent",
            "max_sessions": max, "instances": instances,
        }))
        .unwrap()
    }

    #[test]
    fn a_hold_is_stuck_only_when_the_instances_the_config_keeps_take_every_slot() {
        let run = || vec![("demo".to_string(), "codex".to_string())];
        // Both slots are standing sessions: nothing that ends frees one.
        let cap = capacity("demo", "codex", Some(2), None, [], 2);
        assert!(cap.held());
        assert!(cap.stuck("demo", &standing(Some(2), 2)).unwrap().contains("2 standing instances hold all of its max_sessions (2)"));
        // The scope's own limit has the same edge.
        let cap = capacity("demo", "codex", None, Some(2), [], 2);
        assert!(cap.held());
        assert!(cap.stuck("demo", &standing(None, 2)).unwrap().contains("its scope's max_sessions (2)"));
        // One of them is a run: it ends.
        let cap = capacity("demo", "codex", Some(2), None, run(), 1);
        assert!(cap.held());
        assert_eq!(cap.stuck("demo", &standing(Some(2), 1)), None);
        // An instance is down and a run has its slot: held by the run.
        let cap = capacity("demo", "codex", Some(2), None, run(), 1);
        assert_eq!(cap.stuck("demo", &standing(Some(2), 2)), None);
        // Scaled down to one, the second still draining: it goes once idle.
        let cap = capacity("demo", "codex", Some(2), None, [], 2);
        assert!(cap.held());
        assert_eq!(cap.stuck("demo", &standing(Some(2), 1)), None);
    }

    #[test]
    fn capacity_the_scope_cap_holds_a_bare_adapter_with_no_declaration_of_its_own() {
        // A task on an adapter the scope never declares has no agent cap to
        // check -- only the scope's, counted the same way (#179).
        let counted = vec![("demo".to_string(), "pi".to_string()), ("demo".to_string(), "codex".to_string())];
        let cap = capacity("demo", "codex", None, Some(2), counted, 0);
        assert_eq!(cap.scope_in_use, 2);
        assert!(cap.held());
        assert_eq!(cap.holding_pair(), (2, 2), "the scope's own pair, since the agent has no cap of its own");
    }

    #[test]
    fn capacity_run_uses_a_slot_excludes_a_session_less_blocked_run() {
        // The #184 shape: `Blocked`, no session -- an approval hold, not a
        // dispatch. `run_uses_a_slot` is what a caller filters runs through
        // before ever building the counted list `capacity` sums, so this is
        // the fixture built directly, per the triage's testing note.
        assert!(!run_uses_a_slot(factory_core::run::RunStatus::Blocked, false));
        assert!(run_uses_a_slot(factory_core::run::RunStatus::Blocked, true), "a session-holding block still counts");
        assert!(run_uses_a_slot(factory_core::run::RunStatus::Dispatching, false));
    }

}
