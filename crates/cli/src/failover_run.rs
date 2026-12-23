//! `metrilark failover run` (4-08 S18): the order of
//! [`metrilark_ops::failover`] over the real `cp_failover` steps, the journal's
//! `failover` login, the lifecycle copy and `api billing-reconcile`.
//!
//! Fencing, the local promotion and the services (start, stop, cache reset)
//! run over the nodes of `METRILARK__NODES__*` with the dry-run provider
//! (4-08 P3a C, development and test only); without a `NODES` section the
//! run refuses with `failover_hosts_adapter_missing`. The journal hand-off
//! of steps 7–9 has no adapter yet (4-07 S23c): `Journal::ready` refuses
//! `journal_handoff_adapter_missing` before the first call to a host or a
//! base, so the pools stay lazy and never connect.
use crate::{explicit_uuid, failover, output, rejoin, restore, settings};
use chrono::{DateTime, Utc};
use metrilark_core::config::PostgresSettings;
use metrilark_core::deploy::DeployEnv;
use metrilark_core::telemetry::{self, LogFormat};
use metrilark_ops::failover::{
    FailoverDone, FailoverOutcome, FailoverPlan, FailoverRunError, FailureEvidence, Hosts,
    JournalLogin, PortError, Promoted, RegistryStep,
};
use metrilark_ops::restore::core::promote_actor::FenceReceipt;
use metrilark_ops::restore::cp_failover::Failover;
use metrilark_storage::lifecycle_copy::S3Copy;
use uuid::Uuid;

const HOSTS_MISSING: PortError = PortError("failover_hosts_adapter_missing");

/// `failover run --operation <uuid> --started-at <rfc3339> --reason <text>
/// [--accept-degradation-loss]`.
pub fn command(args: &[&str]) -> Result<(), &'static str> {
    match args {
        ["run", rest @ ..] => run(parse(rest)?),
        _ => Err("invalid_arguments"),
    }
}

fn parse(args: &[&str]) -> Result<FailoverPlan, &'static str> {
    let mut accept_degradation_loss = false;
    let mut values = std::collections::BTreeMap::new();
    let mut rest = args;
    while let [flag, tail @ ..] = rest {
        rest = tail;
        match *flag {
            "--accept-degradation-loss" if !accept_degradation_loss => {
                accept_degradation_loss = true;
            }
            "--operation" | "--started-at" | "--reason" => {
                let [value, tail @ ..] = rest else {
                    return Err("invalid_arguments");
                };
                if values.insert(*flag, *value).is_some() {
                    return Err("invalid_arguments");
                }
                rest = tail;
            }
            _ => return Err("invalid_arguments"),
        }
    }
    let value = |flag: &str| values.get(flag).copied().ok_or("invalid_arguments");
    let reason = value("--reason")?;
    if reason.trim().is_empty() {
        return Err("invalid_arguments");
    }
    Ok(FailoverPlan {
        operation: explicit_uuid(value("--operation")?)?,
        started_at: DateTime::parse_from_rfc3339(value("--started-at")?)
            .map(|at| at.to_utc())
            .map_err(|_| "invalid_arguments")?,
        reason: reason.to_owned(),
        accept_degradation_loss,
    })
}

fn run(plan: FailoverPlan) -> Result<(), &'static str> {
    telemetry::init(LogFormat::Json).map_err(|_| "telemetry_initialization_failed")?;
    let control_plane = settings::load_failover()?;
    let journal = settings::load_journal_failover()?;
    let (copy, env) = settings::load_lifecycle_copy()?;
    let copy = S3Copy::from_config(&copy, env)?;
    let mut hosts = hosts(&plan, env, &journal)?;
    // Every line of a dry run says so (D5).
    let label = match hosts {
        #[cfg(feature = "fake-providers")]
        CliHosts::Nodes(_) => format!(" provider={}", metrilark_ops::fencing::dry_run::NAME),
        CliHosts::Unwired | CliHosts::Refused(_) => String::new(),
    };
    let outcome = failover::block_on(async move {
        let control_plane = metrilark_storage::postgres::lazy_pool(&control_plane, "failover_db")
            .map_err(|_| "failover_credentials_invalid")?;
        let journal = metrilark_storage::postgres::lazy_pool(&journal, "journal_failover_db")
            .map_err(|_| "journal_failover_credentials_invalid")?;
        let failover = Failover::for_failover(control_plane, plan.operation);
        let mut journal = JournalLogin::new(journal);
        let result =
            metrilark_ops::failover::run(&plan, &mut hosts, &mut journal, &failover, &copy).await;
        failover.close().await;
        journal.close().await;
        Ok(result)
    })?;
    match outcome {
        Ok(FailoverDone::Completed(outcome)) => report(&outcome, &label),
        Ok(FailoverDone::Resumed { shredded }) => {
            output(&format!("failover resumed: shredded={shredded}{label}\n"))
        }
        Err(error) => stopped(error, &label),
    }
}

