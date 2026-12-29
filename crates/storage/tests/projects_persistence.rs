//! Ticket 1-06 A against the disposable PostgreSQL LOGIN roles used by CI.
#![cfg(feature = "test-hooks")]

use chrono::{DateTime, Duration, Utc};
use metrilark_control::authz::{Denial, Role, Rule, rule_for};
use metrilark_control::plan::{PlanInterface, Standing, StubPlan, SubscriptionCall};
use metrilark_core::config::PostgresSettings;
use metrilark_identity::{RawToken, SessionDigest};
use metrilark_storage::auth::PgAuth;
use metrilark_storage::projects::{
    PgProjects, ProjectError, ProjectInput, ProjectPatch, SettingsPatch,
};
use sqlx::PgPool;
use uuid::Uuid;

type IdentifierHistoryRow = (String, Option<DateTime<Utc>>, Option<DateTime<Utc>>);
type IdentifierGraceRow = (String, Option<DateTime<Utc>>, Option<DateTime<Utc>>, bool);

#[tokio::test]
#[ignore = "requires owned PG18 LOGIN fixture"]
async fn projects_settings_saved_deleted_manual_keys_do_not_block_other_fields() {
    let w = World::new().await;
    let owner = w.person().await;
    let org = w.org(&owner).await;
    sqlx::query("UPDATE public.auth_session SET reauth_at=now() WHERE user_id=$1")
        .bind(owner.id)
        .execute(&w.db)
        .await
        .expect("fresh property deletion authorization");
    for allowlist in [false, true] {
        let project = w.create(&owner, org).await;
        let list_patch = |keys| {
            if allowlist {
                SettingsPatch {
                    property_allowlist: Some(keys),
                    ..SettingsPatch::default()
                }
            } else {
                SettingsPatch {
                    property_denylist: Some(keys),
                    ..SettingsPatch::default()
                }
            }
        };
        let saved = w
            .projects
            .update_project_settings(
                &owner.digest,
                rule("updateProjectSettings"),
                org,
                project,
                Some(1),
                &list_patch(vec!["private".into()]),
            )
            .await
            .expect("save manual list");
        w.projects
            .request_property_deletion(
                &owner.digest,
                rule("requestPropertyDeletion"),
                org,
                project,
                &["private".into()],
            )
            .await
            .expect("delete saved property");
        let changed = w
            .projects
            .update_project_settings(
                &owner.digest,
                rule("updateProjectSettings"),
                org,
                project,
                Some(saved.config_version),
                &SettingsPatch {
                    domains: Some(vec!["changed.example.test".into()]),
                    ..SettingsPatch::default()
                },
            )
            .await
            .expect("saved deleted keys cannot block a domains-only patch");
        assert_eq!(changed.domains, ["changed.example.test"]);
        let manual = if allowlist {
            &changed.property_allowlist
        } else {
            &changed.property_denylist
        };
        assert_eq!(
            manual,
            &["private"],
            "property deletion preserves the manual list"
        );
        assert!(matches!(
            w.projects
                .update_project_settings(
                    &owner.digest,
                    rule("updateProjectSettings"),
                    org,
                    project,
                    Some(changed.config_version),
                    &list_patch(vec!["private".into()])
                )
                .await,
            Err(ProjectError::InvalidState)
        ));
        let cleared = w
            .projects
            .update_project_settings(
                &owner.digest,
                rule("updateProjectSettings"),
                org,
                project,
                Some(changed.config_version),
                &list_patch(vec![]),
            )
            .await
            .expect("explicit removal is accepted");
        // Each source independently prevents explicitly reintroducing a key.
        sqlx::query("UPDATE public.project_settings SET deleted_property_keys=ARRAY['gone'] WHERE project_id=$1")
            .bind(project).execute(&w.db).await.expect("tombstone-only fixture");
        for key in ["private", "gone"] {
            assert!(
                matches!(
                    w.projects
                        .update_project_settings(
                            &owner.digest,
                            rule("updateProjectSettings"),
                            org,
                            project,
                            Some(cleared.config_version),
                            &list_patch(vec![key.into()])
                        )
                        .await,
                    Err(ProjectError::InvalidState)
                ),
                "{key} must stay deleted"
            );
        }
    }
}

fn settings() -> PostgresSettings {
    PostgresSettings {
        host: "127.0.0.1".into(),
        port: std::env::var("METRILARK_AUTH_TEST_PG_PORT")
            .expect("dedicated PG port")
            .parse()
            .expect("port"),
        user: "cp_api".into(),
        database: std::env::var("METRILARK_AUTH_TEST_PG_DATABASE").unwrap_or("metrilark".into()),
        max_connections: 8,
        acquire_timeout_ms: 5000,
        password: Some("fixture-only-unused-trust-password".into()),
        password_file: None,
    }
}

struct Person {
    id: Uuid,
    digest: SessionDigest,
}
struct World {
    db: PgPool,
    projects: PgProjects,
}

impl World {
    async fn new() -> Self {
        let config = settings();
        let db = PgPool::connect(&format!(
            "postgres://postgres@127.0.0.1:{}/{}",
            config.port, config.database
        ))
        .await
        .expect("fixture owner");
        let projects = PgAuth::new(&config).expect("auth").projects();
        Self { db, projects }
    }

    async fn person(&self) -> Person {
        let token = RawToken::generate().expect("random fixture");
        let email = format!(
            "projects106-{}@example.test",
            token.digest().as_bytes()[..8]
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<String>()
        );
        let id = sqlx::query_scalar("INSERT INTO public.user(email,email_canonical,name) VALUES ($1,$1,'Project owner') RETURNING id")
            .bind(email).fetch_one(&self.db).await.expect("fixture person");
        let digest = token.session_digest();
        sqlx::query("INSERT INTO public.auth_session(id_hash,user_id,idle_expires_at,absolute_expires_at,reauth_at,amr,device_label) VALUES ($1,$2,now()+interval '1 day',now()+interval '2 days',to_timestamp(0),ARRAY['password'],'Fixture')")
            .bind(digest.as_bytes().as_slice()).bind(id).execute(&self.db).await.expect("fixture session");
        Person { id, digest }
    }

    async fn org(&self, owner: &Person) -> Uuid {
        let mut tx = self.db.begin().await.expect("fixture transaction");
        let id = sqlx::query_scalar("INSERT INTO public.organization(name,created_by,trial_eligible) VALUES ('Project org',$1,true) RETURNING id")
            .bind(owner.id).fetch_one(&mut *tx).await.expect("fixture organization");
        sqlx::query(
            "INSERT INTO public.membership(organization_id,user_id,role) VALUES ($1,$2,'owner')",
        )
        .bind(id)
        .bind(owner.id)
        .execute(&mut *tx)
        .await
        .expect("fixture owner membership");
        tx.commit().await.expect("organization has owner");
        id
    }

    async fn create(&self, person: &Person, org: Uuid) -> Uuid {
        self.projects
            .create_project(
                &person.digest,
                rule("createProject"),
                org,
                &input(),
                &StubPlan,
            )
            .await
            .expect("create project")
            .id
    }

