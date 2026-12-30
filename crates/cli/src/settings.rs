//! Each command loads only its dedicated identity, independently of runtime pool settings.

use config::{Config, ConfigError, Environment, File, FileFormat, Map};
use metrilark_core::config::{
    ClickHouseSettings, DEFAULTS_TOML, ExportsSettings, LifecycleCopySettings, PostgresSettings,
};
use metrilark_core::deploy::DeployEnv;
use metrilark_ingestion::journal_guard::Textfile;
use secrecy::ExposeSecret;
use std::net::{Ipv4Addr, SocketAddr};
use std::path::PathBuf;

mod nodes;
pub use nodes::{NodesSettings, env_name, load_fencing_provider, load_nodes};

pub fn load() -> Result<PostgresSettings, &'static str> {
    let settings: PostgresSettings = Config::builder()
        .add_source(File::from_str(
            include_str!("migration.toml"),
            FileFormat::Toml,
        ))
        // Never try_parsing: numeric-looking passwords must remain strings.
        .add_source(
            Environment::with_prefix("METRILARK__MIGRATION_DB")
                .prefix_separator("__")
                .separator("__"),
        )
        .build()
        .and_then(Config::try_deserialize)
        .map_err(|_| "migration_configuration_invalid")?;
    if settings.host.trim().is_empty()
        || settings.user.trim().is_empty()
        || settings.database.trim().is_empty()
        || settings.port == 0
        || !(1..=100).contains(&settings.max_connections)
        || !(100..=60_000).contains(&settings.acquire_timeout_ms)
    {
        return Err("migration_configuration_invalid");
    }
    // Resolved here, once, before runtime creation: the file may be a pipe
    // (/dev/stdin of a one-shot container), empty on a second read.
    let password = settings
        .password("migration_db")
        .map_err(|_| "migration_credentials_invalid")?;
    Ok(PostgresSettings {
        password: Some(password),
        password_file: None,
        ..settings
    })
}

/// Separate journal migration identity; CP and application settings are ignored.
pub fn load_journal() -> Result<PostgresSettings, &'static str> {
    let settings: PostgresSettings = Config::builder()
        .add_source(File::from_str(
            include_str!("migration.toml"),
            FileFormat::Toml,
        ))
        .add_source(File::from_str(
            "database = \"metrilark-journal\"",
            FileFormat::Toml,
        ))
        .add_source(
            Environment::with_prefix("METRILARK__JOURNAL_MIGRATION_DB")
                .prefix_separator("__")
                .separator("__"),
        )
        .build()
        .and_then(Config::try_deserialize)
        .map_err(|_| "journal_migration_configuration_invalid")?;
    if settings.host.trim().is_empty()
        || settings.user.trim().is_empty()
        || settings.database.trim().is_empty()
        || settings.port == 0
        || !(1..=100).contains(&settings.max_connections)
        || !(100..=60_000).contains(&settings.acquire_timeout_ms)
    {
        return Err("journal_migration_configuration_invalid");
    }
    // Once, as in `load`.
    let password = settings
        .password("journal_migration_db")
        .map_err(|_| "journal_migration_credentials_invalid")?;
    Ok(PostgresSettings {
        password: Some(password),
        password_file: None,
        ..settings
    })
}

/// ClickHouse migration admin. Uses METRILARK__CLICKHOUSE__* (compose maps the
/// migration password onto METRILARK__CLICKHOUSE__PASSWORD for probes and DDL).
pub fn load_clickhouse() -> Result<ClickHouseSettings, &'static str> {
    let settings: ClickHouseSettings = Config::builder()
        .add_source(File::from_str(
            include_str!("clickhouse_migration.toml"),
            FileFormat::Toml,
        ))
        .add_source(
            Environment::with_prefix("METRILARK__CLICKHOUSE")
                .prefix_separator("__")
                .separator("__"),
        )
        .build()
        .and_then(Config::try_deserialize)
        .map_err(|_| "clickhouse_migration_configuration_invalid")?;
    if settings.user.trim().is_empty() || settings.database.trim().is_empty() {
        return Err("clickhouse_migration_configuration_invalid");
    }
    // Once, as in `load`.
    let password = settings
        .password()
        .map_err(|_| "clickhouse_migration_credentials_invalid")?;
    Ok(ClickHouseSettings {
        password: Some(password),
        password_file: None,
        ..settings
    })
}

