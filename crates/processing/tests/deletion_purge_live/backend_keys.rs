//! The verifier sees a single job-scoped bit even though revoked keys stay.
use super::*;
use metrilark_processing::deletion::verify::cp::entity_rows;
use metrilark_storage::deletion_runner::verify::backend_key_metadata_cleared;

pub(super) async fn invalid(pool: &PgPool, job: Uuid) {
    assert!(backend_key_metadata_cleared(pool, job).await.is_err());
    let error = sqlx::query("SELECT public.backend_key_metadata_cleared($1)")
        .bind(job)
        .execute(pool)
        .await
        .expect_err("no metadata oracle for an invalid job");
    assert_eq!(
        error.as_database_error().unwrap().code().as_deref(),
        Some("22023")
    );
}

async fn check_acl(db: &PgPool, pool: &PgPool, job: Uuid) {
    for role in lifecycle::FOREIGN_ROLES
        .into_iter()
        .chain(["cp_api", "cp_restore"])
    {
        let can: bool = sqlx::query_scalar(
            "SELECT has_function_privilege($1::name,'public.backend_key_metadata_cleared(uuid)','EXECUTE')",
        ).bind(role).fetch_one(db).await.unwrap();
        assert_eq!(can, role == "cp_deletion_runner", "{role}");
    }
    let mut api = lifecycle::session_as(db, "cp_api").await;
    let denied = sqlx::query("SELECT public.backend_key_metadata_cleared($1)")
        .bind(job)
        .execute(&mut *api)
        .await
        .expect_err("API cannot probe another job");
    assert_eq!(
        denied.as_database_error().unwrap().code().as_deref(),
        Some("42501")
    );
    api.rollback().await.unwrap();

    for query in [
        "SELECT name FROM public.backend_key LIMIT 0",
        "SELECT created_by FROM public.backend_key LIMIT 0",
        "SELECT secret_hash FROM public.backend_key LIMIT 0",
    ] {
        let denied = sqlx::raw_sql(sqlx::AssertSqlSafe(query.to_owned()))
            .execute(pool)
            .await
            .expect_err("the runner must not read any key metadata");
        assert_eq!(
            denied.as_database_error().unwrap().code().as_deref(),
            Some("42501")
        );
    }
}

async fn metadata(db: &PgPool, project: Uuid, name: Option<&str>, creator: Option<Uuid>) {
    let written = sqlx::query(
        "UPDATE public.backend_key SET name=$2,created_by=$3 WHERE environment_id IN
         (SELECT id FROM public.environment WHERE project_id=$1)",
    )
    .bind(project)
    .bind(name)
    .bind(creator)
    .execute(db)
    .await
    .unwrap();
    assert_eq!(written.rows_affected(), 1);
}

async fn verify(pool: &PgPool, job: Uuid, projects: &[Uuid], org: Option<Uuid>, clean: bool) {
    assert_eq!(
        backend_key_metadata_cleared(pool, job).await.unwrap(),
        clean
    );
    let result = entity_rows(pool, job, projects, org).await.unwrap();
    let hits = |names: &[&str]| names.iter().filter(|name| **name == "backend_key").count();
    assert_eq!(hits(&result.checked), 1);
    assert_eq!(hits(&result.with_rows), usize::from(!clean));
    assert_eq!(result.with_rows.is_empty(), clean, "{result:?}");
}

async fn exercise(whole_org: bool) {
    let database = Database::new().await;
    let db = &database.admin;
    let org = organization(db).await;
    let site = project(db, org, "First").await;
    let sibling = project(db, org, "Sibling").await;
    let other = organization(db).await;
    let unrelated = project(db, other, "Other tenant").await;
    for (id, owner) in [
        (site, org.owner),
        (sibling, org.owner),
        (unrelated, other.owner),
    ] {
        metadata(db, id, Some("Before deletion"), Some(owner)).await;
    }
    let (job, projects, organization) = if whole_org {
        (request(db, org).await, vec![site, sibling], Some(org.id))
    } else {
        (
            schedule(db, ("project", site), Some(org.owner))
                .await
                .unwrap(),
            vec![site],
            None,
        )
    };
    let pool = runner_pool(db).await;
    invalid(&pool, Uuid::new_v4()).await;
    invalid(&pool, job).await;
    due_now(db, job).await;
    let cycle = runner(db, Arc::new(Memory::default()), vec![]).await;
    let mut journal = Journal {
        leads: true,
        cursor: i64::MAX,
    };
    tick(&cycle, &mut journal).await;
    tick(&cycle, &mut journal).await;
    assert_eq!(support::job_row(db, job).await.0, "deleting.purging");
    invalid(&pool, job).await;
    let step = ControlPlanePurge::new(pool.clone());
    let task = open_job(&pool, job).await;
    assert_eq!(step.run(&task).await, Ok(StepOutcome::Done));
    tick(&cycle, &mut journal).await;
    assert_eq!(support::job_row(db, job).await.0, "deleting.verifying");
    check_acl(db, &pool, job).await;

    // Unrelated metadata survives. A project job must also ignore its
    // sibling, whereas an organization job must visit that sibling too.
    for id in [unrelated, sibling] {
        let dirty: bool = sqlx::query_scalar(
            "SELECT k.name IS NOT NULL AND k.created_by IS NOT NULL FROM public.backend_key k
             JOIN public.environment e ON e.id=k.environment_id WHERE e.project_id=$1",
        )
        .bind(id)
        .fetch_one(db)
        .await
        .unwrap();
        assert_eq!(dirty, id == unrelated || !whole_org);
    }
    verify(&pool, job, &projects, organization, true).await;
    let last = *projects.last().unwrap();
    metadata(db, site, Some("Restored name"), None).await;
    verify(&pool, job, &projects, organization, false).await;
    metadata(db, site, None, None).await;
    metadata(db, last, None, Some(org.owner)).await;
    verify(&pool, job, &projects, organization, false).await;
    metadata(db, site, Some("Still present"), Some(org.owner)).await;
    verify(&pool, job, &projects, organization, false).await;
    for id in &projects {
        metadata(db, *id, None, None).await;
    }
    verify(&pool, job, &projects, organization, true).await;
    pool.close().await;
}

#[tokio::test]
#[ignore = "requires an isolated migrated control plane"]
async fn backend_key_metadata_is_scoped_to_the_project_job() {
    exercise(false).await;
}

#[tokio::test]
#[ignore = "requires an isolated migrated control plane"]
async fn backend_key_metadata_covers_all_projects_of_the_organization_job() {
    exercise(true).await;
}
