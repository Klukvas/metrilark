//! 1-06 C on real PostgreSQL LOGIN roles, with an isolated database fixture.
#![cfg(feature = "test-hooks")]
use chrono::{DateTime, Duration, Utc};
use metrilark_control::authz::{Denial, Role, rule_for};
use metrilark_storage::{
    lifecycle_copy::{CopyError, LifecycleCopy, PutFuture},
    projects::{BackendKeyInput, ProjectError},
    tenancy::Requested,
};
use sqlx::PgPool;
use std::sync::Arc;
use uuid::Uuid;
#[path = "project_deletion/support.rs"]
mod support;
use support::{FakeCopy, World};
#[path = "project_deletion/outbox_order.rs"]
mod outbox_order;

#[tokio::test]
#[ignore = "requires owned PG18 LOGIN fixture"]
async fn property_and_former_member_account_deletion_share_export_lock_order() {
    let w = World::new().await;
    let owner = w.person().await;
    let org = w.org(&owner).await;
    for _ in 0..12 {
        let former = w.person().await;
        w.join(org, &former, Role::Viewer).await;
        let project = w.project(&owner, org).await;
        let export: Uuid = sqlx::query_scalar("INSERT INTO public.export(organization_id,project_id,generation,requested_by,state,request,enc_identity,expires_at) VALUES ($1,$2,1,$3,'ready',$4,decode('abab','hex'),now()+interval '1 day') RETURNING id")
            .bind(org).bind(project).bind(former.id)
            .bind(serde_json::json!({"datasets":["overview"],"filters":["prop:private:is:canary"]}))
            .fetch_one(&w.db).await.expect("former member's nonexpired export");
        sqlx::query("DELETE FROM public.membership WHERE organization_id=$1 AND user_id=$2")
            .bind(org)
            .bind(former.id)
            .execute(&w.db)
            .await
            .expect("former member");
        // Queue property deletion first behind the shared advisory lock. The
        // old body reaches it before locking exports; account deletion then
        // owns the export and queues behind it, deterministically making a cycle.
        let mut holder = w.db.begin().await.expect("advisory coordinator");
        sqlx::query("SELECT pg_advisory_xact_lock(1296389196::bigint)")
            .execute(&mut *holder)
            .await
            .expect("pause registry allocation");
        let property_name = format!("projects106_property_{}", Uuid::new_v4());
        let account_name = format!("projects106_account_{}", Uuid::new_v4());
        let api = w.api.clone();
        let name = property_name.clone();
        let actor = owner.id;
        let property = tokio::spawn(async move {
            let mut tx = api.begin().await?;
            sqlx::query("SELECT set_config('application_name',$1,true)")
                .bind(name)
                .execute(&mut *tx)
                .await?;
            sqlx::query(
                "SELECT * FROM public.property_keys_delete_request($1,ARRAY['private'],$2)",
            )
            .bind(project)
            .bind(actor)
            .execute(&mut *tx)
            .await?;
            tx.commit().await
        });
        wait_for_deletion_lock(&w.db, &property_name).await;
        let api = w.api.clone();
        let name = account_name.clone();
        let account = tokio::spawn(async move {
            let mut tx = api.begin().await?;
            sqlx::query("SELECT set_config('application_name',$1,true)")
                .bind(name)
                .execute(&mut *tx)
                .await?;
            sqlx::query("SELECT public.account_delete_request($1)")
                .bind(former.id)
                .execute(&mut *tx)
                .await?;
            tx.commit().await
        });
        wait_for_deletion_lock(&w.db, &account_name).await;
        holder.rollback().await.expect("release allocation queue");
        let (property, account) = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            tokio::join!(property, account)
        })
        .await
        .expect("both deletions complete without a lock cycle");
        property
            .expect("property task")
            .expect("property deletion must not deadlock (40P01)");
        account
            .expect("account task")
            .expect("account deletion must not deadlock (40P01)");
        assert!(
            w.scalar::<bool>(
                "SELECT state='expired' AND enc_identity IS NULL FROM public.export WHERE id=$1",
                export
            )
            .await
        );
        assert_eq!(
            w.scalar::<String>("SELECT state FROM public.user WHERE id=$1", former.id)
                .await,
            "deleted"
        );
    }
}

