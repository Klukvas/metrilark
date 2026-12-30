//! Narrow operator operations. No bulk restore command is implemented here.
use crate::auth::{AuthError, transaction::Tx};
use crate::lifecycle_copy::{CopyEvent, LifecycleCopy, PUT_BUDGET};
use chrono::{DateTime, Datelike, Timelike, Utc};
use metrilark_control::invitation::MEMBERSHIPS_PER_USER;
use metrilark_core::config::PostgresSettings;
use sqlx::Error;
use uuid::Uuid;

/// `recipient_limit_hmac` is NOT NULL, but this identity neither reads
/// addresses nor holds the limit key: the letter is addressed by `user_id`
/// and the worker reads the address at send time. No budget counts this kind,
/// so a fixed value that no address can produce stands in for the HMAC.
const NO_ADDRESS_MAC: [u8; 32] = [0; 32];

#[derive(Clone)]
pub struct PgOperator {
    pool: sqlx::PgPool,
}
impl std::fmt::Debug for PgOperator {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PgOperator").finish_non_exhaustive()
    }
}

/// Why `owner assign` refused or failed. Each refusal leaves nothing written.
#[derive(Debug, thiserror::Error)]
pub enum OwnerAssignError {
    #[error("organization_not_found")]
    OrganizationNotFound,
    /// A scheduled organization also needs an unresolved recovery alert.
    #[error("organization_not_active")]
    OrganizationNotActive,
    #[error("owner_exists")]
    OwnerExists,
    #[error("user_not_found")]
    UserNotFound,
    /// Deleted (ADR-0003 п. 5).
    #[error("user_not_active")]
    UserNotActive,
    #[error("user_held")]
    UserHeld,
    #[error("membership_limit")]
    MembershipLimit,
    #[error(transparent)]
    Storage(#[from] AuthError),
}
impl OwnerAssignError {
    fn db(error: Error) -> Self {
        Self::Storage(AuthError::db(error))
    }
}

/// The actor named in the adjustment and the window credit. The CLI does not
/// authenticate a person; `operator_event.actor_kind` says who acted.
const OPERATOR_ACTOR: &str = "operator_cli";
/// A credit belongs to the window, not to a source; its row still needs
/// every dimension, and admission ignores them for credits.
const CREDIT_SOURCE_CLASS: &str = "public_browser";
const SOURCE_CLASSES: [&str; 2] = ["public_browser", "trusted_server"];
const BILL_CLASSES: [&str; 3] = ["billable", "bot", "diagnostic"];
const REASON_MAX_CHARS: usize = 256;

/// `usage credit --organization --window --units --reason`.
#[derive(Debug, Clone)]
pub struct UsageCredit {
    pub organization: Uuid,
    /// The window's start: a UTC month start, or the trial's start.
    pub window_start: DateTime<Utc>,
    /// Positive: a credit only ever moves the stop point up.
    pub units: i64,
    pub reason: String,
}

/// `usage correction --organization --environment --source-class
/// --bill-class --hour --units --reason`.
#[derive(Debug, Clone)]
pub struct UsageCorrection {
    pub organization: Uuid,
    pub environment: Uuid,
    pub source_class: String,
    pub bill_class: String,
    /// A whole UTC hour.
    pub hour: DateTime<Utc>,
    /// Signed and non-zero.
    pub units: i64,
    pub reason: String,
}

impl UsageCredit {
    /// What can be checked without the database; the CLI asks before connecting.
    pub fn is_valid(&self) -> bool {
        self.units > 0 && valid_reason(&self.reason) && is_hour(self.window_start)
    }
}

impl UsageCorrection {
    /// What can be checked without the database; the CLI asks before connecting.
    pub fn is_valid(&self) -> bool {
        self.units != 0
            && valid_reason(&self.reason)
            && is_hour(self.hour)
            && SOURCE_CLASSES.contains(&self.source_class.as_str())
            && BILL_CLASSES.contains(&self.bill_class.as_str())
    }
}

/// Why `usage credit` or `usage correction` refused or failed. Each refusal
/// leaves nothing written.
#[derive(Debug, thiserror::Error)]
pub enum UsageAdjustError {
    #[error("invalid_input")]
    InvalidInput,
    #[error("organization_not_found")]
    OrganizationNotFound,
    /// Missing, or of another organization.
    #[error("environment_not_found")]
    EnvironmentNotFound,
    #[error("production_environment_not_found")]
    ProductionEnvironmentNotFound,
    /// Neither a month window nor the organization's trial.
    #[error("window_not_found")]
    WindowNotFound,
    /// No plan version was in effect at that moment.
    #[error("tariff_version_not_found")]
    TariffVersionNotFound,
    /// `restore_gap` rows come only from the ledger's restore.
    #[error("restore_gap_rejected")]
    RestoreGapRejected,
    #[error(transparent)]
    Storage(#[from] AuthError),
}
impl UsageAdjustError {
    fn db(error: Error) -> Self {
        Self::Storage(AuthError::db(error))
    }