/// ClickHouse `reprocess` login for `metrilark quarantine reprocess`.
/// Password lives only on the operator host (ADR-0006 §9 / data-model).
///
/// Only `METRILARK__CLICKHOUSE_REPROCESS__*` (including `*_PASSWORD_FILE`).
/// No DEV / `METRILARK__CLICKHOUSE__*` fallbacks in a working build.
pub fn load_clickhouse_reprocess() -> Result<ClickHouseSettings, &'static str> {
    let mut settings: ClickHouseSettings = Config::builder()
        .add_source(File::from_str(
            include_str!("clickhouse_reprocess.toml"),
            FileFormat::Toml,
        ))
        .add_source(
            Environment::with_prefix("METRILARK__CLICKHOUSE_REPROCESS")
                .prefix_separator("__")
                .separator("__"),
        )
        .build()
        .and_then(Config::try_deserialize)
        .map_err(|_| "clickhouse_reprocess_configuration_invalid")?;
    // Never honour a different USER from the environment.
    settings.user = "reprocess".to_owned();
    if settings.database.trim().is_empty() || settings.url.expose_secret().trim().is_empty() {
        return Err("clickhouse_reprocess_configuration_invalid");
    }
    settings
        .password_named("clickhouse_reprocess")
        .map_err(|_| "clickhouse_reprocess_credentials_invalid")?;
    Ok(settings)
}

/// ClickHouse `maint` login for the registry pass of `metrilark ch restore`
/// (ADR-0006 §10 step 3): only `METRILARK__CLICKHOUSE_MAINT__*`, USER always
/// `maint`.
pub fn load_clickhouse_maint() -> Result<ClickHouseSettings, &'static str> {
    let mut settings: ClickHouseSettings = Config::builder()
        .add_source(File::from_str(
            include_str!("clickhouse_maint.toml"),
            FileFormat::Toml,
        ))
        .add_source(
            Environment::with_prefix("METRILARK__CLICKHOUSE_MAINT")
                .prefix_separator("__")
                .separator("__"),
        )
        .build()
        .and_then(Config::try_deserialize)
        .map_err(|_| "clickhouse_maint_configuration_invalid")?;
    settings.user = "maint".to_owned();
    if settings.database.trim().is_empty() || settings.url.expose_secret().trim().is_empty() {
        return Err("clickhouse_maint_configuration_invalid");
    }
    settings
        .password_named("clickhouse_maint")
        .map_err(|_| "clickhouse_maint_credentials_invalid")?;
    Ok(settings)
}

/// Dedicated operator credentials; migration/service/journal settings are never read.
///
/// Only `METRILARK__OPERATOR_DB__*` (including `*_PASSWORD_FILE`). USER is always
/// forced to `cp_operator_cli`. No `METRILARK__CONTROL_DB__*` fallback.
pub fn load_operator() -> Result<PostgresSettings, &'static str> {
    load_forced_login(&ForcedLogin {
        prefix: "METRILARK__OPERATOR_DB",
        user: "cp_operator_cli",
        section: "operator_db",
        invalid: "operator_configuration_invalid",
        credentials_invalid: "operator_credentials_invalid",
    })
}

/// `metrilark registry run`: the worker's own collector login, so the pass
/// writes exactly what its hourly pass writes. Only `METRILARK__COLLECTOR_DB__*`;
/// USER is always forced to `cp_collector`.
pub fn load_collector() -> Result<PostgresSettings, &'static str> {
    load_forced_login(&ForcedLogin {
        prefix: "METRILARK__COLLECTOR_DB",
        user: "cp_collector",
        section: "collector_db",
        invalid: "collector_configuration_invalid",
        credentials_invalid: "collector_credentials_invalid",
    })
}

