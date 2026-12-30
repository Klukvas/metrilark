//! Explicit operator entry point. No database clients escape the storage facade.

mod backup;
mod backup_login;
mod ch_restore;
mod email;
mod failover;
mod failover_run;
mod guard_log;
mod guard_ops;
mod ingest;
mod lifecycle;
mod org;
mod reconcile;
mod recovery_service;
mod rejoin;
mod restore;
mod sentry;
mod settings;

use std::io::{self, Write};
use std::process::ExitCode;

use metrilark_core::deploy::{FakeProvidersRefused, TestHooksRefused};
use metrilark_core::telemetry::{self, LogFormat};
use metrilark_ingestion::journal_guard;
use metrilark_ops::{
    DEFAULT_REPROCESS_BATCH_SIZE, MaintenancePauseError, REFUSE_LEGACY_JOURNAL_FIELDS,
    REFUSE_MAPPING_V_MISMATCH, ReprocessRunError, ReprocessRunOptions, ReprocessStopReason,
    run_quarantine_reprocess,
};
use metrilark_processing::AnalyticsWriter;
use metrilark_processing::registry_jobs::{RegistryJobError, RegistryJobs};
use metrilark_storage::operator::{
    OwnerAssignError, UsageAdjustError, UsageCorrection, UsageCredit,
};