async fn wait_for_deletion_lock(db: &PgPool, application: &str) {
    tokio::time::timeout(std::time::Duration::from_secs(3), async {
        loop {
            let waiting: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM pg_stat_activity WHERE application_name=$1 AND wait_event_type='Lock')")
                .bind(application).fetch_one(db).await.expect("lock observer");
            if waiting { return; }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    }).await.expect("deletion reached the coordinated lock");
}

#[derive(Debug)]
struct RecoveryBlockedCopy {
    db: PgPool,
    org: Uuid,
    release: Arc<tokio::sync::Notify>,
}
impl LifecycleCopy for RecoveryBlockedCopy {
    fn put<'a>(&'a self, _key: &'a str, _body: Vec<u8>) -> PutFuture<'a> {
        Box::pin(async move {
            let (db, org, release) = (self.db.clone(), self.org, self.release.clone());
            tokio::spawn(async move {
                let mut tx = db.begin().await.expect("blocker tx");
                sqlx::query("SET LOCAL application_name='project_cancel_blocker'")
                    .execute(&mut *tx)
                    .await
                    .expect("blocker name");
                sqlx::query("SELECT id FROM public.organization WHERE id=$1 FOR UPDATE")
                    .bind(org)
                    .execute(&mut *tx)
                    .await
                    .expect("block recovery after cancel rollback");
                release.notified().await;
                tx.rollback().await.expect("release recovery blocker");
            });
            let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(2);
            loop {
                let waiting: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM pg_stat_activity WHERE application_name='project_cancel_blocker' AND wait_event_type='Lock')").fetch_one(&self.db).await.expect("queued blocker");
                if waiting {
                    break;
                }
                assert!(
                    tokio::time::Instant::now() < deadline,
                    "blocker never queued"
                );
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
            Err(CopyError::Service)
        })
    }
}

#[tokio::test]
#[ignore = "requires owned PG18 LOGIN fixture"]
async fn cancel_recovery_survives_first_failed_attempt_in_background() {
    let w = World::new().await;
    let owner = w.person().await;
    let org = w.org(&owner).await;
    let project = w.project(&owner, org).await;
    let (view, _) = w.request(&owner, org, project).await.expect("request");
    let release = Arc::new(tokio::sync::Notify::new());
    let result = w
        .projects
        .cancel_project_deletion(
            &owner.digest,
            rule_for("cancelProjectDeletion").expect("rule"),
            org,
            project,
            Arc::new(RecoveryBlockedCopy {
                db: w.db.clone(),
                org,
                release: release.clone(),
            }),
        )
        .await;
    // The synchronous recovery times out behind our queued row lock. The
    // response has completed, but a bounded detached worker must still retry.
    release.notify_one();
    assert!(matches!(result, Err(ProjectError::CopyUnavailable)));
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let pending: Option<DateTime<Utc>> = w
            .scalar(
                "SELECT cancel_pending_at FROM public.deletion_job WHERE id=$1",
                view.deletion.job,
            )
            .await;
        if pending.is_some() {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "background recovery lost"
        );
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
}

#[tokio::test]
#[ignore = "requires owned PG18 LOGIN fixture"]
async fn concurrent_project_requests_share_organization_deletion_budget() {
    let w = World::new().await;
    let owner = w.person().await;
    let org = w.org(&owner).await;
    let project = w.project(&owner, org).await;
    for _ in 0..4 {
        w.request(&owner, org, project).await.expect("schedule");
        w.cancel(&owner, org, project, &FakeCopy::default())
            .await
            .expect("cancel");
    }
    let other = w.project(&owner, org).await;
    let (a, b) = tokio::join!(
        w.request(&owner, org, project),
        w.request(&owner, org, other)
    );
    assert!(matches!(
        (&a, &b),
        (Ok(_), Err(ProjectError::DeletionRateLimited { .. }))
            | (Err(ProjectError::DeletionRateLimited { .. }), Ok(_))
    ));
    assert_eq!(
        w.scalar::<i64>(
            "SELECT count(*) FROM public.deletion_job WHERE organization_id=$1 AND kind='project'",
            org
        )
        .await,
        5
    );
}

