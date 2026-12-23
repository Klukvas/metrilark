//! Event admission: validation, deduplication and the durable journal write
//! (ADR-0001, ADR-0002). The HTTP router is `POST /v1/events`. The PostgreSQL
//! writer is [`journal_pg::PgJournalEngine`]; [`pg_writer::PgJournalWriter`]
//! adapts it to [`journal::JournalWriter`].

pub mod actor_socket;
pub mod admission;
pub mod budget_sampler;
pub mod decision;
pub mod fingerprint;
pub mod http;
pub mod ids;
pub mod journal;
pub mod journal_cleanup;
pub mod journal_guard;
pub mod journal_init;
pub mod journal_lifecycle;
pub mod journal_pg;
pub mod journal_readback;
pub mod migrations;
pub mod pg_control;
pub mod pg_writer;
pub mod pii;
pub mod privacy;
pub mod record;
pub mod retry;
pub mod salt;
#[cfg(test)]
mod test_log;
pub mod time;
pub mod ua;
pub mod validation;
pub mod visitor;

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceClass {
    PublicBrowser,
    TrustedServer,
}

impl SourceClass {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::PublicBrowser => "public_browser",
            Self::TrustedServer => "trusted_server",
        }
    }

    pub const fn code(self) -> i16 {
        match self {
            Self::PublicBrowser => 1,
            Self::TrustedServer => 2,
        }
    }

    pub const fn from_code(code: i16) -> Option<Self> {
        match code {
            1 => Some(Self::PublicBrowser),
            2 => Some(Self::TrustedServer),
            _ => None,
        }
    }
}

/// Refusals contain closed codes and field paths, never submitted values.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error, Serialize)]
#[error("{code}")]
pub struct Rejection {
    pub http_status: u16,
    pub code: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub details: Option<Details>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Details {
    pub fields: Vec<FieldViolation>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct FieldViolation {
    pub path: &'static str,
    pub code: &'static str,
}

impl Rejection {
    pub fn new(http_status: u16, code: &'static str) -> Self {
        Self {
            http_status,
            code,
            details: None,
        }
    }

    pub fn invalid() -> Self {
        Self::new(400, "invalid_payload")
    }

    pub fn fields(path: &'static str, codes: impl IntoIterator<Item = &'static str>) -> Self {
        Self {
            details: Some(Details {
                fields: codes
                    .into_iter()
                    .map(|code| FieldViolation { path, code })
                    .collect(),
            }),
            ..Self::invalid()
        }
    }
}

pub mod journal_runtime;