    /// The function's own refusals keep their meaning; anything else is a
    /// storage failure.
    fn from_function(error: Error) -> Self {
        let message = error
            .as_database_error()
            .map(|e| e.message().to_owned())
            .unwrap_or_default();
        if message == "usage_adjustment_insert: restore_gap rejected" {
            Self::RestoreGapRejected
        } else if message == "usage_adjustment_insert: environment does not belong to organization"
        {
            Self::EnvironmentNotFound
        } else {
            Self::db(error)
        }
    }
}

impl PgOperator {
    pub fn new(settings: &PostgresSettings) -> Result<Self, AuthError> {
        if settings.user != "cp_operator_cli" {
            return Err(AuthError::InvalidInput);
        }
        Ok(Self {
            pool: crate::postgres::lazy_pool(settings, "operator_db")
                .map_err(|_| AuthError::Unavailable)?,
        })
    }
    /// Ends everything that opens the account without its owner: sessions,
    /// read tokens and the Google link (ADR-0014), which would otherwise let
    /// the same Google account straight back in.
    pub async fn revoke_user(&self, user_id: Uuid) -> Result<u64, AuthError> {
        if user_id.is_nil() {
            return Err(AuthError::InvalidInput);
        }
        let mut tx = self.pool.begin().await.map_err(AuthError::db)?;
        let row=sqlx::query!("/*cp:operator_user_version*/ UPDATE public.user SET authz_version=authz_version+1 WHERE id=$1 RETURNING id",user_id).fetch_optional(&mut *tx).await.map_err(AuthError::db)?;
        if row.is_none() {
            return Err(AuthError::NotFound);
        }
        let n=sqlx::query!("/*cp:operator_user_revoke*/ UPDATE public.auth_session SET revoked_at=now(),revoke_reason='operator' WHERE user_id=$1 AND revoked_at IS NULL",user_id).execute(&mut *tx).await.map_err(AuthError::db)?.rows_affected();
        sqlx::query!("/*cp:operator_user_read_tokens_revoke*/ UPDATE public.api_read_token SET revoked_at=now(),revoke_reason='operator' WHERE user_id=$1 AND revoked_at IS NULL",user_id).execute(&mut *tx).await.map_err(AuthError::db)?;
        sqlx::query!("/*cp:operator_user_identity_delete*/ DELETE FROM public.user_identity WHERE user_id=$1",user_id).execute(&mut *tx).await.map_err(AuthError::db)?;
        sqlx::query!("/*cp:operator_revoke_audit*/ INSERT INTO public.operator_event (actor_kind,target_type,target_id,action) VALUES ('operator','user',$1,'auth.revoke_user')",user_id).execute(&mut *tx).await.map_err(AuthError::db)?;
        tx.commit().await.map_err(AuthError::db)?;
        Ok(n)
    }