#[tokio::test]
#[ignore = "requires owned PG18 LOGIN fixture"]
async fn project_roles_repeat_suspend_restore_and_copy() {
    let w = World::new().await;
    let owner = w.person().await;
    let admin = w.person().await;
    let viewer = w.person().await;
    let out = w.person().await;
    let org = w.org(&owner).await;
    w.join(org, &admin, Role::Admin).await;
    w.join(org, &viewer, Role::Viewer).await;
    let project = w.project(&owner, org).await;
    let key = w
        .projects
        .create_backend_key(
            &owner.digest,
            rule_for("createBackendKey").expect("rule"),
            org,
            project,
            &BackendKeyInput {
                environment: "production".into(),
                name: "Deletion fixture".into(),
                expires_at: None,
            },
        )
        .await
        .expect("key")
        .key
        .id;
    assert!(matches!(
        w.get(&viewer, org, project).await,
        Err(ProjectError::NotFound)
    ));
    for person in [&viewer, &out] {
        let expected = if person.id == out.id {
            Denial::NotMember
        } else {
            Denial::InsufficientRole(Role::Admin)
        };
        assert!(
            matches!(w.request(person,org,project).await,Err(ProjectError::Denied(d)) if d==expected)
        );
        assert!(
            matches!(w.cancel(person,org,project,&FakeCopy::default()).await,Err(ProjectError::Denied(d)) if d==expected)
        );
    }
    w.stale(&owner).await;
    assert!(matches!(
        w.request(&owner, org, project).await,
        Err(ProjectError::ReauthenticationRequired)
    ));
    let (view, created) = w
        .request(&admin, org, project)
        .await
        .expect("admin schedules");
    assert_eq!(created, Requested::Created);
    assert_eq!(
        view.deletion.requested_by.as_ref().map(|a| a.user_id),
        Some(admin.id)
    );
    assert_eq!(
        view.deletion.purge_after - view.deletion.requested_at,
        Duration::days(7)
    );
    assert_eq!(view.deletion.live_purge_deadline(), None);
    assert_eq!(view.deletion.backups_expire_by(), None);
    assert!(w.scalar::<bool>("SELECT suspended_at IS NOT NULL AND revoked_at IS NULL FROM public.backend_key WHERE id=$1",key).await);
    assert_eq!(w.scalar::<i64>("SELECT count(*) FROM public.public_identifier WHERE environment_id IN (SELECT id FROM public.environment WHERE project_id=$1) AND suspended_at IS NOT NULL AND revoked_at IS NULL",project).await,2);
    for person in [&owner, &admin, &viewer] {
        assert_eq!(
            w.get(person, org, project)
                .await
                .expect("member get")
                .deletion
                .job,
            view.deletion.job
        );
    }
    assert!(matches!(
        w.get(&out, org, project).await,
        Err(ProjectError::Denied(Denial::NotMember))
    ));
    let (again, repeated) = w.request(&admin, org, project).await.expect("repeat");
    assert_eq!(repeated, Requested::Existing);
    assert_eq!(again.deletion.job, view.deletion.job);
    assert!(matches!(
        w.request(&owner, org, project).await,
        Err(ProjectError::ReauthenticationRequired)
    ));
    assert_eq!(w.scalar::<i64>("SELECT count(*) FROM public.audit_event WHERE target_id=$1 AND action='project.deletion_requested'",view.deletion.job).await,1);
    assert_eq!(w.scalar::<i64>("SELECT count(*) FROM public.notification_outbox WHERE project_id=$1 AND kind='project.deletion_scheduled'",project).await,2);
    let copy = FakeCopy::default();
    let cancelled = w
        .cancel(&owner, org, project, &copy)
        .await
        .expect("stale owner cancels");
    assert_eq!(cancelled.deletion.state, "active");
    assert_eq!(cancelled.deletion.cancel_pending_at, None);
    {
        let objects = copy.objects.lock().expect("objects");
        assert_eq!(objects.len(), 1);
        assert!(objects[0].0.starts_with("lifecycle/"));
        assert_eq!(objects[0].1["event"], "cancelled");
        assert_eq!(objects[0].1["target"]["kind"], "project");
    }
    assert!(w.scalar::<bool>("SELECT suspended_at IS NULL AND revoked_at IS NULL FROM public.backend_key WHERE id=$1",key).await);
    assert_eq!(w.scalar::<i64>("SELECT count(*) FROM public.public_identifier WHERE environment_id IN (SELECT id FROM public.environment WHERE project_id=$1) AND suspended_at IS NULL AND revoked_at IS NULL",project).await,2);
    assert!(matches!(
        w.get(&viewer, org, project).await,
        Err(ProjectError::NotFound)
    ));
    assert!(matches!(
        w.cancel(&admin, org, project, &copy).await,
        Err(ProjectError::InvalidLifecycleState)
    ));
}

