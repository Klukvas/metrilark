//! Organizations, memberships, projects, environments and keys: the control API domain.
//!
//! Pure rules only — no I/O. Storage applies them inside its transactions and the
//! API applies them on read paths, so a rule lives here exactly once.
pub mod authz;
pub mod diagnostic_token;
pub mod domain;
pub mod event_name;
pub mod goal;
pub mod invitation;
pub mod name;
pub mod plan;
pub mod project;
pub mod property_key;
pub mod public_id;
pub mod read_token;

pub mod backend_key;