    async fn seed(&self, org: Uuid, count: i32, state: &str, age: &str) {
        sqlx::query("INSERT INTO public.project(organization_id,name,timezone,lifecycle_state,created_at) SELECT $1,'Seed','Etc/UTC',$2,now()-$3::interval FROM generate_series(1,$4)")
            .bind(org).bind(state).bind(age).bind(count).execute(&self.db).await.expect("seed count fixtures");
    }

    async fn trial(&self, org: Uuid) -> Option<DateTime<Utc>> {
        sqlx::query_scalar("SELECT trial_started_at FROM public.organization WHERE id=$1")
            .bind(org)
            .fetch_one(&self.db)
            .await
            .expect("trial mark")
    }
}

fn rule(name: &str) -> &'static Rule {
    rule_for(name).expect("matrix row")
}
fn input() -> ProjectInput {
    ProjectInput {
        name: "Fixture project".into(),
        timezone: "UTC".into(),
        domains: vec![],
    }
}

#[derive(Debug)]
struct InternalPlan;
impl PlanInterface for InternalPlan {
    fn is_internal(&self) -> bool {
        true
    }
    fn standing_for_new_organization(&self, used: bool) -> Standing {
        StubPlan.standing_for_new_organization(used)
    }
    fn standing(&self, eligible: bool) -> Standing {
        StubPlan.standing(eligible)
    }
    fn invitations_per_day(&self, standing: Standing) -> u32 {
        StubPlan.invitations_per_day(standing)
    }
    fn on_deletion_requested(&self, standing: Standing) -> SubscriptionCall {
        StubPlan.on_deletion_requested(standing)
    }
    fn on_deletion_cancelled(&self, cancelled: bool) -> SubscriptionCall {
        StubPlan.on_deletion_cancelled(cancelled)
    }
}

#[tokio::test]
#[ignore = "requires dedicated task PG LOGIN roles"]
async fn projects_creation_and_trial() {
    let w = World::new().await;
    let owner = w.person().await;
    let org = w.org(&owner).await;
    assert_eq!(w.trial(org).await, None);
    let project = w.create(&owner, org).await;
    let view = w
        .projects
        .get_project(&owner.digest, rule("getProject"), org, project)
        .await
        .expect("view");
    assert_eq!(view.timezone, "Etc/UTC");
    let dates: (chrono::NaiveDate, chrono::NaiveDate) = sqlx::query_as("SELECT first_analytic_date,(created_at AT TIME ZONE timezone)::date FROM public.project WHERE id=$1")
        .bind(project).fetch_one(&w.db).await.expect("immutable first date");
    assert_eq!(dates.0, dates.1);
    let trial = w.trial(org).await.expect("first project starts trial");
    assert_eq!(trial.timestamp() % 3600, 0);
    let envs = w
        .projects
        .list_environments(&owner.digest, rule("listEnvironments"), org, project)
        .await
        .expect("two environments");
    assert_eq!(envs.len(), 2);
    for env in &envs {
        assert_eq!(env.hostname_filter_enabled, env.name == "production");
        assert_eq!(
            metrilark_control::public_id::normalize(&env.public_id).as_deref(),
            Some(env.public_id.as_str())
        );
        assert!(env.public_id.starts_with(if env.name == "production" {
            "mlk_prod_pk_"
        } else {
            "mlk_stg_pk_"
        }));
    }
    let settings = w
        .projects
        .get_project_settings(&owner.digest, rule("getProjectSettings"), org, project)
        .await
        .expect("initial settings");
    assert_eq!(settings.config_version, 1);
    assert!(settings.domains.is_empty());
    w.create(&owner, org).await;
    assert_eq!(w.trial(org).await, Some(trial));
    let old_org = w.org(&owner).await;
    sqlx::query("UPDATE public.organization SET created_at=now()-interval '31 days' WHERE id=$1")
        .bind(old_org)
        .execute(&w.db)
        .await
        .expect("expired trial opportunity");
    w.create(&owner, old_org).await;
    assert_eq!(w.trial(old_org).await, None);
    let ineligible = w.org(&owner).await;
    sqlx::query("UPDATE public.organization SET trial_eligible=false WHERE id=$1")
        .bind(ineligible)
        .execute(&w.db)
        .await
        .expect("repeat trial fixture");
    w.create(&owner, ineligible).await;
    assert_eq!(w.trial(ineligible).await, None);
    let internal = w.org(&owner).await;
    w.projects
        .create_project(
            &owner.digest,
            rule("createProject"),
            internal,
            &input(),
            &InternalPlan,
        )
        .await
        .expect("internal project");
    assert_eq!(w.trial(internal).await, None);
    w.db.close().await;
}

/// A trial-eligible organization that paid before its first project: the
/// paid version 1 stays the only one, the project is created, no trial starts
/// (stage 5 backlog, 2026-12-21; the trigger used to collide on version 1).
#[tokio::test]
#[ignore = "requires dedicated task PG LOGIN roles"]
async fn projects_first_project_after_payment_starts_no_trial() {
    let w = World::new().await;
    let owner = w.person().await;
    let org = w.org(&owner).await;
    sqlx::query("INSERT INTO public.plan_version(organization_id,version,effective_from,limits_effective_at,plan_id,included_events,stop_point_pct,trusted_stop_pct,tolerance,staging_limit) SELECT $1,1,date_trunc('hour',now()),now(),id,included_events,stop_point_pct,trusted_stop_pct,tolerance,staging_limit FROM public.plan WHERE id='paid_1m'")
        .bind(org).execute(&w.db).await.expect("first paid version");
    w.create(&owner, org).await;
    assert_eq!(w.trial(org).await, None);
    let versions: Vec<(i32, String)> = sqlx::query_as(
        "SELECT version,plan_id FROM public.plan_version WHERE organization_id=$1 ORDER BY version",
    )
    .bind(org)
    .fetch_all(&w.db)
    .await
    .expect("plan versions");
    assert_eq!(versions, vec![(1, "paid_1m".to_owned())]);
    w.create(&owner, org).await;
    assert_eq!(w.trial(org).await, None);
    w.db.close().await;
}