#[tokio::test]
#[ignore = "requires owned PG18 LOGIN fixture"]
async fn project_cancel_failure_rollback_pending_and_timeout() {
    let w = World::new().await;
    let owner = w.person().await;
    let org = w.org(&owner).await;
    for copy in [
        FakeCopy {
            fail: Some(CopyError::Service),
            ..Default::default()
        },
        FakeCopy {
            delay: Some(std::time::Duration::from_secs(30)),
            ..Default::default()
        },
    ] {
        let project = w.project(&owner, org).await;
        let (view, _) = w.request(&owner, org, project).await.expect("request");
        sqlx::query(
            "UPDATE public.deletion_job SET purge_after=now()+interval '1 hour' WHERE id=$1",
        )
        .bind(view.deletion.job)
        .execute(&w.db)
        .await
        .expect("near fence fixture");
        let start = std::time::Instant::now();
        assert!(matches!(
            w.cancel(&owner, org, project, &copy).await,
            Err(ProjectError::CopyUnavailable)
        ));
        assert!(start.elapsed() < std::time::Duration::from_secs(8));
        let after = w
            .get(&owner, org, project)
            .await
            .expect("get after failure");
        assert_eq!(after.deletion.state, "deleting.scheduled");
        assert!(after.deletion.cancel_pending_at.is_some());
        assert!(w.scalar::<bool>("SELECT purge_after>=cancel_pending_at+interval '72 hours' FROM public.deletion_job WHERE id=$1",view.deletion.job).await);
        assert_eq!(w.scalar::<i64>("SELECT count(*) FROM public.lifecycle_event WHERE deletion_job_id=$1 AND event='cancelled'",view.deletion.job).await,0);
        assert_eq!(w.scalar::<i64>("SELECT count(*) FROM public.notification_outbox WHERE project_id=$1 AND kind='project.deletion_cancelled'",project).await,0);
        assert!(w.scalar::<bool>("SELECT bool_and(suspended_at IS NOT NULL) FROM public.public_identifier WHERE environment_id IN (SELECT id FROM public.environment WHERE project_id=$1)",project).await);
        assert_eq!(
            w.cancel(&owner, org, project, &FakeCopy::default())
                .await
                .expect("retry success")
                .deletion
                .state,
            "active"
        );
    }
}

#[tokio::test]
#[ignore = "requires owned PG18 LOGIN fixture"]
async fn deletion_quotas_include_cancelled_requests_but_not_project_repeats() {
    let w = World::new().await;
    let owner = w.person().await;
    let org = w.org(&owner).await;
    let project = w.project(&owner, org).await;
    for _ in 0..5 {
        w.request(&owner, org, project).await.expect("schedule");
        assert_eq!(
            w.request(&owner, org, project)
                .await
                .expect("free repeat")
                .1,
            Requested::Existing
        );
        w.cancel(&owner, org, project, &FakeCopy::default())
            .await
            .expect("cancel");
    }
    assert!(
        matches!(w.request(&owner,org,project).await,Err(ProjectError::DeletionRateLimited {retry_after}) if (1..=86400).contains(&retry_after))
    );
    for _ in 0..10 {
        w.property(&owner, org, project, &["sensitive".into()])
            .await
            .expect("property request");
    }
    assert!(
        matches!(w.property(&owner,org,project,&["other".into()]).await,Err(ProjectError::DeletionRateLimited {retry_after}) if (1..=86400).contains(&retry_after))
    );
    assert_eq!(w.scalar::<i64>("SELECT count(*) FROM public.deletion_registry WHERE project_id=$1 AND kind='property_key'",project).await,1);
    assert_eq!(
        w.scalar::<i64>(
            "SELECT count(*) FROM public.deletion_job WHERE project_id=$1 AND kind='property_keys'",
            project
        )
        .await,
        10
    );
}