    /// ADR-0003 п. 5 шаг 6: an organization left without an owner after
    /// reconcile gets one. Membership, `authz_version`, both journals and a
    /// letter to every member commit together, or nothing does.
    ///
    /// Lock order: owner rows, the organization via the upsert trigger, then
    /// the user via the version bump (NO KEY UPDATE, compatible with the FK's
    /// KEY SHARE). Recheck holds and the membership cap under that user lock.
    pub async fn assign_owner(
        &self,
        organization: Uuid,
        user: Uuid,
    ) -> Result<u64, OwnerAssignError> {
        if organization.is_nil() || user.is_nil() {
            return Err(AuthError::InvalidInput.into());
        }
        let mut tx = self.pool.begin().await.map_err(OwnerAssignError::db)?;
        let scheduled = check_organization(&mut tx, organization, user).await?;
        if !owners(&mut tx, organization).await?.is_empty() {
            return Err(OwnerAssignError::OwnerExists);
        }
        check_user(&mut tx, user).await?;
        sqlx::query!("/*cp:operator_owner_upsert*/ INSERT INTO public.membership (organization_id,user_id,role) VALUES ($1,$2,'owner') ON CONFLICT (organization_id,user_id) DO UPDATE SET role='owner'",organization,user).execute(&mut *tx).await.map_err(OwnerAssignError::db)?;
        if scheduled != check_organization(&mut tx, organization, user).await? {
            return Err(OwnerAssignError::OrganizationNotActive);
        }
        if owners(&mut tx, organization).await? != [user] {
            return Err(OwnerAssignError::OwnerExists);
        }
        bump(&mut tx, user).await?;
        check_user(&mut tx, user).await?;
        check_memberships(&mut tx, user).await?;
        record(&mut tx, organization, user).await?;
        let letters = notify_members(&mut tx, organization).await?;
        tx.commit().await.map_err(OwnerAssignError::db)?;
        Ok(letters)
    }

    /// `usage credit` (ADR-0004 п. 9, 4-04 D-18): the `credit` adjustment with
    /// its audit and the window credit that moves the stop point commit
    /// together. Returns the adjustment id.
    pub async fn credit_usage(&self, credit: &UsageCredit) -> Result<Uuid, UsageAdjustError> {
        if !credit.is_valid() {
            return Err(UsageAdjustError::InvalidInput);
        }
        let mut tx = self.pool.begin().await.map_err(UsageAdjustError::db)?;
        let trial_started_at = usage_organization(&mut tx, credit.organization).await?;
        let is_window = trial_started_at == Some(credit.window_start)
            || credit.window_start == month_start(credit.window_start);
        if !is_window {
            return Err(UsageAdjustError::WindowNotFound);
        }
        let environment = production_environment(&mut tx, credit.organization).await?;
        let version = tariff_version(&mut tx, credit.organization, credit.window_start).await?;
        let dimensions = Dimensions {
            organization: credit.organization,
            environment,
            env_kind: "production",
            source_class: CREDIT_SOURCE_CLASS,
            bill_class: "billable",
            tariff_rules_version: version,
        };
        let entry = Entry {
            kind: "credit",
            reason: &credit.reason,
            hour: None,
            window_start: credit.window_start,
            units: credit.units,
        };
        let id = insert_adjustment(&mut tx, &dimensions, &entry).await?;
        sqlx::query!("/*cp:operator_usage_window_credit*/ INSERT INTO public.plan_window_credit (organization_id,window_start,units,actor) VALUES ($1,$2,$3,$4)",credit.organization,credit.window_start,credit.units,OPERATOR_ACTOR).execute(&mut *tx).await.map_err(UsageAdjustError::db)?;
        tx.commit().await.map_err(UsageAdjustError::db)?;
        Ok(id)
    }