/// `metrilark maintenance` and `auth revoke-all|expire-tokens` (4-07 S10),
/// later `failover`, `restore` and `registry reconcile`: only
/// `METRILARK__FAILOVER_DB__*`, USER always `cp_failover`. The password lives
/// only on the operator host and `pg_hba` admits only its address (4-07 S3);
/// no service reads this section.
pub fn load_failover() -> Result<PostgresSettings, &'static str> {
    load_forced_login(&FAILOVER_LOGIN)
}

/// The `cp_restore` login of the restore steps that load the ledger archive
/// (ADR-0008 п. 14): only `METRILARK__RESTORE_DB__*`, USER always
/// `cp_restore`, operator host only like `cp_failover`.
pub fn load_restore() -> Result<PostgresSettings, &'static str> {
    load_forced_login(&RESTORE_LOGIN)
}

const FAILOVER_LOGIN: ForcedLogin = ForcedLogin {
    prefix: "METRILARK__FAILOVER_DB",
    user: "cp_failover",
    section: "failover_db",
    invalid: "failover_configuration_invalid",
    credentials_invalid: "failover_credentials_invalid",
};

const RESTORE_LOGIN: ForcedLogin = ForcedLogin {
    prefix: "METRILARK__RESTORE_DB",
    user: "cp_restore",
    section: "restore_db",
    invalid: "restore_configuration_invalid",
    credentials_invalid: "restore_credentials_invalid",
};

/// The journal `failover` login of `metrilark backup manifest done` (4-07
/// S7): only `METRILARK__JOURNAL_FAILOVER_DB__*`, USER always `failover`;
/// S4's SELECT grants on the journal positions.
pub fn load_journal_failover() -> Result<PostgresSettings, &'static str> {
    load_forced_login(&JOURNAL_FAILOVER_LOGIN)
}

const JOURNAL_FAILOVER_LOGIN: ForcedLogin = ForcedLogin {
    prefix: "METRILARK__JOURNAL_FAILOVER_DB",
    user: "failover",
    section: "journal_failover_db",
    invalid: "journal_failover_configuration_invalid",
    credentials_invalid: "journal_failover_credentials_invalid",
};

/// The journal `worker_reader` login of `restore run` step 12 after replay
/// (4-07 S23b): the day builder takes the processing leader key with it, as
/// in the worker. The worker's own `METRILARK__JOURNAL_WORKER_DB__*` section,
/// USER always `worker_reader`; the worker must be stopped, or the key is held.
pub fn load_journal_worker() -> Result<PostgresSettings, &'static str> {
    load_forced_login(&JOURNAL_WORKER_LOGIN)
}

const JOURNAL_WORKER_LOGIN: ForcedLogin = ForcedLogin {
    prefix: "METRILARK__JOURNAL_WORKER_DB",
    user: "worker_reader",
    section: "journal_worker_db",
    invalid: "journal_worker_configuration_invalid",
    credentials_invalid: "journal_worker_credentials_invalid",
};

/// The journal `journal_maint` login of `restore verify` (4-07 S23a): the
/// worker's own `METRILARK__JOURNAL_MAINT_DB__*` section, USER always
/// `journal_maint`, read here only to count a deleted entity's journal rows
/// the way the deletion verifier does.
pub fn load_journal_maint() -> Result<PostgresSettings, &'static str> {
    load_forced_login(&JOURNAL_MAINT_LOGIN)
}

const JOURNAL_MAINT_LOGIN: ForcedLogin = ForcedLogin {
    prefix: "METRILARK__JOURNAL_MAINT_DB",
    user: "journal_maint",
    section: "journal_maint_db",
    invalid: "journal_maint_configuration_invalid",
    credentials_invalid: "journal_maint_credentials_invalid",
};

/// The `exports` bucket of `restore verify` (4-07 S23a): the worker's and
/// the API's `METRILARK__EXPORTS__*` and `METRILARK__ENV`; the bucket is only
/// listed.
pub fn load_exports() -> Result<(ExportsSettings, Option<DeployEnv>), &'static str> {
    const INVALID: &str = "exports_configuration_invalid";
    let exports: ExportsSettings = Config::builder()
        .add_source(
            Environment::with_prefix("METRILARK__EXPORTS")
                .prefix_separator("__")
                .separator("__"),
        )
        .build()
        .and_then(Config::try_deserialize)
        .map_err(|_| INVALID)?;
    Ok((exports, deploy_env(INVALID)?))
}

