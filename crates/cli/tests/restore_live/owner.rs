//! R-10. Exercise the deferred trigger at COMMIT under actual session identities.
use super::*;
use uuid::Uuid;

async fn is_deleted(db: &PgPool, user: Uuid) -> bool {
    sqlx::query_scalar("SELECT state='deleted' AND email IS NULL AND name IS NULL AND NOT EXISTS (SELECT FROM public.membership WHERE user_id=$1) FROM public.\"user\" WHERE id=$1")
        .bind(user).fetch_one(db).await.unwrap()
}

#[tokio::test]
#[ignore = "requires an isolated migrated control plane"]
async fn restore_step5_deletes_confirmed_owners_and_repeats_alert_until_assignment() {
    let database = Database::new().await;
    let db = &database.admin;
    let failover = failover(db).await;
    let first = seed::user(db).await;
    let second = seed::user(db).await;
    let survivor = seed::user(db).await;
    let site = seed::organization(db, first).await;
    let shared = seed::organization(db, first).await;
    let scheduled = seed::organization(db, second).await;
    sqlx::query(
        "INSERT INTO public.membership (organization_id,user_id,role) VALUES ($1,$2,'admin')",
    )
    .bind(scheduled)
    .bind(survivor)
    .execute(db)
    .await
    .unwrap();
    sqlx::query("UPDATE public.organization SET lifecycle_state='deleting.scheduled' WHERE id=$1")
        .bind(scheduled)
        .execute(db)
        .await
        .unwrap();
    sqlx::query("INSERT INTO public.membership (organization_id,user_id,role) VALUES ($1,$2,'owner'),($3,$4,'viewer')")
        .bind(shared).bind(survivor).bind(site).bind(second).execute(db).await.unwrap();
    seed::account_deleted(db, first, 1).await;
    seed::account_deleted(db, second, 2).await;
    let since = started_at();
    // Outside a restore the exception does not apply: the owner stays.
    let refused = failover
        .reapply_accounts(since)
        .await
        .expect_err("step 5 without the restore pause");
    assert_eq!(format!("{refused:?}"), "FailoverError(\"db_constraint\")");
    assert!(!is_deleted(db, first).await);
    // Step 1, as the real flow runs it before step 5.
    failover
        .pause_for_restore("restore drill")
        .await
        .expect("step 1");
    let mut expected = vec![site, scheduled];
    expected.sort();
    for _ in 0..2 {
        let outcome = failover.reapply_accounts(since).await.expect("step 5");
        assert_eq!(outcome.ownerless_organizations, expected);
        assert_eq!((outcome.reapplied, outcome.missing), (2, 0));
        assert_eq!(seed::step_details(db, "5.owner").await.len(), 2);
        for id in [first, second] {
            assert!(is_deleted(db, id).await);
            assert_eq!(seed::letters(db, id, "restore.owner_notice").await, 0);
            assert_eq!(seed::letters(db, id, "restore.user_notice").await, 0);
        }
        assert_eq!(seed::letters(db, survivor, "restore.owner_notice").await, 1);
    }
    let operator = operator(db).await;
    let outsider = seed::user(db).await;
    assert!(matches!(
        operator.assign_owner(scheduled, outsider).await,
        Err(metrilark_storage::operator::OwnerAssignError::OrganizationNotActive)
    ));
    // A later restore can start after the durable alert. An assignment
    // can also have a lower timestamp/UUID after a host clock change.
    let later = sqlx::query_scalar("SELECT now()")
        .fetch_one(db)
        .await
        .unwrap();
    assert_eq!(
        failover
            .reapply_accounts(later)
            .await
            .unwrap()
            .ownerless_organizations,
        expected
    );
    assert_eq!(operator.assign_owner(site, survivor).await.unwrap(), 1);
    sqlx::query("UPDATE public.operator_event SET id='00000000-0000-7000-8000-000000000001',at=now()-interval '1 day' WHERE action='owner.assign' AND target_id=$1")
        .bind(site).execute(db).await.unwrap();
    assert_eq!(
        failover
            .reapply_accounts(since)
            .await
            .unwrap()
            .ownerless_organizations,
        [scheduled]
    );
    assert_eq!(operator.assign_owner(scheduled, survivor).await.unwrap(), 1);
    assert!(
        failover
            .reapply_accounts(since)
            .await
            .unwrap()
            .ownerless_organizations
            .is_empty()
    );
    let state: String =
        sqlx::query_scalar("SELECT lifecycle_state FROM public.organization WHERE id=$1")
            .bind(scheduled)
            .fetch_one(db)
            .await
            .unwrap();
    assert_eq!(state, "deleting.scheduled");
    failover.close().await;
}

#[tokio::test]
#[ignore = "requires an isolated migrated control plane"]
async fn restore_owner_exception_needs_registry_and_does_not_change_api_guard() {
    let database = Database::new().await;
    let db = &database.admin;
    let owner = seed::user(db).await;
    let org = seed::organization(db, owner).await;
    let mut tx = db.begin().await.unwrap();
    sqlx::query("SET LOCAL SESSION AUTHORIZATION cp_failover")
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query("SELECT public.account_delete_reapply($1)")
        .bind(owner)
        .execute(&mut *tx)
        .await
        .unwrap();
    let error = tx.commit().await.unwrap_err();
    assert_eq!(
        error.as_database_error().unwrap().code().as_deref(),
        Some("23514")
    );
    assert!(!is_deleted(db, owner).await);
    seed::account_deleted(db, owner, 1).await;
    let mut api = db.begin().await.unwrap();
    sqlx::query("SET LOCAL SESSION AUTHORIZATION cp_api")
        .execute(&mut *api)
        .await
        .unwrap();
    let error = sqlx::query("SELECT public.account_delete_request($1)")
        .bind(owner)
        .execute(&mut *api)
        .await
        .unwrap_err();
    assert_eq!(
        error.as_database_error().unwrap().code().as_deref(),
        Some("MLK03")
    );
    api.rollback().await.unwrap();
    let mut direct = db.begin().await.unwrap();
    sqlx::query("DELETE FROM public.membership WHERE organization_id=$1")
        .bind(org)
        .execute(&mut *direct)
        .await
        .unwrap();
    assert!(direct.commit().await.is_err());
    assert!(seed::step_details(db, "5.owner").await.is_empty());
    assert!(!is_deleted(db, owner).await);
}

async fn operator(db: &PgPool) -> metrilark_storage::operator::PgOperator {
    let password = variable("PASSWORD").unwrap();
    fixture::set_login_password("cp_operator_cli").await;
    let settings = metrilark_core::config::PostgresSettings {
        // Same defaults as `failover`: CI exports only the port, never the host.
        host: variable("HOST").unwrap_or_else(|| "127.0.0.1".to_owned()),
        port: variable("PORT").map_or(5432, |port| port.parse().expect("port")),
        user: "cp_operator_cli".to_owned(),
        database: sqlx::query_scalar("SELECT current_database()::text")
            .fetch_one(db)
            .await
            .unwrap(),
        max_connections: 1,
        acquire_timeout_ms: 5000,
        password: Some(password.into()),
        password_file: None,
    };
    metrilark_storage::operator::PgOperator::new(&settings).unwrap()
}