    /// `usage correction`: a signed fix of the counted volume for one hour,
    /// in the ledger's month window and the tariff version of that hour.
    pub async fn correct_usage(
        &self,
        correction: &UsageCorrection,
    ) -> Result<Uuid, UsageAdjustError> {
        if !correction.is_valid() {
            return Err(UsageAdjustError::InvalidInput);
        }
        let mut tx = self.pool.begin().await.map_err(UsageAdjustError::db)?;
        usage_organization(&mut tx, correction.organization).await?;
        let env_kind = sqlx::query!(
            "/*cp:operator_usage_env_kind*/ SELECT kind FROM public.environment WHERE id=$1",
            correction.environment
        )
        .fetch_optional(&mut *tx)
        .await
        .map_err(UsageAdjustError::db)?
        .ok_or(UsageAdjustError::EnvironmentNotFound)?
        .kind;
        let version = tariff_version(&mut tx, correction.organization, correction.hour).await?;
        let dimensions = Dimensions {
            organization: correction.organization,
            environment: correction.environment,
            env_kind: &env_kind,
            source_class: &correction.source_class,
            bill_class: &correction.bill_class,
            tariff_rules_version: version,
        };
        let entry = Entry {
            kind: "correction",
            reason: &correction.reason,
            hour: Some(correction.hour),
            window_start: month_start(correction.hour),
            units: correction.units,
        };
        let id = insert_adjustment(&mut tx, &dimensions, &entry).await?;
        tx.commit().await.map_err(UsageAdjustError::db)?;
        Ok(id)
    }
}

/// A restore can move the database clock backwards. Match assignments
/// to the alert ids observed in their transaction, never to a time range.
pub fn unresolved_owner_alerts(
    events: impl IntoIterator<Item = (Uuid, Uuid, String, serde_json::Value)>,
) -> std::collections::BTreeSet<(Uuid, Uuid)> {
    let mut alerts = std::collections::BTreeSet::new();
    let mut closed = std::collections::BTreeSet::new();
    for (org, id, action, details) in events {
        if action == "restore.run" {
            alerts.insert((org, id));
        } else if action == "owner.assign"
            && let Some(ids) = details["resolved_alerts"].as_array()
        {
            for value in ids {
                if let Some(alert) = value.as_str().and_then(|v| Uuid::parse_str(v).ok()) {
                    closed.insert((org, alert));
                }
            }
        }
    }
    alerts.retain(|pair| !closed.contains(pair));
    alerts
}

async fn owner_alerts(tx: &mut Tx<'_>, organization: Uuid) -> Result<Vec<Uuid>, OwnerAssignError> {
    let rows = sqlx::query!(
        "/*cp:operator_recovery_alert*/ SELECT id,action,details FROM public.operator_event WHERE target_type='organization' AND target_id=$1 AND (action='owner.assign' OR (action='restore.run' AND details->>'alert'='restore_owner_missing'))", organization
    ).fetch_all(&mut **tx).await.map_err(OwnerAssignError::db)?;
    Ok(unresolved_owner_alerts(
        rows.into_iter()
            .map(|r| (organization, r.id, r.action, r.details)),
    )
    .into_iter()
    .map(|(_, id)| id)
    .collect())
}

async fn check_organization(
    tx: &mut Tx<'_>,
    organization: Uuid,
    user: Uuid,
) -> Result<bool, OwnerAssignError> {
    let row = sqlx::query!(
        "/*cp:operator_owner_org_state*/ SELECT lifecycle_state FROM public.organization WHERE id=$1",
        organization
    )
    .fetch_optional(&mut **tx)
    .await
    .map_err(OwnerAssignError::db)?
    .ok_or(OwnerAssignError::OrganizationNotFound)?;
    if row.lifecycle_state == "active" {
        return Ok(false);
    }
    // A transfer lost in PITR can leave a scheduled organization with
    // nobody able to cancel. Preserve the membership freeze for outsiders.
    if row.lifecycle_state == "deleting.scheduled"
        && !owner_alerts(tx, organization).await?.is_empty()
            && sqlx::query!("/*cp:operator_recovery_member*/ SELECT user_id FROM public.membership WHERE organization_id=$1 AND user_id=$2 FOR UPDATE", organization, user)
                .fetch_optional(&mut **tx).await.map_err(OwnerAssignError::db)?.is_some() {
        return Ok(true);
    }
    Err(OwnerAssignError::OrganizationNotActive)
}

/// Owner rows of the organization, locked until COMMIT, in user id order.
async fn owners(tx: &mut Tx<'_>, organization: Uuid) -> Result<Vec<Uuid>, OwnerAssignError> {
    Ok(sqlx::query!("/*cp:operator_owner_lock*/ SELECT user_id FROM public.membership WHERE organization_id=$1 AND role='owner' ORDER BY user_id FOR UPDATE",organization).fetch_all(&mut **tx).await.map_err(OwnerAssignError::db)?.into_iter().map(|r| r.user_id).collect())
}

async fn check_user(tx: &mut Tx<'_>, user: Uuid) -> Result<(), OwnerAssignError> {
    let row = sqlx::query!(
        "/*cp:operator_owner_user_state*/ SELECT state FROM public.user WHERE id=$1",
        user
    )
    .fetch_optional(&mut **tx)
    .await
    .map_err(OwnerAssignError::db)?
    .ok_or(OwnerAssignError::UserNotFound)?;
    let held = !sqlx::query!("/*cp:operator_owner_hold*/ SELECT user_id FROM public.registry_hold WHERE kind='user' AND user_id=$1 AND confirmed_at IS NULL AND voided_at IS NULL",user).fetch_all(&mut **tx).await.map_err(OwnerAssignError::db)?.is_empty();
    if row.state != "active" {
        return Err(OwnerAssignError::UserNotActive);
    }
    if held {
        return Err(OwnerAssignError::UserHeld);
    }
    Ok(())
}

/// Called after the upsert and user row lock: a promotion adds no membership,
/// while concurrent joins must take this same lock before checking the cap.
async fn check_memberships(tx: &mut Tx<'_>, user: Uuid) -> Result<(), OwnerAssignError> {
    let limit = (MEMBERSHIPS_PER_USER + 1) as i64;
    let memberships=sqlx::query!("/*cp:operator_owner_memberships*/ SELECT organization_id FROM public.membership WHERE user_id=$1 LIMIT $2",user,limit).fetch_all(&mut **tx).await.map_err(OwnerAssignError::db)?;
    if memberships.len() > MEMBERSHIPS_PER_USER {
        return Err(OwnerAssignError::MembershipLimit);
    }
    Ok(())
}

/// The new owner's rights changed. The state is read again under the row
/// lock: an account deletion that committed meanwhile refuses the assignment.
async fn bump(tx: &mut Tx<'_>, user: Uuid) -> Result<(), OwnerAssignError> {
    let row=sqlx::query!("/*cp:operator_owner_version*/ UPDATE public.user SET authz_version=authz_version+1 WHERE id=$1 RETURNING state",user).fetch_optional(&mut **tx).await.map_err(OwnerAssignError::db)?.ok_or(OwnerAssignError::UserNotFound)?;
    if row.state != "active" {
        return Err(OwnerAssignError::UserNotActive);
    }
    Ok(())
}

/// `operator.owner_assigned` in the organization's audit (no details, as the
/// contract fixes) and `owner.assign` in the operator journal: identifiers only.
async fn record(tx: &mut Tx<'_>, organization: Uuid, user: Uuid) -> Result<(), OwnerAssignError> {
    sqlx::query!("/*cp:operator_owner_audit*/ INSERT INTO public.audit_event (organization_id,actor_kind,action,target_type,target_id) VALUES ($1,'operator','operator.owner_assigned','user',$2)",organization,user).execute(&mut **tx).await.map_err(OwnerAssignError::db)?;
    let mut details = serde_json::json!({ "user_id": user.to_string() });
    let alerts = owner_alerts(tx, organization).await?;
    if !alerts.is_empty() {
        details["resolved_alerts"] = serde_json::json!(alerts);
    }
    sqlx::query!("/*cp:operator_owner_journal*/ INSERT INTO public.operator_event (actor_kind,target_type,target_id,action,details) VALUES ('operator','organization',$1,'owner.assign',$2)",organization,details).execute(&mut **tx).await.map_err(OwnerAssignError::db)?;
    Ok(())
}

/// One letter per member, the new owner included, by `user_id` without an
/// address (data-model `cp_operator_cli`). Returns how many were queued.
async fn notify_members(tx: &mut Tx<'_>, organization: Uuid) -> Result<u64, OwnerAssignError> {
    let members: Vec<Uuid>=sqlx::query!("/*cp:operator_owner_members*/ SELECT user_id FROM public.membership WHERE organization_id=$1 ORDER BY user_id",organization).fetch_all(&mut **tx).await.map_err(OwnerAssignError::db)?.into_iter().map(|r| r.user_id).collect();
    for member in &members {
        sqlx::query!("/*cp:operator_owner_letter*/ INSERT INTO public.notification_outbox (kind,user_id,organization_id,recipient_limit_hmac) VALUES ('organization.owner_assigned',$1,$2,$3)",member,organization,NO_ADDRESS_MAC.as_slice()).execute(&mut **tx).await.map_err(OwnerAssignError::db)?;
    }
    Ok(members.len() as u64)
}

struct Dimensions<'a> {
    organization: Uuid,
    environment: Uuid,
    env_kind: &'a str,
    source_class: &'a str,
    bill_class: &'a str,
    tariff_rules_version: i32,
}

struct Entry<'a> {
    kind: &'a str,
    reason: &'a str,
    hour: Option<DateTime<Utc>>,
    window_start: DateTime<Utc>,
    units: i64,
}