fn report(outcome: &FailoverOutcome, label: &str) -> Result<(), &'static str> {
    let registry = match &outcome.registry {
        RegistryStep::Reconciled(summary) => format!(
            "reconciled restored={} held={}",
            summary.restored,
            summary.held.len()
        ),
        RegistryStep::Deferred(code) => format!("deferred copy={code}"),
    };
    output(&format!(
        "failover done: registry={registry} reapplied={} shredded={} letters_cancelled={} provider_calls_held={} billing_reconciled={}{label}\n",
        outcome.reapplied.reapplied,
        outcome.shredded,
        outcome.quarantined.letters_cancelled,
        outcome.quarantined.provider_calls_held,
        outcome.billing.reconciled,
    ))
}

/// The step goes to stdout, the code to stderr; a refused grant is the wrong
/// login, not a broken database.
fn stopped(error: FailoverRunError, label: &str) -> Result<(), &'static str> {
    output(&format!("failover stopped: step={}{label}\n", error.step()))?;
    Err(match error.code() {
        "db_permission_denied" => "failover_permission_denied",
        code => code,
    })
}

/// The node-level steps: unwired without a `NODES` section, refused with the
/// first code their configuration fails on, or the nodes over SSH with the
/// dry-run provider (decision D5). `api billing-reconcile` runs here.
enum CliHosts {
    Unwired,
    Refused(&'static str),
    #[cfg(feature = "fake-providers")]
    Nodes(Box<node_run::NodeRun>),
}

/// Reads the hosts' configuration; no ssh runs, no connection opens and
/// nothing is written: a refusal later in the run leaves no trace.
fn hosts(
    plan: &FailoverPlan,
    env: Option<DeployEnv>,
    journal: &PostgresSettings,
) -> Result<CliHosts, &'static str> {
    let env = settings::env_name(env);
    let provider = settings::load_fencing_provider(env)?;
    let Some(nodes) = settings::load_nodes()? else {
        return Ok(CliHosts::Unwired);
    };
    let channel = match rejoin::node_channel(env, &nodes) {
        Ok(channel) => channel,
        Err(code) => return Ok(CliHosts::Refused(code)),
    };
    if provider.is_none() {
        return Ok(CliHosts::Refused("failover_provider_adapter_missing"));
    }
    node_run::open(plan, env, channel, nodes, journal)
}

/// The dry-run node run exists only in a `fake-providers` build (D5).
#[cfg(feature = "fake-providers")]
mod node_run {
    use super::CliHosts;
    use crate::settings::NodesSettings;
    use metrilark_core::config::PostgresSettings;
    use metrilark_ingestion::journal_init::host_record::Slot;
    use metrilark_ops::failover::FailoverPlan;
    use metrilark_ops::fencing::Stopped;
    use metrilark_ops::fencing::dry_run::DryRunProvider;
    use metrilark_ops::fencing::node::SshNodes;
    use metrilark_ops::fencing::node_hosts::{NodeHosts, NodePorts};
    use metrilark_ops::fencing::record_session::NodeRecords;
    use metrilark_ops::restore::core::allocator::{JournalPrimary as _, Meta};
    use metrilark_ops::restore::journal::Primary;
    use uuid::Uuid;

    pub(super) type NodeRun = NodeHosts<SshPorts, DryRunProvider>;

    pub(super) fn open(
        plan: &FailoverPlan,
        env: Option<&str>,
        channel: SshNodes,
        nodes: NodesSettings,
        journal: &PostgresSettings,
    ) -> Result<CliHosts, &'static str> {
        let provider = match DryRunProvider::open(&nodes.state_dir, env) {
            Ok(provider) => provider,
            Err(code) => return Ok(CliHosts::Refused(code)),
        };
        let state_dir = nodes.state_dir.clone();
        let ports = SshPorts {
            channel,
            nodes,
            journal: journal.clone(),
        };
        Ok(CliHosts::Nodes(Box::new(NodeHosts::new(
            ports,
            provider,
            plan.operation,
            state_dir,
            true,
        ))))
    }

    /// The SSH channel, the candidate's rejoin session and its journal.
    pub(super) struct SshPorts {
        channel: SshNodes,
        nodes: NodesSettings,
        /// The journal `failover` login; its host is each node's address.
        journal: PostgresSettings,
    }

    impl NodePorts for SshPorts {
        type Channel = SshNodes;
        type Records = NodeRecords;
        type Primary = Primary;

        fn check(&self) -> Result<(), &'static str> {
            self.channel.check_pinned()
        }

        fn channel(&self) -> SshNodes {
            self.channel.clone()
        }

        async fn records(&mut self, slot: Slot, operation: Uuid) -> Result<NodeRecords, Stopped> {
            NodeRecords::open(&self.channel, slot, operation).await
        }

        async fn primary(&mut self, slot: Slot) -> Result<Primary, Stopped> {
            let target = match slot {
                Slot::A => self.nodes.slot_a,
                Slot::B => self.nodes.slot_b,
            };
            let mut login = self.journal.clone();
            login.host = target.address.to_string();
            connect(&login).await
        }

        /// Through the run's own journal login, as configured: no node.
        async fn meta(&mut self) -> Result<Meta, Stopped> {
            let mut journal = connect(&self.journal).await?;
            Ok(journal.meta().await?)
        }

        /// No node step reports the node's own environment: `metrilark-host`
        /// reads its `node-environment` file only as the gate of the
        /// recovery steps. Until a step answers it, no node declares
        /// anything, so a dry run is refused before its first node step
        /// (`node_environment_undeclared`).
        async fn declared_environment(&mut self, _slot: Slot) -> Result<Option<String>, Stopped> {
            Ok(None)
        }
    }

    /// The journal as `login`; one detached connection.
    async fn connect(login: &PostgresSettings) -> Result<Primary, Stopped> {
        let pool = metrilark_storage::postgres::lazy_pool(login, "journal_failover_db")
            .map_err(|_| Stopped::Closed("journal_failover_credentials_invalid"))?;
        let connection = pool
            .acquire()
            .await
            .map_err(|_| Stopped::Retry("db_connection"))?
            .detach();
        Ok(Primary::new(connection))
    }
}

