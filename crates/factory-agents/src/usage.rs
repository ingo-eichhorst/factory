//! Compatibility path: the session usage contract is an L0 schema, because L2
//! produces it (`factory_environment::observer`) and facts live there.
pub use factory_kernel::session_usage::*;
