use executor::{Database, Value};
use faultfs::{FaultController, FaultFs};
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

#[test]
fn wal_logged_explicit_txn_commit_and_rollback() {
    let dir = tempdir().unwrap();
    {
        let mut db = Database::open(dir.path()).unwrap();
        db.execute("CREATE TABLE items (id INT, v INT);").unwrap();
        db.execute("BEGIN;").unwrap();
        db.execute("INSERT INTO items VALUES (1, 10), (2, 20);")
            .unwrap();
        db.execute("COMMIT;").unwrap();
    }
    // Reopen: committed inserts survive WAL recovery.
    {
        let mut db = Database::open(dir.path()).unwrap();
        let res = db.execute("SELECT id, v FROM items ORDER BY id;").unwrap();
        assert_eq!(
            res[0].rows,
            vec![
                vec![Value::Int(1), Value::Int(10)],
                vec![Value::Int(2), Value::Int(20)],
            ]
        );

        // Rolled-back UPDATE and DELETE must not survive.
        db.execute("BEGIN;").unwrap();
        db.execute("UPDATE items SET v = 99 WHERE id = 1;").unwrap();
        db.execute("DELETE FROM items WHERE id = 2;").unwrap();
        db.execute("ROLLBACK;").unwrap();
    }
    {
        let mut db = Database::open(dir.path()).unwrap();
        let res = db.execute("SELECT id, v FROM items ORDER BY id;").unwrap();
        assert_eq!(
            res[0].rows,
            vec![
                vec![Value::Int(1), Value::Int(10)],
                vec![Value::Int(2), Value::Int(20)],
            ]
        );

        // Committed DELETE + UPDATE must survive replay.
        db.execute("BEGIN;").unwrap();
        db.execute("UPDATE items SET v = 42 WHERE id = 1;").unwrap();
        db.execute("DELETE FROM items WHERE id = 2;").unwrap();
        db.execute("COMMIT;").unwrap();
    }
    {
        let mut db = Database::open(dir.path()).unwrap();
        let res = db.execute("SELECT id, v FROM items ORDER BY id;").unwrap();
        assert_eq!(res[0].rows, vec![vec![Value::Int(1), Value::Int(42)]]);
    }
}

#[test]
fn wal_records_emitted_for_dml() {
    let dir = tempdir().unwrap();
    {
        let mut db = Database::open(dir.path()).unwrap();
        db.execute("CREATE TABLE t (id INT, v INT);").unwrap();
        db.execute("INSERT INTO t VALUES (1, 10);").unwrap();
        db.execute("UPDATE t SET v = 20 WHERE id = 1;").unwrap();
        db.execute("DELETE FROM t WHERE id = 1;").unwrap();
    }
    let records = wal::read_all_records_from_path(&dir.path().join("wal.log")).unwrap();
    assert!(records.iter().any(|r| r.rtype == RecordType::Begin));
    assert!(records.iter().any(|r| r.rtype == RecordType::Commit));
    assert!(records.iter().any(|r| r.rtype == RecordType::HeapInsert));
    assert!(records.iter().any(|r| r.rtype == RecordType::HeapUpdate));
}
