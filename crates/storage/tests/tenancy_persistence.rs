//! Tenancy against real LOGIN roles in an explicitly supplied disposable database
//! (the same fixture as `auth_persistence`, started by scripts/ci/auth_ci.py).
#![cfg(feature = "test-hooks")]
use metrilark_control::authz::{Denial, Role, Rule, rule_for};
use metrilark_control::plan::StubPlan;
use metrilark_core::config::PostgresSettings;
use metrilark_identity::{EmailForms, RawToken, SecretString, SessionDigest, SessionKeys};
use metrilark_storage::{
    auth::PgAuth,
    tenancy::{MemberView, PgTenancy, TenancyError},
};
use sqlx::PgPool;
use std::sync::Arc;
use uuid::Uuid;
mod tenancy_account_creation_cases;
mod tenancy_cases;
mod tenancy_creation_cases;

fn settings(role: &str) -> PostgresSettings {
    PostgresSettings {
        host: "127.0.0.1".into(),
        port: std::env::var("METRILARK_AUTH_TEST_PG_PORT")
            .expect("dedicated PG port")
            .parse()
            .expect("port"),
        user: role.into(),
        database: std::env::var("METRILARK_AUTH_TEST_PG_DATABASE").unwrap_or("metrilark".into()),
        max_connections: 8,
        acquire_timeout_ms: 5000,
        password: Some("fixture-only-unused-trust-password".into()),
        password_file: None,
    }
}
pub(crate) fn keys() -> Arc<SessionKeys> {
    Arc::new(
        SessionKeys::new(
            1,
            SecretString::from("fixture-master-key-00000000000000000000"),
            None,
            SecretString::from("fixture-suppression-key-000000000000000"),
        )
        .expect("keys"),
    )
}
async fn owner_pool() -> PgPool {
    role_pool("postgres").await
}
/// A raw pool of one LOGIN role, for calls the storage API never makes itself.
async fn role_pool(role: &str) -> PgPool {
    let config = settings(role);
    PgPool::connect(&format!(
        "postgres://{role}@127.0.0.1:{}/{}",
        config.port, config.database
    ))
    .await
    .expect("role fixture pool")
}

