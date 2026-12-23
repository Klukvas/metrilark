//! Linux-only kernel credentials, real applications on local sockets and
//! two disposable databases. No host paths or command lines come from users.
use super::*;
use crate::held::{Files, inputs, operation};
use metrilark_ingestion::budget_sampler::seed::{
    Closed, LiveBaseline,
    sink_actor::launch::{Activation, Channel, Direct, Phase, Plan, Program},
};
use metrilark_metering::{HourlyRow, NotApplicable, OriginIdentity};
use metrilark_ops::restore::{
    core::hourly_evidence::{SegmentKind, SourceSegment},
    services,
};
use serde::Deserialize;
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use std::{os::unix::process::CommandExt, process::Child};

#[path = "supervised_actor.rs"]
mod actor;
#[path = "supervised_fixture.rs"]
mod fixture;
#[path = "supervised_retained.rs"]
pub(crate) mod retained;

const TEST: &str =
    "held::remote::process::hours::pair::supervised::live_pair_across_service_restarts";
const ACTOR: u32 = 22000;
const JOURNAL: u32 = 22002;
const WORKER: u32 = 65532;
const RUN: &str = "PAIR_RUN";
const CASE: &str = "PAIR_CASE";
const ROLE: &str = "PAIR_ROLE";
const PASSWORD: &str = "PAIR_PASSWORD";
const DATABASE: &str = "PAIR_DATABASE";
const JOURNAL_PASSWORD: &str = "PAIR_JOURNAL_PASSWORD";
const WRITER_PASSWORD: &str = "PAIR_WRITER_PASSWORD";

#[derive(Serialize, Deserialize)]
struct Original {
    seal: RecoverySeal,
    exposure: Option<ReceiptRef>,
    pin: Uuid,
    scope: [u8; 32],
    slot: Uuid,
}

fn child(run: Uuid, case: &str, role: &str, uid: u32) -> Command {
    let mut command = Command::new(env::current_exe().unwrap());
    command
        .env_clear()
        .current_dir("/")
        .env(RUN, run.to_string())
        .env(CASE, case)
        .env(ROLE, role)
        .args([
            "--exact",
            TEST,
            "--ignored",
            "--nocapture",
            "--test-threads=1",
        ])
        .gid(uid)
        .uid(uid);
    command
}

fn producer(run: Uuid, case: &str, program: Program, database: &str) -> Result<Child, Closed> {
    let (name, uid, password, db) = match program {
        Program::WorkerSeal => ("seal", WORKER, WRITER_PASSWORD, database),
        Program::JournalHold => ("sampler", JOURNAL, JOURNAL_PASSWORD, "metrilark_journal"),
        Program::JournalConfirm => ("confirm", JOURNAL, JOURNAL_PASSWORD, "metrilark_journal"),
        Program::JournalHours => ("hours", JOURNAL, JOURNAL_PASSWORD, "metrilark_journal"),
        Program::WorkerHours => ("worker", WORKER, WRITER_PASSWORD, database),
        _ => return Err(Closed::Session),
    };
    let audit_db;
    let (db, password) = if case == "audited" && uid == JOURNAL {
        audit_db = live::Fixture::test_sampler()
            .get_database()
            .unwrap()
            .to_owned();
        (audit_db.as_str(), live::PASSWORD)
    } else {
        (db, password)
    };
    if env::var("PAIR_CLI").as_deref() == Ok("yes") {
        let (mode, prefix, port) = match program {
            Program::WorkerSeal => ("worker-seal", "LEDGER_DB", "5432"),
            Program::JournalHold => ("journal-hold", "JOURNAL_SAMPLER_DB", "5444"),
            Program::JournalConfirm => ("journal-confirm", "JOURNAL_SAMPLER_DB", "5444"),
            Program::JournalHours => ("journal-hours", "JOURNAL_SAMPLER_DB", "5444"),
            Program::WorkerHours => ("worker-hours", "LEDGER_DB", "5432"),
            _ => return Err(Closed::Session),
        };
        return Command::new("/work/target/debug/metrilark")
            .env_clear()
            .env("METRILARK__ENV", "test")
            .env(format!("METRILARK__{prefix}__HOST"), "127.0.0.1")
            .env(format!("METRILARK__{prefix}__PORT"), port)
            .env(format!("METRILARK__{prefix}__DATABASE"), db)
            .args(["recovery-service", mode])
            .current_dir("/")
            .gid(uid)
            .uid(uid)
            .spawn()
            .map_err(|_| Closed::Session);
    }
    child(run, case, name, uid)
        .env(PASSWORD, env::var(password).unwrap())
        .env(DATABASE, db)
        .spawn()
        .map_err(|_| Closed::Session)
}

