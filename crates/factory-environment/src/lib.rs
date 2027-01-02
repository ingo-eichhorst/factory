//! L2 environment domain: sandbox plans, secrets (and the check that a text
//! holds none, `secret_scan`) and declared dependencies.
//!
//! Configuration validation and planning do not reach into whole-instance
//! configuration, adapter traits, process tasks, or the router.
pub mod account_standings;
pub mod channel_ledger;
pub mod channel_queue;
pub mod channels;
pub(crate) mod checkout;
pub mod credential_expiry;
pub mod credentials;
pub mod declarations;
pub mod dependencies;
pub mod dependency_inventory;
pub mod expiry_store;
pub mod mail;
pub mod observed_sessions;
pub mod observer;
pub mod openshell;
pub mod provision;
#[cfg(test)]
mod provider_tests;
pub mod sandbox;
pub mod sandbox_runtime;
pub mod secret_scan;
pub mod secrets;
pub mod service_observations;
