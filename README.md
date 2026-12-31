# Strata

Strata is a relational database engine written from scratch in Rust (a mini PostgreSQL) as a learning/engineering project. It is **not** SQLite/Postgres/DuckDB embedded under a new name: the storage engine, SQL parser, planner, executor, WAL, and MVCC are implemented in this repository. PostgreSQL and SQLite are used only as reference oracles in tests.

> Status: early milestone build (storage foundation). See [docs/design.md](docs/design.md) and [docs/sql-reference.md](docs/sql-reference.md) for the honest supported scope.

## What works today (Milestone 1)

- Fixed-size 8KB disk pages with checksums
- Fault-injecting file layer (`faultfs`) for torn writes / partial fsync / injected errors
- Buffer pool with clock eviction and pin counts
- Slotted heap pages and heap file storage
- Basic crash-safe page read/write tests

## Planned milestones

1. Pages, buffer pool, heap files, faultfs (**in progress**)
2. B+tree with property tests
3. Lexer/parser/catalog + basic single-table executor
4. WAL + ARIES recovery + crash-injection harness
5. MVCC transactions + isolation checker
6. Joins, aggregates, subqueries, CTEs
7. Optimizer, stats, EXPLAIN, differential fuzzing
8. PostgreSQL wire protocol + psql compatibility
9. Replication, backups, PITR
10. M3 console, i18n, observability, benchmarks, docs

## Quick start (dev)

```bash
# Rust toolchain required
cargo test -p faultfs -p storage
```

## Layout

See the proposed structure in `docs/design.md` (will evolve with milestones).

## License

Apache-2.0 (planned).