const HELP: &str = "metrilark <command>\n\nCommands:\n  migrate             Apply pending control-plane migrations (forward only)\n  migrate-journal     Apply pending journal migrations (forward only)\n  migrate-clickhouse  Apply pending ClickHouse migrations (forward only)\n  migrate-clickhouse --to N\n                      Apply ClickHouse migrations up to version N only: the schema\n                      of a backup copy before its data is restored (ADR-0006 §10)\n  journal-guard       Journal durability mode, reaper and disk heartbeat (long-lived)\n  quarantine reprocess [--batch-size N]\n                      Reprocess ClickHouse quarantine under reprocess + cp_operator_cli\n                      (requires maintenance_pause all|deletion_runner; ADR-0006 §9)\n  failover run --operation <uuid> --started-at <rfc3339> --reason <text>\n               [--accept-degradation-loss]\n                      Promote the second node: ADR-0001 p. 4 steps 3-6 with their\n                      checks and fencing, restore steps 1-11a in that order; stops\n                      at the first refusal and opens nothing (cp_failover, journal\n                      failover; needs the host adapters of 4-08 S19)\n  rejoin --slot a|b --operation <uuid> --assignment <uuid>\n                      Rebuild a retired journal slot as the new standby: fence,\n                      retire, wipe, fresh base backup, register, readmit (ADR-0001\n                      §4 step 9). One operator host only; refused until the\n                      provider and node adapters are proven (O-1/O-9)\n  restore plan [--at <rfc3339>]\n               [--ledger-from <YYYY-MM-DD> --ledger-through <YYYY-MM-DD>]\n                      Include gross usage per organization for full UTC days\n                      with both dates. No archive rows are loaded.\n                      The newest finished pg, ch and ledger copies at or before\n                      the moment, by the .done.json manifests (ADR-0008 p. 14)\n  restore status --step 9 --operation <uuid>\n                      Inspect the active step 9 audit without advancing it\n  restore status --step 9 --operation <uuid> --check-hours\n                      Recheck the completed hourly comparison (isolated test nodes only)\n  restore status --step 9 --operation <uuid> --check-source\n                      Compare the registered installations with the audited source; advances nothing (isolated test nodes only)\n  restore run --step 9 --operation <uuid> --pin-archive\n                      Record the original archive after replay (isolated test nodes only)\n  restore run --step 9 --operation <uuid> --collect-hours\n                      Collect hourly evidence once from the pinned archive (isolated test nodes only)\n  restore run --step 9 --operation <uuid> --before-only\n                      Stop at the first durable source receipt; no archive load or corrections (isolated test nodes only)\n  restore run --step 9 --operation <uuid> --load-only\n                      Load the archive days under the restore login; no corrections (isolated test nodes only)\n  restore run --step 9 --operation <uuid> --capture-only\n                      Pin the measured corrections without writing them (isolated test nodes only)\n  restore run --step 9 --operation <uuid> --apply-only\n                      Replay the committed prefix and apply only the remaining corrections (isolated test nodes only)\n  restore run --step 1 --reason <text>\n  restore run --step 3a|5a\n  restore run --step 5|6|10|16 --started-at <rfc3339>\n  restore run --step 11a --mode promote|pitr --started-at <rfc3339>\n                      One restore step under cp_failover (journal pause and\n                      release under the journal failover login); each is idempotent\n                      and leaves an operator_event restore.run\n  restore run --step 12 --ch <id> --started-at <rfc3339> [--phase before-replay|after-replay]\n              [--load-target <container> --load-port <port> --load-network <net>\n               --load-image <image> --load-secrets <dir> [--load-script <path>]]\n                      ClickHouse of ADR-0006 p. 10 in two runs, the worker stopped for\n                      both and started between them to replay. before-replay: load the\n                      copy (only with the --load-* flags, on a clean ClickHouse), apply\n                      the whole deletion registry, roll the processing cursor back to\n                      the copy's checkpoint under the journal failover login (refused\n                      while a worker holds the leader key), clean the lost tail (refused\n                      for a forked journal: no verified cut yet). after-replay, once the\n                      cursor passed --started-at: rebuild the days closed before the\n                      cut, OPTIMIZE, compare agg_day with raw. One JSON line of\n                      sub-steps; no trial-retention\n  restore run --step 13\n                      Recompute raw/agg floors from ClickHouse partitions and mark the\n                      staging floor unknown (cp_restore + CH admin)\n  restore run --step 14 --from <rfc3339> --to <rfc3339>\n                      --reason restore_backup_older_than_replay|journal_new_epoch\n                      Record one period the restore did not return in data_gaps\n  restore verify --started-at <rfc3339> --pg <id> --ch <id> --ledger <id>\n                      Step 15: the ten checks of ADR-0008 p. 14 (sha256 of the\n                      three copies against the first .done.json, salt, export\n                      keys, registry, epochs, ledger, agg_day, frozen days,\n                      canary); one JSON report on stdout and in operator_event;\n                      exits restore_incomplete unless every check passed\n  restore billing-reconcile --since <rfc3339>\n                      Run api billing-reconcile; when reconciled, release the\n                      billing pauses and the held provider calls (step 10 retry)\n  ch restore registry Apply the whole deletion registry to a loaded ClickHouse\n                      copy and wait for the mutations (cp_failover + CH maint)\n  ch restore floors   Recompute raw/agg floors from ClickHouse partitions and\n                      mark the staging floor unknown (cp_restore + CH admin)\n  ch restore gaps --from <rfc3339> --to <rfc3339>\n                  --reason restore_backup_older_than_replay|journal_new_epoch\n                      Record one period the restore did not return in data_gaps\n                      for every environment of the control plane and of\n                      ClickHouse (cp_restore)\n  registry run        Run the event-name and property-key registry pass now,\n                      as the worker's hourly pass does (cp_collector + CH worker)\n  registry reconcile --mode promote|pitr [--confirm] [--deferred]\n                      Apply the registry and lifecycle copy after a restore or\n                      promote; unconfirmed entries are held (cp_failover;\n                      the deletion runner must be paused)\n  registry orphan --project <uuid> --organization <uuid>\n                      Registry entry for a project unknown 7 days after the\n                      last reconcile (cp_failover)\n  usage credit --organization <uuid> --window <rfc3339> --units <n> --reason <text>\n                      Credit a quota window: moves its stop point (cp_operator_cli)\n  usage correction --organization <uuid> --environment <uuid>\n                   --source-class <class> --bill-class <class>\n                   --hour <rfc3339> --units <signed n> --reason <text>\n                      Correct the counted volume of one UTC hour (cp_operator_cli)\n  auth revoke --user <uuid>  End one user’s sessions, read tokens and Google link (cp_operator_cli)\n  auth revoke-all     Revoke every session: step 5 of any restore (cp_failover)\n  auth expire-tokens  Expire every token, clear pending email changes and the\n                      addresses of invitations closed over 30 days ago (cp_failover)\n  maintenance pause all|deletion_runner --reason <text>\n  maintenance resume all|deletion_runner\n                      Pause or resume maintenance jobs (cp_failover)\n  org internal-create --owner <user_id>\n                      Create or read the production SLO probe (cp_operator_cli)\n  org set-plan --org <uuid> --plan internal --reason <text>\n                      Move an existing organization to the internal plan from the next\n                      hour: no quota, paid retention, no billing (cp_operator_cli)\n  ingest pause|resume --env <uuid> --reason abuse|incident|maintenance\n                      Pause or resume one environment's ingestion: 429 quota_exceeded\n                      within 60 s; audited (cp_operator_cli)\n  email unsuppress    Take the address read from stdin off the suppression list;\n                      audited (cp_operator_cli)\n  email maintenance-notice --start <rfc3339>\n                      Queue the planned-maintenance letter to owners and admins of\n                      every active organization; --start must be the first 01:00 UTC\n                      at least 72 h from now, the window the letters name (cp_operator_cli)\n  backup manifest start --store pg|ch|ledger --id <id> --tool <name>
                   --tool-version <v> --git-sha <sha>
  backup manifest done --store pg|ch|ledger --id <id> --objects-prefix <prefix>
                   [--details <file.json>]
                      Write manifests/{store}/{id}.start|done.json to the evidence
                      bucket around a copy (ADR-0008 п. 10)
  sentry check        Send one synthetic error report to the configured Sentry\n                      project and say whether it was accepted (ADR-0012)\n  owner assign --organization <uuid> --user <uuid>\n                      Give an ownerless organization an owner (cp_operator_cli)\n  lifecycle cancel --job <uuid> --reason <text>\n                      Cancel a deletion inside its window: the cancelled event goes\n                      to the lifecycle copy before COMMIT (cp_operator_cli)\n  deletion run --now --skip-grace --project|--organization <uuid> --request-ref <ref>\n                      Fence a requested deletion now, on the owner’s written\n                      request (break-glass; cp_operator_cli)\n\nMigration config: METRILARK__MIGRATION_DB__HOST, PORT, USER, DATABASE,\n  PASSWORD or PASSWORD_FILE, MAX_CONNECTIONS, ACQUIRE_TIMEOUT_MS.\nUSER must explicitly name the migration identity. Journal migration config: METRILARK__JOURNAL_MIGRATION_DB__* (same keys).\nClickHouse migration config: METRILARK__CLICKHOUSE__URL, USER, DATABASE,\n  PASSWORD or PASSWORD_FILE (migration admin; password matches\n  METRILARK__CLICKHOUSE_MIGRATION__PASSWORD in compose).\nNo application credentials are loaded for migrate*.\nSentry check: METRILARK__SENTRY__DSN and RELEASE, METRILARK__ENV; no database\n  and no other secrets.\nJournal guard config: METRILARK__JOURNAL_GUARD_DB__HOST, PORT, DATABASE,\n  PASSWORD or PASSWORD_FILE (USER is always journal_guard), and\n  METRILARK__JOURNAL_GUARD__PGDATA_PATH (absolute mount of the PGDATA volume),\n  METRILARK__JOURNAL_GUARD__OPS_LISTEN_ADDR (/metrics; default 127.0.0.1:9184),\n  METRILARK__ENV (required for a test-hooks build, never production).\nQuarantine reprocess: METRILARK__OPERATOR_DB__* (user forced to cp_operator_cli)\n  and METRILARK__CLICKHOUSE_REPROCESS__URL, DATABASE, PASSWORD or PASSWORD_FILE\n  (user forced to reprocess; password only on the operator host).\nLifecycle cancel, deletion run, org, ingest pause|resume and email: METRILARK__OPERATOR_DB__*\n  (user forced to cp_operator_cli); lifecycle cancel also METRILARK__LIFECYCLE_COPY__* and\n  METRILARK__ENV; email unsuppress also METRILARK__AUTH__SUPPRESSION_KEY__FILE.\nMaintenance, auth revoke-all and expire-tokens: METRILARK__FAILOVER_DB__* (user\n  forced to cp_failover; password only on the operator host).\nFailover run: METRILARK__FAILOVER_DB__*, METRILARK__JOURNAL_FAILOVER_DB__*,\n  METRILARK__LIFECYCLE_COPY__* and METRILARK__ENV; step 10 runs the api binary\n  next to this one.\nRegistry reconcile and orphan: METRILARK__FAILOVER_DB__*; reconcile also\n  METRILARK__LIFECYCLE_COPY__*, METRILARK__ENV and METRILARK__JOURNAL_FAILOVER_DB__*.\nBackup manifest: METRILARK__BACKUP_EVIDENCE__* and METRILARK__BACKUP_SOURCE__*
  (ENDPOINT, BUCKET, REGION, PATH_STYLE, ACCESS_KEY_ID__FILE, SECRET_ACCESS_KEY__FILE);
  done also METRILARK__RESTORE_DB__* (user forced to cp_restore) and
  METRILARK__JOURNAL_FAILOVER_DB__* (user forced to failover).
