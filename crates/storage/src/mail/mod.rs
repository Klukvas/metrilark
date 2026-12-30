//! Single-process outbox sender. SMTP never runs inside a database transaction.
mod auto_deletion_templates;
pub mod bounce;
mod deleted_templates;
mod invitation;
mod queue;
mod quota_templates;
mod restore_templates;
mod service_templates;
mod smtp;
mod templates;

use crate::auth::AuthError;
use metrilark_core::config::PostgresSettings;
use metrilark_core::deploy::DeployEnv;
use metrilark_identity::{SecretString, SessionKeys};
pub(crate) use service_templates::SdkEndOfSupport;
pub use service_templates::maintenance_window_start;
pub use smtp::{SmtpFailure, SmtpStage};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::{Mutex, Semaphore};

#[derive(Clone)]
pub struct MailConfig {
    pub host: String,
    pub port: u16,
    pub from: String,
    pub origin: String,
    pub starttls: bool,
    /// Decides whether credentials may go without STARTTLS: only to a
    /// loopback relay where the environment allows it (4-14, D-3).
    pub env: Option<DeployEnv>,
    pub credentials: Option<(SecretString, SecretString)>,
    /// Whether sign-in with Google is offered; letters mention it only then.
    pub google: bool,
}
impl std::fmt::Debug for MailConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("MailConfig([REDACTED])")
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MailAlert {
    /// The recipient's server refused the letter for a reason other than a dead mailbox.
    SmtpConfiguration(SmtpFailure),
    /// The hourly cap on synchronous suppression writes was reached.
    SuppressionGuard,
    /// Our SMTP relay refused us: a 5xx before RCPT, a TLS failure or no usable
    /// STARTTLS/AUTH. Connection refused and timeouts stay transient. Sending pauses.
    SmtpSender(SmtpFailure),
}

/// Letter kinds the worker sends. A row of any other kind is never picked up and
/// would wait silently, so a test ties this list to the candidate query, the
/// templates and every kind the code writes.
pub(crate) const MAIL_KINDS: [&str; 39] = [
    "registration",
    "registration.exists",
    "google.linked",
    "google.unlinked",
    "recovery",
    "email_change.confirm",
    "email_change.taken",
    "email_change.notice",
    "password.changed",
    "password.disabled",
    "membership.demoted",
    "membership.removed",
    "invitation",
    "account.deleted",
    "organization.deletion_scheduled",
    "organization.deletion_cancelled",
    "organization.owner_assigned",
    "organization.auto_deletion_warning",
    "organization.auto_deletion_scheduled",
    "project.deletion_scheduled",
    "project.deletion_cancelled",
    "project.deleted",
    "organization.deleted",
    "quota.reached_80",
    "quota.reached_100",
    "quota.stopped",
    "quota.trial_stopped",
    "quota.anomaly",
    "quota.upgrade_suggest",
    "registry.property_key_auto_denied",
    "registry.property_key_probable_identifier",
    "registry.event_name_probable_identifier",
    "registry.event_names_over_daily_limit",
    "maintenance.planned",
    "sdk.deprecation",
    "restore.owner_notice",
    "restore.user_notice",
    "project.deletion_rescheduled",
    "organization.deletion_rescheduled",
];

/// After our relay refuses us, retrying every second only hammers it.
const SENDER_PAUSE: Duration = Duration::from_secs(60);
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MailPoll {
    Idle,
    Sent,
    Retried,
    Failed,
    Cancelled,
    Alert(MailAlert),
}
#[derive(Clone)]
pub struct PgMail {
    pool: sqlx::PgPool,
    config: MailConfig,
    keys: Arc<SessionKeys>,
    gate: Arc<Semaphore>,
    suppression_writes: Arc<Mutex<std::collections::VecDeque<Instant>>>,
    paused_until: Arc<Mutex<Option<Instant>>>,
}
impl std::fmt::Debug for PgMail {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PgMail").finish_non_exhaustive()
    }
}
impl PgMail {
    pub fn new(
        settings: &PostgresSettings,
        config: MailConfig,
        keys: Arc<SessionKeys>,
    ) -> Result<Self, AuthError> {
        if settings.user != "cp_api"
            || config.port == 0
            || config.host.is_empty()
            || config.origin.ends_with('/')
            || !(config.origin.starts_with("https://") || config.origin.starts_with("http://"))
        {
            return Err(AuthError::InvalidInput);
        }
        config
            .from
            .parse::<lettre::message::Mailbox>()
            .map_err(|_| AuthError::InvalidInput)?;
        let mut dedicated = settings.clone();
        dedicated.max_connections = 1;
        Ok(Self {
            pool: crate::postgres::lazy_pool(&dedicated, "control_db")
                .map_err(|_| AuthError::Unavailable)?,
            config,
            keys,
            gate: Arc::new(Semaphore::new(1)),
            suppression_writes: Arc::new(Mutex::new(std::collections::VecDeque::new())),
            paused_until: Arc::new(Mutex::new(None)),
        })
    }
    pub async fn poll(&self) -> Result<MailPoll, AuthError> {
        let Ok(_permit) = self.gate.try_acquire() else {
            return Ok(MailPoll::Idle);
        };
        if self
            .paused_until
            .lock()
            .await
            .is_some_and(|until| Instant::now() < until)
        {
            return Ok(MailPoll::Idle);
        }
        let result = tokio::time::timeout(Duration::from_secs(30), self.poll_inner())
            .await
            .map_err(|_| AuthError::Unavailable)?;
        if matches!(result, Ok(MailPoll::Alert(MailAlert::SmtpSender(_)))) {
            *self.paused_until.lock().await = Some(Instant::now() + SENDER_PAUSE);
        }
        result
    }
    async fn allow_suppression(&self) -> bool {
        let mut times = self.suppression_writes.lock().await;
        while times
            .front()
            .is_some_and(|at| at.elapsed() >= Duration::from_secs(3600))
        {
            times.pop_front();
        }
        if times.len() >= 100 {
            metrics::counter!("email_suppression_fuse_tripped_total").increment(1);
            return false;
        }
        times.push_back(Instant::now());
        metrics::counter!("email_suppression_sync_writes_total").increment(1);
        true
    }
}