/// The suppression list key of `metrilark email unsuppress` (4-08 S15): the
/// API's own `METRILARK__AUTH__SUPPRESSION_KEY__FILE`, from a file only, so
/// the key never sits in the operator's environment. No other auth secret
/// is read: the list needs only this key, never the master key.
pub fn load_suppression_key() -> Result<secrecy::SecretString, &'static str> {
    let file = std::env::var_os("METRILARK__AUTH__SUPPRESSION_KEY__FILE")
        .map(PathBuf::from)
        .ok_or("suppression_key_invalid")?;
    metrilark_core::secret::resolve("auth.suppression_key", None, Some(&file))
        .map_err(|_| "suppression_key_invalid")
}

/// One login whose USER the environment cannot change.
struct ForcedLogin {
    prefix: &'static str,
    user: &'static str,
    section: &'static str,
    invalid: &'static str,
    credentials_invalid: &'static str,
}

fn load_forced_login(login: &ForcedLogin) -> Result<PostgresSettings, &'static str> {
    load_forced_login_from(login, None)
}

fn load_forced_login_from(
    login: &ForcedLogin,
    source: Option<Map<String, String>>,
) -> Result<PostgresSettings, &'static str> {
    forced_login_settings(login, source, None)
}

/// Step 15 holds the original journal snapshot while reading a fresh one.
/// Only this check needs two pooled connections. The leader is detached.
pub fn load_retained_journal() -> Result<PostgresSettings, &'static str> {
    retained_journal_from(None)
}

fn retained_journal_from(
    source: Option<Map<String, String>>,
) -> Result<PostgresSettings, &'static str> {
    let settings =
        forced_login_settings(&JOURNAL_FAILOVER_LOGIN, source, Some("max_connections = 2"))?;
    if settings.max_connections < 2 {
        return Err("journal_failover_configuration_invalid");
    }
    Ok(settings)
}

fn forced_login_settings(
    login: &ForcedLogin,
    source: Option<Map<String, String>>,
    defaults: Option<&'static str>,
) -> Result<PostgresSettings, &'static str> {
    let builder = Config::builder()
        .add_source(File::from_str(
            include_str!("migration.toml"),
            FileFormat::Toml,
        ))
        .set_override("user", login.user)
        .map_err(|_| login.invalid)?;
    let builder = match defaults {
        Some(text) => builder.add_source(File::from_str(text, FileFormat::Toml)),
        None => builder,
    };
    let mut settings: PostgresSettings = builder
        .add_source(
            Environment::with_prefix(login.prefix)
                .prefix_separator("__")
                .separator("__")
                .source(source),
        )
        .build()
        .and_then(Config::try_deserialize)
        .map_err(|_| login.invalid)?;
    if settings.host.trim().is_empty()
        || settings.database.trim().is_empty()
        || settings.user != login.user
        || settings.port == 0
        || !(1..=100).contains(&settings.max_connections)
        || !(100..=60_000).contains(&settings.acquire_timeout_ms)
    {
        return Err(login.invalid);
    }
    // The only read, as in `load`: /dev/stdin is empty on a second one.
    let password = settings.password(login.section);
    settings.password = Some(password.map_err(|_| login.credentials_invalid)?);
    settings.password_file = None;
    Ok(settings)
}

/// The `lifecycle/` copy of `metrilark lifecycle cancel`: only
/// `METRILARK__LIFECYCLE_COPY__*` and `METRILARK__ENV`, which decides whether
/// the keys must come from files (ADR-0009). The client checks the values.
pub fn load_lifecycle_copy() -> Result<(LifecycleCopySettings, Option<DeployEnv>), &'static str> {
    load_bucket(
        "METRILARK__LIFECYCLE_COPY",
        "lifecycle_copy_configuration_invalid",
    )
}

