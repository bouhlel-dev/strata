# Strata

Strata is a relational database engine written from scratch in Rust (a mini PostgreSQL) as a learning/engineering project. It is **not** SQLite/Postgres/DuckDB embedded under a new name: the storage engine, SQL parser, executor, WAL, and MVCC are implemented in this repository. PostgreSQL and SQLite may be used only as reference oracles in tests.

> Status: milestones 1–5b plus part of 6 implemented. See [docs/design.md](docs/design.md) and [docs/sql-reference.md](docs/sql-reference.md) for the honest supported scope and limitations.

## What works today

- Fault-injecting file layer (`faultfs`): torn writes, partial fsync, injected errors, crash-after-N-writes
- Fixed-size 8KB slotted disk pages with CRC32C checksums and page LSNs
- Buffer pool with clock eviction and pin counts
- Heap file storage with before/after page images for WAL
- B+tree index structure with property tests (not wired into the SQL executor yet)
- WAL with ARIES-lite recovery (winner REDO, loser UNDO) and crash-injection harnesses
- MVCC row versions (`xmin`/`xmax` binary header) with `BEGIN`/`COMMIT`/`ROLLBACK`,
  savepoint status SQL, visibility rules, and WAL-logged `INSERT`/`DELETE`/`UPDATE`
- SQL: `CREATE/DROP TABLE`, `INSERT`, `SELECT` (joins, `WHERE`, `GROUP BY`, `HAVING`,
  `ORDER BY`, `LIMIT`, non-recursive CTEs, subqueries, `UNION`/`INTERSECT`/`EXCEPT`), `DELETE`, `UPDATE`

## Honest gaps

- No savepoint row-level undo, snapshot write-conflict detection, or persistent transaction status table.
- Serializable isolation is documented strict 2PL (not SSI).
- Qualified column names resolve by column name only (not table alias); no recursive
  CTEs, correlated subqueries, window functions, `CASE`, `DISTINCT`, `OFFSET`, `RETURNING`,
  `ALTER TABLE`, or enforced unique/foreign-key/check constraints.
- No optimizer/statistics/EXPLAIN, pgwire/psql server, replication/backups/PITR,
  M3 console, i18n, or observability stack yet.

## Milestone roadmap

1. Pages, buffer pool, heap files, faultfs (**done**)
2. B+tree with property tests (**done**)
3. Lexer/parser/catalog + basic single-table executor (**done**)
4. WAL + ARIES recovery + crash-injection harness (**done**)
5. MVCC transactions + isolation checker (**done**, strict 2PL)
5b. Savepoints + transaction SQL (**partial**)
6. Joins, aggregates, subqueries, CTEs, set ops, DML (**in progress**)
7. Optimizer, stats, EXPLAIN, differential fuzzing
8. PostgreSQL wire protocol + psql compatibility
9. Replication, backups, PITR
10. M3 console, i18n, observability, benchmarks, docs

## Quick start (dev)

```bash
# Rust toolchain required
cargo test -p faultfs -p storage -p btree -p wal -p txn -p sql -p catalog -p executor
```

## Layout

- `crates/faultfs` — fault-injecting file IO
- `crates/storage` — pages, buffer pool, heap files
- `crates/btree` — B+tree index
- `crates/wal` — log records, manager, recovery helpers
- `crates/txn` — transaction manager, snapshots, isolation checker
- `crates/sql` — lexer, AST, parser
- `crates/catalog` — schema catalog
- `crates/executor` — database, MVCC visibility, SQL execution, recovery
- `crates/planner`, `protocol`, `replication`, `server`, `cli` — scaffolded for later milestones
- `docs/design.md`, `docs/sql-reference.md` — living design and supported SQL subset

## License

Apache-2.0 (planned).