fn valid_reason(reason: &str) -> bool {
    !reason.trim().is_empty() && reason.chars().count() <= REASON_MAX_CHARS
}

fn is_hour(at: DateTime<Utc>) -> bool {
    at.minute() == 0 && at.second() == 0 && at.nanosecond() == 0
}

/// The ledger's window of an hour: its UTC month.
fn month_start(at: DateTime<Utc>) -> DateTime<Utc> {
    at.with_day(1)
        .and_then(|day| day.with_hour(0))
        .and_then(|hour| hour.with_minute(0))
        .and_then(|minute| minute.with_second(0))
        .and_then(|second| second.with_nanosecond(0))
        .unwrap_or(at)
}

/// The organization's trial start, if any; refuses an unknown organization.
async fn usage_organization(
    tx: &mut Tx<'_>,
    organization: Uuid,
) -> Result<Option<DateTime<Utc>>, UsageAdjustError> {
    let row=sqlx::query!("/*cp:operator_usage_organization*/ SELECT trial_started_at FROM public.organization WHERE id=$1",organization).fetch_optional(&mut **tx).await.map_err(UsageAdjustError::db)?.ok_or(UsageAdjustError::OrganizationNotFound)?;
    Ok(row.trial_started_at)
}

/// The oldest production environment of the organization: a credit's row
/// needs one, and any of them names the same window.
async fn production_environment(
    tx: &mut Tx<'_>,
    organization: Uuid,
) -> Result<Uuid, UsageAdjustError> {
    let projects: Vec<Uuid> = sqlx::query!(
        "/*cp:operator_usage_projects*/ SELECT id FROM public.project WHERE organization_id=$1",
        organization
    )
    .fetch_all(&mut **tx)
    .await
    .map_err(UsageAdjustError::db)?
    .into_iter()
    .map(|r| r.id)
    .collect();
    let row=sqlx::query!("/*cp:operator_usage_production*/ SELECT id FROM public.environment WHERE project_id=ANY($1) AND kind='production' ORDER BY created_at,id LIMIT 1",&projects).fetch_optional(&mut **tx).await.map_err(UsageAdjustError::db)?.ok_or(UsageAdjustError::ProductionEnvironmentNotFound)?;
    Ok(row.id)
}

