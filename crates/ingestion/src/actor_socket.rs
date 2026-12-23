//! 4-08 S19a: the systemd socket of a slot's local actor (decisions.md,
//! 4-07 S19b actor wiring and 4-09 S13a/S13b). On every journal node
//! `metrilark-<actor>-<a|b>.socket` (`Accept=yes`, group `metrilark-worker`,
//! 0660) starts one `@.service` per connection under the slot's uid with the
//! connection as stdin and stdout and a fixed `--config` argument baked into
//! the unit. The worker reaches it through `/run/metrilark/actors`, mounted
//! read-only into the worker container only (infra-policy `actor-sockets`).
//!
//! The actor checks the connected peer with `SO_PEERCRED`: only the worker
//! uid. The caller's arguments travel inside the socket protocol of each
//! actor, never as process arguments; the only argument is the unit's own
//! slot configuration, and only its two known paths are accepted.
use crate::journal_readback::NodeSlot;
use std::os::fd::AsFd as _;
use std::path::PathBuf;

/// Directory of the actor sockets, the same path inside the worker.
pub const ACTOR_SOCKETS: &str = "/run/metrilark/actors";
/// The uid of the app containers (infra `worker_gid`); only the worker
/// container mounts the sockets.
pub const WORKER_UID: u32 = 65532;
/// Read only by a `test-hooks` build outside production: the fixture's uid.
#[cfg(feature = "test-hooks")]
pub const TEST_PEER_UID_ENV: &str = "METRILARK_TEST_ACTOR_PEER_UID";

pub const READBACK_ACTOR: &str = "journal-readback";
pub const SEED_SINK_ACTOR: &str = "seed-sink";

const fn letter(slot: NodeSlot) -> &'static str {
    match slot {
        NodeSlot::A => "a",
        NodeSlot::B => "b",
    }
}

/// `/run/metrilark/actors/<actor>-<a|b>.sock` under `directory`.
pub fn socket_path(directory: &str, actor: &str, slot: NodeSlot) -> PathBuf {
    PathBuf::from(format!("{directory}/{actor}-{}.sock", letter(slot)))
}

/// `/etc/metrilark/slot_<x>/<actor>.conf`: the unit's fixed argument.
pub fn slot_config_path(actor: &str, slot: NodeSlot) -> String {
    format!("/etc/metrilark/{}/{actor}.conf", slot.as_str())
}

/// Exactly `--config <one of the two slot paths of actor>`.
pub fn config_argument(arguments: &[String], actor: &str) -> Option<NodeSlot> {
    let [flag, path] = arguments else {
        return None;
    };
    if flag != "--config" {
        return None;
    }
    [NodeSlot::A, NodeSlot::B]
        .into_iter()
        .find(|slot| *path == slot_config_path(actor, *slot))
}

/// The process arguments without the program name, all UTF-8.
pub fn arguments() -> Option<Vec<String>> {
    std::env::args_os()
        .skip(1)
        .map(|argument| argument.into_string().ok())
        .collect()
}

/// stdin as the accepted connection: a socket, not a file or a terminal.
pub fn stdin_socket() -> Result<std::os::unix::net::UnixStream, &'static str> {
    use rustix::fs::FileType;
    let stdin = std::io::stdin();
    let stat = rustix::fs::fstat(stdin.as_fd()).map_err(|_| "socket")?;
    if FileType::from_raw_mode(stat.st_mode) != FileType::Socket {
        return Err("socket");
    }
    let socket = stdin
        .as_fd()
        .try_clone_to_owned()
        .map(std::os::unix::net::UnixStream::from)
        .map_err(|_| "socket")?;
    socket.set_nonblocking(true).map_err(|_| "socket")?;
    Ok(socket)
}

/// The uid a connected peer must have. A `test-hooks` build may name the
/// fixture's uid, never in production.
pub fn expected_peer_uid() -> Result<u32, &'static str> {
    #[cfg(feature = "test-hooks")]
    if let Ok(uid) = std::env::var(TEST_PEER_UID_ENV) {
        return match std::env::var("METRILARK__ENV").as_deref() {
            Ok("production") | Err(_) => Err("peer_test_override_refused"),
            Ok(_) => uid.parse().map_err(|_| "peer_test_override_refused"),
        };
    }
    Ok(WORKER_UID)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn owned(arguments: &[&str]) -> Vec<String> {
        arguments
            .iter()
            .map(|argument| (*argument).to_owned())
            .collect()
    }

    #[test]
    fn only_the_two_slot_configs_of_the_actor_are_accepted() {
        let accepted = |arguments: &[&str]| config_argument(&owned(arguments), READBACK_ACTOR);
        assert_eq!(
            accepted(&["--config", "/etc/metrilark/slot_a/journal-readback.conf"]),
            Some(NodeSlot::A)
        );
        assert_eq!(
            accepted(&["--config", "/etc/metrilark/slot_b/journal-readback.conf"]),
            Some(NodeSlot::B)
        );
        for refused in [
            &["--config", "/etc/metrilark/slot_a/seed-sink.conf"][..],
            &["--config", "/etc/metrilark/slot_c/journal-readback.conf"],
            &[
                "--config",
                "/etc/metrilark/slot_a/../slot_a/journal-readback.conf",
            ],
            &["--config", "/tmp/journal-readback.conf"],
            &["--config=/etc/metrilark/slot_a/journal-readback.conf"],
            &["--config"],
            &[
                "--config",
                "/etc/metrilark/slot_a/journal-readback.conf",
                "extra",
            ],
            &[],
        ] {
            assert_eq!(accepted(refused), None, "{refused:?}");
        }
    }

    #[test]
    fn socket_names_follow_the_units() {
        assert_eq!(
            socket_path(ACTOR_SOCKETS, READBACK_ACTOR, NodeSlot::A),
            PathBuf::from("/run/metrilark/actors/journal-readback-a.sock")
        );
        assert_eq!(
            socket_path(ACTOR_SOCKETS, SEED_SINK_ACTOR, NodeSlot::B),
            PathBuf::from("/run/metrilark/actors/seed-sink-b.sock")
        );
    }
}
