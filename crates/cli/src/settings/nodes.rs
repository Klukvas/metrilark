//! The node settings of `failover run` and `rejoin` (4-08 P3a C): the two
//! journal nodes (`METRILARK__NODES__*`) and the fencing provider
//! (`METRILARK__FENCING__PROVIDER`, decision D5).

use config::{Config, ConfigError, Environment, Map};
use metrilark_core::deploy::DeployEnv;
use metrilark_ops::fencing::node::NodeTarget;
use std::path::PathBuf;

/// The two journal nodes: only `METRILARK__NODES__*`. `None` when no
/// `NODES` key is set at all; a partial or malformed section is refused.
/// The state directory's path rules are `SshNodes::new`'s, checked where the
/// channel is built.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NodesSettings {
    pub state_dir: PathBuf,
    pub slot_a: NodeTarget,
    pub slot_b: NodeTarget,
}

/// The dry-run provider's name; the provider itself exists only in a
/// `fake-providers` build.
const DRY_RUN: &str = "dry-run";

const NODES_INVALID: &str = "nodes_configuration_invalid";
const NODE_KEYS: [&str; 5] = [
    "nodes.state_dir",
    "nodes.slot_a.address",
    "nodes.slot_a.incarnation",
    "nodes.slot_b.address",
    "nodes.slot_b.incarnation",
];

pub fn load_nodes() -> Result<Option<NodesSettings>, &'static str> {
    load_nodes_from(None)
}

fn environment(source: Option<Map<String, String>>) -> Result<Config, ConfigError> {
    Config::builder()
        .add_source(
            Environment::with_prefix("METRILARK")
                .prefix_separator("__")
                .separator("__")
                .source(source),
        )
        .build()
}

fn load_nodes_from(
    source: Option<Map<String, String>>,
) -> Result<Option<NodesSettings>, &'static str> {
    let rest = environment(source).map_err(|_| NODES_INVALID)?;
    let mut values = Vec::with_capacity(NODE_KEYS.len());
    for key in NODE_KEYS {
        match rest.get_string(key) {
            Ok(value) => values.push(Some(value)),
            Err(ConfigError::NotFound(_)) => values.push(None),
            Err(_) => return Err(NODES_INVALID),
        }
    }
    if values.iter().all(Option::is_none) {
        return Ok(None);
    }
    let [Some(state_dir), Some(a), Some(a_id), Some(b), Some(b_id)] = values.as_slice() else {
        return Err(NODES_INVALID);
    };
    let (slot_a, slot_b) = (target(a, a_id)?, target(b, b_id)?);
    if slot_a.address == slot_b.address || slot_a.incarnation == slot_b.incarnation {
        return Err(NODES_INVALID);
    }
    Ok(Some(NodesSettings {
        state_dir: PathBuf::from(state_dir),
        slot_a,
        slot_b,
    }))
}

fn target(address: &str, incarnation: &str) -> Result<NodeTarget, &'static str> {
    let id = crate::explicit_uuid(incarnation).map_err(|_| NODES_INVALID)?;
    // Canonical only: the id names the node's known_hosts file.
    if id.hyphenated().to_string() != incarnation {
        return Err(NODES_INVALID);
    }
    Ok(NodeTarget {
        address: address.parse().map_err(|_| NODES_INVALID)?,
        incarnation: id,
    })
}

/// `METRILARK__FENCING__PROVIDER` (decision D5): unset means no provider
/// adapter; `dry-run` only in a `fake-providers` build with `METRILARK__ENV`
/// development or test; anything else is refused.
pub fn load_fencing_provider(env: Option<&str>) -> Result<Option<&'static str>, &'static str> {
    load_fencing_provider_from(None, env)
}

fn load_fencing_provider_from(
    source: Option<Map<String, String>>,
    env: Option<&str>,
) -> Result<Option<&'static str>, &'static str> {
    let rest = environment(source).map_err(|_| "fencing_provider_invalid")?;
    match rest.get_string("fencing.provider") {
        Ok(name) => select(&name, env).map(|()| Some(DRY_RUN)),
        Err(ConfigError::NotFound(_)) => Ok(None),
        Err(_) => Err("fencing_provider_invalid"),
    }
}

#[cfg(feature = "fake-providers")]
fn select(name: &str, env: Option<&str>) -> Result<(), &'static str> {
    metrilark_ops::fencing::dry_run::select(name, env)
}

