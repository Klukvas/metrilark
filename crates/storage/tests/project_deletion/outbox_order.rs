//! 1-06: a former member shares outbox rows, but no membership or organization
//! locks, with deletion scheduling. Both calls must commit without a retry.
use super::{Role, World, wait_for_deletion_lock};
use uuid::Uuid;

#[tokio::test]
#[ignore = "requires owned PG18 LOGIN fixture"]
async fn organization_and_former_member_account_deletion_share_outbox_lock_order() {
    deletion_with_former_member("organization", false).await;
}

#[tokio::test]
#[ignore = "requires owned PG18 LOGIN fixture"]
async fn project_and_former_member_account_deletion_share_outbox_lock_order() {
    deletion_with_former_member("project", false).await;
}

#[tokio::test]
#[ignore = "requires owned PG18 LOGIN fixture"]
async fn organization_and_account_deletion_lock_multiple_letters_by_id() {
    deletion_with_former_member("organization", true).await;
}

#[tokio::test]
#[ignore = "requires owned PG18 LOGIN fixture"]
async fn project_and_account_deletion_lock_multiple_letters_by_id() {
    deletion_with_former_member("project", true).await;
}

async fn deletion_with_former_member(kind: &'static str, reversed_mail: bool) {
    let w = World::new().await;
    for round in 0..12 {
        let owner = w.person().await;
        let former = w.person().await;
        let org = w.org(&owner).await;
        w.join(org, &former, Role::Viewer).await;
        let project = if kind == "project" {
            Some(w.project(&owner, org).await)
        } else {
            None
        };
        sqlx::query("DELETE FROM public.membership WHERE organization_id=$1 AND user_id=$2")
            .bind(org)
            .bind(former.id)
            .execute(&w.db)
            .await
            .expect("former member");
        let mut letters = vec![Uuid::new_v4()];
        if reversed_mail {
            letters.push(Uuid::new_v4());
        }
        letters.sort();
        // Reverse heap order intentionally differs from the required id order.
        for id in letters.iter().rev() {
            sqlx::query("INSERT INTO public.notification_outbox(id,kind,organization_id,project_id,user_id,recipient_limit_hmac) VALUES ($1,'membership.removed',$2,$3,$4,decode(repeat('ab',32),'hex'))")
                .bind(id).bind(org).bind(project).bind(former.id).execute(&w.db).await.expect("pending former-member letter");
        }
        // Old schedule queues for the advisory lock without owning the mail.
        // Account deletion then owns that mail and queues for the same lock.
        // New schedule owns the mail first, so account waits there instead.
        let mut holder = w.db.begin().await.expect("advisory coordinator");
        if reversed_mail {
            // Both callers queue on the first id. An unsorted account UPDATE
            // owns the high id already and cycles once schedule gets the low id.
            sqlx::query("SELECT id FROM public.notification_outbox WHERE id=$1 FOR UPDATE")
                .bind(letters[0])
                .execute(&mut *holder)
                .await
                .expect("pause first outbox row");
        } else {
            sqlx::query("SELECT pg_advisory_xact_lock(1296389196::bigint)")
                .execute(&mut *holder)
                .await
                .expect("pause registry allocation");
        }
        let schedule_name = format!("projects106_schedule_{}", Uuid::new_v4());
        let account_name = format!("projects106_account_{}", Uuid::new_v4());
        let api = w.api.clone();
        let name = schedule_name.clone();
        let actor = owner.id;
        let schedule = tokio::spawn(async move {
            let mut tx = api.begin().await?;
            sqlx::query("SET LOCAL lock_timeout='2s'")
                .execute(&mut *tx)
                .await?;
            sqlx::query("SELECT set_config('application_name',$1,true)")
                .bind(name)
                .execute(&mut *tx)
                .await?;
            sqlx::query("SELECT * FROM public.lifecycle_schedule($1,$2,$3)")
                .bind(kind)
                .bind(project.unwrap_or(org))
                .bind(actor)
                .execute(&mut *tx)
                .await?;
            tx.commit().await
        });
        wait_for_deletion_lock(&w.db, &schedule_name).await;
        let api = w.api.clone();
        let name = account_name.clone();
        let user = former.id;
        let account = tokio::spawn(async move {
            let mut tx = api.begin().await?;
            sqlx::query("SET LOCAL lock_timeout='2s'")
                .execute(&mut *tx)
                .await?;
            sqlx::query("SELECT set_config('application_name',$1,true)")
                .bind(name)
                .execute(&mut *tx)
                .await?;
            if reversed_mail {
                // Make the former unordered UPDATE visit heap insertion order;
                // a correct sorted prelock is independent of the UPDATE plan.
                sqlx::query("SET LOCAL enable_indexscan=off")
                    .execute(&mut *tx)
                    .await?;
                sqlx::query("SET LOCAL enable_bitmapscan=off")
                    .execute(&mut *tx)
                    .await?;
            }
            sqlx::query("SELECT public.account_delete_request($1)")
                .bind(user)
                .execute(&mut *tx)
                .await?;
            tx.commit().await
        });
        wait_for_deletion_lock(&w.db, &account_name).await;
        holder.rollback().await.expect("release allocation queue");
        let (schedule, account) = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            tokio::join!(schedule, account)
        })
        .await
        .expect("both deletions finish within the bounded wait");
        let schedule = schedule.expect("schedule task");
        let account = account.expect("account task");
        assert!(
            schedule.is_ok() && account.is_ok(),
            "{kind} round {round}, reversed_mail={reversed_mail}: BOTH calls must succeed without 40P01 or 55P03: schedule={schedule:?}; account={account:?}"
        );
        assert!(w.scalar::<bool>("SELECT bool_and(state='cancelled') FROM public.notification_outbox WHERE user_id=$1", former.id).await);
        assert_eq!(
            w.scalar::<String>("SELECT state FROM public.user WHERE id=$1", former.id)
                .await,
            "deleted"
        );
        assert!(w.scalar::<bool>("SELECT EXISTS(SELECT 1 FROM public.deletion_job WHERE organization_id=$1 AND state='deleting.scheduled')", org).await);
    }
}