/// The buckets of `metrilark backup manifest` (4-07 S7): the evidence bucket
/// from `METRILARK__BACKUP_EVIDENCE__*`, the copy's own bucket from
/// `METRILARK__BACKUP_SOURCE__*`; same keys as the lifecycle copy.
pub fn load_backup_buckets() -> Result<
    (
        LifecycleCopySettings,
        LifecycleCopySettings,
        Option<DeployEnv>,
    ),
    &'static str,
> {
    let (evidence, env) = load_bucket(
        "METRILARK__BACKUP_EVIDENCE",
        "backup_evidence_configuration_invalid",
    )?;
    let (source, _) = load_bucket(
        "METRILARK__BACKUP_SOURCE",
        "backup_source_configuration_invalid",
    )?;
    Ok((evidence, source, env))
}

pub(crate) fn load_bucket(
    prefix: &str,
    invalid: &'static str,
) -> Result<(LifecycleCopySettings, Option<DeployEnv>), &'static str> {
    let copy: LifecycleCopySettings = Config::builder()
        .add_source(
            Environment::with_prefix(prefix)
                .prefix_separator("__")
                .separator("__"),
        )
        .build()
        .and_then(Config::try_deserialize)
        .map_err(|_| invalid)?;
    Ok((copy, deploy_env(invalid)?))
}

/// `METRILARK__ENV`, which decides whether bucket keys must come from files.
pub fn deploy_env(invalid: &'static str) -> Result<Option<DeployEnv>, &'static str> {
    let rest = Config::builder()
        .add_source(Environment::with_prefix("METRILARK").prefix_separator("__"))
        .build()
        .map_err(|_| invalid)?;
    match rest.get::<DeployEnv>("env") {
        Ok(env) => Ok(Some(env)),
        Err(ConfigError::NotFound(_)) => Ok(None),
        Err(_) => Err(invalid),
    }
}

/// ClickHouse `worker` login of `metrilark registry run`, the one the worker's
/// registry pass reads with. Only `METRILARK__CLICKHOUSE_WORKER__*`: in this
/// binary `METRILARK__CLICKHOUSE__*` names the migration admin. USER is always
/// forced to `worker`.
pub fn load_clickhouse_worker() -> Result<ClickHouseSettings, &'static str> {
    let mut settings: ClickHouseSettings = Config::builder()
        .set_default("url", "")
        .and_then(|builder| builder.set_default("user", "worker"))
        .and_then(|builder| builder.set_default("database", "metrilark"))
        .map_err(|_| "clickhouse_worker_configuration_invalid")?
        .add_source(
            Environment::with_prefix("METRILARK__CLICKHOUSE_WORKER")
                .prefix_separator("__")
                .separator("__"),
        )
        .build()
        .and_then(Config::try_deserialize)
        .map_err(|_| "clickhouse_worker_configuration_invalid")?;
    // Never honour a different USER from the environment.
    settings.user = "worker".to_owned();
    if settings.database.trim().is_empty() || settings.url.expose_secret().trim().is_empty() {
        return Err("clickhouse_worker_configuration_invalid");
    }
    settings
        .password_named("clickhouse_worker")
        .map_err(|_| "clickhouse_worker_credentials_invalid")?;
    Ok(settings)
}

/// The worker's checkpoint stream for `restore verify` (4-07 S23a): the
/// shipped `processing.stream` default overridden by
/// `METRILARK__PROCESSING__STREAM`, the sources the worker's settings read.
pub fn load_checkpoint_stream() -> Result<String, &'static str> {
    const INVALID: &str = "checkpoint_stream_configuration_invalid";
    let stream: String = Config::builder()
        .add_source(File::from_str(DEFAULTS_TOML, FileFormat::Toml))
        .add_source(
            Environment::with_prefix("METRILARK")
                .prefix_separator("__")
                .separator("__"),
        )
        .build()
        .and_then(|config| config.get::<String>("processing.stream"))
        .map_err(|_| INVALID)?;
    if stream.trim().is_empty() {
        return Err(INVALID);
    }
    Ok(stream)
}