Registry run: METRILARK__COLLECTOR_DB__* (user forced to cp_collector) and\n  METRILARK__CLICKHOUSE_WORKER__URL, DATABASE, PASSWORD or PASSWORD_FILE\n  (user forced to worker): the worker's own logins.\n\nOptions:\n  -h, --help          Show help\n  -V, --version       Show version\n";

fn main() -> ExitCode {
    // Install before argv allocation, config parsing, telemetry errors or Tokio creation.
    telemetry::install_panic_hook();
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(REPORTED) => ExitCode::FAILURE,
        Err(code) => {
            eprintln!("{code}");
            ExitCode::FAILURE
        }
    }
}

/// The failure was already written in the command's own format.
const REPORTED: &str = "";

fn run() -> Result<(), &'static str> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let args: Vec<_> = args
        .iter()
        .map(|value| value.to_str().ok_or("invalid_arguments"))
        .collect::<Result<_, _>>()?;
    match args.as_slice() {
        ["--help" | "-h"] | [] => output(HELP),
        ["--version" | "-V"] => output(concat!("metrilark ", env!("CARGO_PKG_VERSION"), "\n")),
        ["migrate"] => migrate(),
        ["migrate", "--help" | "-h"] => output(HELP),
        ["migrate-journal"] => migrate_journal(),
        ["migrate-journal", "--help" | "-h"] => output(HELP),
        ["migrate-clickhouse"] => migrate_clickhouse(),
        ["migrate-clickhouse", "--help" | "-h"] => output(HELP),
        ["migrate-clickhouse", "--to", version] => migrate_clickhouse_to(version),
        ["migrate-clickhouse", ..] => Err("invalid_arguments"),
        ["journal-guard"] => journal_guard_command(),
        ["journal-guard", "--help" | "-h"] => output(HELP),
        ["journal-guard", ..] => Err("invalid_arguments"),
        ["recovery-service", mode] => recovery_service::command(mode),
        ["recovery-service", ..] => Err("invalid_arguments"),
        ["recovery-compare"] => recovery_service::compare(),
        ["recovery-compare", ..] => Err("invalid_arguments"),
        ["recovery-probe"] => recovery_service::probe(),
        ["recovery-probe", ..] => Err("invalid_arguments"),
        ["recovery-retained"] => recovery_service::retained(),
        ["recovery-retained", ..] => Err("invalid_arguments"),
        ["recovery-actor"] => recovery_service::actor(),
        ["recovery-actor", ..] => Err("invalid_arguments"),
        ["auth", "revoke", "--user", value] => auth_revoke(value),
        ["auth", "revoke", ..] => Err("invalid_arguments"),
        ["auth", "revoke-all"] => failover::revoke_all(),
        ["auth", "expire-tokens"] => failover::expire_tokens(),
        ["auth", ..] => Err("invalid_arguments"),
        ["maintenance", "pause", job, "--reason", reason] => failover::pause(job, reason),
        ["maintenance", "resume", job] => failover::resume(job),
        ["maintenance", ..] => Err("invalid_arguments"),
        ["org", "internal-create", "--owner", owner] => org::internal_create(owner),
        [
            "org",
            "set-plan",
            "--org",
            organization,
            "--plan",
            plan,
            "--reason",
            reason,
        ] => org::set_plan(organization, plan, reason),
        ["org", ..] => Err("invalid_arguments"),
        ["ingest", "pause", "--env", environment, "--reason", reason] => {
            ingest::pause(environment, reason)
        }
        ["ingest", "resume", "--env", environment, "--reason", reason] => {
            ingest::resume(environment, reason)
        }
        ["ingest", ..] => Err("invalid_arguments"),
        ["email", "unsuppress"] => email::unsuppress_from_stdin(),
        ["email", "maintenance-notice", "--start", start] => email::maintenance_notice(start),
        ["email", ..] => Err("invalid_arguments"),
        ["sentry", "check"] => sentry::check(),
        ["sentry", ..] => Err("invalid_arguments"),
        ["backup", "manifest", "start", rest @ ..] => backup::start(rest),
        ["backup", "manifest", "done", rest @ ..] => backup::done(rest),
        ["backup", ..] => Err("invalid_arguments"),
        [
            "owner",
            "assign",
            "--organization",
            organization,
            "--user",
            user,
        ] => owner_assign(organization, user),
        ["owner", ..] => Err("invalid_arguments"),
        [
            "usage",
            "credit",
            "--organization",
            organization,
            "--window",
            window,
            "--units",
            units,
            "--reason",
            reason,
        ] => usage_credit(UsageCredit {
            organization: explicit_uuid(organization)?,
            window_start: utc_time(window)?,
            units: units.parse().map_err(|_| "invalid_arguments")?,
            reason: (*reason).to_owned(),
        }),
        [
            "usage",
            "correction",
            "--organization",
            organization,
            "--environment",
            environment,
            "--source-class",
            source_class,
            "--bill-class",
            bill_class,
            "--hour",
            hour,
            "--units",
            units,
            "--reason",
            reason,
        ] => usage_correction(UsageCorrection {
            organization: explicit_uuid(organization)?,
            environment: explicit_uuid(environment)?,
            source_class: (*source_class).to_owned(),
            bill_class: (*bill_class).to_owned(),
            hour: utc_time(hour)?,
            units: units.parse().map_err(|_| "invalid_arguments")?,
            reason: (*reason).to_owned(),
        }),
        ["usage", ..] => Err("invalid_arguments"),
        ["quarantine", "reprocess"] => quarantine_reprocess(DEFAULT_REPROCESS_BATCH_SIZE),
        ["quarantine", "reprocess", "--batch-size", size] => {
            let size: u64 = size.parse().map_err(|_| "invalid_arguments")?;
            if size == 0 {
                return Err("invalid_arguments");
            }
            quarantine_reprocess(size)
        }
        ["quarantine", "reprocess", ..] => Err("invalid_arguments"),
        ["quarantine", ..] => Err("invalid_arguments"),
        ["registry", "run"] => registry_run(),
        ["registry", "run", ..] => Err("invalid_arguments"),
        ["registry", "reconcile", rest @ ..] => reconcile::reconcile(rest),
        [
            "registry",
            "orphan",
            "--project",
            project,
            "--organization",
            organization,
        ] => reconcile::orphan(project, organization),
        ["registry", "orphan", ..] => Err("invalid_arguments"),
        ["lifecycle", "cancel", "--job", job, "--reason", reason] => lifecycle::cancel(job, reason),
        ["lifecycle", ..] => Err("invalid_arguments"),
        [
            "deletion",
            "run",
            "--now",
            "--skip-grace",
            kind,
            id,
            "--request-ref",
            request_ref,
        ] => lifecycle::run_now(kind, id, request_ref),
        ["deletion", ..] => Err("invalid_arguments"),
        ["ch", "restore", "registry"] => ch_restore::registry(),
        ["ch", "restore", "floors"] => ch_restore::floors(),
        [
            "ch",
            "restore",
            "gaps",
            "--from",
            from,
            "--to",
            to,
            "--reason",
            reason,
        ] => ch_restore::gaps(from, to, reason),
        ["ch", "restore", ..] => Err("invalid_arguments"),
        ["restore", rest @ ..] => restore::command(rest),
        ["failover", rest @ ..] => failover_run::command(rest),
        ["rejoin", rest @ ..] => rejoin::command(rest),
        _ => Err("invalid_arguments"),
    }
}