#[tokio::test]
#[ignore = "requires owned PG18 LOGIN fixture"]
async fn all_five_operations_reject_foreign_projects_and_foreign_jobs() {
    let w = World::new().await;
    let owner = w.person().await;
    let org = w.org(&owner).await;
    let other = w.org(&owner).await;
    let project = w.project(&owner, org).await;
    let foreign = w.project(&owner, other).await;
    let job = w
        .property(&owner, org, project, &["private".into()])
        .await
        .expect("property")
        .id;
    assert!(matches!(
        w.request(&owner, org, foreign).await,
        Err(ProjectError::NotFound)
    ));
    assert!(matches!(
        w.get(&owner, org, foreign).await,
        Err(ProjectError::NotFound)
    ));
    assert!(matches!(
        w.cancel(&owner, org, foreign, &FakeCopy::default()).await,
        Err(ProjectError::NotFound)
    ));
    assert!(matches!(
        w.property(&owner, org, foreign, &["private".into()]).await,
        Err(ProjectError::NotFound)
    ));
    assert!(matches!(
        w.get_property(&owner, org, foreign, job).await,
        Err(ProjectError::NotFound)
    ));
    assert!(matches!(
        w.get_property(&owner, other, foreign, job).await,
        Err(ProjectError::NotFound)
    ));
}

#[tokio::test]
#[ignore = "requires owned PG18 LOGIN fixture"]
async fn property_sql_registry_idempotency_exports_and_owner_only_trigger() {
    let w = World::new().await;
    let owner = w.person().await;
    let org = w.org(&owner).await;
    let project = w.project(&owner, org).await;
    let request = serde_json::json!({"environment":"production","from":"2026-11-01","to":"2026-11-02","datasets":["overview"],"filters":["prop:private:is:canary","path:is:/safe"]});
    let export:Uuid=sqlx::query_scalar("INSERT INTO public.export(organization_id,project_id,generation,requested_by,state,request,enc_identity,expires_at) VALUES ($1,$2,1,$3,'ready',$4,decode('abab','hex'),now()+interval '1 day') RETURNING id").bind(org).bind(project).bind(owner.id).bind(&request).fetch_one(&w.db).await.expect("export");
    let untouched:Uuid=sqlx::query_scalar("INSERT INTO public.export(organization_id,project_id,generation,requested_by,state,request,enc_identity,expires_at) VALUES ($1,$2,1,$3,'ready',$4,decode('abab','hex'),now()+interval '1 day') RETURNING id").bind(org).bind(project).bind(owner.id).bind(serde_json::json!({"datasets":["overview"],"filters":["path:is:/safe"]})).fetch_one(&w.db).await.expect("safe export");
    let queued:Uuid=sqlx::query_scalar("INSERT INTO public.export(organization_id,project_id,generation,requested_by,request) VALUES ($1,$2,1,$3,'{\"datasets\":[\"breakdowns\"]}') RETURNING id").bind(org).bind(project).bind(owner.id).fetch_one(&w.db).await.expect("queued breakdown export");
    let first = w
        .property(&owner, org, project, &["private".into()])
        .await
        .expect("absent key request");
    let again = w
        .property(&owner, org, project, &["private".into()])
        .await
        .expect("repeat");
    assert_ne!(first.id, again.id);
    assert_eq!(first.state, "hidden");
    assert_eq!(first.keys, ["private"]);
    assert_eq!(
        first.live_purge_deadline() - first.requested_at,
        Duration::hours(48)
    );
    assert_eq!(first.backups_expire_by(), None);
    assert_eq!(
        w.scalar::<String>(
            "SELECT status FROM public.property_key_registry WHERE project_id=$1 AND key='private'",
            project
        )
        .await,
        "deleted"
    );
    assert_eq!(w.scalar::<i64>("SELECT count(*) FROM public.deletion_registry WHERE project_id=$1 AND key_name='private'",project).await,1);
    assert_eq!(
        w.scalar::<Vec<String>>(
            "SELECT deleted_property_keys FROM public.project_settings WHERE project_id=$1",
            project
        )
        .await,
        ["private"]
    );
    assert!(
        w.scalar::<bool>(
            "SELECT enc_identity IS NULL AND state='expired' FROM public.export WHERE id=$1",
            export
        )
        .await
    );
    // The early expiry is now, not the day the export would have run out
    // (4-06 S19b): the nightly job ages the keyless object from it.
    assert!(
        w.scalar::<bool>(
            "SELECT expires_at<=now() AND expires_at>now()-interval '5 minutes' AND finished_at IS NULL FROM public.export WHERE id=$1",
            export
        )
        .await
    );
    assert_eq!(
        w.scalar::<serde_json::Value>(
            "SELECT request->'filters' FROM public.export WHERE id=$1",
            export
        )
        .await,
        serde_json::json!([null, "path:is:/safe"])
    );
    assert!(
        w.scalar::<bool>(
            "SELECT enc_identity IS NOT NULL AND state='ready' FROM public.export WHERE id=$1",
            untouched
        )
        .await
    );
    assert!(w.scalar::<bool>("SELECT state='failed' AND error_code='property_deleted' AND finished_at IS NOT NULL FROM public.export WHERE id=$1",queued).await);
    sqlx::query("INSERT INTO public.property_key_registry(project_id,key,status,first_seen_on,last_seen_on) VALUES ($1,'allowed','allowed',current_date,current_date)").bind(project).execute(&w.db).await.expect("allowed registry fixture");
    for (key, state) in [("allowed", "deleted"), ("private", "allowed")] {
        let error = sqlx::query(
            "UPDATE public.property_key_registry SET status=$3 WHERE project_id=$1 AND key=$2",
        )
        .bind(project)
        .bind(key)
        .bind(state)
        .execute(&w.api)
        .await
        .expect_err("cp_api direct deleted transition denied");
        assert_eq!(
            error.as_database_error().and_then(|e| e.code()).as_deref(),
            Some("42501")
        );
    }
    for invalid in [
        vec![],
        (0..21).map(|i| format!("key_{i}")).collect(),
        vec!["duplicate".into(), "duplicate".into()],
        vec!["UPPER".into()],
    ] {
        assert!(matches!(
            w.property(&owner, org, project, &invalid).await,
            Err(ProjectError::Validation { .. })
        ));
    }
}