/// A signed-in user made directly by the fixture owner: tenancy does not care
/// how the account came to be, only about its session and state.
pub(crate) struct Person {
    pub id: Uuid,
    pub digest: SessionDigest,
    pub email: EmailForms,
}
pub(crate) struct World {
    pub db: PgPool,
    pub tenancy: PgTenancy,
}
impl World {
    pub async fn person(&self, label: &str) -> Person {
        let email = format!("tenancy105-{label}-{}@example.test", random_hex());
        let id: Uuid = sqlx::query_scalar(
            "INSERT INTO public.user (email,email_canonical,name) VALUES ($1,$1,$2) RETURNING id",
        )
        .bind(&email)
        .bind(format!("Person {label}"))
        .fetch_one(&self.db)
        .await
        .expect("user");
        let digest = RawToken::generate().expect("token").session_digest();
        sqlx::query("INSERT INTO public.auth_session (id_hash,user_id,idle_expires_at,absolute_expires_at,reauth_at,amr,device_label) VALUES ($1,$2,now()+interval '1 day',now()+interval '2 days',to_timestamp(0),ARRAY['password'],'Firefox · Linux')")
            .bind(digest.as_bytes().as_slice())
            .bind(id)
            .execute(&self.db)
            .await
            .expect("session");
        let email = EmailForms::parse(&email).expect("fixture address");
        Person { id, digest, email }
    }
    /// A fresh step-up, as `reauthenticate` would leave it.
    pub async fn step_up(&self, person: &Person) {
        sqlx::query("UPDATE public.auth_session SET reauth_at=now() WHERE id_hash=$1")
            .bind(person.digest.as_bytes().as_slice())
            .execute(&self.db)
            .await
            .expect("step-up");
    }
    pub async fn organization(&self, owner: &Person) -> Uuid {
        self.allow_creation(owner).await;
        self.tenancy
            .create_organization(&owner.digest, "Fixture org", &StubPlan)
            .await
            .expect("organization")
            .id
    }
    /// Moves earlier creations out of the daily window so a test can create more.
    pub async fn allow_creation(&self, owner: &Person) {
        sqlx::query("UPDATE public.organization SET created_at=created_at-interval '2 days' WHERE created_by=$1")
            .bind(owner.id)
            .execute(&self.db)
            .await
            .expect("age creations");
    }
    pub async fn join(&self, organization: Uuid, person: &Person, role: Role) {
        sqlx::query(
            "INSERT INTO public.membership (organization_id,user_id,role) VALUES ($1,$2,$3)",
        )
        .bind(organization)
        .bind(person.id)
        .bind(role.as_str())
        .execute(&self.db)
        .await
        .expect("membership");
    }
    pub async fn role_of(&self, organization: Uuid, user: Uuid) -> Option<String> {
        sqlx::query_scalar(
            "SELECT role FROM public.membership WHERE organization_id=$1 AND user_id=$2",
        )
        .bind(organization)
        .bind(user)
        .fetch_optional(&self.db)
        .await
        .expect("role")
    }
    pub async fn authz_version(&self, user: Uuid) -> i64 {
        sqlx::query_scalar("SELECT authz_version FROM public.user WHERE id=$1")
            .bind(user)
            .fetch_one(&self.db)
            .await
            .expect("version")
    }
    pub async fn audit(&self, organization: Uuid) -> Vec<(String, serde_json::Value)> {
        sqlx::query_as(
            "SELECT action,details FROM public.audit_event WHERE organization_id=$1 ORDER BY at,id",
        )
        .bind(organization)
        .fetch_all(&self.db)
        .await
        .expect("audit")
    }
    pub async fn letters(&self, organization: Uuid, user: Uuid) -> Vec<(String, String)> {
        sqlx::query_as("SELECT kind,state FROM public.notification_outbox WHERE organization_id=$1 AND user_id=$2 ORDER BY created_at,id")
            .bind(organization)
            .bind(user)
            .fetch_all(&self.db)
            .await
            .expect("letters")
    }
}

pub(crate) fn random_hex() -> String {
    let token = RawToken::generate().expect("random");
    token.digest().as_bytes()[..8]
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}
/// One caller acting on one organization, to keep scenarios short.
pub(crate) struct Acting<'a> {
    tenancy: &'a PgTenancy,
    caller: &'a Person,
    org: Uuid,
}
impl World {
    pub fn acting<'a>(&'a self, caller: &'a Person, org: Uuid) -> Acting<'a> {
        Acting {
            tenancy: &self.tenancy,
            caller,
            org,
        }
    }
}
impl Acting<'_> {
    pub async fn read(&self, name: &str) -> Result<Role, TenancyError> {
        self.tenancy
            .admit(rule(name), self.org, self.caller.id, false)
            .await
    }
    pub async fn rename(&self, name: &str) -> Result<(), TenancyError> {
        let rule = rule("updateOrganization");
        let digest = &self.caller.digest;
        let result = self
            .tenancy
            .rename_organization(digest, rule, self.org, name);
        result.await.map(|_| ())
    }
    pub async fn set(&self, user: Uuid, role: Role) -> Result<MemberView, TenancyError> {
        let rule = rule("updateMemberRole");
        let digest = &self.caller.digest;
        self.tenancy
            .change_role(digest, rule, self.org, user, role)
            .await
    }
    pub async fn remove(&self, user: Uuid) -> Result<(), TenancyError> {
        let rule = rule("removeMember");
        let digest = &self.caller.digest;
        self.tenancy
            .remove_member(digest, rule, self.org, user)
            .await
    }
    pub async fn transfer(&self, user: Uuid, keep: bool) -> Result<Vec<MemberView>, TenancyError> {
        let rule = rule("transferOwnership");
        let digest = &self.caller.digest;
        let result = self
            .tenancy
            .transfer_ownership(digest, rule, self.org, user, keep);
        result.await
    }
}
/// A refusal as the matrix names it; any other error fails the test.
pub(crate) fn outcome<T>(result: Result<T, TenancyError>) -> Result<(), Denial> {
    match result {
        Ok(_) => Ok(()),
        Err(TenancyError::Denied(denial)) => Err(denial),
        Err(other) => panic!("expected success or a denial, got {other:?}"),
    }
}
/// A registry sequence number no other test uses.
pub(crate) fn hold_seq() -> i64 {
    i64::from(u32::from_str_radix(&random_hex()[..7], 16).expect("hex")) + 1
}
pub(crate) fn rule(name: &str) -> &'static Rule {
    rule_for(name).expect("matrix row")
}

