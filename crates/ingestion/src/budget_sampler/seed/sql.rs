//! Fixed literal seed SQL on the dedicated sampler session.
use super::types::{
    Closed, Cursor, Marker, Operation, OrganizationScope, Origin, Position, QuotaKey, QuotaRow,
    Receipt, RetainedRow, Scope,
};
use chrono::{DateTime, Utc};
use sqlx::PgConnection;
use sqlx::Row as _;
use sqlx::postgres::PgRow;
use uuid::Uuid;

#[derive(Debug)]
pub(crate) struct State {
    pub cursor: Cursor,
    pub meta: Origin,
    pub active: bool,
    pub operation_id: Option<Uuid>,
    pub seeded_epoch: Option<i32>,
    pub marker: Option<Marker>,
    pub phase: Option<String>,
}

pub(crate) async fn state(connection: &mut PgConnection) -> Result<State, Closed> {
    state_matching(connection, None).await
}

pub(super) async fn state_matching(
    connection: &mut PgConnection,
    expected: Option<(&Operation, &Receipt)>,
) -> Result<State, Closed> {
    if matches!(
        super::super::seed_state::read(connection)
            .await
            .map_err(|_| Closed::Database)?,
        super::super::types::SeedState::Malformed
    ) {
        return Err(Closed::Provenance);
    }
    let row = sqlx::query("SELECT c.dataset_id,c.activation_id,c.epoch,c.txid::text,c.seq,m.dataset_id,m.activation_id,m.epoch,m.phase,m.operation_id,b.seeded_epoch,b.seed_op_id,b.seed_phase,b.seed_target_dataset_id,b.seed_target_activation_id,b.seed_target_epoch,b.seed_old_source_sha256,b.seed_input_sha256,b.seed_cut_dataset_id,b.seed_cut_activation_id,b.seed_cut_epoch,b.seed_cut_txid::text,b.seed_cut_seq,b.ledger_final_receipt_id FROM journal.sampler_cursor c CROSS JOIN journal.journal_meta m CROSS JOIN journal.budget_snapshot b WHERE b.scope='global'")
        .fetch_one(&mut *connection).await.map_err(|_| Closed::Database)?;
    let cursor = Cursor {
        origin: Origin {
            dataset_id: row.try_get(0).map_err(|_| Closed::Provenance)?,
            activation_id: row.try_get(1).map_err(|_| Closed::Provenance)?,
            epoch: row.try_get(2).map_err(|_| Closed::Provenance)?,
        },
        position: position(
            row.try_get(3).map_err(|_| Closed::Provenance)?,
            row.try_get(4).map_err(|_| Closed::Provenance)?,
        )?,
    };
    cursor.validate()?;
    let operation_id: Option<Uuid> = row.try_get(11).map_err(|_| Closed::Provenance)?;
    let phase: Option<String> = row.try_get(12).map_err(|_| Closed::Provenance)?;
    if let Some((op, receipt)) = expected {
        let target = Origin {
            dataset_id: row.try_get(13).map_err(|_| Closed::Provenance)?,
            activation_id: row.try_get(14).map_err(|_| Closed::Provenance)?,
            epoch: row.try_get(15).map_err(|_| Closed::Provenance)?,
        };
        let held_hash = digest(row.try_get(16).map_err(|_| Closed::Provenance)?)?;
        if operation_id != Some(op.operation_id)
            || phase.as_deref() != Some("held_old_source")
            || target != op.target
            || cursor != receipt.envelope.cursor
            || held_hash != receipt.envelope.sha256
        {
            return Err(Closed::Provenance);
        }
    }
    let marker = if let Some(operation_id) = operation_id {
        let input: Option<Vec<u8>> = row.try_get(17).map_err(|_| Closed::Envelope)?;
        if phase.as_deref() == Some("held_old_source") {
            None
        } else {
            Some(Marker {
                operation_id,
                target: Origin {
                    dataset_id: row.try_get(13).map_err(|_| Closed::Provenance)?,
                    activation_id: row.try_get(14).map_err(|_| Closed::Provenance)?,
                    epoch: row.try_get(15).map_err(|_| Closed::Provenance)?,
                },
                source_sha256: digest(row.try_get(16).map_err(|_| Closed::Envelope)?)?,
                input_sha256: digest(input.ok_or(Closed::Envelope)?)?,
                cut: Cursor {
                    origin: Origin {
                        dataset_id: row.try_get(18).map_err(|_| Closed::Provenance)?,
                        activation_id: row.try_get(19).map_err(|_| Closed::Provenance)?,
                        epoch: row.try_get(20).map_err(|_| Closed::Provenance)?,
                    },
                    position: position(
                        row.try_get(21).map_err(|_| Closed::Provenance)?,
                        row.try_get(22).map_err(|_| Closed::Provenance)?,
                    )?,
                },
                ledger_final_receipt_id: row.try_get(23).map_err(|_| Closed::Envelope)?,
                verified: phase.as_deref() == Some("verified"),
            })
        }
    } else {
        None
    };
    Ok(State {
        cursor,
        meta: Origin {
            dataset_id: row.try_get(5).map_err(|_| Closed::Provenance)?,
            activation_id: row.try_get(6).map_err(|_| Closed::Provenance)?,
            epoch: row.try_get(7).map_err(|_| Closed::Provenance)?,
        },
        active: row
            .try_get::<String, _>(8)
            .map_err(|_| Closed::Provenance)?
            == "active",
        operation_id: row.try_get(9).map_err(|_| Closed::Provenance)?,
        seeded_epoch: row.try_get(10).map_err(|_| Closed::Provenance)?,
        marker,
        phase,
    })
}