/// ClickHouse `builder` login of `restore verify` (4-07 S23a), the one the
/// worker's day builder reads `agg_day`, `agg_dim_daily` and raw with. Only
/// `METRILARK__CLICKHOUSE_BUILDER__*`, USER always `builder`.
pub fn load_clickhouse_builder() -> Result<ClickHouseSettings, &'static str> {
    const INVALID: &str = "clickhouse_builder_configuration_invalid";
    let mut settings: ClickHouseSettings = Config::builder()
        .set_default("url", "")
        .and_then(|builder| builder.set_default("user", "builder"))
        .and_then(|builder| builder.set_default("database", "metrilark"))
        .map_err(|_| INVALID)?
        .add_source(
            Environment::with_prefix("METRILARK__CLICKHOUSE_BUILDER")
                .prefix_separator("__")
                .separator("__"),
        )
        .build()
        .and_then(Config::try_deserialize)
        .map_err(|_| INVALID)?;
    // Never honour a different USER from the environment.
    settings.user = "builder".to_owned();
    if settings.database.trim().is_empty() || settings.url.expose_secret().trim().is_empty() {
        return Err(INVALID);
    }
    settings
        .password_named("clickhouse_builder")
        .map_err(|_| "clickhouse_builder_credentials_invalid")?;
    Ok(settings)
}

/// `metrilark journal-guard`: the actual `journal_guard` LOGIN on the local
/// journal-pg node, the mount of its PGDATA volume, its ops listener and
/// `METRILARK__ENV` (G-26: a `test-hooks` build refuses production or an
/// unset environment).
#[derive(Debug)]
pub struct JournalGuardSettings {
    pub db: PostgresSettings,
    pub pgdata_path: PathBuf,
    pub ops_listen_addr: SocketAddr,
    /// `METRILARK__JOURNAL_GUARD__METRICS_TEXTFILE` + `…__METRICS_SLOT`
    /// (4-08 S5b): where a guard without network writes its gauges.
    pub metrics_textfile: Option<Textfile>,
    pub env: Option<DeployEnv>,
}

/// `/metrics` of the guard (4-08 D-4): loopback only unless set otherwise;
/// the services hold 9180-9183.
pub const JOURNAL_GUARD_OPS_ADDR: SocketAddr =
    SocketAddr::new(std::net::IpAddr::V4(Ipv4Addr::LOCALHOST), 9184);

pub fn load_journal_guard() -> Result<JournalGuardSettings, &'static str> {
    load_journal_guard_from(None)
}

/// `source`: the environment to read; `None` is the process environment.
fn load_journal_guard_from(
    source: Option<Map<String, String>>,
) -> Result<JournalGuardSettings, &'static str> {
    let db = journal_guard_db(source.clone())?;
    let rest = Config::builder()
        .add_source(
            Environment::with_prefix("METRILARK")
                .prefix_separator("__")
                .separator("__")
                .source(source),
        )
        .build()
        .map_err(|_| "journal_guard_configuration_invalid")?;
    let pgdata_path = rest
        .get_string("journal_guard.pgdata_path")
        .map(PathBuf::from)
        .map_err(|_| "journal_guard_configuration_invalid")?;
    if !pgdata_path.is_absolute() {
        return Err("journal_guard_configuration_invalid");
    }
    let ops_listen_addr = match rest.get_string("journal_guard.ops_listen_addr") {
        Ok(text) => text
            .parse()
            .map_err(|_| "journal_guard_configuration_invalid")?,
        Err(ConfigError::NotFound(_)) => JOURNAL_GUARD_OPS_ADDR,
        Err(_) => return Err("journal_guard_configuration_invalid"),
    };
    let metrics_textfile = metrics_textfile(&rest)?;
    let env = match rest.get::<DeployEnv>("env") {
        Ok(env) => Some(env),
        Err(ConfigError::NotFound(_)) => None,
        Err(_) => return Err("journal_guard_configuration_invalid"),
    };
    Ok(JournalGuardSettings {
        db,
        pgdata_path,
        ops_listen_addr,
        metrics_textfile,
        env,
    })
}