#[tokio::test]
#[ignore = "requires dedicated task PG LOGIN roles (scripts/ci/auth_ci.py)"]
async fn current_user_trial_available_until_first_organization() {
    let auth = PgAuth::new(&settings("cp_api")).expect("auth");
    let world = World {
        db: owner_pool().await,
        tenancy: auth.tenancy(keys()),
    };
    let founder = world.person("trial-available").await;
    for expected in [true, false] {
        let view = auth
            .session(&founder.digest, false)
            .await
            .expect("session")
            .expect("active session");
        assert_eq!(view.user.trial_available, expected, "getMe/getSession view");
        let updated = auth
            .update_name(&founder.digest, Some("Trial founder"))
            .await
            .expect("updateMe view");
        assert_eq!(updated.trial_available, expected, "updateMe view");
        if expected {
            world
                .tenancy
                .create_organization(&founder.digest, "First organization", &StubPlan)
                .await
                .expect("first organization spends trial");
        }
    }
    world.db.close().await;
}

#[tokio::test]
#[ignore = "requires dedicated task PG LOGIN roles (scripts/ci/auth_ci.py)"]
async fn tenancy_real_roles() {
    let world = World {
        db: owner_pool().await,
        tenancy: PgAuth::new(&settings("cp_api"))
            .expect("auth")
            .tenancy(keys()),
    };
    tenancy_cases::creation(&world).await;
    tenancy_cases::creation_limits(&world).await;
    tenancy_cases::role_matrix(&world).await;
    tenancy_cases::idor(&world).await;
    tenancy_cases::role_changes(&world).await;
    tenancy_cases::removal(&world).await;
    tenancy_cases::last_owner(&world).await;
    tenancy_cases::concurrent_owners(&world).await;
    tenancy_cases::concurrent_transfer(&world).await;
    tenancy_cases::transfer_to_owner_is_noop(&world).await;
    tenancy_cases::deleting_freezes(&world).await;
    tenancy_cases::tombstones(&world).await;
    tenancy_cases::audit_pages(&world).await;
    tenancy_cases::invitations::lifecycle(&world).await;
    tenancy_cases::invitations::matrix(&world).await;
    tenancy_cases::invitations::idor(&world).await;
    tenancy_cases::invitation_limits::pending_and_seats(&world).await;
    tenancy_cases::invitation_limits::memberships_per_user(&world).await;
    tenancy_cases::invitation_limits::letter_budgets(&world).await;
    tenancy_cases::invitation_accept::new_and_existing_users(&world).await;
    tenancy_cases::invitation_accept::dead_tokens_look_alike(&world).await;
    tenancy_cases::invitation_accept::held_address(&world).await;
    tenancy_cases::invitation_accept::deleting_organization(&world).await;
    tenancy_cases::invitation_accept::races(&world).await;
    tenancy_cases::invitation_mail::delivery_rotation_and_deferral(&world).await;
    let api = role_pool("cp_api").await;
    tenancy_cases::deletion::request_get_cancel(&world).await;
    tenancy_cases::deletion::copy_failure(&world).await;
    tenancy_cases::deletion::not_cancellable(&world).await;
    tenancy_cases::deletion::matrix(&world).await;
    tenancy_cases::deletion::functions_only_from_api(&world, &api).await;
    tenancy_cases::deletion::garage_cancel(&world).await;
    tenancy_cases::account::delete_account(&world).await;
    tenancy_cases::account::idempotent(&world, &api).await;
    tenancy_cases::account::lock_order(&world).await;
    api.close().await;
    world.db.close().await;
}

