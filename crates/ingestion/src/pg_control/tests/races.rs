//! Loads of one key are not single-flight: answers ending out of order must
//! not undo a revocation, nor drop a record read after an older "unknown".
use super::super::engine::LOAD_DEADLINE;
use super::fakes::{Reply, Rig};
use super::{advance, is_unknown, millis, public, resolved, secs, served};
use crate::http::{ControlPlane, Lookup};

/// Before the fix the late success removed the newer negative entry and put
/// the revoked record back in the cache.
#[tokio::test(start_paused = true)]
async fn an_older_success_ending_late_does_not_undo_a_revocation() {
    let rig = Rig::new();
    let key = public(1);
    rig.loader.set(Reply::Slow(millis(300)));
    let (early, ()) = tokio::join!(rig.core.lookup(&key), async {
        // The second read is sent later than the first.
        advance(millis(10)).await;
        rig.loader.set(Reply::Unknown);
        assert!(matches!(rig.core.refresh(&key).await, Lookup::Unknown));
        advance(millis(300)).await;
    });
    // The request that sent first still gets its answer...
    resolved(early);
    // ...but the cache keeps the revocation.
    assert!(is_unknown(&rig, &key).await);
    assert_eq!(rig.loader.calls(), 2, "answered from the negative entry");
}

#[tokio::test(start_paused = true)]
async fn an_older_unknown_ending_late_does_not_drop_a_newer_record() {
    let rig = Rig::new();
    let key = public(1);
    rig.loader.set(Reply::SlowUnknown(millis(300)));
    let (early, ()) = tokio::join!(rig.core.lookup(&key), async {
        advance(millis(10)).await;
        rig.loader.set(Reply::Record);
        resolved(rig.core.refresh(&key).await);
        advance(millis(300)).await;
    });
    assert!(matches!(early, Lookup::Unknown));
    let served = resolved(rig.core.lookup(&key).await);
    assert!(served.fresh(rig.now()));
    assert_eq!(rig.loader.calls(), 2, "served from the newer record");
}

/// Before the fix a request whose read failed answered from the record it
/// had seen before the read: a revocation that arrived meanwhile was undone
/// once by the stale record.
#[tokio::test(start_paused = true)]
async fn a_failed_read_does_not_serve_stale_a_record_revoked_meanwhile() {
    let rig = Rig::new();
    let key = public(1);
    served(&rig, &key).await;
    advance(secs(60)).await;
    rig.loader.set(Reply::Hang);
    let (late, ()) = tokio::join!(rig.core.lookup(&key), async {
        advance(millis(10)).await;
        rig.loader.set(Reply::Unknown);
        assert!(matches!(rig.core.refresh(&key).await, Lookup::Unknown));
        advance(LOAD_DEADLINE).await;
    });
    assert!(matches!(late, Lookup::Unknown), "{late:?}");
}
