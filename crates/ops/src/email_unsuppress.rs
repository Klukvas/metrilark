//! `metrilark email unsuppress` (4-08 S15, ADR-0003 п. 9): the operator takes
//! a wrong entry off the suppression list.
//!
//! The list holds only HMAC(`email_suppression_key`, limit form of the
//! address), so the command needs that key, never the master key. The DELETE
//! and its `email.unsuppress` row in `operator_event` commit in one
//! transaction under `cp_operator_cli`. A call that finds nothing is still
//! journaled with `removed: false`: the journal records every lookup of an
//! address. Details carry neither the address nor its HMAC.

use metrilark_identity::{EmailForms, ExposeSecret, SecretString, suppression_mac};
use metrilark_processing::sqlx_error_class;
use serde_json::json;
use sqlx::PgPool;
use thiserror::Error;

/// The same floor as the API's `SessionKeys`: a shorter key is a broken
/// secret file, and its HMAC would never match a worker's entry.
const SUPPRESSION_KEY_MIN_BYTES: usize = 32;

/// Why the command wrote nothing. A database failure is a static class.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum UnsuppressError {
    #[error("invalid_address")]
    InvalidAddress,
    #[error("suppression_key_invalid")]
    InvalidKey,
    #[error("email unsuppress storage: {0}")]
    Db(&'static str),
}

impl From<sqlx::Error> for UnsuppressError {
    fn from(error: sqlx::Error) -> Self {
        Self::Db(sqlx_error_class(&error))
    }
}

/// An address the operator named, checked before any secret is read.
#[derive(Debug, Clone)]
pub struct NamedAddress(EmailForms);

impl NamedAddress {
    pub fn parse(address: &str) -> Result<Self, UnsuppressError> {
        EmailForms::parse(address)
            .map(Self)
            .map_err(|_| UnsuppressError::InvalidAddress)
    }
}

/// The list key of `address`, as the mail worker computes it before sending.
pub fn address_key(
    key: &SecretString,
    address: &NamedAddress,
) -> Result<[u8; 32], UnsuppressError> {
    if key.expose_secret().len() < SUPPRESSION_KEY_MIN_BYTES {
        return Err(UnsuppressError::InvalidKey);
    }
    Ok(suppression_mac(key, address.0.limit()))
}

/// What the command removed: the entry's reason, or None when the address
/// was not on the list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unsuppressed {
    HardBounce,
    Complaint,
    NotListed,
}

impl Unsuppressed {
    fn reason(self) -> Option<&'static str> {
        match self {
            Self::HardBounce => Some("hard_bounce"),
            Self::Complaint => Some("complaint"),
            Self::NotListed => None,
        }
    }
}

/// Deletes the entry of `address_hmac` and journals the call.
pub async fn unsuppress(
    pool: &PgPool,
    address_hmac: &[u8; 32],
) -> Result<Unsuppressed, UnsuppressError> {
    let mut tx = pool.begin().await?;
    let removed = sqlx::query!(
        "/*cp:operator_email_unsuppress_delete*/ DELETE FROM public.email_suppression WHERE address_hmac=$1 RETURNING reason",
        address_hmac.as_slice()
    )
    .fetch_optional(&mut *tx)
    .await?;
    let outcome = match removed.as_ref().map(|row| row.reason.as_str()) {
        None => Unsuppressed::NotListed,
        Some("complaint") => Unsuppressed::Complaint,
        // The table's CHECK allows only these two reasons.
        Some(_) => Unsuppressed::HardBounce,
    };
    let details = json!({
        "removed": outcome != Unsuppressed::NotListed,
        "reason": outcome.reason(),
    });
    sqlx::query!(
        "/*cp:operator_email_unsuppress_journal*/ INSERT INTO public.operator_event (actor_kind,target_type,action,details) VALUES ('operator','email_suppression','email.unsuppress',$1)",
        details
    )
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(outcome)
}

#[cfg(test)]
mod tests {
    use super::{NamedAddress, UnsuppressError, address_key};
    use metrilark_identity::{SecretString, SessionKeys};

    #[test]
    fn the_key_is_the_workers_suppression_hmac_of_the_limit_form() {
        let key = "fixture-suppression-key-000000000000000";
        let keys = SessionKeys::new(
            1,
            "fixture-master-key-00000000000000000000".into(),
            None,
            key.into(),
        )
        .expect("keys");
        let worker = keys.suppression_mac(
            metrilark_identity::EmailForms::parse("Reader+news@Example.test")
                .expect("address")
                .limit(),
        );
        let address = NamedAddress::parse(" Reader+news@Example.test\n").expect("address");
        assert_eq!(address_key(&SecretString::from(key), &address), Ok(worker));
        assert!(matches!(
            NamedAddress::parse("not an address"),
            Err(UnsuppressError::InvalidAddress)
        ));
        assert_eq!(
            address_key(&SecretString::from("short"), &address),
            Err(UnsuppressError::InvalidKey)
        );
    }
}
