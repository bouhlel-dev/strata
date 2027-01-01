use executor::Database;
use tempfile::tempdir;

#[test]
fn join_group_agg_basic() {
    let dir = tempdir().unwrap();
    let mut db = Database::open(dir.path()).unwrap();
    db.execute("CREATE TABLE users (id INT, name TEXT);")
        .unwrap();
    db.execute("CREATE TABLE orders (id INT, user_id INT, amount INT);")
        .unwrap();
    db.execute("INSERT INTO users VALUES (1,'Alice'),(2,'Bob');")
        .unwrap();
    db.execute("INSERT INTO orders VALUES (10,1,50),(11,1,20),(12,2,5);")
        .unwrap();

    let res = db.execute("SELECT name, amount FROM users JOIN orders ON user_id = id WHERE amount > 10 ORDER BY amount DESC;").unwrap();
    assert_eq!(res[0].rows.len(), 2);

    let agg = db
        .execute("SELECT COUNT(*), SUM(amount), MIN(amount), MAX(amount) FROM orders;")
        .unwrap();
    assert_eq!(agg[0].rows.len(), 1);
}

#[test]
fn mvcc_rollback_hides_uncommitted_rows() {
    let dir = tempdir().unwrap();
    let mut db = Database::open(dir.path()).unwrap();
    db.execute("CREATE TABLE t (id INT, v TEXT);").unwrap();
    db.execute("BEGIN;").unwrap();
    db.execute("INSERT INTO t VALUES (1,'a');").unwrap();
    let inside = db.execute("SELECT id, v FROM t;").unwrap();
    assert_eq!(inside[0].rows.len(), 1);
    db.execute("ROLLBACK;").unwrap();
    let after = db.execute("SELECT id, v FROM t;").unwrap();
    assert_eq!(
        after[0].rows.len(),
        0,
        "rolled back row must not be visible"
    );
}

#[test]
fn group_by_having_basic() {
    let dir = tempdir().unwrap();
    let mut db = Database::open(dir.path()).unwrap();
    db.execute("CREATE TABLE orders (id INT, user_id INT, amount INT);")
        .unwrap();
    db.execute("INSERT INTO orders VALUES (10,1,50),(11,1,20),(12,2,5);")
        .unwrap();
    let grouped = db.execute("SELECT user_id, COUNT(*), SUM(amount) FROM orders GROUP BY user_id HAVING SUM(amount) > 10 ORDER BY user_id;").unwrap();
    assert_eq!(grouped[0].rows.len(), 1);
}

#[test]
fn cte_non_recursive_basic() {
    let dir = tempdir().unwrap();
    let mut db = Database::open(dir.path()).unwrap();
    db.execute("CREATE TABLE t (id INT, v INT);").unwrap();
    db.execute("INSERT INTO t VALUES (1,10),(2,20),(3,30);")
        .unwrap();
    let res = db
        .execute("WITH x AS (SELECT id, v FROM t WHERE v > 10) SELECT id, v FROM x ORDER BY id;")
        .unwrap();
    assert_eq!(res[0].rows.len(), 2);
}

#[test]
fn delete_and_update_mvcc_basic() {
    let dir = tempdir().unwrap();
    let mut db = Database::open(dir.path()).unwrap();
    db.execute("CREATE TABLE t (id INT, v INT);").unwrap();
    db.execute("INSERT INTO t VALUES (1,10),(2,20),(3,30);")
        .unwrap();
    let del = db.execute("DELETE FROM t WHERE id = 2;").unwrap();
    assert_eq!(del[0].rows_affected, 1);
    let after_del = db.execute("SELECT id, v FROM t ORDER BY id;").unwrap();
    assert_eq!(after_del[0].rows.len(), 2);

    let upd = db.execute("UPDATE t SET v = 99 WHERE id = 3;").unwrap();
    assert_eq!(upd[0].rows_affected, 1);
    let after_upd = db.execute("SELECT id, v FROM t ORDER BY id;").unwrap();
    assert_eq!(after_upd[0].rows.len(), 2);
}
