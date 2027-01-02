//! Transaction manager, MVCC visibility, locks, and isolation primitives.

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};

pub type TxnId = u64;
pub const INVALID_TXN: TxnId = 0;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum IsolationLevel {
    ReadCommitted,
    Snapshot,
    Serializable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TxnState {
    Active,
    Committed,
    Aborted,
}

#[derive(Debug, Clone)]
pub struct Snapshot {
    pub xmin: TxnId, // txns < xmin are all committed/aborted
    pub xmax: TxnId, // next txn id at snapshot time
    pub active: HashSet<TxnId>,
}

impl Snapshot {
    pub fn is_visible(
        &self,
        xmin: TxnId,
        xmax: TxnId,
        my_txn: TxnId,
        committed: &HashSet<TxnId>,
    ) -> bool {
        // creator visible?
        let creator_visible = xmin == my_txn
            || (committed.contains(&xmin) && !self.active.contains(&xmin) && xmin < self.xmax);
        if !creator_visible {
            return false;
        }
        // not deleted invisibly
        if xmax == INVALID_TXN {
            return true;
        }
        if xmax == my_txn {
            return false;
        } // deleted by self
        let deleter_committed =
            committed.contains(&xmax) && !self.active.contains(&xmax) && xmax < self.xmax;
        !deleter_committed
    }
}

#[derive(Debug)]
struct TxnEntry {
    state: TxnState,
}

#[derive(Debug)]
pub struct TxnManager {
    next_txn: AtomicU64,
    inner: Mutex<TxnInner>,
}

#[derive(Debug, Default)]
struct TxnInner {
    txns: HashMap<TxnId, TxnEntry>,
    committed: HashSet<TxnId>,
    aborted: HashSet<TxnId>,
    // simple lock manager: key -> owner txns (shared/exclusive simplified)
    write_locks: HashMap<String, TxnId>,
    read_locks: HashMap<String, HashSet<TxnId>>,
    // wait-for edges for deadlock detection: waiter -> holder
    waits_for: HashMap<TxnId, HashSet<TxnId>>,
}

#[derive(Debug, Clone)]
pub struct TxnHandle {
    pub id: TxnId,
    pub isolation: IsolationLevel,
    pub snapshot: Snapshot,
}

#[derive(Debug, Clone, Default)]
pub struct Savepoint {
    pub name: String,
    pub write_lock_keys: Vec<String>,
}

impl TxnManager {
    pub fn new() -> Self {
        Self::with_next_txn(1)
    }

    /// Create a manager whose next transaction id is `next`, used to avoid
    /// reusing transaction ids from a recovered WAL.
    pub fn with_next_txn(next: TxnId) -> Self {
        Self {
            next_txn: AtomicU64::new(next),
            inner: Mutex::new(TxnInner::default()),
        }
    }

    /// Restore a transaction's durable status during recovery.
    pub fn record_status(&self, txn_id: TxnId, state: TxnState) {
        let mut inner = self.inner.lock();
        match state {
            TxnState::Committed => {
                inner.committed.insert(txn_id);
            }
            TxnState::Aborted => {
                inner.aborted.insert(txn_id);
            }
            TxnState::Active => {}
        }
        inner.txns.insert(txn_id, TxnEntry { state });
    }

    pub fn begin(&self, isolation: IsolationLevel) -> TxnHandle {
        let mut inner = self.inner.lock();
        let id = self.next_txn.fetch_add(1, Ordering::SeqCst);
        let active: HashSet<TxnId> = inner
            .txns
            .iter()
            .filter(|(_, t)| t.state == TxnState::Active)
            .map(|(id, _)| *id)
            .collect();
        let xmin = active.iter().min().copied().unwrap_or(id);
        let xmax = id + 1;
        inner.txns.insert(
            id,
            TxnEntry {
                state: TxnState::Active,
            },
        );
        TxnHandle {
            id,
            isolation,
            snapshot: Snapshot { xmin, xmax, active },
        }
    }

    pub fn commit(&self, txn: &TxnHandle) -> Result<(), String> {
        let mut inner = self.inner.lock();
        if let Some(t) = inner.txns.get_mut(&txn.id) {
            t.state = TxnState::Committed;
        }
        inner.committed.insert(txn.id);
        Self::release_locks_locked(&mut inner, txn.id);
        Ok(())
    }

    pub fn abort(&self, txn: &TxnHandle) {
        let mut inner = self.inner.lock();
        if let Some(t) = inner.txns.get_mut(&txn.id) {
            t.state = TxnState::Aborted;
        }
        inner.aborted.insert(txn.id);
        Self::release_locks_locked(&mut inner, txn.id);
    }

    pub fn snapshot(&self, txn: &TxnHandle) -> Snapshot {
        let inner = self.inner.lock();
        match txn.isolation {
            IsolationLevel::ReadCommitted => {
                let active: HashSet<TxnId> = inner
                    .txns
                    .iter()
                    .filter(|(_, t)| t.state == TxnState::Active)
                    .map(|(id, _)| *id)
                    .collect();
                let xmin = active.iter().min().copied().unwrap_or(txn.id);
                let xmax = self.next_txn.load(Ordering::SeqCst);
                Snapshot { xmin, xmax, active }
            }
            IsolationLevel::Snapshot | IsolationLevel::Serializable => txn.snapshot.clone(),
        }
    }

    pub fn is_visible(&self, snap: &Snapshot, xmin: TxnId, xmax: TxnId, my_txn: TxnId) -> bool {
        let inner = self.inner.lock();
        snap.is_visible(xmin, xmax, my_txn, &inner.committed)
    }

    /// Strict 2PL lock acquisition for serializable mode (documented alternative to SSI).
    pub fn lock_write(&self, txn: &TxnHandle, key: &str) -> Result<(), String> {
        let mut inner = self.inner.lock();
        loop {
            if let Some(owner) = inner.write_locks.get(key).copied() {
                if owner == txn.id {
                    return Ok(());
                }
                inner.waits_for.entry(txn.id).or_default().insert(owner);
                if Self::has_deadlock(&inner, txn.id) {
                    Self::release_locks_locked(&mut inner, txn.id);
                    return Err("deadlock detected".into());
                }
                // no blocking wait in this simple implementation; fail fast
                Self::release_locks_locked(&mut inner, txn.id);
                return Err(format!("lock conflict on {key}"));
            }
            let readers = inner.read_locks.get(key).cloned().unwrap_or_default();
            let other_readers: Vec<_> = readers.into_iter().filter(|id| *id != txn.id).collect();
            if !other_readers.is_empty() {
                for o in other_readers {
                    inner.waits_for.entry(txn.id).or_default().insert(o);
                }
                if Self::has_deadlock(&inner, txn.id) {
                    Self::release_locks_locked(&mut inner, txn.id);
                    return Err("deadlock detected".into());
                }
                Self::release_locks_locked(&mut inner, txn.id);
                return Err(format!("lock conflict on {key}"));
            }
            inner.write_locks.insert(key.to_string(), txn.id);
            inner.waits_for.remove(&txn.id);
            return Ok(());
        }
    }

    pub fn lock_read(&self, txn: &TxnHandle, key: &str) -> Result<(), String> {
        let mut inner = self.inner.lock();
        if let Some(owner) = inner.write_locks.get(key).copied() {
            if owner == txn.id {
                return Ok(());
            }
            inner.waits_for.entry(txn.id).or_default().insert(owner);
            if Self::has_deadlock(&inner, txn.id) {
                Self::release_locks_locked(&mut inner, txn.id);
                return Err("deadlock detected".into());
            }
            Self::release_locks_locked(&mut inner, txn.id);
            return Err(format!("lock conflict on {key}"));
        }
        inner
            .read_locks
            .entry(key.to_string())
            .or_default()
            .insert(txn.id);
        inner.waits_for.remove(&txn.id);
        Ok(())
    }

    fn release_locks_locked(inner: &mut TxnInner, txn_id: TxnId) {
        inner.write_locks.retain(|_, owner| *owner != txn_id);
        for readers in inner.read_locks.values_mut() {
            readers.remove(&txn_id);
        }
        inner.read_locks.retain(|_, readers| !readers.is_empty());
        inner.waits_for.remove(&txn_id);
        for waits in inner.waits_for.values_mut() {
            waits.remove(&txn_id);
        }
    }

    fn has_deadlock(inner: &TxnInner, start: TxnId) -> bool {
        // DFS over waits-for graph
        fn dfs(inner: &TxnInner, cur: TxnId, target: TxnId, seen: &mut HashSet<TxnId>) -> bool {
            if !seen.insert(cur) {
                return false;
            }
            if let Some(nexts) = inner.waits_for.get(&cur) {
                for n in nexts {
                    if *n == target {
                        return true;
                    }
                    if dfs(inner, *n, target, seen) {
                        return true;
                    }
                }
            }
            false
        }
        let mut seen = HashSet::new();
        dfs(inner, start, start, &mut seen)
    }

    pub fn create_savepoint(&self, _txn: &TxnHandle, name: &str) -> Savepoint {
        Savepoint {
            name: name.to_string(),
            write_lock_keys: Vec::new(),
        }
    }

    pub fn release_savepoint(&self, _txn: &TxnHandle, _sp: &Savepoint) {}

    pub fn committed_set(&self) -> HashSet<TxnId> {
        self.inner.lock().committed.clone()
    }

    pub fn is_committed(&self, txn_id: TxnId) -> bool {
        self.inner.lock().committed.contains(&txn_id)
    }

    pub fn is_aborted(&self, txn_id: TxnId) -> bool {
        self.inner.lock().aborted.contains(&txn_id)
    }

    pub fn is_active(&self, txn_id: TxnId) -> bool {
        matches!(
            self.inner.lock().txns.get(&txn_id).map(|t| t.state),
            Some(TxnState::Active)
        )
    }

    pub fn rollback_to_savepoint(&self, txn: &TxnHandle, sp: &Savepoint) {
        let mut inner = self.inner.lock();
        inner
            .write_locks
            .retain(|k, owner| *owner != txn.id || sp.write_lock_keys.contains(k));
        inner.read_locks.retain(|_, readers| {
            readers.remove(&txn.id);
            !readers.is_empty()
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snapshot_visibility_basic() {
        let tm = TxnManager::new();
        let t1 = tm.begin(IsolationLevel::Snapshot);
        let t2 = tm.begin(IsolationLevel::Snapshot);
        tm.commit(&t1).unwrap();
        // t2 snapshot should not see t1? t1 was active when t2 began (active set contained t1)
        let snap2 = t2.snapshot.clone();
        assert!(!tm.is_visible(&snap2, t1.id, INVALID_TXN, t2.id));
        // new snapshot after commit in RC would see it, but t2 is SI
        let t3 = tm.begin(IsolationLevel::ReadCommitted);
        let snap3 = tm.snapshot(&t3);
        assert!(tm.is_visible(&snap3, t1.id, INVALID_TXN, t3.id));
    }

    #[test]
    fn serializable_lock_conflict_detected() {
        let tm = TxnManager::new();
        let t1 = tm.begin(IsolationLevel::Serializable);
        let t2 = tm.begin(IsolationLevel::Serializable);
        tm.lock_write(&t1, "table:1").unwrap();
        let err = tm.lock_write(&t2, "table:1").unwrap_err();
        assert!(err.contains("conflict") || err.contains("deadlock"));
    }
}