#[tokio::test]
#[ignore = "requires dedicated task PG LOGIN roles"]
async fn projects_creation_limits_and_races() {
    let w = World::new().await;
    let owner = w.person().await;
    let org = w.org(&owner).await;
    // The oldest projects do not use the rolling creation budget.
    w.seed(org, 99, "active", "32 days").await;
    let first_input = input();
    let second_input = input();
    let (a, b) = tokio::join!(
        w.projects.create_project(
            &owner.digest,
            rule("createProject"),
            org,
            &first_input,
            &StubPlan
        ),
        w.projects.create_project(
            &owner.digest,
            rule("createProject"),
            org,
            &second_input,
            &StubPlan
        )
    );
    assert_eq!(usize::from(a.is_ok()) + usize::from(b.is_ok()), 1);
    assert!(
        matches!(a, Err(ProjectError::LimitExceeded))
            || matches!(b, Err(ProjectError::LimitExceeded))
    );
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM public.project WHERE organization_id=$1 AND lifecycle_state<>'deleted'")
        .bind(org).fetch_one(&w.db).await.expect("live count");
    assert_eq!(count, 100);
    // Deleted tombstones still consume the 31-day creation budget.
    let rolling_org = w.org(&owner).await;
    w.seed(rolling_org, 99, "deleted", "1 hour").await;
    let (a, b) = tokio::join!(
        w.projects.create_project(
            &owner.digest,
            rule("createProject"),
            rolling_org,
            &first_input,
            &StubPlan
        ),
        w.projects.create_project(
            &owner.digest,
            rule("createProject"),
            rolling_org,
            &second_input,
            &StubPlan
        )
    );
    assert_eq!(usize::from(a.is_ok()) + usize::from(b.is_ok()), 1);
    let limited = a.err().or(b.err()).expect("one rate limit");
    match limited {
        ProjectError::RateLimited { retry_after, scope } => {
            assert!((1..=86400).contains(&retry_after));
            assert_eq!(scope, "organization");
        }
        error => panic!("expected rolling limit, got {error:?}"),
    }
    assert_eq!(
        w.trial(rolling_org).await,
        None,
        "tombstones mean this is not the first project"
    );
    w.db.close().await;
}

#[tokio::test]
#[ignore = "requires dedicated task PG LOGIN roles"]
async fn projects_timezone_rotation_and_settings() {
    let w = World::new().await;
    let owner = w.person().await;
    let org = w.org(&owner).await;
    let project = w.create(&owner, org).await;
    let patch = ProjectPatch {
        name: Some("Renamed".into()),
        timezone: Some("Europe/Kiev".into()),
        primary_goal_id: Some(None),
    };
    let changed = w
        .projects
        .update_project(&owner.digest, rule("updateProject"), org, project, &patch)
        .await
        .expect("rename and schedule");
    assert_eq!(changed.name, "Renamed");
    assert_eq!(changed.timezone, "Etc/UTC");
    let pending = changed.timezone_change.expect("pending timezone");
    assert_eq!(pending.timezone, "Europe/Kyiv");
    let expected: DateTime<Utc> = sqlx::query_scalar("SELECT (date_trunc('day',now() AT TIME ZONE 'Etc/UTC')+interval '1 day') AT TIME ZONE 'Etc/UTC'")
        .fetch_one(&w.db).await.expect("old timezone midnight");
    assert_eq!(pending.effective_at, expected);
    let first: chrono::NaiveDate =
        sqlx::query_scalar("SELECT first_analytic_date FROM public.project WHERE id=$1")
            .bind(project)
            .fetch_one(&w.db)
            .await
            .expect("first date");
    let before = w
        .projects
        .get_environment(
            &owner.digest,
            rule("getEnvironment"),
            org,
            project,
            "production",
        )
        .await
        .expect("production");
    let rotated = w
        .projects
        .rotate_public_id(
            &owner.digest,
            rule("rotatePublicId"),
            org,
            project,
            "production",
        )
        .await
        .expect("rotate without step-up");
    assert_ne!(rotated.public_id, before.public_id);
    let previous = rotated.previous_public_id.expect("previous id visible");
    assert_eq!(previous.public_id, before.public_id);
    let rows: Vec<IdentifierHistoryRow> = sqlx::query_as("SELECT value,rotated_at,valid_until FROM public.public_identifier WHERE environment_id=(SELECT id FROM public.environment WHERE project_id=$1 AND kind='production') ORDER BY created_at,id")
        .bind(project).fetch_all(&w.db).await.expect("retained identifiers");
    assert_eq!(rows.len(), 2);
    let old = rows
        .iter()
        .find(|r| r.0 == before.public_id)
        .expect("old row retained");
    assert_eq!(
        old.2.expect("expiry") - old.1.expect("rotation"),
        Duration::hours(24)
    );
    assert_eq!(previous.valid_until, old.2.expect("expiry"));
    let settings = w
        .projects
        .get_project_settings(&owner.digest, rule("getProjectSettings"), org, project)
        .await
        .expect("settings");
    let patch = SettingsPatch {
        domains: Some(vec![]),
        property_policy: Some("allowlist".into()),
        property_allowlist: Some(vec!["plan".into()]),
        ..SettingsPatch::default()
    };
    assert!(matches!(
        w.projects
            .update_project_settings(
                &owner.digest,
                rule("updateProjectSettings"),
                org,
                project,
                None,
                &patch
            )
            .await,
        Err(ProjectError::PreconditionRequired)
    ));
    let updated = w
        .projects
        .update_project_settings(
            &owner.digest,
            rule("updateProjectSettings"),
            org,
            project,
            Some(settings.config_version),
            &patch,
        )
        .await
        .expect("CAS settings");
    assert_eq!(updated.config_version, 2);
    assert!(updated.domains.is_empty());
    assert_eq!(updated.property_allowlist, ["plan"]);
    assert_eq!(updated.updated_by.expect("author").id, owner.id);
    assert!(matches!(
        w.projects
            .update_project_settings(
                &owner.digest,
                rule("updateProjectSettings"),
                org,
                project,
                Some(1),
                &patch
            )
            .await,
        Err(ProjectError::VersionConflict)
    ));
    let denied = SettingsPatch {
        property_denylist: Some(vec!["private".into()]),
        ..SettingsPatch::default()
    };
    let allowed = SettingsPatch {
        property_allowlist: Some(vec!["tier".into()]),
        ..SettingsPatch::default()
    };
    let (a, b) = tokio::join!(
        w.projects.update_project_settings(
            &owner.digest,
            rule("updateProjectSettings"),
            org,
            project,
            Some(2),
            &denied
        ),
        w.projects.update_project_settings(
            &owner.digest,
            rule("updateProjectSettings"),
            org,
            project,
            Some(2),
            &allowed
        )
    );
    assert_eq!(
        usize::from(a.is_ok()) + usize::from(b.is_ok()),
        1,
        "one editor wins"
    );
    assert!(
        matches!(a, Err(ProjectError::VersionConflict))
            || matches!(b, Err(ProjectError::VersionConflict))
    );
    sqlx::query("UPDATE public.project_settings SET deleted_property_keys=ARRAY['gone'] WHERE project_id=$1")
        .bind(project).execute(&w.db).await.expect("deleted key fixture");
    let forbidden = SettingsPatch {
        property_allowlist: Some(vec!["gone".into()]),
        ..SettingsPatch::default()
    };
    assert!(matches!(
        w.projects
            .update_project_settings(
                &owner.digest,
                rule("updateProjectSettings"),
                org,
                project,
                Some(3),
                &forbidden
            )
            .await,
        Err(ProjectError::InvalidState)
    ));
    let after = w
        .projects
        .get_project_settings(&owner.digest, rule("getProjectSettings"), org, project)
        .await
        .expect("rejected edit rolled back");
    assert_eq!(after.config_version, 3);
    let retained: chrono::NaiveDate =
        sqlx::query_scalar("SELECT first_analytic_date FROM public.project WHERE id=$1")
            .bind(project)
            .fetch_one(&w.db)
            .await
            .expect("retained first date");
    assert_eq!(first, retained);
    w.db.close().await;
}