#[tokio::test]
#[ignore = "requires owned PG18 LOGIN fixture"]
async fn property_visibility_parent_fences_deleted_and_actor_holds() {
    let w = World::new().await;
    let owner = w.person().await;
    let admin = w.person().await;
    let viewer = w.person().await;
    let out = w.person().await;
    let org = w.org(&owner).await;
    w.join(org, &admin, Role::Admin).await;
    w.join(org, &viewer, Role::Viewer).await;
    let project = w.project(&owner, org).await;
    assert!(matches!(
        w.property(&viewer, org, project, &["private".into()]).await,
        Err(ProjectError::Denied(Denial::InsufficientRole(Role::Admin)))
    ));
    let job = w
        .property(&admin, org, project, &["private".into()])
        .await
        .expect("admin property");
    for person in [&owner, &admin, &viewer] {
        assert_eq!(
            w.get_property(person, org, project, job.id)
                .await
                .expect("member get")
                .id,
            job.id
        );
    }
    assert!(matches!(
        w.get_property(&out, org, project, job.id).await,
        Err(ProjectError::Denied(Denial::NotMember))
    ));
    sqlx::query("INSERT INTO public.registry_hold(registry_seq,kind,user_id) VALUES (nextval('public.deletion_registry_seq'),'user',$1)").bind(admin.id).execute(&w.db).await.expect("held actor");
    let actor = w
        .get_property(&owner, org, project, job.id)
        .await
        .expect("held actor get")
        .requested_by;
    assert!(actor.deleted);
    assert_eq!(actor.name, None);
    w.request(&owner, org, project)
        .await
        .expect("project deletion");
    sqlx::query("UPDATE public.project SET lifecycle_state='deleting.fenced' WHERE id=$1")
        .bind(project)
        .execute(&w.db)
        .await
        .expect("future runner fence fixture");
    sqlx::query("UPDATE public.deletion_job SET state='cancelled' WHERE id=$1")
        .bind(job.id)
        .execute(&w.db)
        .await
        .expect("future parent fence cancelling property fixture");
    assert!(matches!(
        w.get_property(&owner, org, project, job.id).await,
        Err(ProjectError::ProjectDeleting)
    ));
    sqlx::query("UPDATE public.project SET lifecycle_state='deleted' WHERE id=$1")
        .bind(project)
        .execute(&w.db)
        .await
        .expect("future deleted fixture");
    assert!(matches!(
        w.get_property(&owner, org, project, job.id).await,
        Err(ProjectError::NotFound)
    ));
    sqlx::query("UPDATE public.project SET lifecycle_state='active' WHERE id=$1")
        .bind(project)
        .execute(&w.db)
        .await
        .expect("org visibility fixture");
    sqlx::query("UPDATE public.organization SET lifecycle_state='deleting.fenced' WHERE id=$1")
        .bind(org)
        .execute(&w.db)
        .await
        .expect("org fence fixture");
    assert!(matches!(
        w.get_property(&owner, org, project, job.id).await,
        Err(ProjectError::Denied(Denial::OrganizationDeleting))
    ));
    sqlx::query("UPDATE public.organization SET lifecycle_state='deleted' WHERE id=$1")
        .bind(org)
        .execute(&w.db)
        .await
        .expect("org deleted fixture");
    assert!(matches!(
        w.get_property(&owner, org, project, job.id).await,
        Err(ProjectError::Denied(Denial::NotMember))
    ));
    assert!(matches!(
        w.get_property(&out, org, project, job.id).await,
        Err(ProjectError::Denied(Denial::NotMember))
    ));
}