pub(crate) async fn clear_quota(connection: &mut PgConnection) -> Result<(), Closed> {
    sqlx::query("DELETE FROM journal.quota_usage")
        .execute(&mut *connection)
        .await
        .map_err(|_| Closed::Database)?;
    Ok(())
}

fn digest(bytes: Vec<u8>) -> Result<[u8; 32], Closed> {
    bytes.try_into().map_err(|_| Closed::Envelope)
}

pub(crate) fn position(txid: Option<String>, seq: Option<i64>) -> Result<Option<Position>, Closed> {
    match (txid, seq) {
        (None, None) => Ok(None),
        (Some(txid), Some(seq)) if !txid.is_empty() && txid.bytes().all(|v| v.is_ascii_digit()) => {
            Ok(Some(Position {
                txid: txid.parse().map_err(|_| Closed::Provenance)?,
                seq,
            }))
        }
        _ => Err(Closed::Provenance),
    }
}

pub(crate) async fn begin_read(
    connection: &mut PgConnection,
) -> Result<(String, u64, DateTime<Utc>), Closed> {
    sqlx::query("BEGIN ISOLATION LEVEL REPEATABLE READ, READ ONLY")
        .execute(&mut *connection)
        .await
        .map_err(|_| Closed::Database)?;
    // A replaying standby can still show the old active identity and cursor.
    // Check the server role on the connection that takes this snapshot.
    let row = sqlx::query("SELECT pg_catalog.pg_current_snapshot()::text,pg_catalog.pg_snapshot_xmin(pg_catalog.pg_current_snapshot())::text,pg_catalog.clock_timestamp() WHERE NOT pg_catalog.pg_is_in_recovery()")
        .fetch_optional(&mut *connection).await.map_err(|_| Closed::Database)?
        .ok_or(Closed::SourceChanged)?;
    let horizon: String = row.try_get(1).map_err(|_| Closed::Provenance)?;
    Ok((
        row.try_get(0).map_err(|_| Closed::Provenance)?,
        horizon.parse().map_err(|_| Closed::Provenance)?,
        row.try_get(2).map_err(|_| Closed::Provenance)?,
    ))
}

