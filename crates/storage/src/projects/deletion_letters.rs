//! Deletion notifications are transactional and outside the email budgets.
use super::{PgProjects, ProjectError};
use crate::auth::transaction::{self, Tx};
use metrilark_identity::EmailForms;
use uuid::Uuid;

impl PgProjects {
    pub(super) async fn deletion_letters(
        &self,
        tx: &mut Tx<'_>,
        org: Uuid,
        project: Uuid,
        cancelled: bool,
    ) -> Result<(), ProjectError> {
        let keys = self
            .deletion_keys
            .as_ref()
            .ok_or(ProjectError::Unavailable)?;
        let managers = sqlx::query!("/*cp:projects_deletion_recipients*/ SELECT user_id FROM public.membership WHERE organization_id=$1 AND role IN ('owner','admin') ORDER BY user_id",org).fetch_all(&mut **tx).await.map_err(ProjectError::db)?;
        for manager in managers {
            let person = sqlx::query!(
                "/*cp:projects_deletion_address*/ SELECT email,state FROM public.user WHERE id=$1",
                manager.user_id
            )
            .fetch_optional(&mut **tx)
            .await
            .map_err(ProjectError::db)?;
            let Some(email) = person.filter(|p| p.state == "active").and_then(|p| p.email) else {
                continue;
            };
            if transaction::held(tx, manager.user_id).await? {
                continue;
            }
            let address = EmailForms::parse(&email).map_err(|_| ProjectError::Unavailable)?;
            let mac = keys.limit_mac(address.limit());
            let kind = if cancelled {
                "project.deletion_cancelled"
            } else {
                "project.deletion_scheduled"
            };
            sqlx::query!("/*cp:projects_deletion_letter*/ INSERT INTO public.notification_outbox (kind,user_id,organization_id,project_id,recipient_limit_hmac) VALUES ($1,$2,$3,$4,$5)",kind,manager.user_id,org,project,mac.as_slice()).execute(&mut **tx).await.map_err(ProjectError::db)?;
        }
        Ok(())
    }
}
