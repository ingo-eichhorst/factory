use thiserror::Error;

/// Every adapter fails through this type, so the daemon can tell an adapter's
/// fault from its own without downcasting.
#[derive(Debug, Error)]
pub enum FactoryError {
    #[error("no such task: {0}")]
    TaskNotFound(String),

    #[error("no {kind} adapter named {name:?}; registered: {available}")]
    NoSuchAdapter {
        kind: &'static str,
        name: String,
        available: String,
    },

    #[error("no scope named {0:?}")]
    NoSuchScope(String),

    #[error("{adapter}: {message}")]
    Adapter { adapter: String, message: String },

    #[error("invalid request: {0}")]
    BadRequest(String),

    #[error("not permitted: {0}")]
    Denied(String),

    /// The harness a task would be handed to does not start (`#131`). The
    /// message names the binary and the repair command. Not an adapter's
    /// failure: the task is blocked before a run exists, never failed.
    #[error("{0}")]
    HarnessUnhealthy(String),

    /// `agent`, or its scope, already has `max_sessions` sessions in use
    /// (`#179`). Held at the same point `HarnessUnhealthy` is -- before any
    /// run row exists -- but the task stays `Pending`, waiting for a slot,
    /// rather than `Blocked` waiting for a person. `stuck` says why no slot
    /// will open by itself, when standing instances hold every one.
    #[error(
        "waiting for a {agent} slot ({in_use}/{max} in use){}",
        .stuck.as_ref().map(|why| format!("; this will not clear by itself: {why}")).unwrap_or_default()
    )]
    CapacityHeld {
        agent: String,
        in_use: u32,
        max: u32,
        stuck: Option<String>,
    },

    /// A budget of the task's scope, or of one above it, has reached its
    /// limit and holds new runs (#471). Like `CapacityHeld` it comes before
    /// any run row exists and leaves the task `Pending`: the month ends, the
    /// limit is raised, or a person releases the task or the budget.
    #[error("held by the budget of {scope}: its limit for the month is reached; new runs start again at {}, or when a person releases it", .until.format("%Y-%m-%d %H:%M UTC"))]
    BudgetHeld {
        /// The id of the scope the budget is written for.
        budget: String,
        scope: String,
        until: chrono::DateTime<chrono::Utc>,
    },

    /// A window of the AI account the run would use is as full as its
    /// declaration allows (#470). Like `BudgetHeld` it leaves the task
    /// `Pending`: the window is reset, or a person starts the run anyway.
    #[error(
        "waiting for the AI account {}: {} of its {} are used; new runs on it start again at {}, or when a person starts one anyway",
        .0.account, .0.used(), crate::window_name(.0.window_minutes), .0.until.format("%Y-%m-%d %H:%M UTC")
    )]
    AccountHeld(crate::AccountHold),

    /// Another dispatch already claimed this task or advanced its attempt.
    /// Not a failure of the winning run: callers must leave it alone.
    #[error("dispatch superseded: {0}")]
    DispatchSuperseded(String),

    #[error(transparent)]
    Other(#[from] anyhow::Error),
}

impl FactoryError {
    pub fn adapter(adapter: impl Into<String>, message: impl Into<String>) -> Self {
        Self::Adapter {
            adapter: adapter.into(),
            message: message.into(),
        }
    }

    /// A short, stable string the wire protocol can carry instead of the prose.
    pub fn code(&self) -> &'static str {
        match self {
            Self::TaskNotFound(_) => "task_not_found",
            Self::NoSuchAdapter { .. } => "no_such_adapter",
            Self::NoSuchScope(_) => "no_such_scope",
            Self::Adapter { .. } => "adapter_failed",
            Self::BadRequest(_) => "bad_request",
            Self::Denied(_) => "denied",
            Self::HarnessUnhealthy(_) => "harness_unhealthy",
            Self::CapacityHeld { .. } => "capacity_held",
            Self::BudgetHeld { .. } => "budget_held",
            Self::AccountHeld(_) => "account_held",
            Self::DispatchSuperseded(_) => "dispatch_superseded",
            Self::Other(_) => "internal",
        }
    }
}

pub type Result<T, E = FactoryError> = std::result::Result<T, E>;