fn migrate() -> Result<(), &'static str> {
    telemetry::init(LogFormat::Json).map_err(|_| "telemetry_initialization_failed")?;
    let settings = settings::load()?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|_| "runtime_initialization_failed")?;
    runtime
        .block_on(metrilark_storage::migrations::migrate_control_plane(
            &settings,
        ))
        .map_err(|error| error.code)?;
    output("control-plane migrations applied\n")
}

fn migrate_journal() -> Result<(), &'static str> {
    telemetry::init(LogFormat::Json).map_err(|_| "telemetry_initialization_failed")?;
    let settings = settings::load_journal()?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|_| "runtime_initialization_failed")?;
    runtime.block_on(async {
        let pool = metrilark_storage::postgres::lazy_pool(&settings, "journal_migration_db")
            .map_err(|_| "journal_migration_credentials_invalid")?;
        let result = metrilark_ingestion::migrations::migrate_journal(&pool)
            .await
            .map_err(|error| error.code);
        pool.close().await;
        result
    })?;
    output("journal migrations applied\n")
}

fn migrate_clickhouse() -> Result<(), &'static str> {
    telemetry::init(LogFormat::Json).map_err(|_| "telemetry_initialization_failed")?;
    let settings = settings::load_clickhouse()?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|_| "runtime_initialization_failed")?;
    runtime
        .block_on(metrilark_storage::clickhouse_migrations::migrate_clickhouse(&settings))
        .map_err(|error| error.code)?;
    output("clickhouse migrations applied\n")
}

