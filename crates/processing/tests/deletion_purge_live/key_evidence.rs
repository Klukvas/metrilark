//! Exercise the real key-deletion request before running the verifier.
use super::*;
use metrilark_processing::deletion::verify::store::{key_filters, key_objects};
use metrilark_storage::deletion_runner::verify::{key_evidence, project_exports};
use metrilark_storage::export_store::ExportObjectKey;

#[tokio::test]
#[ignore = "requires an isolated migrated control plane"]
async fn property_export_verification_covers_redacted_filters_keys_and_late_uploads() {
    let database = Database::new().await;
    let db = &database.admin;
    let org = organization(db).await;
    let site = project(db, org, "Key verification").await;
    let [ready, queued, other] = exports(db, org.id, site, org.owner).await;
    let [expired, older, _] = exports(db, org.id, site, org.owner).await;
    sqlx::query(
        "UPDATE public.export SET request='{\"datasets\":[\"breakdowns\"]}' WHERE id IN ($1,$2)",
    )
    .bind(ready)
    .bind(expired)
    .execute(db)
    .await
    .unwrap();
    sqlx::query("UPDATE public.export SET expires_at=now()-interval '1 hour' WHERE id=$1")
        .bind(expired)
        .execute(db)
        .await
        .unwrap();
    sqlx::query("UPDATE public.export SET request='{\"filters\":[\"prop:plan:pro\",\"path:/\"]}' WHERE id=$1")
        .bind(queued).execute(db).await.unwrap();
    sqlx::query(
        "UPDATE public.export SET request='{\"filters\":[\"prop:planet:mars\"]}' WHERE id=$1",
    )
    .bind(other)
    .execute(db)
    .await
    .unwrap();
    sqlx::query(r#"UPDATE public.export SET state='failed',finished_at=now(),error_code='property_deleted',enc_identity=NULL,request='{"filters":[null,"prop:plan:pro"]}' WHERE id=$1"#)
        .bind(older).execute(db).await.unwrap();
    let mut tx = db.begin().await.unwrap();
    sqlx::query("SET LOCAL SESSION AUTHORIZATION cp_api")
        .execute(&mut *tx)
        .await
        .unwrap();
    let job: Uuid = sqlx::query_scalar(
        "SELECT deletion_job_id FROM public.property_keys_delete_request($1,ARRAY['plan'],$2)",
    )
    .bind(site)
    .bind(org.owner)
    .fetch_one(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();
    let pool = runner_pool(db).await;
    assert!(key_evidence(&pool, job, site).await.is_err());
    // A restore can bring back a request containing an expired filter.
    sqlx::query(r#"UPDATE public.export SET request='{"filters":["prop:plan:secret","prop:planet:mars"]}' WHERE id=$1"#)
        .bind(expired).execute(db).await.unwrap();
    sqlx::query("UPDATE public.deletion_job SET state='deleting.purging', purge_after=now()+interval '72 hours' WHERE id=$1")
        .bind(job).execute(db).await.unwrap();
    let todo = open_job(&pool, job).await;
    let bucket = Arc::new(Bucket::default());
    let name = |id| ExportObjectKey::new(org.id, site, id).as_str().to_owned();
    let prefix = ExportPrefix::project(org.id, site);
    let sweep = ExportsPurge::new(pool.clone(), bucket.clone());
    assert!(sweep.applies(&todo));
    bucket.insert(name(other));
    bucket.insert(name(older));
    bucket.upload_late(name(queued));
    for _ in 0..2 {
        assert_eq!(sweep.run(&todo).await, Ok(StepOutcome::Done));
        assert_eq!(bucket.under(&prefix), [name(other)]);
        bucket.insert(name(ready));
    }
    assert_eq!(sweep.run(&todo).await, Ok(StepOutcome::Done));
    let purge = ControlPlanePurge::new(pool.clone());
    assert!(purge.applies(&todo));
    for _ in 0..2 {
        assert_eq!(purge.run(&todo).await, Ok(StepOutcome::Done));
    }
    let preserved: bool = sqlx::query_scalar(r#"SELECT request->'filters'='[null,"prop:planet:mars"]'::jsonb FROM public.export WHERE id=$1"#)
        .bind(expired).fetch_one(db).await.unwrap();
    assert!(preserved);
    sqlx::query("UPDATE public.deletion_job SET state='deleting.verifying', purge_after=now()+interval '72 hours' WHERE id=$1")
        .bind(job).execute(db).await.unwrap();
    // Verifying a property key cannot authorize an entity-wide inspection.
    backend_keys::invalid(&pool, job).await;
    let [later, _, _] = exports(db, org.id, site, org.owner).await;
    sqlx::query("UPDATE public.export SET request='{\"datasets\":[\"breakdowns\"]}' WHERE id=$1")
        .bind(later)
        .execute(db)
        .await
        .unwrap();
    let evidence = key_evidence(&pool, job, site).await.unwrap();
    assert_eq!(
        evidence.affected,
        [ready, queued, older].into_iter().collect()
    );
    assert_eq!(evidence.keys_left, 0);
    let all = project_exports(&pool, site).await.unwrap();
    assert_eq!(key_filters(&all, &["plan".to_owned()]), 0);
    for keep in [later, other, expired] {
        bucket.insert(name(keep));
    }
    let count = || key_objects(bucket.as_ref(), org.id, site, &all, &evidence);
    assert_eq!(count().await.unwrap(), 0);
    bucket.upload_late(name(queued));
    assert_eq!(count().await.unwrap(), 1);
    bucket.insert(name(ready));
    bucket.insert(name(Uuid::new_v4()));
    assert_eq!(count().await.unwrap(), 3);
    sqlx::query("UPDATE public.export SET enc_identity=decode('aaaa','hex') WHERE id=$1")
        .bind(queued)
        .execute(db)
        .await
        .unwrap();
    assert_eq!(key_evidence(&pool, job, site).await.unwrap().keys_left, 1);
    assert!(key_evidence(&pool, job, Uuid::new_v4()).await.is_err());
    for sql in [
        "SELECT enc_identity FROM public.export LIMIT 0",
        "SELECT object_key FROM public.export LIMIT 0",
    ] {
        let error = sqlx::raw_sql(sqlx::AssertSqlSafe(sql.to_owned()))
            .execute(&pool)
            .await
            .unwrap_err();
        assert_eq!(
            error.as_database_error().unwrap().code().as_deref(),
            Some("42501")
        );
    }
    let error = sqlx::query("SELECT export_id FROM public.export_keys_left($1,now())")
        .bind(site)
        .execute(&pool)
        .await
        .unwrap_err();
    assert_eq!(
        error.as_database_error().unwrap().code().as_deref(),
        Some("22023")
    );
    for role in ["cp_api", "cp_failover", "cp_operator_cli", "cp_readonly"] {
        let can:bool=sqlx::query_scalar("SELECT has_function_privilege($1::name,'public.export_keys_left(uuid,timestamptz)','execute')")
            .bind(role).fetch_one(db).await.unwrap();
        assert!(!can);
    }
    pool.close().await;
}