pub(crate) async fn quota_page(
    connection: &mut PgConnection,
    scope: &Scope,
    after: Option<&QuotaKey>,
) -> Result<Vec<QuotaRow>, Closed> {
    let organization = match scope.organization {
        OrganizationScope::All => None,
        OrganizationScope::One(id) => Some(id),
    };
    let rows = sqlx::query("SELECT organization_id,project_id,env_kind,source_class,bill_class,hour_utc,count FROM journal.quota_usage WHERE hour_utc >= $1 AND hour_utc < $2 AND ($3::uuid IS NULL OR organization_id=$3) AND ($4::uuid IS NULL OR (organization_id,project_id,env_kind,source_class,bill_class,hour_utc)>($4,$5,$6,$7,$8,$9)) ORDER BY organization_id,project_id,env_kind,source_class,bill_class,hour_utc LIMIT 512")
        .bind(scope.from_hour).bind(scope.to_hour).bind(organization)
        .bind(after.map(|k| k.organization_id)).bind(after.map(|k| k.project_id)).bind(after.map(|k| k.env_kind)).bind(after.map(|k| k.source_class)).bind(after.map(|k| k.bill_class)).bind(after.map(|k| k.hour))
        .fetch_all(&mut *connection).await.map_err(|_| Closed::Database)?;
    quota_rows(rows)
}

// Applying a seed replaces the whole relation. A time predicate or a
// seeded-only filter would hide residual rows from the pre-admission check.
pub(super) async fn committed_page(
    connection: &mut PgConnection,
    after: Option<&QuotaKey>,
) -> Result<Vec<QuotaRow>, Closed> {
    let rows = sqlx::query("SELECT organization_id,project_id,env_kind,source_class,bill_class,hour_utc,count,seeded FROM journal.quota_usage WHERE ($1::uuid IS NULL OR (organization_id,project_id,env_kind,source_class,bill_class,hour_utc)>($1,$2,$3,$4,$5,$6)) ORDER BY organization_id,project_id,env_kind,source_class,bill_class,hour_utc LIMIT 512")
        .bind(after.map(|k| k.organization_id)).bind(after.map(|k| k.project_id)).bind(after.map(|k| k.env_kind)).bind(after.map(|k| k.source_class)).bind(after.map(|k| k.bill_class)).bind(after.map(|k| k.hour))
        .fetch_all(&mut *connection).await.map_err(|_| Closed::Database)?;
    for row in &rows {
        if !row.try_get::<bool, _>(7).map_err(|_| Closed::Dimensions)? {
            return Err(Closed::Conflict);
        }
    }
    quota_rows(rows)
}

fn quota_rows(rows: Vec<PgRow>) -> Result<Vec<QuotaRow>, Closed> {
    rows.into_iter()
        .map(|row| {
            let key = QuotaKey {
                organization_id: row.try_get(0).map_err(|_| Closed::Dimensions)?,
                project_id: row.try_get(1).map_err(|_| Closed::Dimensions)?,
                env_kind: row.try_get(2).map_err(|_| Closed::Dimensions)?,
                source_class: row.try_get(3).map_err(|_| Closed::Dimensions)?,
                bill_class: row.try_get(4).map_err(|_| Closed::Dimensions)?,
                hour: row.try_get(5).map_err(|_| Closed::Dimensions)?,
            };
            key.validate()?;
            let count = row.try_get(6).map_err(|_| Closed::Dimensions)?;
            Ok(QuotaRow { key, count })
        })
        .collect()
}