/// Both keys or neither: the slot is the label that keeps the two guards of a
/// node apart in node_exporter, so a file without it is refused.
fn metrics_textfile(rest: &Config) -> Result<Option<Textfile>, &'static str> {
    let optional = |key: &str| match rest.get_string(key) {
        Ok(value) => Ok(Some(value)),
        Err(ConfigError::NotFound(_)) => Ok(None),
        Err(_) => Err("journal_guard_configuration_invalid"),
    };
    match (
        optional("journal_guard.metrics_textfile")?,
        optional("journal_guard.metrics_slot")?,
    ) {
        (None, None) => Ok(None),
        (Some(path), Some(slot)) => Textfile::new(PathBuf::from(path), &slot)
            .map(Some)
            .map_err(|_| "journal_guard_configuration_invalid"),
        _ => Err("journal_guard_configuration_invalid"),
    }
}

fn journal_guard_db(source: Option<Map<String, String>>) -> Result<PostgresSettings, &'static str> {
    let db: PostgresSettings = Config::builder()
        .add_source(File::from_str(
            include_str!("migration.toml"),
            FileFormat::Toml,
        ))
        .add_source(File::from_str(
            "database = \"metrilark-journal\"",
            FileFormat::Toml,
        ))
        .set_override("user", "journal_guard")
        .map_err(|_| "journal_guard_configuration_invalid")?
        .add_source(
            Environment::with_prefix("METRILARK__JOURNAL_GUARD_DB")
                .prefix_separator("__")
                .separator("__")
                .source(source),
        )
        .build()
        .and_then(Config::try_deserialize)
        .map_err(|_| "journal_guard_configuration_invalid")?;
    // One session: observations, switches and the reaper run in sequence.
    if db.host.trim().is_empty()
        || db.database.trim().is_empty()
        || db.user != "journal_guard"
        || db.port == 0
        || db.max_connections != 1
        || !(100..=60_000).contains(&db.acquire_timeout_ms)
    {
        return Err("journal_guard_configuration_invalid");
    }
    db.password("journal_guard_db")
        .map_err(|_| "journal_guard_credentials_invalid")?;
    Ok(db)
}

#[cfg(test)]
mod tests {
    use super::{
        FAILOVER_LOGIN, JOURNAL_GUARD_OPS_ADDR, RESTORE_LOGIN, load_forced_login_from,
        load_journal_guard_from,
    };
    use config::Map;
    use metrilark_core::deploy::DeployEnv;

    fn environment(extra: &[(&str, &str)]) -> Map<String, String> {
        [
            ("METRILARK__JOURNAL_GUARD_DB__HOST", "127.0.0.1"),
            ("METRILARK__JOURNAL_GUARD_DB__PASSWORD", "throwaway"),
            (
                "METRILARK__JOURNAL_GUARD__PGDATA_PATH",
                "/var/lib/postgresql/data",
            ),
        ]
        .iter()
        .chain(extra)
        .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
        .collect()
    }

    #[test]
    fn another_user_is_overridden_with_journal_guard() {
        for user in ["postgres", "ingest_writer", "journal_owner"] {
            let settings = load_journal_guard_from(Some(environment(&[(
                "METRILARK__JOURNAL_GUARD_DB__USER",
                user,
            )])))
            .expect("settings");
            assert_eq!(settings.db.user, "journal_guard", "{user}");
        }
    }

    #[test]
    fn deploy_environment_is_read_for_the_test_hooks_refusal() {
        let unset = load_journal_guard_from(Some(environment(&[]))).expect("settings");
        assert_eq!(unset.env, None);
        let production =
            load_journal_guard_from(Some(environment(&[("METRILARK__ENV", "production")])))
                .expect("settings");
        assert_eq!(production.env, Some(DeployEnv::Production));
        let invalid = load_journal_guard_from(Some(environment(&[("METRILARK__ENV", "prod")])));
        assert_eq!(invalid.err(), Some("journal_guard_configuration_invalid"));
    }