/// The plan version in effect at `at`, by `effective_from` as the ledger
/// prices events (ADR-0008 п. 13).
async fn tariff_version(
    tx: &mut Tx<'_>,
    organization: Uuid,
    at: DateTime<Utc>,
) -> Result<i32, UsageAdjustError> {
    let row=sqlx::query!("/*cp:operator_usage_tariff*/ SELECT version FROM public.plan_version WHERE organization_id=$1 AND effective_from<=$2 ORDER BY effective_from DESC,version DESC LIMIT 1",organization,at).fetch_optional(&mut **tx).await.map_err(UsageAdjustError::db)?.ok_or(UsageAdjustError::TariffVersionNotFound)?;
    Ok(row.version)
}

/// The function checks the environment, refuses `restore_gap` and writes
/// `usage.credit` or `usage.correction` to `operator_event` itself.
async fn insert_adjustment(
    tx: &mut Tx<'_>,
    dimensions: &Dimensions<'_>,
    entry: &Entry<'_>,
) -> Result<Uuid, UsageAdjustError> {
    let reference = serde_json::json!({ "command": format!("usage {}", entry.kind) });
    let row=sqlx::query!("/*cp:operator_usage_insert*/ SELECT public.usage_adjustment_insert($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13) AS adjustment_id",entry.kind,entry.reason,dimensions.organization,dimensions.environment,dimensions.env_kind,dimensions.source_class,dimensions.bill_class,dimensions.tariff_rules_version,entry.hour,entry.window_start,entry.units,OPERATOR_ACTOR,reference).fetch_one(&mut **tx).await.map_err(UsageAdjustError::from_function)?;
    row.adjustment_id
        .ok_or(UsageAdjustError::Storage(AuthError::StoredDataInvalid))
}