/// 4-06 S1 expand schema: `too_large` is a closed-list export failure code.
#[tokio::test]
#[ignore = "requires dedicated task PG LOGIN roles (scripts/ci/auth_ci.py)"]
async fn export_error_code_check_accepts_too_large() {
    let world = World {
        db: owner_pool().await,
        tenancy: PgAuth::new(&settings("cp_api"))
            .expect("auth")
            .tenancy(keys()),
    };
    tenancy_cases::export_deletion_schema::too_large_export(&world).await;
    world.db.close().await;
}

/// 4-06 S1 (D-3): only the "deleted" letters may lack the address budget HMAC.
#[tokio::test]
#[ignore = "requires dedicated task PG LOGIN roles (scripts/ci/auth_ci.py)"]
async fn deleted_letter_rows_may_omit_budget_hmac_only() {
    let world = World {
        db: owner_pool().await,
        tenancy: PgAuth::new(&settings("cp_api"))
            .expect("auth")
            .tenancy(keys()),
    };
    tenancy_cases::export_deletion_schema::deleted_letters_only_omit_hmac(&world).await;
    world.db.close().await;
}

/// Operator and janitor identities of 1-05 part C. Kept apart from the cp_api
/// scenarios: it needs only PostgreSQL, and its janitor sweeps see the whole
/// database, so it runs first (tests run by name, one thread).
#[tokio::test]
#[ignore = "requires dedicated task PG LOGIN roles (scripts/ci/auth_ci.py)"]
async fn tenancy_operator_and_janitor() {
    let world = World {
        db: owner_pool().await,
        tenancy: PgAuth::new(&settings("cp_api"))
            .expect("auth")
            .tenancy(keys()),
    };
    tenancy_cases::owner_assign::assigns(&world).await;
    tenancy_cases::owner_assign::assigns_non_member(&world).await;
    tenancy_cases::owner_assign::refusals(&world).await;
    tenancy_cases::owner_assign::concurrent(&world).await;
    tenancy_cases::owner_assign::only_operator().await;
    tenancy_cases::owner_assign::membership_limit(&world).await;
    tenancy_cases::owner_assign::promotion_at_membership_limit(&world).await;
    tenancy_cases::owner_assign::concurrent_membership_limit(&world).await;
    tenancy_cases::retention::invitation_scrub_window(&world).await;
    tenancy_cases::retention::invitation_addresses(&world).await;
    tenancy_cases::retention::invitation_expiry(&world).await;
    tenancy_cases::retention::journals(&world).await;
    tenancy_cases::quota_retention::quota_tables(&world).await;
    world.db.close().await;
}

/// Nightly billing cleanup (4-04 S13): every table by its own age, nothing
/// under a retention pause.
#[tokio::test]
#[ignore = "requires dedicated task PG LOGIN roles (scripts/ci/auth_ci.py)"]
async fn billing_tables_purged_by_age_and_idle_under_pause() {
    let world = World {
        db: owner_pool().await,
        tenancy: PgAuth::new(&settings("cp_api"))
            .expect("auth")
            .tenancy(keys()),
    };
    tenancy_cases::billing_retention::billing_tables(&world).await;
    world.db.close().await;
}