    #[test]
    fn the_ops_listener_is_loopback_unless_set() {
        let default = load_journal_guard_from(Some(environment(&[]))).expect("settings");
        assert_eq!(default.ops_listen_addr, JOURNAL_GUARD_OPS_ADDR);
        assert!(default.ops_listen_addr.ip().is_loopback());
        let key = "METRILARK__JOURNAL_GUARD__OPS_LISTEN_ADDR";
        let set = load_journal_guard_from(Some(environment(&[(key, "127.0.0.1:0")])));
        assert_eq!(set.expect("settings").ops_listen_addr.port(), 0);
        for invalid in ["localhost:9184", "127.0.0.1", "private-canary"] {
            let refused = load_journal_guard_from(Some(environment(&[(key, invalid)])));
            assert_eq!(refused.err(), Some("journal_guard_configuration_invalid"));
        }
    }

    #[test]
    fn the_metrics_textfile_needs_a_plain_prom_path_and_a_known_slot() {
        let path = "METRILARK__JOURNAL_GUARD__METRICS_TEXTFILE";
        let slot = "METRILARK__JOURNAL_GUARD__METRICS_SLOT";
        let none = load_journal_guard_from(Some(environment(&[]))).expect("settings");
        assert_eq!(none.metrics_textfile, None);
        let set = load_journal_guard_from(Some(environment(&[
            (path, "/run/textfile/journal_guard_a.prom"),
            (slot, "a"),
        ])))
        .expect("settings");
        assert!(set.metrics_textfile.is_some());
        for extra in [
            vec![(path, "/run/textfile/journal_guard_a.prom")],
            vec![(slot, "a")],
            vec![(path, "run/textfile/g.prom"), (slot, "a")],
            vec![(path, "/run/textfile/g.txt"), (slot, "a")],
            vec![(path, "/run/textfile/g.prom"), (slot, "z")],
        ] {
            let refused = load_journal_guard_from(Some(environment(&extra)));
            assert_eq!(refused.err(), Some("journal_guard_configuration_invalid"));
        }
    }

    #[test]
    fn retained_journal_default_is_scoped_and_respects_the_configured_limit() {
        let source = |limit: Option<&str>| {
            Some(
                std::iter::once(("PASSWORD", "throwaway"))
                    .chain(limit.map(|value| ("MAX_CONNECTIONS", value)))
                    .map(|(key, value)| {
                        (
                            format!("METRILARK__JOURNAL_FAILOVER_DB__{key}"),
                            value.to_owned(),
                        )
                    })
                    .collect(),
            )
        };
        let regular = load_forced_login_from(&super::JOURNAL_FAILOVER_LOGIN, source(None)).unwrap();
        assert_eq!(regular.max_connections, 1);
        let retained = super::retained_journal_from(source(None)).unwrap();
        assert_eq!(retained.max_connections, 2);
        assert_eq!(retained.user, "failover");
        assert_eq!(
            super::retained_journal_from(source(Some("4")))
                .unwrap()
                .max_connections,
            4
        );
        for bad in ["0", "1", "101", "invalid"] {
            assert_eq!(
                super::retained_journal_from(source(Some(bad))).err(),
                Some("journal_failover_configuration_invalid")
            );
        }
    }

    #[test]
    fn restore_logins_force_their_user_and_need_their_own_password() {
        for (login, user, prefix) in [
            (&FAILOVER_LOGIN, "cp_failover", "METRILARK__FAILOVER_DB"),
            (&RESTORE_LOGIN, "cp_restore", "METRILARK__RESTORE_DB"),
        ] {
            let source = |extra: &[(&str, &str)]| {
                Some(
                    [("HOST", "127.0.0.1"), ("USER", "cp_operator_cli")]
                        .iter()
                        .chain(extra)
                        .map(|(key, value)| (format!("{prefix}__{key}"), (*value).to_owned()))
                        .collect(),
                )
            };
            let settings = load_forced_login_from(login, source(&[("PASSWORD", "throwaway")]))
                .expect("settings");
            assert_eq!(settings.user, user);
            assert_eq!(
                load_forced_login_from(login, source(&[])).err(),
                Some(login.credentials_invalid),
            );
        }
    }
}
