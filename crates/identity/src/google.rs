//! Sign-in with Google (ADR-0014): the sealed state of one flow and the checks
//! of the ID token. No network and no storage.
mod claims;
mod flow;

pub use claims::{ClaimsError, GoogleIdentity, GoogleSubject, verify_id_token};
pub use flow::{FLOW_LIFETIME_SECONDS, FlowRequest, Intent, ReturnedFlow, StartedFlow};
