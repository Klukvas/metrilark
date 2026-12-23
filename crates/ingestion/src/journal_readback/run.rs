//! One actor invocation: identity checks, the saved inventory, native
//! observations, the verdict and the create-once receipt (stdout).
use super::argv::{ActorPhase, Request};
use super::config::{ActorConfig, NodeSlot};
use super::files::{self, Observation};
use super::inventory::{self, Fork, Item, Manifest, RelationKind};
use super::receipt::{self, Binding, Body, Observed, StoreError};
use super::sql;
use super::verdict::{self, CatalogSet, Inputs};
use crate::journal_lifecycle::LifecycleTimings;
use crate::journal_pg::parse_lsn;
use rustix::fd::OwnedFd;
use sqlx::PgPool;
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use std::collections::BTreeSet;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Fixed exit codes of the command.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Exit {
    Pass = 0,
    Fail = 1,
    Usage = 2,
    Config = 3,
    Identity = 4,
    Unavailable = 5,
    ReceiptConflict = 6,
    NoSpace = 7,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{code}")]
pub struct Refusal {
    pub exit: Exit,
    pub code: &'static str,
}

const fn refuse(exit: Exit, code: &'static str) -> Refusal {
    Refusal { exit, code }
}

const MAINT: &str = "journal_maint";

/// A successful run: the receipt bytes and whether the verdict passed.
#[derive(Debug)]
pub struct Outcome {
    pub receipt: Vec<u8>,
    pub passed: bool,
}

struct Node {
    pgdata: OwnedFd,
    socket_port: u16,
    postmaster_start: i64,
    system_identifier: u64,
}

fn open_node(config: &ActorConfig, euid: u32) -> Result<Node, Refusal> {
    let pgdata =
        files::open_directory(&config.pgdata).map_err(|_| refuse(Exit::Identity, "pgdata_path"))?;
    let (owner, mode) =
        files::directory_owner_mode(&pgdata).map_err(|_| refuse(Exit::Identity, "pgdata_path"))?;
    if owner != euid {
        return Err(refuse(Exit::Identity, "euid_not_pgdata_owner"));
    }
    if mode != 0o700 && mode != 0o750 {
        return Err(refuse(Exit::Identity, "pgdata_mode"));
    }
    let pid = files::read_child(&pgdata, "postmaster.pid", 4096)
        .map_err(|_| refuse(Exit::Identity, "postmaster_pid"))?;
    let pid = String::from_utf8(pid).map_err(|_| refuse(Exit::Identity, "postmaster_pid"))?;
    let lines: Vec<&str> = pid.lines().collect();
    let (Some(start), Some(port), Some(socket)) = (lines.get(2), lines.get(3), lines.get(4)) else {
        return Err(refuse(Exit::Identity, "postmaster_pid"));
    };
    if *socket != config.socket_dir.to_string_lossy() {
        return Err(refuse(Exit::Identity, "socket_dir"));
    }
    let global = files::open_child_directory(&pgdata, "global")
        .map_err(|_| refuse(Exit::Identity, "pg_control"))?;
    let control = files::read_child(&global, "pg_control", 8192)
        .map_err(|_| refuse(Exit::Identity, "pg_control"))?;
    let identifier: [u8; 8] = control
        .get(..8)
        .and_then(|bytes| bytes.try_into().ok())
        .ok_or(refuse(Exit::Identity, "pg_control"))?;
    Ok(Node {
        socket_port: port
            .trim()
            .parse()
            .map_err(|_| refuse(Exit::Identity, "postmaster_pid"))?,
        postmaster_start: start
            .trim()
            .parse()
            .map_err(|_| refuse(Exit::Identity, "postmaster_pid"))?,
        system_identifier: u64::from_ne_bytes(identifier),
        pgdata,
    })
}

fn parse_items(rows: &[sql::ExportRow]) -> Result<Vec<Item>, Refusal> {
    let bad = refuse(Exit::Identity, "inventory_shape");
    let oid = |value: Option<i64>| value.and_then(|v| u32::try_from(v).ok()).ok_or(bad);
    rows.iter()
        .filter(|row| row.row_kind == "item")
        .map(|row| {
            Ok(Item {
                item_no: row.item_no.ok_or(bad)?,
                leaf_oid: oid(row.leaf_oid)?,
                relation_oid: oid(row.relation_oid)?,
                kind: row
                    .relation_kind
                    .as_deref()
                    .and_then(RelationKind::parse)
                    .ok_or(bad)?,
                tablespace_oid: oid(row.tablespace_oid)?,
                relfilenode: oid(row.relfilenode)?,
                fork: row.fork.as_deref().and_then(Fork::parse).ok_or(bad)?,
                segment: row.segment.filter(|s| *s >= 0).ok_or(bad)?,
                size_bytes: row.size_bytes.ok_or(bad)?,
                allocated_bytes: row.allocated_bytes.ok_or(bad)?,
            })
        })
        .collect()
}

async fn connect(config: &ActorConfig, node: &Node) -> Result<PgPool, Refusal> {
    let options = PgConnectOptions::new()
        .socket(&config.socket_dir)
        .port(node.socket_port)
        .username(MAINT)
        .database(&config.database);
    PgPoolOptions::new()
        .max_connections(1)
        .acquire_timeout(Duration::from_secs(5))
        .connect_with(options)
        .await
        .map_err(|_| refuse(Exit::Unavailable, "sql_connect"))
}

fn check_role(
    phase: ActorPhase,
    config: &ActorConfig,
    session: &sql::Session,
    manifest: &Manifest,
) -> Result<(), Refusal> {
    let active = NodeSlot::parse(&manifest.bootstrap.active_slot)
        .ok_or(refuse(Exit::Identity, "active_slot"))?;
    if phase.on_standby() {
        if !session.in_recovery || config.node_slot == active {
            return Err(refuse(Exit::Identity, "not_the_standby"));
        }
    } else if session.in_recovery
        || config.node_slot != active
        || config.node_incarnation != manifest.bootstrap.incarnation
    {
        return Err(refuse(Exit::Identity, "not_the_primary"));
    }
    Ok(())
}

async fn wait_replay(pool: &PgPool, fence: Option<u64>) -> Result<(bool, Option<String>), Refusal> {
    let fence = fence.ok_or(refuse(Exit::Identity, "fence_missing"))?;
    let budget = LifecycleTimings::from_environment()
        .map_err(|code| refuse(Exit::Config, code))?
        .standby;
    let deadline = tokio::time::Instant::now() + budget;
    loop {
        let replay = sql::replay_lsn(pool)
            .await
            .map_err(|_| refuse(Exit::Unavailable, "sql_replay"))?;
        if replay
            .as_deref()
            .and_then(parse_lsn)
            .is_some_and(|lsn| lsn >= fence)
        {
            return Ok((true, replay));
        }
        if tokio::time::Instant::now() >= deadline {
            return Ok((false, replay));
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

fn catalog_set(rows: &[(i64, String, i64)]) -> Result<CatalogSet, Refusal> {
    let bad = refuse(Exit::Identity, "catalog_shape");
    rows.iter()
        .map(|(relation, kind, filenode)| {
            Ok((
                u32::try_from(*relation).map_err(|_| bad)?,
                RelationKind::parse(kind).ok_or(bad)?,
                u32::try_from(*filenode).map_err(|_| bad)?,
            ))
        })
        .collect()
}

/// The whole run after argv/config: never writes anything but the receipt.
pub async fn actor(request: Request, config: &ActorConfig, euid: u32) -> Result<Outcome, Refusal> {
    let node = open_node(config, euid)?;
    let pool = connect(config, &node).await?;
    let session = sql::session(&pool)
        .await
        .map_err(|_| refuse(Exit::Unavailable, "sql_session"))?;
    if session.session_user != MAINT || session.postmaster_start_epoch != node.postmaster_start {
        return Err(refuse(Exit::Identity, "sql_session_not_this_pgdata"));
    }
    if session.system_identifier != node.system_identifier.to_string() {
        return Err(refuse(Exit::Identity, "system_identifier"));
    }
    let rows = sql::export(&pool, request.operation_id, request.phase.export_phase())
        .await
        .map_err(|error| match sql::sqlstate(&error).as_deref() {
            // The phase does not match the operation state (e.g. post-DROP before DROP).
            Some("MR009") => refuse(Exit::Identity, "phase_state"),
            _ => refuse(Exit::Unavailable, "sql_export"),
        })?;
    let header = rows
        .iter()
        .find(|row| row.row_kind == "manifest")
        .and_then(|row| row.header.as_deref())
        .ok_or(refuse(Exit::Identity, "unknown_operation"))?;
    let manifest =
        Manifest::from_header(header).map_err(|_| refuse(Exit::Identity, "manifest_header"))?;
    let items = parse_items(&rows)?;
    // Replicated catalog fact (S2 bootstrap receipt) against this node's pg_control.
    if manifest.bootstrap.system_identifier != node.system_identifier.to_string() {
        return Err(refuse(Exit::Identity, "system_identifier"));
    }
    if i64::from(manifest.database_oid) != session.database_oid {
        return Err(refuse(Exit::Identity, "database_oid"));
    }
    check_role(request.phase, config, &session, &manifest)?;
    inventory::verify(&manifest, &items).map_err(|code| refuse(Exit::Identity, code))?;
    let fence = manifest.fence_lsn.as_deref().and_then(parse_lsn);
    let (replay_reached, replay_lsn) = if request.phase.on_standby() {
        wait_replay(&pool, fence).await?
    } else {
        (false, None)
    };
    let catalog = if request.phase == ActorPhase::PreDrop {
        let leaves = [
            i64::from(manifest.event_key_leaf_oid),
            i64::from(manifest.business_key_leaf_oid),
        ];
        let rows = sql::catalog(&pool, &leaves)
            .await
            .map_err(|_| refuse(Exit::Unavailable, "sql_catalog"))?;
        Some(catalog_set(&rows)?)
    } else {
        None
    };
    let checkpoint = if request.phase == ActorPhase::Tombstone {
        Some(
            sql::checkpoints(&pool)
                .await
                .map_err(|_| refuse(Exit::Unavailable, "sql_checkpoints"))?,
        )
    } else {
        None
    };
    pool.close().await;
    let base = files::open_child_directory(&node.pgdata, "base")
        .map_err(|_| refuse(Exit::Identity, "base_path"))?;
    let database = files::open_child_directory(&base, manifest.database_oid.to_string())
        .map_err(|_| refuse(Exit::Identity, "database_path"))?;
    let observations = items
        .iter()
        .map(|item| files::observe(&database, &item.file_name()))
        .collect::<Result<Vec<Observation>, _>>()
        .map_err(|_| refuse(Exit::Unavailable, "stat_error"))?;
    let filenodes: BTreeSet<u32> = items.iter().map(|item| item.relfilenode).collect();
    let names: BTreeSet<String> = items.iter().map(Item::file_name).collect();
    let extra_paths: BTreeSet<String> =
        files::list(&database, |name| inventory::belongs_to(name, &filenodes))
            .map_err(|_| refuse(Exit::Unavailable, "dir_read"))?
            .into_iter()
            .filter(|name| !names.contains(name))
            .collect();
    let decided = verdict::classify(
        request.phase,
        &Inputs {
            manifest: &manifest,
            items: &items,
            observations: &observations,
            extra_paths: &extra_paths,
            catalog: catalog.as_ref(),
            replay_reached,
        },
    );
    let binding = Binding {
        operation_id: request.operation_id,
        phase: request.phase,
        node_slot: config.node_slot,
        manifest_sha256: manifest.manifest_sha256.clone(),
        fence_lsn: manifest.fence_lsn.clone(),
    };
    let body = Body {
        node_incarnation: config.node_incarnation,
        system_identifier: node.system_identifier.to_string(),
        pgdata: config.pgdata.to_string_lossy().into_owned(),
        database_oid: manifest.database_oid,
        inventory_count: manifest.inventory_count,
        replay_lsn,
        observations: items
            .iter()
            .zip(&observations)
            .map(|(item, observation)| Observed {
                item_no: item.item_no,
                path: item.relative_path(manifest.database_oid),
                observation: *observation,
            })
            .collect(),
        extra_paths: extra_paths
            .into_iter()
            .map(|name| format!("base/{}/{name}", manifest.database_oid))
            .collect(),
        checkpoint,
        passed: decided.passed,
        code: decided.code,
        observed_at_us: SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| i64::try_from(d.as_micros()).unwrap_or(i64::MAX)),
        timings: LifecycleTimings::from_environment()
            .map_err(|code| refuse(Exit::Config, code))?
            .label(),
    };
    let directory = receipts_directory(config, euid)?;
    let stored = receipt::store_once(&directory, &binding, &receipt::render(&binding, &body))
        .map_err(|error| match error {
            StoreError::Conflict => refuse(Exit::ReceiptConflict, "receipt_conflict"),
            StoreError::NoSpace => refuse(Exit::NoSpace, "no_space"),
            StoreError::Io(code) => refuse(Exit::Unavailable, code),
        })?;
    // A returned existing receipt carries its own (earlier) verdict.
    let passed = serde_json::from_slice::<serde_json::Value>(&stored)
        .ok()
        .and_then(|value| {
            value
                .get("verdict")
                .and_then(|v| v.as_str())
                .map(|v| v == "pass")
        })
        .unwrap_or(false);
    Ok(Outcome {
        receipt: stored,
        passed,
    })
}

fn receipts_directory(config: &ActorConfig, euid: u32) -> Result<OwnedFd, Refusal> {
    let directory = files::open_directory(&config.receipts_dir)
        .map_err(|_| refuse(Exit::Config, "receipts_dir"))?;
    let (owner, mode) = files::directory_owner_mode(&directory)
        .map_err(|_| refuse(Exit::Config, "receipts_dir"))?;
    if owner != euid || mode != 0o700 {
        return Err(refuse(Exit::Config, "receipts_dir_owner_mode"));
    }
    Ok(directory)
}