/// Why `lifecycle cancel` or `deletion run --now` refused or failed. A
/// refusal leaves nothing written.
#[derive(Debug, thiserror::Error)]
pub enum LifecycleOperatorError {
    /// No reason or request reference, or a nil identifier.
    #[error("invalid_input")]
    InvalidInput,
    #[error("not_found")]
    NotFound,
    /// Not a project or organization job, deleted, or nothing requested.
    #[error("invalid_lifecycle_state")]
    InvalidState,
    /// The cancel window is over, or the job is fenced.
    #[error("deletion_not_cancellable")]
    NotCancellable,
    /// A cancel is pending: its copy write failed (ADR-0007 п. 11).
    #[error("fence_not_due")]
    FenceNotDue,
    /// An unconfirmed registry hold covers the entity.
    #[error("fence_held")]
    FenceHeld,
    /// The copy write failed or timed out: the cancel was rolled back.
    #[error("lifecycle_copy_unavailable")]
    CopyUnavailable,
    #[error(transparent)]
    Storage(#[from] AuthError),
}

impl LifecycleOperatorError {
    fn db(error: Error) -> Self {
        Self::Storage(AuthError::db(error))
    }

    /// The functions' own refusals (S6) keep their meaning.
    fn from_function(error: Error) -> Self {
        let refusal = error.as_database_error().map(|e| {
            (
                e.code().unwrap_or_default().into_owned(),
                e.message().to_owned(),
            )
        });
        match refusal
            .as_ref()
            .map(|(code, message)| (code.as_str(), message.as_str()))
        {
            Some(("22023", _)) => Self::InvalidInput,
            Some(("P0002", _)) => Self::NotFound,
            Some(("MLK02", _)) => Self::NotCancellable,
            Some(("MLK01", "fence_not_due")) => Self::FenceNotDue,
            Some(("MLK01", "fence_held")) => Self::FenceHeld,
            Some(("MLK01", _)) => Self::InvalidState,
            _ => Self::db(error),
        }
    }
}

/// What `lifecycle cancel` did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CancelOutcome {
    Cancelled {
        lifecycle_seq: i64,
    },
    /// An earlier cancel: nothing written, no second copy object.
    AlreadyCancelled {
        lifecycle_seq: i64,
    },
}

/// The entity `deletion run --now --skip-grace` fences.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BreakGlassTarget {
    Project(Uuid),
    Organization(Uuid),
}