/// A restore's schema step: the version comes from the copy's manifest, so a
/// copy newer than this binary refuses before any connection.
fn migrate_clickhouse_to(version: &str) -> Result<(), &'static str> {
    if version.is_empty() || !version.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err("invalid_arguments");
    }
    let version: u64 = version.parse().map_err(|_| "invalid_arguments")?;
    telemetry::init(LogFormat::Json).map_err(|_| "telemetry_initialization_failed")?;
    let settings = settings::load_clickhouse()?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|_| "runtime_initialization_failed")?;
    runtime
        .block_on(
            metrilark_storage::clickhouse_migrations::migrate_clickhouse_to(&settings, version),
        )
        .map_err(|error| error.code)?;
    output(&format!(
        "clickhouse migrations applied up to version {version}\n"
    ))
}

/// Long-lived: runs until SIGTERM/SIGINT. Each guard event is one JSON log
/// line on stdout with a catalog message (static codes and numbers only); a
/// fatal refusal is `journal_guard_exit` with its static code in `reason` and
/// a non-zero exit. Without a log subscriber the bare code goes to stderr.
fn journal_guard_command() -> Result<(), &'static str> {
    telemetry::init(LogFormat::Json).map_err(|_| "telemetry_initialization_failed")?;
    journal_guard().map_err(|code| {
        guard_log::log(&journal_guard::GuardEvent::Exit { code });
        REPORTED
    })
}

