use executor::{Database, Value};
use tempfile::tempdir;

#[test]
fn rollback_to_savepoint_undoes_rows_and_survives_recovery() {
    let dir = tempdir().unwrap();
    {
        let mut db = Database::open(dir.path()).unwrap();
        db.execute("CREATE TABLE t (id INT, v INT);").unwrap();
        db.execute("BEGIN;").unwrap();
        db.execute("INSERT INTO t VALUES (1, 10);").unwrap();
        db.execute("SAVEPOINT s1;").unwrap();
        db.execute("INSERT INTO t VALUES (2, 20);").unwrap();
        db.execute("UPDATE t SET v = 99 WHERE id = 1;").unwrap();
        db.execute("ROLLBACK TO SAVEPOINT s1;").unwrap();

        let res = db.execute("SELECT id, v FROM t ORDER BY id;").unwrap();
        assert_eq!(res[0].rows, vec![vec![Value::Int(1), Value::Int(10)]]);

        // Rolling back to the same savepoint again is idempotent.
        db.execute("ROLLBACK TO SAVEPOINT s1;").unwrap();
        let res = db.execute("SELECT id, v FROM t ORDER BY id;").unwrap();
        assert_eq!(res[0].rows, vec![vec![Value::Int(1), Value::Int(10)]]);

        db.execute("RELEASE SAVEPOINT s1;").unwrap();
        assert!(db.execute("ROLLBACK TO SAVEPOINT s1;").is_err());
        db.execute("COMMIT;").unwrap();
    }
    // Replay WAL: committed state must reflect the savepoint rollback.
    let mut db = Database::open(dir.path()).unwrap();
    let res = db.execute("SELECT id, v FROM t ORDER BY id;").unwrap();
    assert_eq!(res[0].rows, vec![vec![Value::Int(1), Value::Int(10)]]);
}
