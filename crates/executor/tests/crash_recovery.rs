use executor::{Database, Value};
use faultfs::{FaultController, FaultFs};
use std::sync::Arc;
use storage::{BufferPoolConfig, HeapFile};
use tempfile::tempdir;
use wal::{RecordType, WalManager, WalRecord};

#[test]
fn crash_harness_uncommitted_not_visible_after_reopen() {
    let dir = tempdir().unwrap();
    let fs = FaultFs::new(FaultController::new());

    {
        let mut db = Database::open(dir.path()).unwrap();
        db.execute("CREATE TABLE items (id INT, name TEXT);")
            .unwrap();
        db.execute("INSERT INTO items VALUES (1, 'committed');")
            .unwrap();
    }

    // Simulate crash: write an uncommitted WAL record and flush dirty page.
    let wal = WalManager::open(&fs, dir.path().join("wal.log")).unwrap();
    let txn_id = 42u64;
    let lsn1 = wal
        .append(WalRecord {
            lsn: 0,
            prev_lsn: 0,
            txn_id,
            rtype: RecordType::Begin,
            page_id: 0,
            payload: vec![],
            undo_next_lsn: 0,
        })
        .unwrap();
    let heap = HeapFile::open(
        &fs,
        dir.path().join("items.heap"),
        BufferPoolConfig { capacity: 32 },
    )
    .unwrap();
    let row = serde_json::to_vec(&vec![Value::Int(2), Value::Text("uncommitted".into())]).unwrap();
    let (rid, before, after) = heap.insert_with_images(&row).unwrap();
    let payload = {
        // mirror executor's private encoding format (table name + before + after)
        let mut out = Vec::new();
        let name = b"items";
        out.extend_from_slice(&(name.len() as u32).to_le_bytes());
        out.extend_from_slice(name);
        out.extend_from_slice(&before);
        out.extend_from_slice(&after);
        out
    };
    let _lsn2 = wal
        .append(WalRecord {
            lsn: 0,
            prev_lsn: lsn1,
            txn_id,
            rtype: RecordType::HeapInsert,
            page_id: rid.page_id,
            payload,
            undo_next_lsn: 0,
        })
        .unwrap();
    wal.flush().unwrap();
    heap.flush().unwrap(); // dirty page hit disk, but txn never committed

    let mut db = Database::open(dir.path()).unwrap();
    let res = db
        .execute("SELECT id, name FROM items ORDER BY id;")
        .unwrap();
    assert_eq!(
        res[0].rows,
        vec![vec![Value::Int(1), Value::Text("committed".into())]]
    );
}