#[tokio::test]
#[ignore = "requires owned PG18 LOGIN fixture"]
async fn immutable_project_cancel_refuses_deleting_org_and_elapsed_fence() {
    let w = World::new().await;
    let owner = w.person().await;
    let org = w.org(&owner).await;
    let project = w.project(&owner, org).await;
    w.request(&owner, org, project).await.expect("request");
    sqlx::query("SELECT public.lifecycle_schedule('organization',$1,$2)")
        .bind(org)
        .bind(owner.id)
        .execute(&w.api)
        .await
        .expect("org schedule");
    assert!(matches!(
        w.cancel(&owner, org, project, &FakeCopy::default()).await,
        Err(ProjectError::Denied(Denial::OrganizationDeleting))
    ));
    assert!(matches!(
        w.get(&owner, org, project).await,
        Err(ProjectError::Denied(Denial::OrganizationDeleting))
    ));
    assert!(matches!(
        w.request(&owner, org, project).await,
        Err(ProjectError::Denied(Denial::OrganizationDeleting))
    ));
    // The organization gate precedes even an unknown project lookup.
    for target in [project, Uuid::new_v4()] {
        assert!(matches!(
            w.get(&owner, org, target).await,
            Err(ProjectError::Denied(Denial::OrganizationDeleting))
        ));
        assert!(matches!(
            w.request(&owner, org, target).await,
            Err(ProjectError::Denied(Denial::OrganizationDeleting))
        ));
        assert!(matches!(
            w.cancel(&owner, org, target, &FakeCopy::default()).await,
            Err(ProjectError::Denied(Denial::OrganizationDeleting))
        ));
    }
    let org_job: Uuid = sqlx::query_scalar("SELECT id FROM public.deletion_job WHERE organization_id=$1 AND kind='organization' AND state='deleting.scheduled'").bind(org).fetch_one(&w.db).await.expect("organization job");
    sqlx::query("SELECT public.lifecycle_cancel($1,$2)")
        .bind(org_job)
        .bind(owner.id)
        .execute(&w.api)
        .await
        .expect("cancel organization first");
    w.cancel(&owner, org, project, &FakeCopy::default())
        .await
        .expect("project cancellation follows organization cancellation");
    // A fresh project deletion cycle provides the future fenced state.
    let (view, _) = w
        .request(&owner, org, project)
        .await
        .expect("new project cycle");
    sqlx::query("UPDATE public.deletion_job SET purge_after=now()-interval '1 second',fenced_at=now(),purged_at=now() WHERE id=$1").bind(view.deletion.job).execute(&w.db).await.expect("future fence fixture");
    assert!(matches!(
        w.cancel(&owner, org, project, &FakeCopy::default()).await,
        Err(ProjectError::DeletionNotCancellable)
    ));
    let resource = w.get(&owner, org, project).await.expect("dates");
    let fence = resource.deletion.fenced_at.expect("fence");
    assert_eq!(
        resource.deletion.live_purge_deadline(),
        Some(fence + Duration::hours(48))
    );
    assert_eq!(
        resource.deletion.backups_expire_by(),
        resource
            .deletion
            .purged_at
            .map(|at| at + Duration::days(35))
    );
    let _: DateTime<Utc> = resource.deletion.requested_at;
}