fn journal_guard() -> Result<(), &'static str> {
    let settings = settings::load_journal_guard()?;
    // G-26: a build with `test-hooks` starts only in an explicit non-production environment.
    metrilark_core::deploy::check_test_hooks(settings.env).map_err(|error| match error {
        TestHooksRefused::Unset => "journal_guard_environment_required",
        TestHooksRefused::Production => "journal_guard_production_refused",
        TestHooksRefused::StagingLocal => "journal_guard_staging_local_refused",
    })?;
    // The guard has no fake adapter, so no signing key: only the environment
    // half of the fake-provider gate applies (4-04 D-1, 4-14 S3).
    metrilark_core::deploy::check_fake_providers_environment(settings.env).map_err(|error| {
        match error {
            FakeProvidersRefused::Unset => "journal_guard_environment_required",
            FakeProvidersRefused::Environment
            | FakeProvidersRefused::SigningKeyMissing
            | FakeProvidersRefused::SigningKeyTooShort => "journal_guard_fake_providers_refused",
        }
    })?;
    metrilark_core::deploy::announce_build();
    let timings = journal_guard::GuardTimings::from_environment()?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|_| "runtime_initialization_failed")?;
    runtime.block_on(async {
        let pool = metrilark_storage::postgres::lazy_pool(&settings.db, "journal_guard_db")
            .map_err(|_| "journal_guard_credentials_invalid")?;
        let config = journal_guard::GuardConfig {
            pgdata: settings.pgdata_path,
            timings,
            textfile: settings.metrics_textfile,
        };
        let shutdown = stop_signal()?;
        let ops = guard_ops::start(settings.ops_listen_addr).await?;
        let result = journal_guard::run(pool.clone(), config, shutdown, |event| {
            guard_log::log(&event);
        })
        .await
        .map_err(journal_guard::GuardError::code);
        pool.close().await;
        let stopped = ops.stop().await;
        result.and(stopped)
    })
}

/// SIGTERM or SIGINT; the guard finishes its current tick first.
fn stop_signal() -> Result<impl std::future::Future<Output = &'static str>, &'static str> {
    use tokio::signal::unix::{SignalKind, signal};
    let mut terminate =
        signal(SignalKind::terminate()).map_err(|_| "signal_initialization_failed")?;
    let mut interrupt =
        signal(SignalKind::interrupt()).map_err(|_| "signal_initialization_failed")?;
    Ok(async move {
        tokio::select! {
            _ = terminate.recv() => "SIGTERM",
            _ = interrupt.recv() => "SIGINT",
        }
    })
}

fn auth_revoke(value: &str) -> Result<(), &'static str> {
    let user_id = uuid::Uuid::parse_str(value).map_err(|_| "invalid_arguments")?;
    if user_id.is_nil() {
        return Err("invalid_arguments");
    }
    telemetry::init(LogFormat::Json).map_err(|_| "telemetry_initialization_failed")?;
    let settings = settings::load_operator()?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|_| "runtime_initialization_failed")?;
    // The pool is lazy but still needs a Tokio context to be created.
    runtime.block_on(async {
        let operator = metrilark_storage::operator::PgOperator::new(&settings)
            .map_err(|_| "operator_configuration_invalid")?;
        operator
            .revoke_user(user_id)
            .await
            .map_err(|_| "auth_revoke_failed")
    })?;
    output("user sessions revoked\n")
}