#[tokio::test]
#[ignore = "requires dedicated task PG LOGIN roles"]
async fn projects_access_state_and_environment_grant() {
    let w = World::new().await;
    let owner = w.person().await;
    let outsider = w.person().await;
    let viewer = w.person().await;
    let org = w.org(&owner).await;
    let foreign_org = w.org(&outsider).await;
    let project = w.create(&owner, org).await;
    let foreign_project = w.create(&outsider, foreign_org).await;
    sqlx::query(
        "INSERT INTO public.membership(organization_id,user_id,role) VALUES ($1,$2,'viewer')",
    )
    .bind(org)
    .bind(viewer.id)
    .execute(&w.db)
    .await
    .expect("viewer");
    assert!(matches!(
        w.projects
            .get_project(&outsider.digest, rule("getProject"), org, project)
            .await,
        Err(ProjectError::Denied(Denial::NotMember))
    ));
    assert!(matches!(
        w.projects
            .get_project(&owner.digest, rule("getProject"), org, foreign_project)
            .await,
        Err(ProjectError::NotFound)
    ));
    let patch = ProjectPatch {
        name: Some("Not allowed".into()),
        ..ProjectPatch::default()
    };
    assert!(matches!(
        w.projects
            .update_project(
                &viewer.digest,
                rule("updateProject"),
                org,
                foreign_project,
                &patch
            )
            .await,
        Err(ProjectError::Denied(Denial::InsufficientRole(Role::Admin)))
    ));
    let changed = w
        .projects
        .update_environment(
            &owner.digest,
            rule("updateEnvironment"),
            org,
            project,
            "production",
            false,
        )
        .await
        .expect("column grant permits filter update");
    assert!(!changed.hostname_filter_enabled);
    let unchanged = w
        .projects
        .update_environment(
            &owner.digest,
            rule("updateEnvironment"),
            org,
            project,
            "production",
            false,
        )
        .await
        .expect("idempotent filter update");
    assert!(!unchanged.hostname_filter_enabled);
    let events: Vec<serde_json::Value> = sqlx::query_scalar("SELECT details FROM public.audit_event WHERE organization_id=$1 AND action='environment.hostname_filter_changed'")
        .bind(org).fetch_all(&w.db).await.expect("hostname filter audit");
    assert_eq!(
        events,
        [serde_json::json!({})],
        "only a real change is audited"
    );
    let api = PgPool::connect(&format!(
        "postgres://cp_api@127.0.0.1:{}/{}",
        settings().port,
        settings().database
    ))
    .await
    .expect("API ACL fixture");
    for sql in [
        "UPDATE public.environment SET kind=kind WHERE project_id=$1",
        "UPDATE public.environment SET project_id=project_id WHERE project_id=$1",
    ] {
        let error = sqlx::query(sql)
            .bind(project)
            .execute(&api)
            .await
            .expect_err("immutable environment columns denied");
        assert_eq!(
            error
                .as_database_error()
                .and_then(|error| error.code())
                .as_deref(),
            Some("42501")
        );
    }
    api.close().await;
    // Registry holds act as deleting; lists still show the hold to members.
    sqlx::query("INSERT INTO public.registry_hold(kind,organization_id,project_id,registry_seq,up_to_generation) VALUES ('project',$1,$2,$3,1)")
        .bind(org).bind(project).bind(i64::from(Utc::now().timestamp_subsec_nanos())+1).execute(&w.db).await.expect("project hold");
    assert!(matches!(
        w.projects
            .get_project(&owner.digest, rule("getProject"), org, project)
            .await,
        Err(ProjectError::ProjectDeleting)
    ));
    let listed = w
        .projects
        .list_projects(&owner.digest, rule("listProjects"), org)
        .await
        .expect("hold summary");
    assert!(
        listed
            .iter()
            .find(|p| p.id == project)
            .expect("held project listed")
            .held_at
            .is_some()
    );
    // Organization state is checked before role and project existence.
    sqlx::query("UPDATE public.organization SET lifecycle_state='deleting.scheduled' WHERE id=$1")
        .bind(org)
        .execute(&w.db)
        .await
        .expect("deleting organization fixture");
    assert!(matches!(
        w.projects
            .update_project(
                &viewer.digest,
                rule("updateProject"),
                org,
                foreign_project,
                &patch
            )
            .await,
        Err(ProjectError::Denied(Denial::OrganizationDeleting))
    ));
    assert!(matches!(
        w.projects
            .get_project(&outsider.digest, rule("getProject"), org, project)
            .await,
        Err(ProjectError::Denied(Denial::NotMember))
    ));
    sqlx::query(
        "UPDATE public.auth_session SET revoked_at=now(),revoke_reason='user' WHERE id_hash=$1",
    )
    .bind(owner.digest.as_bytes().as_slice())
    .execute(&w.db)
    .await
    .expect("revoke session");
    assert!(matches!(
        w.projects
            .get_project(&owner.digest, rule("getProject"), org, project)
            .await,
        Err(ProjectError::Unauthorized)
    ));
    w.db.close().await;
}

#[tokio::test]
#[ignore = "requires dedicated task PG LOGIN roles"]
async fn projects_domain_normalization() {
    let w = World::new().await;
    let owner = w.person().await;
    let org = w.org(&owner).await;
    let project_input = ProjectInput {
        domains: vec!["WWW.Example.COM.".into(), "bücher.de".into()],
        ..input()
    };
    let project = w
        .projects
        .create_project(
            &owner.digest,
            rule("createProject"),
            org,
            &project_input,
            &StubPlan,
        )
        .await
        .expect("domains normalized at creation")
        .id;
    let settings = w
        .projects
        .get_project_settings(&owner.digest, rule("getProjectSettings"), org, project)
        .await
        .expect("initial domains");
    assert_eq!(settings.domains, ["example.com", "xn--bcher-kva.de"]);
    let patch = SettingsPatch {
        domains: Some(vec!["Shop.Example.ORG.".into()]),
        ..SettingsPatch::default()
    };
    let changed = w
        .projects
        .update_project_settings(
            &owner.digest,
            rule("updateProjectSettings"),
            org,
            project,
            Some(1),
            &patch,
        )
        .await
        .expect("normalize replacement domains");
    assert_eq!(changed.domains, ["shop.example.org"]);
    assert_eq!(changed.config_version, 2);
    w.db.close().await;
}