/// Bottom has its own shape: no lower tuple or time predicate.
pub(crate) async fn events(
    connection: &mut PgConnection,
    lower: Option<Position>,
    horizon: u64,
) -> Result<Vec<RetainedRow>, Closed> {
    let rows = if let Some(lower)=lower {
        sqlx::query("SELECT e.txid::text,e.seq,e.organization_id,e.project_id,e.env_kind,e.source_class,e.bill_class,date_trunc('hour',e.accepted_at,'UTC') FROM journal.event e WHERE (e.txid,e.seq)>($1::text::xid8,$2) AND e.txid<$3::text::xid8 ORDER BY e.txid,e.seq LIMIT 512")
            .bind(lower.txid.to_string()).bind(lower.seq).bind(horizon.to_string()).fetch_all(&mut *connection).await
    } else {
        sqlx::query("SELECT e.txid::text,e.seq,e.organization_id,e.project_id,e.env_kind,e.source_class,e.bill_class,date_trunc('hour',e.accepted_at,'UTC') FROM journal.event e WHERE e.txid<$1::text::xid8 ORDER BY e.txid,e.seq LIMIT 512")
            .bind(horizon.to_string()).fetch_all(&mut *connection).await
    }.map_err(|_| Closed::Database)?;
    event_rows(rows)
}

/// The pre-correction projection enumerates *all* retained committed rows
/// through the authenticated frozen cut. A worker horizon must not hide an
/// unsupported pending sampler tail from the coverage check.
pub(crate) async fn source_events(
    connection: &mut PgConnection,
    lower: Option<Position>,
    upper: Option<Position>,
) -> Result<Vec<RetainedRow>, Closed> {
    let Some(upper) = upper else {
        return Ok(Vec::new());
    };
    let rows=if let Some(lower)=lower{
        sqlx::query("SELECT e.txid::text,e.seq,e.organization_id,e.project_id,e.env_kind,e.source_class,e.bill_class,date_trunc('hour',e.accepted_at,'UTC') FROM journal.event e WHERE (e.txid,e.seq)>($1::text::xid8,$2) AND (e.txid,e.seq)<=($3::text::xid8,$4) ORDER BY e.txid,e.seq LIMIT 512")
            .bind(lower.txid.to_string()).bind(lower.seq).bind(upper.txid.to_string()).bind(upper.seq).fetch_all(&mut *connection).await
    }else{
        sqlx::query("SELECT e.txid::text,e.seq,e.organization_id,e.project_id,e.env_kind,e.source_class,e.bill_class,date_trunc('hour',e.accepted_at,'UTC') FROM journal.event e WHERE (e.txid,e.seq)<=($1::text::xid8,$2) ORDER BY e.txid,e.seq LIMIT 512")
            .bind(upper.txid.to_string()).bind(upper.seq).fetch_all(&mut *connection).await
    }.map_err(|_|Closed::Database)?;
    event_rows(rows)
}

fn event_rows(rows: Vec<PgRow>) -> Result<Vec<RetainedRow>, Closed> {
    rows.into_iter()
        .map(|row| {
            let position = position(
                Some(row.try_get(0).map_err(|_| Closed::Provenance)?),
                Some(row.try_get(1).map_err(|_| Closed::Provenance)?),
            )?
            .ok_or(Closed::Provenance)?;
            let key = QuotaKey {
                organization_id: row.try_get(2).map_err(|_| Closed::Dimensions)?,
                project_id: row.try_get(3).map_err(|_| Closed::Dimensions)?,
                env_kind: row.try_get(4).map_err(|_| Closed::Dimensions)?,
                source_class: row.try_get(5).map_err(|_| Closed::Dimensions)?,
                bill_class: row.try_get(6).map_err(|_| Closed::Dimensions)?,
                hour: row.try_get(7).map_err(|_| Closed::Dimensions)?,
            };
            key.validate()?;
            Ok(RetainedRow {
                position,
                quota: QuotaRow { key, count: 1 },
            })
        })
        .collect()
}