async fn service(case: &str, role: &str) {
    assert!(fs::read_dir("/vault").is_err());
    for key in [
        "PAIR_ORIGINAL",
        "PAIR_OBSERVER",
        "PAIR_LEDGER_JOURNAL",
        "PAIR_ADMIN",
    ] {
        assert!(env::var(key).is_err());
    }
    assert!(env::var("METRILARK__CONTROL_DB__PASSWORD").is_err());
    let program = match role {
        "sampler" => Program::JournalHold,
        "seal" => Program::WorkerSeal,
        "hours" => Program::JournalHours,
        "worker" => Program::WorkerHours,
        "confirm" => Program::JournalConfirm,
        _ => panic!("unknown role"),
    };
    let channel = Channel::direct(program).await.unwrap();
    let (user, port) = if matches!(role, "worker" | "seal") {
        ("ledger_writer", 5432)
    } else {
        ("budget_sampler", 5444)
    };
    let pool = PgPoolOptions::new()
        .max_connections(1)
        .connect_lazy_with(fixture::options(
            &env::var(DATABASE).unwrap(),
            user,
            port,
            PASSWORD,
        ));
    let result = match role {
        "sampler" => services::journal_source(channel, &pool).await,
        "seal" => services::worker(channel, Program::WorkerSeal, &pool).await,
        "hours" => services::journal_live_hours(channel, &pool).await,
        "worker" => services::worker(channel, Program::WorkerHours, &pool).await,
        "confirm" => services::journal_confirmation(channel, &pool).await,
        _ => panic!("unknown role"),
    };
    match (case, role) {
        ("changed", "hours") => assert_eq!(result, Err(Closed::Conflict)),
        ("changed", "worker") => {
            assert_eq!(result, Err(Closed::Session));
            assert_eq!(pool.size(), 0);
        }
        ("regressed", "confirm") => assert_eq!(result, Err(Closed::SourceChanged)),
        _ => result.unwrap(),
    }
}

type Saved = (ReceiptRef, Vec<u8>, ReceiptRef);

async fn launch(db: &str, original: &Original, case: &str, prior: Option<&Saved>) -> Option<Saved> {
    let run = Uuid::new_v4();
    let source = matches!(case, "capture" | "changed");
    let (kind, plan) = if source {
        (ArtifactKind::SeedVerification, Plan::Verify)
    } else {
        (ArtifactKind::SeedSource, Plan::ConfirmOnly)
    };
    let op = fixture::live(&original.seal);
    let binding = op.binding(kind);
    let listener = Direct::listen().unwrap();
    let process = child(run, case, "actor", ACTOR)
        .env(
            "PAIR_ORIGINAL",
            serde_json::to_string(&(original, prior)).unwrap(),
        )
        .spawn()
        .unwrap();
    let supervisor = listener.supervise(process, ACTOR, JOURNAL);
    let mut called = vec![];
    let result = supervisor
        .run(&binding, plan, |program| {
            called.push(program);
            producer(run, case, program, db)
        })
        .await;
    if env::var("PAIR_CLI").as_deref() == Ok("yes") && matches!(case, "changed" | "regressed") {
        assert_eq!(result, Err(Closed::Session));
    } else {
        result.unwrap();
    }
    if source {
        assert_eq!(called, [Program::WorkerHours, Program::JournalHours]);
    } else {
        assert_eq!(called, [Program::JournalConfirm]);
    }
    let bytes = fs::read(format!("/vault/{run}.json")).unwrap();
    let reply = serde_json::from_slice(&bytes).unwrap();
    // restore_services_live.py counts these lines: a launch that stops
    // happening fails the runner instead of passing unnoticed.
    use std::io::Write as _;
    writeln!(std::io::stdout().lock(), "pair launch {case} passed").unwrap();
    reply
}

#[tokio::test]
#[ignore = "only via scripts/dev/restore_services_live.py in its isolated Linux container"]
async fn live_pair_across_service_restarts() {
    if let Ok(role) = env::var(ROLE) {
        let run = Uuid::parse_str(&env::var(RUN).unwrap()).unwrap();
        let case = env::var(CASE).unwrap();
        if role == "retained" {
            retained::actor(&case).await;
        } else if role == "actor" {
            actor::exercise(run, &case).await;
        } else {
            service(&case, &role).await;
        }
        return;
    }
    assert!(rustix::process::geteuid().is_root());
    assert_eq!(env::var("PAIR_FIXTURE").as_deref(), Ok("linux-private-v1"));
    assert_eq!(
        env::var("METRILARK__CONTROL_DB__HOST").as_deref(),
        Ok("127.0.0.1")
    );
    fixture::exercise().await;
}