#[tokio::test]
#[ignore = "requires dedicated task PG LOGIN roles"]
async fn projects_repeated_and_parallel_rotations() {
    let w = World::new().await;
    let owner = w.person().await;
    let org = w.org(&owner).await;
    let project = w.create(&owner, org).await;
    let original = w
        .projects
        .get_environment(
            &owner.digest,
            rule("getEnvironment"),
            org,
            project,
            "production",
        )
        .await
        .expect("original ID");
    let first = w
        .projects
        .rotate_public_id(
            &owner.digest,
            rule("rotatePublicId"),
            org,
            project,
            "production",
        )
        .await
        .expect("first rotation");
    let second = w
        .projects
        .rotate_public_id(
            &owner.digest,
            rule("rotatePublicId"),
            org,
            project,
            "production",
        )
        .await
        .expect("second rotation without cooldown");
    assert_ne!(original.public_id, first.public_id);
    assert_ne!(first.public_id, second.public_id);
    let previous = second
        .previous_public_id
        .expect("only first rotated ID has grace");
    assert_eq!(previous.public_id, first.public_id);
    let rows: Vec<IdentifierGraceRow> = sqlx::query_as("SELECT value,rotated_at,valid_until,valid_until>now() FROM public.public_identifier WHERE environment_id=(SELECT id FROM public.environment WHERE project_id=$1 AND kind='production') AND rotated_at IS NOT NULL")
        .bind(project).fetch_all(&w.db).await.expect("retained old IDs");
    assert_eq!(rows.len(), 2);
    let original_row = rows
        .iter()
        .find(|row| row.0 == original.public_id)
        .expect("original tombstone");
    assert!(!original_row.3, "the second rotation ends the first grace");
    let previous_row = rows
        .iter()
        .find(|row| row.0 == first.public_id)
        .expect("new previous");
    assert_eq!(
        previous_row.2.unwrap() - previous_row.1.unwrap(),
        Duration::hours(24)
    );
    assert_eq!(previous.valid_until, previous_row.2.unwrap());
    let (a, b) = tokio::join!(
        w.projects.rotate_public_id(
            &owner.digest,
            rule("rotatePublicId"),
            org,
            project,
            "production"
        ),
        w.projects.rotate_public_id(
            &owner.digest,
            rule("rotatePublicId"),
            org,
            project,
            "production"
        ),
    );
    let a = a.expect("parallel first");
    let b = b.expect("parallel second");
    assert_ne!(a.public_id, b.public_id);
    let ids: Vec<(String, bool, bool)> = sqlx::query_as("SELECT value,rotated_at IS NULL,COALESCE(valid_until>now(),false) FROM public.public_identifier WHERE environment_id=(SELECT id FROM public.environment WHERE project_id=$1 AND kind='production')")
        .bind(project).fetch_all(&w.db).await.expect("all IDs retained");
    assert_eq!(ids.len(), 5, "rotations append; IDs are never reused");
    assert_eq!(ids.iter().filter(|row| row.1).count(), 1);
    assert_eq!(ids.iter().filter(|row| row.2).count(), 1);
    for (value, _, _) in ids {
        assert_eq!(
            metrilark_control::public_id::normalize(&value).as_deref(),
            Some(value.as_str())
        );
    }
    sqlx::query("UPDATE public.public_identifier SET valid_until=now()-interval '1 second' WHERE environment_id=(SELECT id FROM public.environment WHERE project_id=$1 AND kind='production') AND rotated_at IS NOT NULL")
        .bind(project).execute(&w.db).await.expect("elapsed grace fixture");
    let current = w
        .projects
        .get_environment(
            &owner.digest,
            rule("getEnvironment"),
            org,
            project,
            "production",
        )
        .await
        .expect("expired previous hidden");
    assert!(current.previous_public_id.is_none());
    let audits: Vec<(String, serde_json::Value)> = sqlx::query_as("SELECT target_type,details FROM public.audit_event WHERE organization_id=$1 AND action='public_id.rotated'")
        .bind(org).fetch_all(&w.db).await.expect("rotation audit");
    assert_eq!(audits.len(), 4);
    assert!(
        audits
            .iter()
            .all(|(target, details)| target == "environment" && *details == serde_json::json!({}))
    );
    w.db.close().await;
}

async fn assert_subresources_hidden(
    w: &World,
    owner: &Person,
    org: Uuid,
    project: Uuid,
    not_member: bool,
) {
    let results = [
        w.projects
            .get_project(&owner.digest, rule("getProject"), org, project)
            .await
            .map(|_| ()),
        w.projects
            .list_environments(&owner.digest, rule("listEnvironments"), org, project)
            .await
            .map(|_| ()),
        w.projects
            .get_environment(
                &owner.digest,
                rule("getEnvironment"),
                org,
                project,
                "production",
            )
            .await
            .map(|_| ()),
        w.projects
            .get_project_settings(&owner.digest, rule("getProjectSettings"), org, project)
            .await
            .map(|_| ()),
        w.projects
            .update_project(
                &owner.digest,
                rule("updateProject"),
                org,
                project,
                &ProjectPatch {
                    name: Some("Forbidden mutation".into()),
                    ..ProjectPatch::default()
                },
            )
            .await
            .map(|_| ()),
        w.projects
            .update_environment(
                &owner.digest,
                rule("updateEnvironment"),
                org,
                project,
                "production",
                false,
            )
            .await
            .map(|_| ()),
        w.projects
            .rotate_public_id(
                &owner.digest,
                rule("rotatePublicId"),
                org,
                project,
                "production",
            )
            .await
            .map(|_| ()),
        w.projects
            .update_project_settings(
                &owner.digest,
                rule("updateProjectSettings"),
                org,
                project,
                Some(1),
                &SettingsPatch {
                    domains: Some(vec![]),
                    ..SettingsPatch::default()
                },
            )
            .await
            .map(|_| ()),
    ];
    for (index, result) in results.into_iter().enumerate() {
        let error = result.expect_err("foreign/deleted project must remain hidden");
        if not_member {
            assert!(
                matches!(error, ProjectError::Denied(Denial::NotMember)),
                "subresource {index}: {error:?}"
            );
        } else {
            assert!(
                matches!(error, ProjectError::NotFound),
                "subresource {index}: {error:?}"
            );
        }
    }
}

#[tokio::test]
#[ignore = "requires dedicated task PG LOGIN roles"]
async fn projects_all_subresources_reject_idor_and_deleted_objects() {
    let w = World::new().await;
    let owner = w.person().await;
    let foreign_owner = w.person().await;
    let org = w.org(&owner).await;
    let foreign_org = w.org(&foreign_owner).await;
    let project = w.create(&owner, org).await;
    let foreign_project = w.create(&foreign_owner, foreign_org).await;
    assert_subresources_hidden(&w, &owner, org, foreign_project, false).await;
    assert_subresources_hidden(&w, &owner, foreign_org, foreign_project, true).await;
    let audit_count: i64 =
        sqlx::query_scalar("SELECT count(*) FROM public.audit_event WHERE organization_id=$1")
            .bind(foreign_org)
            .fetch_one(&w.db)
            .await
            .expect("foreign audit count");
    assert_eq!(audit_count, 1, "denied writes add no audit");
    sqlx::query("UPDATE public.project SET lifecycle_state='deleted' WHERE id=$1")
        .bind(project)
        .execute(&w.db)
        .await
        .expect("deleted fixture");
    assert_subresources_hidden(&w, &owner, org, project, false).await;
    assert!(
        w.projects
            .list_projects(&owner.digest, rule("listProjects"), org)
            .await
            .expect("list hides tombstone")
            .is_empty()
    );
    w.db.close().await;
}