/// ADR-0003 п. 5 шаг 6. A refusal names its reason with a stable code and
/// writes nothing; storage failures stay `owner_assign_failed`.
fn owner_assign(organization: &str, user: &str) -> Result<(), &'static str> {
    let organization = explicit_uuid(organization)?;
    let user = explicit_uuid(user)?;
    telemetry::init(LogFormat::Json).map_err(|_| "telemetry_initialization_failed")?;
    let settings = settings::load_operator()?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|_| "runtime_initialization_failed")?;
    runtime.block_on(async {
        let operator = metrilark_storage::operator::PgOperator::new(&settings)
            .map_err(|_| "operator_configuration_invalid")?;
        operator
            .assign_owner(organization, user)
            .await
            .map_err(owner_assign_code)
    })?;
    output("organization owner assigned\n")
}

fn owner_assign_code(error: OwnerAssignError) -> &'static str {
    match error {
        OwnerAssignError::OrganizationNotFound => "organization_not_found",
        OwnerAssignError::OrganizationNotActive => "organization_not_active",
        OwnerAssignError::OwnerExists => "owner_exists",
        OwnerAssignError::UserNotFound => "user_not_found",
        OwnerAssignError::UserNotActive => "user_not_active",
        OwnerAssignError::UserHeld => "user_held",
        OwnerAssignError::MembershipLimit => "membership_limit",
        OwnerAssignError::Storage(_) => "owner_assign_failed",
    }
}

/// ADR-0004 п. 9: the credit row, its audit and the window credit commit
/// together (4-04 D-18). Prints the adjustment id for the operator's record.
fn usage_credit(credit: UsageCredit) -> Result<(), &'static str> {
    if !credit.is_valid() {
        return Err("invalid_arguments");
    }
    let id = with_operator(|operator| async move {
        operator
            .credit_usage(&credit)
            .await
            .map_err(|error| usage_code(error, "usage_credit_failed"))
    })?;
    output(&format!("usage credit recorded: adjustment={id}\n"))
}

fn usage_correction(correction: UsageCorrection) -> Result<(), &'static str> {
    if !correction.is_valid() {
        return Err("invalid_arguments");
    }
    let id = with_operator(|operator| async move {
        operator
            .correct_usage(&correction)
            .await
            .map_err(|error| usage_code(error, "usage_correction_failed"))
    })?;
    output(&format!("usage correction recorded: adjustment={id}\n"))
}

/// Runs one operator call under cp_operator_cli on a fresh runtime.
pub(crate) fn with_operator<T, F, Fut>(call: F) -> Result<T, &'static str>
where
    F: FnOnce(metrilark_storage::operator::PgOperator) -> Fut,
    Fut: std::future::Future<Output = Result<T, &'static str>>,
{
    telemetry::init(LogFormat::Json).map_err(|_| "telemetry_initialization_failed")?;
    let settings = settings::load_operator()?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|_| "runtime_initialization_failed")?;
    // The pool is lazy but still needs a Tokio context to be created.
    runtime.block_on(async {
        let operator = metrilark_storage::operator::PgOperator::new(&settings)
            .map_err(|_| "operator_configuration_invalid")?;
        call(operator).await
    })
}

fn usage_code(error: UsageAdjustError, failed: &'static str) -> &'static str {
    match error {
        UsageAdjustError::InvalidInput => "invalid_arguments",
        UsageAdjustError::OrganizationNotFound => "organization_not_found",
        UsageAdjustError::EnvironmentNotFound => "environment_not_found",
        UsageAdjustError::ProductionEnvironmentNotFound => "production_environment_not_found",
        UsageAdjustError::WindowNotFound => "window_not_found",
        UsageAdjustError::TariffVersionNotFound => "tariff_version_not_found",
        UsageAdjustError::RestoreGapRejected => "restore_gap_rejected",
        UsageAdjustError::Storage(_) => failed,
    }
}

/// ADR-0006 §9 / 3-13: reprocess quarantine under CH `reprocess` + `cp_operator_cli`.
/// One registry pass now, with the worker's code and logins, so a key or an
/// event name reaches the registry without waiting for the next UTC hour.
/// The worker's own pass may run at the same time: both take the project-row
/// locks of the pass, and a second pass over the same window changes nothing.
fn registry_run() -> Result<(), &'static str> {
    telemetry::init(LogFormat::Json).map_err(|_| "telemetry_initialization_failed")?;
    let collector = settings::load_collector()?;
    let clickhouse = settings::load_clickhouse_worker()?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|_| "runtime_initialization_failed")?;
    let counts = runtime.block_on(async {
        let pool = metrilark_storage::postgres::lazy_pool(&collector, "collector_db")
            .map_err(|_| "collector_credentials_invalid")?;
        let client = metrilark_storage::clickhouse::client(&clickhouse)
            .map_err(|_| "clickhouse_worker_credentials_invalid")?;
        let result = RegistryJobs::new(pool.clone(), client)
            .run()
            .await
            .map_err(registry_run_code);
        pool.close().await;
        result
    })?;
    if counts.paused {
        return Err("registry_run_paused");
    }
    output(&format!(
        "registry run completed: property_keys_upserted={} event_names_upserted={} event_names_zeroed={} auto_denied={}\n",
        counts.property_keys_upserted,
        counts.event_names_upserted,
        counts.event_names_zeroed,
        counts.auto_denied,
    ))
}

