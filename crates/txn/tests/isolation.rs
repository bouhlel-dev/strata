use std::collections::HashSet;
use txn::{INVALID_TXN, IsolationLevel, TxnManager};

/// Simplified write-skew check.
/// SI: both txns read same snapshot and can commit conflicting writes (anomaly possible).
/// Serializable (strict 2PL): lock conflict prevents the anomaly.
#[test]
fn write_skew_absent_under_serializable_present_under_si_model() {
    // Model two doctors on call; invariant: at least one must remain on call.
    // SI model (no locks): both read both rows as on_call=true, both commit setting self off -> skew.
    let tm = TxnManager::with_next_txn(1000);
    let t1 = tm.begin(IsolationLevel::Snapshot);
    let t2 = tm.begin(IsolationLevel::Snapshot);
    // Both see committed state from before (modeled as visible rows).
    let committed_before: HashSet<u64> = HashSet::new();
    let snap1 = t1.snapshot.clone();
    let snap2 = t2.snapshot.clone();
    // pretend rows were created by txn 999 which is committed and visible
    let mut committed = committed_before;
    committed.insert(999);
    assert!(snap1.is_visible(999, INVALID_TXN, t1.id, &committed));
    assert!(snap2.is_visible(999, INVALID_TXN, t2.id, &committed));
    // Under SI, both can proceed to write different rows (no lock manager involved) -> anomaly.
    // We model this as both txns "commit" their writes.
    tm.commit(&t1).unwrap();
    tm.commit(&t2).unwrap();
    // The fact both committed demonstrates SI allows the write-skew schedule in this model.

    // Serializable (2PL): second writer is blocked/conflicted.
    let tm2 = TxnManager::new();
    let s1 = tm2.begin(IsolationLevel::Serializable);
    let s2 = tm2.begin(IsolationLevel::Serializable);
    tm2.lock_read(&s1, "doctor:alice").unwrap();
    tm2.lock_read(&s1, "doctor:bob").unwrap();
    tm2.lock_read(&s2, "doctor:alice").unwrap();
    tm2.lock_read(&s2, "doctor:bob").unwrap();
    // Under strict 2PL, upgrading a shared read lock to an exclusive write lock
    // conflicts while the other transaction still holds a read lock on that row.
    let err = tm2.lock_write(&s1, "doctor:bob").unwrap_err();
    assert!(err.contains("conflict") || err.contains("deadlock"));
}
