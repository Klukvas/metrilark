//! journal-pg side of the restore entrypoint test: the `failover` login and
//! the ledger mirror rows it rewrites. The cluster is the migrated journal
//! of `METRILARK_E3_ADMIN_URL` (`scripts/ci.sh --only journal-live`).

use sqlx::PgPool;
use sqlx::postgres::{PgConnectOptions, PgPoolOptions, PgSslMode};
use std::str::FromStr;
use uuid::Uuid;

pub struct Journal {
    pub admin: PgPool,
    pub failover: PgPool,
}

async fn connect(role: &str) -> PgPool {
    let admin = std::env::var("METRILARK_E3_ADMIN_URL").expect("METRILARK_E3_ADMIN_URL");
    let url = admin.replacen("://postgres@", &format!("://{role}@"), 1);
    let options = PgConnectOptions::from_str(&url)
        .expect("url")
        .ssl_mode(PgSslMode::Disable);
    PgPoolOptions::new()
        .max_connections(1)
        .connect_with(options)
        .await
        .unwrap_or_else(|error| panic!("connect {role}: {error}"))
}

impl Journal {
    pub async fn open() -> Self {
        Self {
            admin: connect("postgres").await,
            failover: connect("failover").await,
        }
    }

    /// The mirror of the parent lineage: singleton and two history rows.
    pub async fn mirror_parent(&self, dataset: Uuid, parent: Uuid) {
        sqlx::query(
            "INSERT INTO journal.ledger_position (dataset_id,activation_id,epoch,txid,seq,at) VALUES ($1,$2,1,'150'::xid8,150,now()) ON CONFLICT (singleton) DO UPDATE SET dataset_id=EXCLUDED.dataset_id, activation_id=EXCLUDED.activation_id, epoch=1, txid=EXCLUDED.txid, seq=EXCLUDED.seq, at=EXCLUDED.at",
        )
        .bind(dataset)
        .bind(parent)
        .execute(&self.admin)
        .await
        .expect("ledger_position");
        sqlx::query(
            "INSERT INTO journal.ledger_position_history (dataset_id,activation_id,epoch,txid,seq,at) SELECT $1,$2,1,(g::text)::xid8,g,now() FROM generate_series(140,150,10) AS g",
        )
        .bind(dataset)
        .bind(parent)
        .execute(&self.admin)
        .await
        .expect("ledger_position_history");
    }

    /// Step 5 of the restore: the CLI pauses journal maintenance.
    pub async fn pause(&self, paused: bool) {
        let sql = if paused {
            "UPDATE journal.journal_meta SET maint_paused_at=now(), maint_pause_reason='rebase_live'"
        } else {
            "UPDATE journal.journal_meta SET maint_paused_at=NULL, maint_pause_reason=NULL"
        };
        sqlx::query(sql).execute(&self.admin).await.expect("pause");
    }

    pub async fn position(&self) -> String {
        sqlx::query_scalar(
            "SELECT concat_ws(',',activation_id::text,epoch,txid::text,seq) FROM journal.ledger_position",
        )
        .fetch_one(&self.admin)
        .await
        .expect("ledger_position")
    }

    pub async fn history_rows(&self) -> i64 {
        sqlx::query_scalar("SELECT count(*) FROM journal.ledger_position_history")
            .fetch_one(&self.admin)
            .await
            .expect("history")
    }

    pub async fn close(self) {
        self.failover.close().await;
        self.admin.close().await;
    }
}
