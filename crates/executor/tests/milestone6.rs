use executor::{Database, Value};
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

#[test]
fn right_and_full_outer_join() {
    let dir = tempdir().unwrap();
    let mut db = Database::open(dir.path()).unwrap();
    db.execute("CREATE TABLE l (id INT, lv TEXT);").unwrap();
    db.execute("CREATE TABLE r (id INT, rv TEXT);").unwrap();
    db.execute("INSERT INTO l VALUES (1, 'a'), (2, 'b');")
        .unwrap();
    db.execute("INSERT INTO r VALUES (2, 'B'), (3, 'C');")
        .unwrap();

    let right = db
        .execute("SELECT l.id, r.id FROM l RIGHT JOIN r ON l.id = r.id;")
        .unwrap();
    assert_eq!(right[0].rows.len(), 2);
    assert!(right[0].rows.contains(&vec![Value::Int(2), Value::Int(2)]));
    assert!(right[0].rows.contains(&vec![Value::Null, Value::Int(3)]));

    let full = db
        .execute("SELECT l.id, r.id FROM l FULL OUTER JOIN r ON l.id = r.id ORDER BY l.id;")
        .unwrap();
    assert_eq!(full[0].rows.len(), 3);
    assert!(full[0].rows.contains(&vec![Value::Int(1), Value::Null]));
    assert!(full[0].rows.contains(&vec![Value::Int(2), Value::Int(2)]));
    assert!(full[0].rows.contains(&vec![Value::Null, Value::Int(3)]));
}

#[test]
fn predicates_is_null_in_between_like() {
    let dir = tempdir().unwrap();
    let mut db = Database::open(dir.path()).unwrap();
    db.execute("CREATE TABLE people (id INT, name TEXT, age INT);")
        .unwrap();
    db.execute("INSERT INTO people VALUES (1, 'Alice', 30), (2, 'Bob', NULL), (3, 'Alicia', 45), (4, NULL, 20);")
        .unwrap();

    let not_null = db
        .execute("SELECT id FROM people WHERE age IS NOT NULL ORDER BY id;")
        .unwrap();
    assert_eq!(not_null[0].rows.len(), 3);
    let is_null = db
        .execute("SELECT id FROM people WHERE age IS NULL;")
        .unwrap();
    assert_eq!(is_null[0].rows, vec![vec![Value::Int(2)]]);

    let in_list = db
        .execute("SELECT id FROM people WHERE id IN (1, 3) ORDER BY id;")
        .unwrap();
    assert_eq!(
        in_list[0].rows,
        vec![vec![Value::Int(1)], vec![Value::Int(3)]]
    );
    let not_in = db
        .execute("SELECT id FROM people WHERE id NOT IN (1, 3) ORDER BY id;")
        .unwrap();
    assert_eq!(
        not_in[0].rows,
        vec![vec![Value::Int(2)], vec![Value::Int(4)]]
    );

    let between = db
        .execute("SELECT id FROM people WHERE age BETWEEN 25 AND 40 ORDER BY id;")
        .unwrap();
    assert_eq!(between[0].rows, vec![vec![Value::Int(1)]]);
    let not_between = db
        .execute("SELECT id FROM people WHERE age NOT BETWEEN 25 AND 40 ORDER BY id;")
        .unwrap();
    assert_eq!(
        not_between[0].rows,
        vec![vec![Value::Int(3)], vec![Value::Int(4)]]
    );

    let like = db
        .execute("SELECT id FROM people WHERE name LIKE 'Ali%' ORDER BY id;")
        .unwrap();
    assert_eq!(like[0].rows, vec![vec![Value::Int(1)], vec![Value::Int(3)]]);
    let underscore = db
        .execute("SELECT id FROM people WHERE name LIKE 'B_b';")
        .unwrap();
    assert_eq!(underscore[0].rows, vec![vec![Value::Int(2)]]);
    let not_like = db
        .execute(
            "SELECT id FROM people WHERE name IS NOT NULL AND name NOT LIKE 'Ali%' ORDER BY id;",
        )
        .unwrap();
    assert_eq!(not_like[0].rows, vec![vec![Value::Int(2)]]);
}

#[test]
fn set_operations_union_intersect_except() {
    let dir = tempdir().unwrap();
    let mut db = Database::open(dir.path()).unwrap();
    db.execute("CREATE TABLE a (x INT);").unwrap();
    db.execute("CREATE TABLE b (x INT);").unwrap();
    db.execute("INSERT INTO a VALUES (1),(2),(2),(3);").unwrap();
    db.execute("INSERT INTO b VALUES (2),(3),(4);").unwrap();

    let union = db
        .execute("SELECT x FROM a UNION SELECT x FROM b ORDER BY x;")
        .unwrap();
    assert_eq!(
        union[0].rows,
        vec![
            vec![Value::Int(1)],
            vec![Value::Int(2)],
            vec![Value::Int(3)],
            vec![Value::Int(4)],
        ]
    );
    let union_all = db
        .execute("SELECT x FROM a UNION ALL SELECT x FROM b;")
        .unwrap();
    assert_eq!(union_all[0].rows.len(), 7);

    let inter = db
        .execute("SELECT x FROM a INTERSECT SELECT x FROM b ORDER BY x;")
        .unwrap();
    assert_eq!(
        inter[0].rows,
        vec![vec![Value::Int(2)], vec![Value::Int(3)]]
    );
    let inter_all = db
        .execute("SELECT x FROM a INTERSECT ALL SELECT x FROM b;")
        .unwrap();
    assert_eq!(inter_all[0].rows.len(), 2);

    let except = db
        .execute("SELECT x FROM a EXCEPT SELECT x FROM b;")
        .unwrap();
    assert_eq!(except[0].rows, vec![vec![Value::Int(1)]]);
    let except_all = db
        .execute("SELECT x FROM a EXCEPT ALL SELECT x FROM b;")
        .unwrap();
    assert_eq!(
        except_all[0].rows,
        vec![vec![Value::Int(1)], vec![Value::Int(2)]]
    );
}