#[cfg(test)]
mod kinds {
    use super::*;
    use std::collections::BTreeSet;

    const QUEUE: &str = include_str!("queue.rs");
    const WRITERS: [&str; 10] = [
        include_str!("../auth/requests.rs"),
        include_str!("../auth/credentials.rs"),
        include_str!("../auth/tokens.rs"),
        include_str!("../auth/google.rs"),
        include_str!("../tenancy/letters.rs"),
        include_str!("../tenancy/invitations.rs"),
        include_str!("../tenancy/account.rs"),
        include_str!("../operator.rs"),
        include_str!("../projects/deletion_letters.rs"),
        // The operator's maintenance letter lives with its command (4-08 S15).
        include_str!("../../../ops/src/maintenance_notice.rs"),
    ];

    fn quoted(text: &str) -> BTreeSet<String> {
        text.split('\'')
            .skip(1)
            .step_by(2)
            .map(str::to_owned)
            .collect()
    }

    /// Kinds named in the `kind IN (...)` filter of the candidate query.
    fn candidate_kinds() -> BTreeSet<String> {
        let query = QUEUE.split("/*cp:mail_candidates*/").nth(1).expect("query");
        let list = query.split("kind IN (").nth(1).expect("kind filter");
        quoted(list.split(')').next().expect("closing parenthesis"))
    }

    /// Kinds the auth code writes: literal INSERT values and `notify(.., "kind", ..)` calls.
    fn written_kinds() -> BTreeSet<String> {
        let mut kinds = BTreeSet::new();
        for source in WRITERS {
            for insert in source
                .split("INSERT INTO public.notification_outbox")
                .skip(1)
            {
                if let Some(values) = insert.split("VALUES ('").nth(1) {
                    kinds.insert(values.split('\'').next().expect("kind").to_owned());
                }
            }
            for kind in ["project.deletion_scheduled", "project.deletion_cancelled"] {
                if source.contains(&format!("\"{kind}\"")) {
                    kinds.insert(kind.to_owned());
                }
            }
            for call in source.split("notify(").skip(1) {
                let args = call.split(')').next().expect("arguments");
                if let Some(kind) = args.split('"').nth(1) {
                    kinds.insert(kind.to_owned());
                }
            }
        }
        kinds
    }

    #[test]
    fn every_written_kind_is_picked_up_and_has_a_template() {
        let handled: BTreeSet<String> = MAIL_KINDS.iter().map(|k| (*k).to_owned()).collect();
        assert_eq!(
            candidate_kinds(),
            handled,
            "candidate query and MAIL_KINDS differ"
        );
        let written = written_kinds();
        assert!(
            written.len() >= 8,
            "scan found too few writers: {written:?}"
        );
        assert!(
            written.is_subset(&handled),
            "unhandled kinds: {:?}",
            &written - &handled
        );
        let config = MailConfig {
            host: "localhost".into(),
            port: 25,
            from: "robot@example.test".into(),
            origin: "https://dashboard.example.test".into(),
            starttls: false,
            env: None,
            credentials: None,
            google: false,
        };
        let token = metrilark_identity::RawToken::generate().expect("token");
        let context = templates::Context::at(chrono::Utc::now(), Some("Acme".into()));
        for kind in MAIL_KINDS {
            assert!(
                templates::render(&config, kind, "reader@example.test", Some(&token), &context)
                    .is_ok(),
                "{kind} has no template"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use metrilark_testkit::recorder::Recorded;
    #[tokio::test]
    async fn synchronous_suppression_guard_allows_one_hundred_then_denies() {
        let settings = PostgresSettings {
            host: "127.0.0.1".into(),
            port: 1,
            user: "cp_api".into(),
            database: "fixture".into(),
            max_connections: 1,
            acquire_timeout_ms: 100,
            password: Some("fake-fixture-password".into()),
            password_file: None,
        };
        let config = MailConfig {
            host: "127.0.0.1".into(),
            port: 1,
            from: "robot@example.test".into(),
            origin: "https://dashboard.example.test".into(),
            starttls: false,
            env: None,
            credentials: None,
            google: false,
        };
        let keys = Arc::new(
            SessionKeys::new(
                1,
                "fixture-master-key-00000000000000000000".into(),
                None,
                "fixture-suppression-key-000000000000000".into(),
            )
            .expect("keys"),
        );
        let sender = PgMail::new(&settings, config, keys).expect("sender");
        let recorded = Recorded::default();
        let _metrics = metrics::set_default_local_recorder(&recorded);
        for _ in 0..100 {
            assert!(sender.allow_suppression().await)
        }
        assert_eq!(recorded.counter("email_suppression_sync_writes_total"), 100);
        assert_eq!(recorded.counter("email_suppression_fuse_tripped_total"), 0);
        assert!(!sender.allow_suppression().await);
        assert!(!sender.allow_suppression().await);
        assert_eq!(recorded.counter("email_suppression_sync_writes_total"), 100);
        assert_eq!(recorded.counter("email_suppression_fuse_tripped_total"), 2);
    }
}
