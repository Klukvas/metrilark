//! The guard's ops listener (4-08 D-4): `/metrics` with the gauges of
//! `journal_guard::gauges` through the services' recorder and ops router,
//! plus `/healthz` and a probe-less `/readyz`. Loopback by default.
use metrilark_core::health::Readiness;
use metrilark_core::shutdown::Shutdown;
use std::net::SocketAddr;
use std::time::Duration;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

/// `/readyz` has no probe to wait for; the value only bounds an empty set.
const PROBE_TIMEOUT: Duration = Duration::from_secs(1);

#[derive(Debug)]
pub struct Ops {
    stop: oneshot::Sender<()>,
    served: JoinHandle<std::io::Result<()>>,
}

/// Installs the global recorder. A taken port fails start-up, as it does for
/// the services, before the guard changes anything.
pub async fn start(addr: SocketAddr) -> Result<Ops, &'static str> {
    let handle = metrilark_server::metrics::install_recorder()
        .map_err(|_| "journal_guard_metrics_unavailable")?;
    let listener = metrilark_server::bind("ops", addr)
        .await
        .map_err(|_| "journal_guard_ops_bind_failed")?;
    let router =
        metrilark_server::ops_router(Readiness::new(Vec::new(), PROBE_TIMEOUT), Some(handle));
    let (stop, stopped) = oneshot::channel::<()>();
    let shutdown = Shutdown::on(async move {
        // A dropped sender also means stop.
        let _ = stopped.await;
    });
    let served = tokio::spawn(listener.serve(router, shutdown));
    Ok(Ops { stop, served })
}

impl Ops {
    /// Stops the listener once the guard has stopped.
    pub async fn stop(self) -> Result<(), &'static str> {
        // An error means the server already ended; its result says why.
        let _ = self.stop.send(());
        match self.served.await {
            Ok(Ok(())) => Ok(()),
            Ok(Err(_)) | Err(_) => Err("journal_guard_ops_failed"),
        }
    }
}

#[cfg(test)]
mod tests {
    use metrilark_ingestion::journal_guard::gauges;
    use std::time::Duration;

    fn rendered(set: impl FnOnce()) -> String {
        let recorder = metrilark_server::metrics::recorder_builder()
            .expect("buckets")
            .build_recorder();
        let handle = recorder.handle();
        metrics::with_local_recorder(&recorder, set);
        handle.render()
    }

    fn value(text: &str, name: &str) -> f64 {
        text.lines()
            .find_map(|line| line.strip_prefix(name)?.strip_prefix(' '))
            .unwrap_or_else(|| panic!("{name} missing: {text}"))
            .parse()
            .expect("number")
    }

    #[test]
    fn every_gauge_exists_from_the_start_at_zero() {
        let text = rendered(gauges::zero);
        for name in gauges::ALL {
            assert_eq!(value(&text, name), 0.0, "{name}");
        }
    }

    #[test]
    fn the_textfile_declares_the_names_and_types_of_the_http_metrics() {
        let types = |text: &str| {
            let mut found: Vec<String> = text
                .lines()
                .filter(|line| line.starts_with("# TYPE "))
                .map(str::to_owned)
                .collect();
            found.sort();
            found
        };
        let http = rendered(gauges::zero);
        let textfile = metrilark_ingestion::journal_guard::render_textfile("a", [0.0; 4]);
        assert_eq!(types(&http), types(&textfile));
        assert_eq!(types(&http).len(), gauges::ALL.len());
    }

    #[test]
    fn heartbeat_degradation_and_empty_parameter_are_published() {
        let text = rendered(|| {
            gauges::zero();
            gauges::heartbeat_written();
            gauges::degraded(Duration::from_secs(600));
            gauges::standby_names_empty(Duration::from_secs(301));
        });
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("after 1970")
            .as_secs_f64();
        assert!(
            (now - value(&text, gauges::HEARTBEAT)).abs() < 60.0,
            "{text}"
        );
        assert_eq!(value(&text, gauges::DEGRADED), 1.0);
        let since = value(&text, gauges::DEGRADED_SINCE);
        assert!((now - 600.0 - since).abs() < 60.0, "{text}");
        assert_eq!(value(&text, gauges::STANDBY_NAMES_EMPTY), 301.0);
        let text = rendered(|| {
            gauges::degraded(Duration::from_secs(5));
            gauges::synchronous();
        });
        assert_eq!(value(&text, gauges::DEGRADED), 0.0);
        assert_eq!(value(&text, gauges::DEGRADED_SINCE), 0.0);
    }
}