#[tokio::test]
#[ignore = "requires dedicated task PG LOGIN roles"]
async fn projects_exact_rolling_retry_and_deleting_limit() {
    let w = World::new().await;
    let owner = w.person().await;
    let deleting_org = w.org(&owner).await;
    w.seed(deleting_org, 100, "deleting.scheduled", "32 days")
        .await;
    assert!(matches!(
        w.projects
            .create_project(
                &owner.digest,
                rule("createProject"),
                deleting_org,
                &input(),
                &StubPlan
            )
            .await,
        Err(ProjectError::LimitExceeded)
    ));
    let org = w.org(&owner).await;
    w.seed(org, 99, "deleted", "1 hour").await;
    w.seed(org, 1, "deleted", "31 days - 10 minutes").await;
    let frees: DateTime<Utc> = sqlx::query_scalar(
        "SELECT min(created_at)+interval '31 days' FROM public.project WHERE organization_id=$1",
    )
    .bind(org)
    .fetch_one(&w.db)
    .await
    .expect("oldest creation frees the slot");
    let before: DateTime<Utc> = sqlx::query_scalar("SELECT now()")
        .fetch_one(&w.db)
        .await
        .expect("before");
    let result = w
        .projects
        .create_project(
            &owner.digest,
            rule("createProject"),
            org,
            &input(),
            &StubPlan,
        )
        .await;
    let after: DateTime<Utc> = sqlx::query_scalar("SELECT now()")
        .fetch_one(&w.db)
        .await
        .expect("after");
    match result {
        Err(ProjectError::RateLimited { retry_after, scope }) => {
            assert_eq!(scope, "organization");
            let lower = (frees - after).num_seconds().clamp(1, 86400) as u64;
            let upper = (frees - before).num_seconds().clamp(1, 86400) as u64;
            assert!(
                (lower..=upper).contains(&retry_after),
                "retry {retry_after} must equal oldest+31d-server_now ({lower}..={upper})"
            );
            assert!(
                retry_after <= 600,
                "must use the oldest row, rather than the newest or the 24h clamp"
            );
        }
        other => panic!("expected exact rolling limit: {other:?}"),
    }
    w.db.close().await;
}

#[tokio::test]
#[ignore = "requires dedicated task PG LOGIN roles"]
async fn projects_trial_boundary_validation_and_audit_privacy() {
    let w = World::new().await;
    let owner = w.person().await;
    let inside = w.org(&owner).await;
    sqlx::query("UPDATE public.organization SET created_at=now()-interval '30 days'+interval '1 second' WHERE id=$1")
        .bind(inside).execute(&w.db).await.expect("within trial eligibility boundary");
    let project = w.create(&owner, inside).await;
    assert!(w.trial(inside).await.is_some());
    let outside = w.org(&owner).await;
    sqlx::query("UPDATE public.organization SET created_at=now()-interval '30 days'-interval '1 second' WHERE id=$1")
        .bind(outside).execute(&w.db).await.expect("past trial eligibility boundary");
    w.create(&owner, outside).await;
    assert!(w.trial(outside).await.is_none());
    let bad_timezone = "private-invalid-zone";
    let invalid = ProjectPatch {
        timezone: Some(bad_timezone.into()),
        ..ProjectPatch::default()
    };
    let error = w
        .projects
        .update_project(
            &owner.digest,
            rule("updateProject"),
            inside,
            project,
            &invalid,
        )
        .await
        .expect_err("invalid timezone");
    assert!(
        matches!(&error, ProjectError::Validation { path, code } if path == "/timezone" && *code == "timezone_unsupported")
    );
    assert!(!format!("{error:?}").contains(bad_timezone));
    let invalid = SettingsPatch {
        path_templates: Some(vec!["https://private.example/secret".into()]),
        ..SettingsPatch::default()
    };
    let error = w
        .projects
        .update_project_settings(
            &owner.digest,
            rule("updateProjectSettings"),
            inside,
            project,
            Some(1),
            &invalid,
        )
        .await
        .expect_err("invalid template");
    assert!(matches!(&error, ProjectError::Validation { path, .. } if path == "/path_templates/0"));
    assert!(!format!("{error:?}").contains("private.example"));
    let patch = ProjectPatch {
        name: Some("Private renamed value".into()),
        timezone: Some("Europe/Kiev".into()),
        ..ProjectPatch::default()
    };
    w.projects
        .update_project(
            &owner.digest,
            rule("updateProject"),
            inside,
            project,
            &patch,
        )
        .await
        .expect("audited update");
    let events: Vec<(String, String, Uuid, serde_json::Value)> = sqlx::query_as("SELECT action,target_type,target_id,details FROM public.audit_event WHERE organization_id=$1 ORDER BY at,id")
        .bind(inside).fetch_all(&w.db).await.expect("closed audit details");
    assert_eq!(events.len(), 2, "invalid input must not add audit events");
    assert!(
        events
            .iter()
            .any(|(action, target, id, details)| action == "project.created"
                && target == "project"
                && *id == project
                && *details == serde_json::json!({}))
    );
    assert!(
        events
            .iter()
            .any(|(action, target, id, details)| action == "project.updated"
                && target == "project"
                && *id == project
                && *details == serde_json::json!({"fields":["name","timezone"]}))
    );
    assert!(!format!("{events:?}").contains("Private renamed value"));
    w.db.close().await;
}

#[tokio::test]
#[ignore = "requires dedicated task PG LOGIN roles"]
async fn projects_reads_do_not_wait_for_mutation_row_locks() {
    let w = World::new().await;
    let owner = w.person().await;
    let org = w.org(&owner).await;
    let project = w.create(&owner, org).await;
    let mut blocker = w.db.begin().await.expect("lock holder");
    sqlx::query("SELECT user_id FROM public.membership WHERE organization_id=$1 AND role='owner' ORDER BY user_id FOR UPDATE")
        .bind(org).fetch_all(&mut *blocker).await.expect("owner lock");
    sqlx::query("SELECT id FROM public.organization WHERE id=$1 FOR UPDATE")
        .bind(org)
        .fetch_one(&mut *blocker)
        .await
        .expect("organization lock");
    sqlx::query("SELECT id FROM public.project WHERE id=$1 FOR UPDATE")
        .bind(project)
        .fetch_one(&mut *blocker)
        .await
        .expect("project lock");
    tokio::time::timeout(std::time::Duration::from_secs(2), async {
        w.projects
            .list_projects(&owner.digest, rule("listProjects"), org)
            .await
            .expect("list uses no mutation locks");
        w.projects
            .get_project(&owner.digest, rule("getProject"), org, project)
            .await
            .expect("get uses no mutation locks");
        w.projects
            .get_project(&owner.digest, rule("updateProject"), org, project)
            .await
            .expect("API pre-admission remains a read even with write rule");
        w.projects
            .list_environments(&owner.digest, rule("listEnvironments"), org, project)
            .await
            .expect("environments use no mutation locks");
        w.projects
            .get_environment(
                &owner.digest,
                rule("getEnvironment"),
                org,
                project,
                "production",
            )
            .await
            .expect("environment uses no mutation locks");
        w.projects
            .get_project_settings(&owner.digest, rule("getProjectSettings"), org, project)
            .await
            .expect("settings use no mutation locks");
    })
    .await
    .expect("GET operations must finish while mutation rows are locked");
    let patch = ProjectPatch {
        name: Some("Serialized mutation".into()),
        ..ProjectPatch::default()
    };
    let mutation =
        w.projects
            .update_project(&owner.digest, rule("updateProject"), org, project, &patch);
    tokio::pin!(mutation);
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(100), &mut mutation)
            .await
            .is_err(),
        "writes retain serialization locks"
    );
    blocker.rollback().await.expect("release locks");
    tokio::time::timeout(std::time::Duration::from_secs(2), mutation)
        .await
        .expect("writer resumes after release")
        .expect("serialized mutation succeeds");
    w.db.close().await;
}

