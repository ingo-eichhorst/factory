//! The vocabulary every part of Factory shares: the domain, the event stream,
//! the wire protocol, and the six adapter traits. Nothing here knows about
//! sqlite, herdr, axum, or any other concrete choice.

pub mod adapter;
pub mod agent;
pub mod backup;
pub mod bench;
pub mod benchmark;
pub use factory_assurance::{bench_store, bench_timer};
pub mod building;
pub mod budget;
pub mod channels;
pub use factory_environment::channel_queue;
pub use factory_kernel::{BridgeProblem, DeliveryState};
pub mod chat;
pub use factory_process::choice;
pub use factory_process::{direct, direct_figures};
pub use factory_process::estimates;
pub mod config;
pub mod conformance;
pub mod control_plan;
pub mod daily_report;
pub mod dashboard;
pub mod dataset;
pub mod dependencies;
pub mod environments;
pub mod error;
pub mod event;
pub mod goals;
pub use factory_direction::goals_store;
pub mod harness;
pub mod intake;
pub mod knowledge;
pub mod metrics;
pub mod metrics_catalogue;
pub mod occupancy;
pub mod openshell;
pub mod agent_access;
pub mod observation;
pub mod operations;
pub mod owner_messages;
pub mod policy;
pub use factory_assurance::checks;
pub mod policy_export;
pub mod protocol;
pub mod provenance;
pub mod quality;
pub mod ready;
pub mod reported;
pub mod reporting_clock;
pub mod recovery_journal;
pub mod renewals;
pub mod role;
pub mod run;
pub mod scenario;
pub use factory_process::slot_gaps;
pub mod secrets;
pub mod task;
pub mod usage;
pub mod workflow;

pub use adapter::{Agent, AdapterKind, AgentRuntime, Interface, TaskStore};
pub use config::{Config, Factory, Scope};
pub use error::{FactoryError, Result};
pub use agent::{AgentSession, AgentState, Lifetime};
pub use role::{Grant, Reach, Role, RoleDef, RoleSpec, Roles};
pub use event::{Event, EventBus};
pub use run::{BlockSource, FailKind, NewRun, Run, RunPatch, RunStatus, Trigger};
pub use task::{
    CostEstimateRange, Estimate, NewTask, PendingRetry, RetryPolicy, Schedule, SessionRef, Task,
    TaskEntry, TaskFilter, TaskPatch, TaskReport, TaskStatus, TimeEstimateRange, WorkflowOrigin,
};
pub use workflow::{
    CanvasPoint, WorkflowDefinition, WorkflowDraft, WorkflowEdge, WorkflowNode, WorkflowNodeKind,
    WorkflowNodeRun, WorkflowNodeStatus, WorkflowRun, WorkflowRunStatus,
};

/// A short, unguessable string for a task's callback token. Not cryptographic
/// identity -- it only has to stop one running agent from closing another's
/// task by mistake.
pub fn new_token() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}