pub(crate) async fn held(
    connection: &mut PgConnection,
    operation: &Operation,
    source: &Receipt,
) -> Result<(), Closed> {
    let done=sqlx::query("UPDATE journal.budget_snapshot SET seed_op_id=$1,seed_phase='held_old_source',seed_target_dataset_id=$2,seed_target_activation_id=$3,seed_target_epoch=$4,seed_old_source_sha256=$5,seed_input_sha256=NULL,seed_cut_dataset_id=NULL,seed_cut_activation_id=NULL,seed_cut_epoch=NULL,seed_cut_txid=NULL,seed_cut_seq=NULL,ledger_final_receipt_id=NULL WHERE scope='global' AND seeded_epoch IS DISTINCT FROM $4 AND (seed_op_id IS NULL OR seed_phase='verified' OR (seed_op_id=$1 AND seed_phase='held_old_source' AND seed_old_source_sha256=$5 AND seed_target_dataset_id=$2 AND seed_target_activation_id=$3 AND seed_target_epoch=$4))")
        .bind(operation.operation_id).bind(operation.target.dataset_id).bind(operation.target.activation_id).bind(operation.target.epoch).bind(source.envelope.sha256.as_slice()).execute(&mut *connection).await.map_err(|_| Closed::Database)?;
    if done.rows_affected() != 1 {
        return Err(Closed::Conflict);
    }
    Ok(())
}

pub(crate) async fn staged(connection: &mut PgConnection, marker: &Marker) -> Result<(), Closed> {
    let cut = marker.cut.position;
    let done=sqlx::query("UPDATE journal.budget_snapshot SET seed_phase='final_staged',seed_input_sha256=$2,seed_cut_dataset_id=$3,seed_cut_activation_id=$4,seed_cut_epoch=$5,seed_cut_txid=$6::text::xid8,seed_cut_seq=$7,ledger_final_receipt_id=$8 WHERE scope='global' AND seed_op_id=$1 AND seed_old_source_sha256=$9 AND seed_target_dataset_id=$3 AND seed_target_activation_id=$4 AND seed_target_epoch=$5 AND seed_phase='held_old_source'")
        .bind(marker.operation_id).bind(marker.input_sha256.as_slice()).bind(marker.cut.origin.dataset_id).bind(marker.cut.origin.activation_id).bind(marker.cut.origin.epoch).bind(cut.map(|p|p.txid.to_string())).bind(cut.map(|p|p.seq)).bind(marker.ledger_final_receipt_id).bind(marker.source_sha256.as_slice()).execute(&mut *connection).await.map_err(|_| Closed::Database)?;
    if done.rows_affected() != 1 {
        return Err(Closed::Conflict);
    }
    Ok(())
}

pub(crate) async fn insert_quota(
    connection: &mut PgConnection,
    rows: &[QuotaRow],
) -> Result<(), Closed> {
    if rows.is_empty() {
        return Ok(());
    }
    let value = serde_json::to_value(rows).map_err(|_| Closed::Envelope)?;
    sqlx::query("INSERT INTO journal.quota_usage AS q (organization_id,project_id,env_kind,source_class,bill_class,hour_utc,count,seeded) SELECT (r->'key'->>'organization_id')::uuid,(r->'key'->>'project_id')::uuid,(r->'key'->>'env_kind')::smallint,(r->'key'->>'source_class')::smallint,(r->'key'->>'bill_class')::smallint,(r->'key'->>'hour')::timestamptz,sum((r->>'count')::bigint)::bigint,true FROM jsonb_array_elements($1::jsonb) r GROUP BY 1,2,3,4,5,6 ON CONFLICT (organization_id,project_id,env_kind,source_class,bill_class,hour_utc) DO UPDATE SET count=q.count+EXCLUDED.count")
        .bind(value).execute(&mut *connection).await.map_err(|error| {
            if error.as_database_error().and_then(|error| error.code()).as_deref() == Some("22003") { Closed::CountOverflow } else { Closed::Database }
        })?;
    Ok(())
}