#[tokio::test]
#[ignore = "requires dedicated task PG LOGIN roles"]
async fn projects_settings_read_uses_one_repeatable_snapshot() {
    let w = World::new().await;
    let owner = w.person().await;
    let org = w.org(&owner).await;
    let project = w.create(&owner, org).await;
    let existing_pids: Vec<i32> =
        sqlx::query_scalar("SELECT pid FROM pg_stat_activity WHERE usename='cp_api'")
            .fetch_all(&w.db)
            .await
            .expect("existing API backends");
    // A fresh pool identifies this reader without hooks in production code.
    let reader = PgAuth::new(&settings())
        .expect("snapshot reader pool")
        .projects();
    let mut writer = w.db.begin().await.expect("coordinated writer");
    sqlx::query("LOCK TABLE public.project IN ACCESS EXCLUSIVE MODE")
        .execute(&mut *writer)
        .await
        .expect("pause reader after authorization snapshot");
    let digest = owner.digest;
    let task = tokio::spawn(async move {
        reader
            .get_project_settings(&digest, rule("getProjectSettings"), org, project)
            .await
    });
    tokio::time::timeout(std::time::Duration::from_secs(3), async {
        loop {
            let waiting: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM pg_stat_activity WHERE usename='cp_api' AND NOT (pid=ANY($1)) AND wait_event_type='Lock' AND query LIKE '/*cp:projects_view_read*/%')")
                .bind(&existing_pids).fetch_one(&w.db).await.expect("reader lock wait");
            if waiting {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    }).await.expect("reader established its snapshot before the settings change");
    sqlx::query("UPDATE public.project_settings SET config_version=2 WHERE project_id=$1")
        .bind(project)
        .execute(&mut *writer)
        .await
        .expect("new config version");
    sqlx::query(
        "INSERT INTO public.project_domain(project_id,hostname) VALUES ($1,'after.example.test')",
    )
    .bind(project)
    .execute(&mut *writer)
    .await
    .expect("new config domains");
    writer
        .commit()
        .await
        .expect("publish version and release reader");
    let snapshot = tokio::time::timeout(std::time::Duration::from_secs(3), task)
        .await
        .expect("reader resumed")
        .expect("reader task")
        .expect("coherent snapshot");
    assert_eq!(
        snapshot.config_version, 1,
        "authorization and settings use the same snapshot"
    );
    assert!(
        snapshot.domains.is_empty(),
        "domains belong to config version 1"
    );
    let fresh = w
        .projects
        .get_project_settings(&owner.digest, rule("getProjectSettings"), org, project)
        .await
        .expect("next request sees committed settings");
    assert_eq!(fresh.config_version, 2);
    assert_eq!(fresh.domains, ["after.example.test"]);
    w.db.close().await;
}

#[tokio::test]
#[ignore = "requires owned PG18 LOGIN fixture"]
async fn settings_audit_records_supplied_fields_and_noops_and_rolls_back_on_failure() {
    let w = World::new().await;
    let owner = w.person().await;
    let org = w.org(&owner).await;
    let project = w.create(&owner, org).await;
    let patch = SettingsPatch {
        domains: Some(vec!["private.example.test".into()]),
        path_templates: Some(vec!["/private/:id".into()]),
        property_policy: Some("allowlist".into()),
        property_denylist: Some(vec!["private_deny".into()]),
        property_allowlist: Some(vec!["private_allow".into()]),
        ..SettingsPatch::default()
    };
    let result = w
        .projects
        .update_project_settings(
            &owner.digest,
            rule("updateProjectSettings"),
            org,
            project,
            Some(1),
            &patch,
        )
        .await
        .unwrap();
    assert_eq!(result.config_version, 2);
    let rows: Vec<(Uuid, Uuid, String, serde_json::Value)> = sqlx::query_as("SELECT organization_id,actor_user_id,target_type,details FROM public.audit_event WHERE target_id=$1 AND action='project.settings_updated' ORDER BY at,id")
        .bind(project).fetch_all(&w.db).await.unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].0, org);
    assert_eq!(rows[0].1, owner.id);
    assert_eq!(rows[0].2, "project");
    assert_eq!(
        rows[0].3,
        serde_json::json!({"fields":["domains","path_templates","property_policy","property_denylist","property_allowlist"],"config_version":2,"property_policy":"allowlist"})
    );
    // Identical inputs still increment the version, and therefore have an audit record.
    w.projects
        .update_project_settings(
            &owner.digest,
            rule("updateProjectSettings"),
            org,
            project,
            Some(2),
            &patch,
        )
        .await
        .unwrap();
    let domains_only = SettingsPatch {
        domains: Some(vec!["private.example.test".into()]),
        ..SettingsPatch::default()
    };
    w.projects
        .update_project_settings(
            &owner.digest,
            rule("updateProjectSettings"),
            org,
            project,
            Some(3),
            &domains_only,
        )
        .await
        .unwrap();
    let details: Vec<serde_json::Value> = sqlx::query_scalar("SELECT details FROM public.audit_event WHERE target_id=$1 AND action='project.settings_updated' ORDER BY at,id")
        .bind(project).fetch_all(&w.db).await.unwrap();
    assert_eq!(details.len(), 3);
    assert_eq!(details[1]["config_version"], 3);
    assert_eq!(
        details[2],
        serde_json::json!({"fields":["domains"],"config_version":4})
    );
    for version in [None, Some(1)] {
        assert!(
            w.projects
                .update_project_settings(
                    &owner.digest,
                    rule("updateProjectSettings"),
                    org,
                    project,
                    version,
                    &patch
                )
                .await
                .is_err()
        );
    }
    assert!(
        w.projects
            .update_project_settings(
                &owner.digest,
                rule("updateProjectSettings"),
                org,
                project,
                Some(4),
                &SettingsPatch::default()
            )
            .await
            .is_err()
    );
    // A fixture constraint fails only this project's next audit insert, leaving other tests independent.
    // Only a locally generated UUID and its hex identifier enter this fixture DDL.
    let constraint = format!("fixture_audit_{}", project.simple());
    sqlx::query(sqlx::AssertSqlSafe(format!("ALTER TABLE public.audit_event ADD CONSTRAINT {constraint} CHECK (action <> 'project.settings_updated' OR target_id <> '{project}'::uuid) NOT VALID")))
        .execute(&w.db).await.unwrap();
    let failed = w
        .projects
        .update_project_settings(
            &owner.digest,
            rule("updateProjectSettings"),
            org,
            project,
            Some(4),
            &SettingsPatch {
                domains: Some(vec!["changed.example.test".into()]),
                ..SettingsPatch::default()
            },
        )
        .await;
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "ALTER TABLE public.audit_event DROP CONSTRAINT {constraint}"
    )))
    .execute(&w.db)
    .await
    .unwrap();
    assert!(matches!(failed, Err(ProjectError::Unavailable)));
    let after = w
        .projects
        .get_project_settings(&owner.digest, rule("getProjectSettings"), org, project)
        .await
        .unwrap();
    assert_eq!(after.config_version, 4);
    assert_eq!(after.domains, ["private.example.test"]);
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM public.audit_event WHERE target_id=$1 AND action='project.settings_updated'").bind(project).fetch_one(&w.db).await.unwrap();
    assert_eq!(count, 3, "failed PATCHes cannot leave audit records");

    // Rollback retains new-action history, restores the old NOT VALID constraint, and re-up validates it.
    let mut tx = w.db.begin().await.unwrap();
    // This migration knows no later action: other suites may have written some, and
    // the transaction is rolled back so that they can still write them.
    sqlx::query("DELETE FROM public.audit_event WHERE action LIKE $1")
        .bind("read_token.%")
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::raw_sql(include_str!(
        "../../../migrations/postgres/202611130011_project_settings_audit.down.sql"
    ))
    .execute(&mut *tx)
    .await
    .unwrap();
    let valid: bool = sqlx::query_scalar("SELECT convalidated FROM pg_constraint WHERE conrelid='public.audit_event'::regclass AND conname='audit_event_action_check'").fetch_one(&mut *tx).await.unwrap();
    assert!(!valid);
    let preserved: i64 = sqlx::query_scalar("SELECT count(*) FROM public.audit_event WHERE target_id=$1 AND action='project.settings_updated'").bind(project).fetch_one(&mut *tx).await.unwrap();
    assert_eq!(preserved, 3);
    sqlx::raw_sql("SAVEPOINT reject_new_action")
        .execute(&mut *tx)
        .await
        .unwrap();
    assert!(sqlx::query("INSERT INTO public.audit_event(organization_id,actor_kind,action,target_type,target_id) VALUES ($1,'system','project.settings_updated','project',$2)").bind(org).bind(project).execute(&mut *tx).await.is_err());
    sqlx::raw_sql("ROLLBACK TO SAVEPOINT reject_new_action")
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::raw_sql(include_str!(
        "../../../migrations/postgres/202611130011_project_settings_audit.up.sql"
    ))
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.rollback().await.unwrap();
}