/// `usage credit` and `usage correction` (4-04 S14): the adjustment, its
/// audit, the moved stop point, refusals and the other identities' denial.
#[tokio::test]
#[ignore = "requires dedicated task PG LOGIN roles (scripts/ci/auth_ci.py)"]
async fn usage_credit_and_correction_write_adjustment_and_audit() {
    let world = World {
        db: owner_pool().await,
        tenancy: PgAuth::new(&settings("cp_api"))
            .expect("auth")
            .tenancy(keys()),
    };
    tenancy_cases::usage_adjust::credit_and_correction(&world).await;
    tenancy_cases::usage_adjust::refusals(&world).await;
    tenancy_cases::usage_adjust::only_operator(&world).await;
    world.db.close().await;
}

/// `restore_gap` is the ledger's own reason: the operator cannot write it.
#[tokio::test]
#[ignore = "requires dedicated task PG LOGIN roles (scripts/ci/auth_ci.py)"]
async fn usage_correction_rejects_restore_gap() {
    let world = World {
        db: owner_pool().await,
        tenancy: PgAuth::new(&settings("cp_api"))
            .expect("auth")
            .tenancy(keys()),
    };
    tenancy_cases::usage_adjust::restore_gap_refused(&world).await;
    world.db.close().await;
}

/// Quota and anomaly letters and the billing view of 2-35. The letter task
/// sees every organization with mirror rows; only these scenarios write them.
#[tokio::test]
#[ignore = "requires dedicated task PG LOGIN roles (scripts/ci/auth_ci.py)"]
async fn tenancy_quota_notices() {
    let world = World {
        db: owner_pool().await,
        tenancy: PgAuth::new(&settings("cp_api"))
            .expect("auth")
            .tenancy(keys()),
    };
    tenancy_cases::quota_notices::paid_thresholds_on_two_instances(&world).await;
    tenancy_cases::quota_notices::trial_stop_is_its_hundred_letter(&world).await;
    tenancy_cases::quota_notices::staging_stop_writes_nothing(&world).await;
    tenancy_cases::quota_notices::anomaly_letter_once(&world).await;
    tenancy_cases::quota_notices::keep_data_reads_billing_state(&world).await;
    tenancy_cases::quota_notices::second_instance_skips_while_locked(&world).await;
    tenancy_cases::quota_notices::locked_and_deleting_organizations(&world).await;
    tenancy_cases::quota_notices::lifted_stop_is_not_repeated(&world).await;
    tenancy_cases::quota_notices::anomaly_waits_for_a_window(&world).await;
    tenancy_cases::quota_notices::upgrade_suggested_once_per_pair(&world).await;
    tenancy_cases::quota_notices::upgrade_not_suggested(&world).await;
    world.db.close().await;
}

/// Regression scenarios needing PostgreSQL only; no shared CI service or Garage.
#[tokio::test]
#[ignore = "requires dedicated task PG LOGIN roles"]
async fn tenancy_state_transitions() {
    let world = World {
        db: owner_pool().await,
        tenancy: PgAuth::new(&settings("cp_api"))
            .expect("auth")
            .tenancy(keys()),
    };
    let api = role_pool("cp_api").await;
    tenancy_cases::lifecycle_races::user_before_sequence(&world, &api).await;
    tenancy_cases::lifecycle_races::transfer_before_delete(&world, &api).await;
    tenancy_cases::lifecycle_races::concurrent_account_delete(&world).await;
    tenancy_cases::lifecycle_races::project_cancel_requires_active_parent(&world, &api).await;
    tenancy_cases::transfer_to_owner_is_noop(&world).await;
    tenancy_cases::invitation_accept::new_and_existing_users(&world).await;
    tenancy_cases::cancel_recovery::aborted_request(&world).await;
    tenancy_cases::cancel_recovery::lock_timeouts(&world, &api).await;
    tenancy_cases::cancel_recovery::commit_failure(&world).await;
    api.close().await;
    world.db.close().await;
}