/// A release build has no dry-run provider: its name is known but never
/// available.
#[cfg(not(feature = "fake-providers"))]
fn select(name: &str, _env: Option<&str>) -> Result<(), &'static str> {
    if name == DRY_RUN {
        Err("fencing_provider_unavailable")
    } else {
        Err("fencing_provider_invalid")
    }
}

/// `METRILARK__ENV` as written (the `DeployEnv` serde name), for the node
/// channel's own environment check; `deploy_env` has validated it.
pub fn env_name(env: Option<DeployEnv>) -> Option<&'static str> {
    env.map(|env| match env {
        DeployEnv::Development => "development",
        DeployEnv::Test => "test",
        DeployEnv::StagingLocal => "staging-local",
        DeployEnv::Staging => "staging",
        DeployEnv::Production => "production",
    })
}

#[cfg(test)]
mod tests {
    use super::{load_fencing_provider_from, load_nodes_from};
    use config::Map;

    fn nodes(extra: &[(&str, &str)]) -> Map<String, String> {
        [
            ("METRILARK__NODES__STATE_DIR", "/var/lib/metrilark-operator"),
            ("METRILARK__NODES__SLOT_A__ADDRESS", "192.0.2.10"),
            (
                "METRILARK__NODES__SLOT_A__INCARNATION",
                "00000000-0000-0000-0000-0000000000a1",
            ),
            ("METRILARK__NODES__SLOT_B__ADDRESS", "192.0.2.11"),
            (
                "METRILARK__NODES__SLOT_B__INCARNATION",
                "00000000-0000-0000-0000-0000000000b1",
            ),
        ]
        .iter()
        .chain(extra)
        .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
        .collect()
    }

    #[test]
    fn the_nodes_section_is_all_or_nothing_and_well_formed() {
        assert_eq!(load_nodes_from(Some(Map::new())), Ok(None));
        let loaded = load_nodes_from(Some(nodes(&[]))).expect("valid");
        let loaded = loaded.expect("configured");
        assert_eq!(loaded.slot_a.address.to_string(), "192.0.2.10");
        let partial: Map<String, String> = nodes(&[])
            .into_iter()
            .filter(|(key, _)| !key.ends_with("SLOT_B__ADDRESS"))
            .collect();
        assert_eq!(
            load_nodes_from(Some(partial)),
            Err("nodes_configuration_invalid")
        );
        for (key, value) in [
            ("METRILARK__NODES__SLOT_A__ADDRESS", "node-a.example"),
            ("METRILARK__NODES__SLOT_A__ADDRESS", "192.0.2.11"),
            (
                "METRILARK__NODES__SLOT_B__INCARNATION",
                "00000000-0000-0000-0000-000000000000",
            ),
            (
                "METRILARK__NODES__SLOT_B__INCARNATION",
                "000000000000000000000000000000b1",
            ),
        ] {
            assert_eq!(
                load_nodes_from(Some(nodes(&[(key, value)]))),
                Err("nodes_configuration_invalid"),
                "{key}={value}"
            );
        }
    }

    /// D5: the dry-run provider needs the build feature and a disposable
    /// environment; another name is refused, unset is no provider. A
    /// release build (no feature) refuses `dry-run` as unavailable.
    #[test]
    fn the_fencing_provider_is_dry_run_only_where_allowed() {
        let key = "METRILARK__FENCING__PROVIDER";
        let source = |value: &str| Some([(key.to_owned(), value.to_owned())].into());
        let load = load_fencing_provider_from;
        assert_eq!(load(Some(Map::new()), Some("test")), Ok(None));
        let expected = if cfg!(feature = "fake-providers") {
            Ok(Some("dry-run"))
        } else {
            Err("fencing_provider_unavailable")
        };
        for env in ["development", "test"] {
            assert_eq!(load(source("dry-run"), Some(env)), expected, "{env}");
        }
        for env in [
            None,
            Some("staging"),
            Some("staging-local"),
            Some("production"),
        ] {
            assert_eq!(
                load(source("dry-run"), env),
                Err("fencing_provider_unavailable"),
                "{env:?}"
            );
        }
        assert_eq!(
            load(source("hetzner"), Some("test")),
            Err("fencing_provider_invalid")
        );
    }

    #[cfg(feature = "fake-providers")]
    #[test]
    fn the_name_is_the_providers_own() {
        assert_eq!(super::DRY_RUN, metrilark_ops::fencing::dry_run::NAME);
    }
}
