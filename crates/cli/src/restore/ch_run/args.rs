//! The flags of `restore run --step 12`, checked before any login loads.
use super::super::{only, started_at};
use chrono::{DateTime, Utc};
use metrilark_ops::backup::manifest::valid_backup_id;
use metrilark_ops::restore::clickhouse::load::{LoadTarget, default_script};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// Which half of ADR-0006 §10 this run is. The worker's replay (§10 step 6)
/// sits between them, and the rebuild needs the worker's leader key, so the
/// worker is stopped for both and runs in between.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Phase {
    /// Load, whole registry, cursor rollback, lost tail.
    BeforeReplay,
    /// Rebuild of the days closed before the cut, `OPTIMIZE`, verification.
    AfterReplay,
}

impl Phase {
    pub(super) fn as_str(self) -> &'static str {
        match self {
            Self::BeforeReplay => "before_replay",
            Self::AfterReplay => "after_replay",
        }
    }
}

#[derive(Debug, Clone)]
pub(super) struct Args {
    pub backup_id: String,
    pub started_at: DateTime<Utc>,
    pub phase: Phase,
    /// Only with `--load-target`: the loader runs against a clean ClickHouse.
    pub load: Option<LoadTarget>,
}

const LOAD_FLAGS: [&str; 5] = [
    "load-target",
    "load-port",
    "load-network",
    "load-image",
    "load-secrets",
];

pub(super) fn parse(flags: &BTreeMap<&str, &str>) -> Result<Args, &'static str> {
    only(
        flags,
        &[
            "ch",
            "started-at",
            "phase",
            "load-target",
            "load-port",
            "load-network",
            "load-image",
            "load-secrets",
            "load-script",
        ],
    )?;
    let backup_id = flags.get("ch").ok_or("invalid_arguments")?;
    if !valid_backup_id(backup_id) {
        return Err("invalid_arguments");
    }
    let phase = match flags.get("phase").copied() {
        None | Some("before-replay") => Phase::BeforeReplay,
        Some("after-replay") => Phase::AfterReplay,
        Some(_) => return Err("invalid_arguments"),
    };
    let load = load_target(flags, backup_id)?;
    if load.is_some() && phase == Phase::AfterReplay {
        return Err("invalid_arguments");
    }
    Ok(Args {
        backup_id: (*backup_id).to_owned(),
        started_at: started_at(flags)?,
        phase,
        load,
    })
}

/// All five loader flags or none: a half-named target never starts a load.
fn load_target(
    flags: &BTreeMap<&str, &str>,
    backup_id: &str,
) -> Result<Option<LoadTarget>, &'static str> {
    let named = LOAD_FLAGS
        .iter()
        .filter(|name| flags.contains_key(**name))
        .count();
    if named == 0 && !flags.contains_key("load-script") {
        return Ok(None);
    }
    if named != LOAD_FLAGS.len() {
        return Err("invalid_arguments");
    }
    let port: u16 = flags["load-port"]
        .parse()
        .map_err(|_| "invalid_arguments")?;
    if port == 0 {
        return Err("invalid_arguments");
    }
    let script = flags
        .get("load-script")
        .map_or_else(|| default_script(Path::new(".")), PathBuf::from);
    let metrilark_bin = std::env::current_exe().map_err(|_| "invalid_arguments")?;
    Ok(Some(LoadTarget {
        script,
        backup_id: backup_id.to_owned(),
        container: flags["load-target"].to_owned(),
        port,
        network: flags["load-network"].to_owned(),
        image: flags["load-image"].to_owned(),
        metrilark_bin,
        secrets: PathBuf::from(flags["load-secrets"]),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn flags<'a>(pairs: &[(&'a str, &'a str)]) -> BTreeMap<&'a str, &'a str> {
        pairs.iter().copied().collect()
    }

    const BASE: [(&str, &str); 2] = [
        ("ch", "ch-20261217"),
        ("started-at", "2026-12-17T00:00:00Z"),
    ];

    fn with<'a>(extra: &[(&'a str, &'a str)]) -> BTreeMap<&'a str, &'a str> {
        let mut all: Vec<(&str, &str)> = BASE.to_vec();
        all.extend_from_slice(extra);
        flags(&all)
    }

    #[test]
    fn restore_step12_defaults_to_the_half_before_replay() {
        let args = parse(&with(&[])).expect("valid");
        assert_eq!(args.phase, Phase::BeforeReplay);
        assert_eq!(args.backup_id, "ch-20261217");
        assert!(args.load.is_none());
        let after = parse(&with(&[("phase", "after-replay")])).expect("valid");
        assert_eq!(after.phase, Phase::AfterReplay);
    }

    #[test]
    fn restore_step12_refuses_bad_arguments() {
        for bad in [
            flags(&[("started-at", "2026-12-17T00:00:00Z")]),
            flags(&[("ch", "ch-1")]),
            flags(&[("ch", "../ch"), ("started-at", "2026-12-17T00:00:00Z")]),
            flags(&[("ch", "ch-1"), ("started-at", "yesterday")]),
            with(&[("phase", "replay")]),
            with(&[("pg", "pg-1")]),
        ] {
            assert_eq!(parse(&bad).expect_err("refused"), "invalid_arguments");
        }
    }

    #[test]
    fn restore_step12_loader_flags_come_whole_and_only_before_replay() {
        let all = [
            ("load-target", "ch-new"),
            ("load-port", "8123"),
            ("load-network", "restore-net"),
            ("load-image", "sidecar:1"),
            ("load-secrets", "/run/restore"),
        ];
        let args = parse(&with(&all)).expect("valid");
        let load = args.load.expect("loader");
        assert_eq!((load.container.as_str(), load.port), ("ch-new", 8123));
        assert_eq!(load.backup_id, "ch-20261217");
        for skipped in 0..all.len() {
            let mut partial: Vec<_> = all.to_vec();
            partial.remove(skipped);
            assert!(parse(&with(&partial)).is_err(), "missing {skipped}");
        }
        assert!(parse(&with(&[("load-script", "./x.sh")])).is_err());
        let mut late: Vec<_> = all.to_vec();
        late.push(("phase", "after-replay"));
        assert!(parse(&with(&late)).is_err());
        let mut bad_port: Vec<_> = all.to_vec();
        bad_port[1] = ("load-port", "0");
        assert!(parse(&with(&bad_port)).is_err());
    }
}