#[tokio::test]
#[ignore = "requires owned PG18 LOGIN fixture"]
async fn blocked_event_names_patch_bumps_etag_and_shows_in_ingest_project() {
    let w = World::new().await;
    let owner = w.person().await;
    let org = w.org(&owner).await;
    let project = w.create(&owner, org).await;
    let before = w
        .projects
        .get_project_settings(&owner.digest, rule("getProjectSettings"), org, project)
        .await
        .unwrap();
    assert!(before.blocked_event_names.is_empty());
    let changed = w
        .projects
        .update_project_settings(
            &owner.digest,
            rule("updateProjectSettings"),
            org,
            project,
            Some(before.config_version),
            &SettingsPatch {
                blocked_event_names: Some(vec![
                    "Blocked.Event".to_owned(),
                    "legacy_click".to_owned(),
                ]),
                ..SettingsPatch::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(changed.config_version, before.config_version + 1);
    assert_eq!(
        changed.blocked_event_names,
        vec!["Blocked.Event".to_owned(), "legacy_click".to_owned()]
    );
    // Stale ETag → 409 version_conflict (same path as property_denylist).
    let conflict = w
        .projects
        .update_project_settings(
            &owner.digest,
            rule("updateProjectSettings"),
            org,
            project,
            Some(before.config_version),
            &SettingsPatch {
                blocked_event_names: Some(vec![]),
                ..SettingsPatch::default()
            },
        )
        .await;
    assert!(matches!(conflict, Err(ProjectError::VersionConflict)));
    // ingest_project exposes the list for privacy → event_name_blocked.
    let names: Vec<String> = sqlx::query_scalar(
        "SELECT blocked_event_names FROM public.ingest_project WHERE project_id=$1",
    )
    .bind(project)
    .fetch_one(&w.db)
    .await
    .unwrap();
    assert_eq!(names, vec!["Blocked.Event", "legacy_click"]);
}

#[tokio::test]
#[ignore = "requires owned PG18 LOGIN fixture"]
async fn registry_flag_mail_enqueues_one_outbox_row_per_owner_admin() {
    // cp_collector persistence: one call → one letter per owner/admin; kind
    // carries no key/event names. Job-level “once per transition” is covered
    // by reports::http_tests (apply_observed), not by a second SQL call here.
    let w = World::new().await;
    let owner = w.person().await;
    let admin = w.person().await;
    let org = w.org(&owner).await;
    // admin membership
    sqlx::query(
        "INSERT INTO public.membership (organization_id,user_id,role) VALUES ($1,$2,'admin')",
    )
    .bind(org)
    .bind(admin.id)
    .execute(&w.db)
    .await
    .unwrap();
    let project = w.create(&owner, org).await;
    let collector = PgPool::connect(&format!(
        "postgres://cp_collector@127.0.0.1:{}/{}",
        settings().port,
        settings().database
    ))
    .await
    .expect("cp_collector pool");
    let kind = "registry.property_key_auto_denied";
    sqlx::query("SELECT public.registry_flag_mail($1, $2)")
        .bind(project)
        .bind(kind)
        .execute(&collector)
        .await
        .expect("enqueue");
    let count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM public.notification_outbox WHERE project_id=$1 AND kind=$2",
    )
    .bind(project)
    .bind(kind)
    .fetch_one(&w.db)
    .await
    .unwrap();
    assert_eq!(count, 2, "owner + admin");
    // Bodies must not carry key/event names — only the closed kind.
    let kinds: Vec<String> = sqlx::query_scalar(
        "SELECT kind FROM public.notification_outbox WHERE project_id=$1 ORDER BY user_id",
    )
    .bind(project)
    .fetch_all(&w.db)
    .await
    .unwrap();
    assert!(kinds.iter().all(|k| k == kind));
}