/// A build without `fake-providers` has no provider, so no node run:
/// `CliHosts` has no `Nodes` and this `NodeRun` has no value.
#[cfg(not(feature = "fake-providers"))]
mod node_run {
    use super::CliHosts;
    use crate::settings::NodesSettings;
    use chrono::{DateTime, Utc};
    use metrilark_core::config::PostgresSettings;
    use metrilark_ops::failover::{FailoverPlan, FailureEvidence, Hosts, PortError, Promoted};
    use metrilark_ops::fencing::node::SshNodes;
    use metrilark_ops::restore::core::promote_actor::FenceReceipt;
    use uuid::Uuid;

    pub(super) enum NodeRun {}

    pub(super) fn open(
        _plan: &FailoverPlan,
        _env: Option<&str>,
        _channel: SshNodes,
        _nodes: NodesSettings,
        _journal: &PostgresSettings,
    ) -> Result<CliHosts, &'static str> {
        Ok(CliHosts::Refused("fencing_provider_unavailable"))
    }

    impl Hosts for NodeRun {
        fn ready(&self) -> Result<(), PortError> {
            match *self {}
        }
        async fn failure(&mut self) -> Result<FailureEvidence, PortError> {
            match *self {}
        }
        async fn close(&mut self) -> Result<(), PortError> {
            match *self {}
        }
        async fn fence(&mut self, _operation: Uuid) -> Result<FenceReceipt, PortError> {
            match *self {}
        }
        async fn promote(
            &mut self,
            _operation: Uuid,
            _fence: &FenceReceipt,
        ) -> Result<Promoted, PortError> {
            match *self {}
        }
        async fn billing_reconcile(&mut self, _since: DateTime<Utc>) -> Result<i32, PortError> {
            match *self {}
        }
        async fn open_ingest(&mut self) -> Result<(), PortError> {
            match *self {}
        }
        async fn start_salt_rotator(&mut self) -> Result<(), PortError> {
            match *self {}
        }
        async fn open_api(&mut self) -> Result<(), PortError> {
            match *self {}
        }
    }
}

impl CliHosts {
    fn nodes(&mut self) -> Result<&mut node_run::NodeRun, PortError> {
        match self {
            #[cfg(feature = "fake-providers")]
            Self::Nodes(hosts) => Ok(hosts),
            Self::Refused(code) => Err(PortError(code)),
            Self::Unwired => Err(HOSTS_MISSING),
        }
    }
}

impl Hosts for CliHosts {
    fn ready(&self) -> Result<(), PortError> {
        match self {
            #[cfg(feature = "fake-providers")]
            Self::Nodes(hosts) => hosts.ready(),
            Self::Refused(code) => Err(PortError(code)),
            Self::Unwired => Err(HOSTS_MISSING),
        }
    }

    async fn failure(&mut self) -> Result<FailureEvidence, PortError> {
        self.nodes()?.failure().await
    }

    async fn close(&mut self) -> Result<(), PortError> {
        self.nodes()?.close().await
    }

    async fn fence(&mut self, operation: Uuid) -> Result<FenceReceipt, PortError> {
        self.nodes()?.fence(operation).await
    }

    async fn promote(
        &mut self,
        operation: Uuid,
        fence: &FenceReceipt,
    ) -> Result<Promoted, PortError> {
        self.nodes()?.promote(operation, fence).await
    }

    async fn billing_reconcile(&mut self, since: DateTime<Utc>) -> Result<i32, PortError> {
        restore::run_api_reconcile(since).map_err(PortError)
    }

    async fn open_ingest(&mut self) -> Result<(), PortError> {
        self.nodes()?.open_ingest().await
    }

    async fn start_salt_rotator(&mut self) -> Result<(), PortError> {
        self.nodes()?.start_salt_rotator().await
    }

    async fn open_api(&mut self) -> Result<(), PortError> {
        self.nodes()?.open_api().await
    }
}