#[tokio::test]
#[ignore = "requires dedicated task PG LOGIN roles"]
async fn tenancy_cancel_recovery_retries_without_request() {
    let world = World {
        db: owner_pool().await,
        tenancy: PgAuth::new(&settings("cp_api"))
            .expect("auth")
            .tenancy(keys())
            .with_cancel_recovery_delays([std::time::Duration::from_millis(50); 5]),
    };
    tenancy_cases::cancel_recovery::recovery_retries_without_request(&world).await;
    world.db.close().await;
}

#[tokio::test]
#[ignore = "requires dedicated task PG LOGIN roles"]
async fn tenancy_cancel_recovery_deadline() {
    let world = World {
        db: owner_pool().await,
        tenancy: PgAuth::new(&settings("cp_api"))
            .expect("auth")
            .tenancy(keys())
            .with_cancel_recovery_timeout(std::time::Duration::from_millis(100))
            .with_cancel_recovery_delays([std::time::Duration::from_secs(1); 5]),
    };
    tenancy_cases::cancel_recovery::recovery_deadline(&world).await;
    world.db.close().await;
}

#[tokio::test]
#[ignore = "requires dedicated task PG LOGIN roles"]
async fn tenancy_cancel_recovery_worker_cap() {
    let world = World {
        db: owner_pool().await,
        tenancy: PgAuth::new(&settings("cp_api"))
            .expect("auth")
            .tenancy(keys())
            .with_cancel_recovery_delays([std::time::Duration::from_millis(50); 5]),
    };
    tenancy_cases::cancel_recovery::recovery_worker_cap(&world).await;
    world.db.close().await;
}

#[tokio::test]
#[ignore = "requires dedicated task PG LOGIN roles"]
async fn tenancy_retained_owner_promotion_during_delete() {
    let world = World {
        db: owner_pool().await,
        tenancy: PgAuth::new(&settings("cp_api"))
            .expect("auth")
            .tenancy(keys()),
    };
    let api = role_pool("cp_api").await;
    tenancy_cases::lifecycle_races::retained_owner_promotion(&world, &api).await;
    api.close().await;
    world.db.close().await;
}

#[tokio::test]
#[ignore = "requires dedicated task PG LOGIN roles"]
async fn tenancy_viewer_membership_order_during_promotion() {
    let world = World {
        db: owner_pool().await,
        tenancy: PgAuth::new(&settings("cp_api"))
            .expect("auth")
            .tenancy(keys()),
    };
    let api = role_pool("cp_api").await;
    tenancy_cases::lifecycle_races::viewer_membership_order(&world, &api).await;
    api.close().await;
    world.db.close().await;
}

#[tokio::test]
#[ignore = "requires dedicated task PG LOGIN roles"]
async fn tenancy_stale_promoted_owner_snapshot() {
    let world = World {
        db: owner_pool().await,
        tenancy: PgAuth::new(&settings("cp_api"))
            .expect("auth")
            .tenancy(keys()),
    };
    let api = role_pool("cp_api").await;
    tenancy_cases::lifecycle_races::stale_promoted_owner(&world, &api).await;
    api.close().await;
    world.db.close().await;
}

/// A deletion commits precisely while creation waits for the creator row.
#[tokio::test]
#[ignore = "requires dedicated task PG LOGIN roles"]
async fn creation_rechecks_deleted_creator_after_actual_lock_wait() {
    tokio::time::timeout(
        std::time::Duration::from_secs(10),
        deletion_before_creation(),
    )
    .await
    .expect("deletion and creation finish without deadlock");
}