fn registry_run_code(error: RegistryJobError) -> &'static str {
    match error {
        RegistryJobError::Db(_) => "registry_run_database_failed",
        RegistryJobError::ClickHouse(_) => "registry_run_clickhouse_failed",
        RegistryJobError::ClockUnavailable => "registry_run_clock_unavailable",
    }
}

fn quarantine_reprocess(batch_size: u64) -> Result<(), &'static str> {
    telemetry::init(LogFormat::Json).map_err(|_| "telemetry_initialization_failed")?;
    let operator = settings::load_operator()?;
    let clickhouse = settings::load_clickhouse_reprocess()?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|_| "runtime_initialization_failed")?;
    let report = runtime.block_on(async {
        let pool = metrilark_storage::postgres::lazy_pool(&operator, "operator_db")
            .map_err(|_| "operator_credentials_invalid")?;
        let client = metrilark_storage::clickhouse::client(&clickhouse)
            .map_err(|_| "clickhouse_reprocess_credentials_invalid")?;
        let writer = AnalyticsWriter::new(client.clone());
        let result = run_quarantine_reprocess(
            &pool,
            &writer,
            &client,
            ReprocessRunOptions {
                batch_size,
                ..ReprocessRunOptions::default()
            },
        )
        .await
        .map_err(quarantine_reprocess_code);
        pool.close().await;
        result
    })?;
    let stop = match report.stop_reason {
        ReprocessStopReason::Completed => "completed",
        ReprocessStopReason::PauseCleared => "maintenance_pause_cleared",
    };
    output(&format!(
        "quarantine reprocess {stop}: reprocessed={} remaining={} discarded={} failed_mapping={} refused_{}={} refused_{}={} batches={}\n",
        report.counts.mapped,
        report.remaining,
        report.counts.discarded,
        report.counts.failed_mapping,
        REFUSE_LEGACY_JOURNAL_FIELDS,
        report.counts.refused_legacy,
        REFUSE_MAPPING_V_MISMATCH,
        report.counts.refused_mapping_v,
        report.batches,
    ))
}

fn quarantine_reprocess_code(error: ReprocessRunError) -> &'static str {
    match error {
        ReprocessRunError::Pause(MaintenancePauseError::Missing) => "maintenance_pause_required",
        ReprocessRunError::Pause(MaintenancePauseError::Db(_)) => "quarantine_reprocess_failed",
        ReprocessRunError::Context(_) => "quarantine_reprocess_failed",
        ReprocessRunError::Audit(_) => "quarantine_reprocess_failed",
        ReprocessRunError::ClickHouse(_) => "quarantine_reprocess_failed",
        ReprocessRunError::Write(_) => "quarantine_reprocess_failed",
    }
}

pub(crate) fn explicit_uuid(value: &str) -> Result<uuid::Uuid, &'static str> {
    match uuid::Uuid::parse_str(value) {
        Ok(id) if !id.is_nil() => Ok(id),
        _ => Err("invalid_arguments"),
    }
}

/// An explicit UTC instant, `2026-12-01T00:00:00Z`.
fn utc_time(value: &str) -> Result<chrono::DateTime<chrono::Utc>, &'static str> {
    chrono::DateTime::parse_from_rfc3339(value)
        .map(|at| at.to_utc())
        .map_err(|_| "invalid_arguments")
}

pub(crate) fn output(text: &str) -> Result<(), &'static str> {
    io::stdout()
        .lock()
        .write_all(text.as_bytes())
        .map_err(|_| "output_failed")
}
