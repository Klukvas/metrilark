//! Stop exactly during the second read of the selected backup, after
//! ClickHouse answered but before the comparison child can reply.
use super::*;
use std::sync::mpsc;
use std::time::Duration;
use tokio::sync::oneshot;

#[derive(Default)]
pub(super) struct Barrier(Mutex<Option<Wait>>);

struct Wait {
    remaining: usize,
    reached: oneshot::Sender<()>,
    resume: mpsc::Receiver<()>,
}

impl Barrier {
    pub(super) fn intercept(&self, target: &str) {
        if target.split('?').next() != Some("/restore/manifests/ledger/pre-incident.done.json")
            || target.contains("versionId=")
        {
            return;
        }
        let mut waiting = self.0.lock().unwrap();
        if let Some(wait) = waiting.as_mut() {
            wait.remaining -= 1;
            if wait.remaining == 0 {
                let wait = waiting.take().unwrap();
                let _ = wait.reached.send(());
                let _ = wait.resume.recv_timeout(Duration::from_secs(8));
            }
        }
    }
}

impl Archive {
    pub(crate) fn hold_final_read(&self) -> (oneshot::Receiver<()>, mpsc::Sender<()>) {
        let (notify, reached) = oneshot::channel();
        let (resume, go) = mpsc::channel();
        let mut state = self.barrier.0.lock().unwrap();
        assert!(state.is_none());
        *state = Some(Wait {
            remaining: 2,
            reached: notify,
            resume: go,
        });
        (reached, resume)
    }
}