async fn deletion_before_creation() {
    let world = World {
        db: owner_pool().await,
        tenancy: PgAuth::new(&settings("cp_api"))
            .expect("auth")
            .tenancy(keys()),
    };
    let creator = world.person("create-delete-race").await;
    let api = role_pool("cp_api").await;
    let mut deletion = api.begin().await.expect("connection A");
    let blocker: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *deletion)
        .await
        .expect("race fixture operation");
    sqlx::query("SELECT id FROM public.user WHERE id=$1 FOR UPDATE")
        .bind(creator.id)
        .fetch_one(&mut *deletion)
        .await
        .expect("race fixture operation");

    // Poll B through an autocommit observer; A's transaction would cache
    // pg_stat_activity and could miss B entering its lock wait. PostgreSQL
    // must prove B is waiting on A in the actual creator-lock statement.
    let creation = world
        .tenancy
        .create_organization(&creator.digest, "Must not exist", &StubPlan);
    tokio::pin!(creation);
    let waiting = tokio::time::timeout(std::time::Duration::from_secs(10), async {
        loop {
            let blocked: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM pg_catalog.pg_stat_activity a WHERE a.wait_event_type='Lock' AND a.query LIKE '/*cp:tenancy_creator_lock*/%' AND $1=ANY(pg_catalog.pg_blocking_pids(a.pid)) AND EXISTS (SELECT 1 FROM pg_catalog.pg_locks l WHERE l.pid=a.pid AND NOT l.granted))"
            ).bind(blocker).fetch_one(&world.db).await.expect("race fixture operation");
            if blocked {
                break;
            }
            tokio::task::yield_now().await;
        }
    });
    tokio::select! {
        result = &mut creation => panic!("creation finished before blocking: {result:?}"),
        result = waiting => if result.is_err() { tenancy_creation_cases::lock_wait_timeout(&world.db, blocker).await; },
    }
    sqlx::query("SELECT public.account_delete_request($1)")
        .bind(creator.id)
        .execute(&mut *deletion)
        .await
        .expect("delete account on A");
    deletion.commit().await.expect("commit deletion");
    let result = tokio::time::timeout(std::time::Duration::from_secs(10), &mut creation)
        .await
        .expect("creation released");
    tenancy_account_creation_cases::cancel_notifications(&world, creator.id).await;
    assert!(
        matches!(result, Err(TenancyError::Unauthorized)),
        "{result:?}"
    );
    let state: (String, bool) =
        sqlx::query_as("SELECT state,trial_used_at IS NULL FROM public.user WHERE id=$1")
            .bind(creator.id)
            .fetch_one(&world.db)
            .await
            .expect("race fixture operation");
    assert_ne!(state.0, "active");
    assert!(state.1, "failed creation must not spend the trial");
    for sql in [
        "SELECT count(*) FROM public.organization WHERE created_by=$1",
        "SELECT count(*) FROM public.membership WHERE user_id=$1",
    ] {
        let count: i64 = sqlx::query_scalar(sql)
            .bind(creator.id)
            .fetch_one(&world.db)
            .await
            .expect("race fixture operation");
        assert_eq!(count, 0, "{sql}");
    }
    api.close().await;
    world.db.close().await;
}

/// Reverse F-2: creation commits precisely while deleteMe waits for its user.
#[tokio::test]
#[ignore = "requires dedicated task PG LOGIN roles"]
async fn deletion_rechecks_owner_created_during_actual_lock_wait() {
    tokio::time::timeout(
        std::time::Duration::from_secs(10),
        tenancy_account_creation_cases::creation_before_deletion(),
    )
    .await
    .expect("creation and deletion finish without deadlock");
}

#[tokio::test]
#[ignore = "requires dedicated task PG LOGIN roles"]
async fn creation_rejects_idle_expiry_committed_during_actual_lock_wait() {
    tenancy_creation_cases::committed_expiry_during_lock(false).await;
}

#[tokio::test]
#[ignore = "requires dedicated task PG LOGIN roles"]
async fn creation_rejects_absolute_expiry_committed_during_actual_lock_wait() {
    tenancy_creation_cases::committed_expiry_during_lock(true).await;
}
