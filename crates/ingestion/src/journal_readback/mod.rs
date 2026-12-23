//! Native readback (2-01 S5; ADR-0001 §5 «Доверие inventory и native readback
//! (2-19)», model «Inventory и native readback (2-19)»).
//!
//! `metrilark-journal-readback <operation_id> <phase>` is a fixed one-shot
//! command on each node, run under the OS UID that owns the registered PGDATA:
//!
//! * the node configuration is a fixed file owned by that UID (`config`);
//! * PGDATA is opened component by component without following symlinks; the
//!   SQL session is bound to it through `postmaster.pid` (socket, start time)
//!   and `global/pg_control` (system identifier, also checked against the
//!   replicated bootstrap receipt);
//! * the inventory comes only from `journal.readback_export` as
//!   `journal_maint`; digest and count are recomputed here;
//! * paths are computed (`base/<db>/<filenode>[_fork][.segment]`, default
//!   tablespace only) and observed with `lstat` (`st_size`, `st_blocks`);
//! * the receipt is created once (`O_EXCL`, file and directory fsync) in a
//!   0700 directory of this UID and printed to stdout.
//!
//! The lifecycle (maintenance path) reads stdout and records only the receipt
//! id and SHA-256 in `journal.readback_phase`.
//!
//! On a deployed node the same actor runs behind its socket unit as
//! `metrilark-journal-readback --config /etc/metrilark/slot_<x>/journal-readback.conf`
//! (4-08 S19a, `socket`): the request and the exit code travel over the
//! accepted connection, the peer is checked with `SO_PEERCRED`.
mod argv;
mod config;
mod files;
mod inventory;
mod receipt;
mod run;
pub mod socket;
mod sql;
mod verdict;

pub use argv::{ActorPhase, Request, parse as parse_argv};
pub use config::{
    ActorConfig, CONFIG_PATH, ConfigError, NodeSlot, checked_path, config_path, load as load_config,
};
pub use files::Observation;
pub use inventory::{
    Bootstrap, Fork, HeaderError, Item, Manifest, PhaseRecord, RelationKind, belongs_to,
    digest_hex, digest_text, hex, main_fork_rule, verify as verify_inventory,
};
pub use receipt::{Binding, Receipt, derived_uuid, verify as verify_receipt};
pub use run::{Exit, Outcome, Refusal, actor};
pub use verdict::{Verdict, classify};

/// Schema of the hourly leaves (S5 council В-3): outside every search_path.
pub const LEAF_SCHEMA: &str = "journal_part";

/// Entry point of the binary. With `--config <slot path>` it serves one
/// connection on stdin (`socket`); with `<operation_id> <phase>` it is the
/// command: stdout holds only the receipt. stderr holds only a closed code.
pub fn main_entry() -> i32 {
    let arguments = crate::actor_socket::arguments();
    let euid = rustix::process::geteuid().as_raw();
    let slot = arguments.as_deref().and_then(|arguments| {
        crate::actor_socket::config_argument(arguments, crate::actor_socket::READBACK_ACTOR)
    });
    match slot {
        Some(slot) => socket_entry(slot, euid),
        None => command_entry(arguments, euid),
    }
}

fn runtime() -> Result<tokio::runtime::Runtime, Refusal> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|_| Refusal {
            exit: Exit::Unavailable,
            code: "runtime",
        })
}

fn socket_entry(slot: NodeSlot, euid: u32) -> i32 {
    let socket = match crate::actor_socket::stdin_socket() {
        Ok(socket) => socket,
        Err(code) => {
            return report(Refusal {
                exit: Exit::Usage,
                code,
            });
        }
    };
    let served = runtime().and_then(|runtime| {
        runtime.block_on(async {
            let stream = tokio::net::UnixStream::from_std(socket).map_err(|_| Refusal {
                exit: Exit::Usage,
                code: "socket",
            })?;
            socket::serve(stream, slot, euid, crate::actor_socket::expected_peer_uid()).await
        })
    });
    served.unwrap_or_else(report)
}

fn command_entry(arguments: Option<Vec<String>>, euid: u32) -> i32 {
    let Some(request) = arguments.and_then(parse_argv) else {
        return report(Refusal {
            exit: Exit::Usage,
            code: "usage",
        });
    };
    let config = match config_path().and_then(|path| load_config(&path, euid)) {
        Ok(config) => config,
        Err(error) => {
            return report(Refusal {
                exit: Exit::Config,
                code: error.0,
            });
        }
    };
    let runtime = match runtime() {
        Ok(runtime) => runtime,
        Err(refusal) => return report(refusal),
    };
    match runtime.block_on(actor(request, &config, euid)) {
        Ok(outcome) => {
            use std::io::Write as _;
            let mut stdout = std::io::stdout().lock();
            if stdout
                .write_all(&outcome.receipt)
                .and_then(|()| stdout.flush())
                .is_err()
            {
                return report(Refusal {
                    exit: Exit::Unavailable,
                    code: "stdout",
                });
            }
            if outcome.passed {
                Exit::Pass as i32
            } else {
                Exit::Fail as i32
            }
        }
        Err(refusal) => report(refusal),
    }
}

fn report(refusal: Refusal) -> i32 {
    eprintln!(
        "{{\"event\":\"journal_readback_refused\",\"code\":\"{}\"}}",
        refusal.code
    );
    refusal.exit as i32
}