impl PgOperator {
    /// `metrilark lifecycle cancel`: the same protocol as the API's cancel
    /// (1-05). `lifecycle_cancel_operator` locks the job and numbers the
    /// event; the `cancelled` object goes to the copy before COMMIT, and a
    /// failed or timed-out PUT rolls the cancel back.
    pub async fn cancel_deletion(
        &self,
        job: Uuid,
        reason: &str,
        copy: &dyn LifecycleCopy,
    ) -> Result<CancelOutcome, LifecycleOperatorError> {
        if job.is_nil() || !valid_reason(reason) {
            return Err(LifecycleOperatorError::InvalidInput);
        }
        let mut tx = self
            .pool
            .begin()
            .await
            .map_err(LifecycleOperatorError::db)?;
        let target=sqlx::query!("/*cp:operator_cancel_job*/ SELECT kind,organization_id,project_id FROM public.deletion_job WHERE id=$1",job).fetch_optional(&mut *tx).await.map_err(LifecycleOperatorError::db)?.ok_or(LifecycleOperatorError::NotFound)?;
        let lifecycle_seq=sqlx::query!("/*cp:operator_lifecycle_cancel*/ SELECT public.lifecycle_cancel_operator($1,$2) AS lifecycle_seq",job,reason).fetch_one(&mut *tx).await.map_err(LifecycleOperatorError::from_function)?.lifecycle_seq.ok_or(LifecycleOperatorError::Storage(AuthError::StoredDataInvalid))?;
        // The function journals a fresh cancel at the transaction's now(); a
        // repeat returns the earlier lifecycle_seq and journals nothing.
        let fresh=sqlx::query!("/*cp:operator_cancel_fresh*/ SELECT id FROM public.operator_event WHERE target_id=$1 AND action='lifecycle.cancel' AND at=now()",job).fetch_optional(&mut *tx).await.map_err(LifecycleOperatorError::db)?.is_some();
        if !fresh {
            tx.commit().await.map_err(LifecycleOperatorError::db)?;
            return Ok(CancelOutcome::AlreadyCancelled { lifecycle_seq });
        }
        let at = sqlx::query!("/*cp:operator_clock*/ SELECT now() AS server_now")
            .fetch_one(&mut *tx)
            .await
            .map_err(LifecycleOperatorError::db)?
            .server_now
            .ok_or(LifecycleOperatorError::Storage(
                AuthError::StoredDataInvalid,
            ))?;
        let event = CopyEvent {
            lifecycle_seq,
            deletion_job_id: Some(job),
            target_id: target.project_id.unwrap_or(target.organization_id),
            target_kind: target.kind,
            event: "cancelled".to_owned(),
            at,
        };
        let key = event.key();
        match tokio::time::timeout(PUT_BUDGET, copy.put(&key, event.body())).await {
            Ok(Ok(())) => {
                // After a successful PUT an uncertain COMMIT is replayed by the
                // runner from the copy (lifecycle_cancel_from_copy).
                tx.commit().await.map_err(LifecycleOperatorError::db)?;
                Ok(CancelOutcome::Cancelled { lifecycle_seq })
            }
            Ok(Err(_)) | Err(_) => {
                tx.rollback().await.map_err(LifecycleOperatorError::db)?;
                Err(LifecycleOperatorError::CopyUnavailable)
            }
        }
    }

    /// `metrilark deletion run --now --skip-grace`: on the owner's written
    /// request the requested deletion skips its window and is fenced now
    /// (ADR-0007 п. 3). A repeat returns the same `registry_seq`.
    pub async fn break_glass_fence(
        &self,
        target: BreakGlassTarget,
        request_ref: &str,
    ) -> Result<i64, LifecycleOperatorError> {
        let id = match target {
            BreakGlassTarget::Project(id) | BreakGlassTarget::Organization(id) => id,
        };
        if id.is_nil() || !valid_reason(request_ref) {
            return Err(LifecycleOperatorError::InvalidInput);
        }
        let mut tx = self
            .pool
            .begin()
            .await
            .map_err(LifecycleOperatorError::db)?;
        let registry_seq = match target {
            BreakGlassTarget::Project(_) => sqlx::query!("/*cp:operator_break_glass_project*/ SELECT public.lifecycle_fence_break_glass('project',$1,$2) AS registry_seq",id,request_ref).fetch_one(&mut *tx).await.map_err(LifecycleOperatorError::from_function)?.registry_seq,
            BreakGlassTarget::Organization(_) => sqlx::query!("/*cp:operator_break_glass_organization*/ SELECT public.lifecycle_fence_break_glass('organization',$1,$2) AS registry_seq",id,request_ref).fetch_one(&mut *tx).await.map_err(LifecycleOperatorError::from_function)?.registry_seq,
        }
        .ok_or(LifecycleOperatorError::Storage(AuthError::StoredDataInvalid))?;
        tx.commit().await.map_err(LifecycleOperatorError::db)?;
        Ok(registry_seq)
    }
}