pub(crate) async fn apply(connection: &mut PgConnection, marker: &Marker) -> Result<(), Closed> {
    let cut = marker.cut.position;
    sqlx::query("INSERT INTO journal.sampler_cursor (singleton,dataset_id,activation_id,epoch,txid,seq) VALUES (true,$1,$2,$3,$4::text::xid8,$5) ON CONFLICT (singleton) DO UPDATE SET dataset_id=EXCLUDED.dataset_id,activation_id=EXCLUDED.activation_id,epoch=EXCLUDED.epoch,txid=EXCLUDED.txid,seq=EXCLUDED.seq")
        .bind(marker.target.dataset_id).bind(marker.target.activation_id).bind(marker.target.epoch).bind(cut.map(|p|p.txid.to_string())).bind(cut.map(|p|p.seq)).execute(&mut *connection).await.map_err(|_| Closed::Database)?;
    let done=sqlx::query("UPDATE journal.budget_snapshot SET seed_phase='verified',seeded_epoch=$2 WHERE scope='global' AND seed_op_id=$1 AND seed_phase='final_staged' AND seed_input_sha256=$3 AND seed_cut_txid IS NOT DISTINCT FROM $4::text::xid8 AND seed_cut_seq IS NOT DISTINCT FROM $5 AND seed_target_dataset_id=$6 AND seed_target_activation_id=$7 AND seed_target_epoch=$2 AND seed_old_source_sha256=$8 AND ledger_final_receipt_id=$9")
        .bind(marker.operation_id).bind(marker.target.epoch).bind(marker.input_sha256.as_slice()).bind(cut.map(|p|p.txid.to_string())).bind(cut.map(|p|p.seq)).bind(marker.target.dataset_id).bind(marker.target.activation_id).bind(marker.source_sha256.as_slice()).bind(marker.ledger_final_receipt_id).execute(&mut *connection).await.map_err(|_| Closed::Database)?;
    if done.rows_affected() != 1 {
        return Err(Closed::Conflict);
    }
    Ok(())
}

/// Held → the prior verified marker (or no seed at all), only for this
/// operation's hold over this source and while the old source is still the
/// active generation without a pending operation.
pub(crate) async fn release(
    connection: &mut PgConnection,
    operation: &Operation,
    source: &Receipt,
    prior: Option<&Marker>,
) -> Result<(), Closed> {
    let origin = operation.source.cp_cursor.origin;
    let cut = prior.and_then(|marker| marker.cut.position);
    let done=sqlx::query("UPDATE journal.budget_snapshot SET seed_op_id=$2,seed_phase=$3,seed_target_dataset_id=$4,seed_target_activation_id=$5,seed_target_epoch=$6,seed_old_source_sha256=$7,seed_input_sha256=$8,seed_cut_dataset_id=$9,seed_cut_activation_id=$10,seed_cut_epoch=$11,seed_cut_txid=$12::text::xid8,seed_cut_seq=$13,ledger_final_receipt_id=$14 WHERE scope='global' AND seed_op_id=$1 AND seed_phase='held_old_source' AND seed_old_source_sha256=$15 AND seeded_epoch IS NOT DISTINCT FROM $6 AND (SELECT m.operation_id IS DISTINCT FROM $1 AND m.dataset_id=$16 AND m.activation_id=$17 AND m.epoch=$18 FROM journal.journal_meta m)")
        .bind(operation.operation_id).bind(prior.map(|m| m.operation_id)).bind(prior.map(|_| "verified"))
        .bind(prior.map(|m| m.target.dataset_id)).bind(prior.map(|m| m.target.activation_id)).bind(prior.map(|m| m.target.epoch))
        .bind(prior.map(|m| m.source_sha256.to_vec())).bind(prior.map(|m| m.input_sha256.to_vec()))
        .bind(prior.map(|m| m.cut.origin.dataset_id)).bind(prior.map(|m| m.cut.origin.activation_id)).bind(prior.map(|m| m.cut.origin.epoch))
        .bind(cut.map(|p| p.txid.to_string())).bind(cut.map(|p| p.seq)).bind(prior.map(|m| m.ledger_final_receipt_id))
        .bind(source.envelope.sha256.as_slice()).bind(origin.dataset_id).bind(origin.activation_id).bind(origin.epoch)
        .execute(&mut *connection).await.map_err(|_| Closed::Database)?;
    if done.rows_affected() != 1 {
        return Err(Closed::Conflict);
    }
    Ok(())
}
