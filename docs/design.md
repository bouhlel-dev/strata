# Strata Design (living document)

## Status

Implemented through milestones 1–5b and part of 6: fault-injecting IO, 8KB slotted
pages, buffer pool, heap files, B+tree, WAL with ARIES-lite recovery, MVCC row
versions, savepoint/txn SQL parsing, joins, aggregates, CTEs, set operations,
`DELETE`/`UPDATE`, and a basic SQL executor. Milestones 7–10 are not implemented.

## Page layout (8KB)

- Fixed page size: 8192 bytes.
- Header (32 bytes): `page_id u32 | lsn u64 | type u8 | flags u8 | checksum u32 | free_start u16 | free_end u16 | slot_count u16 | reserved u64`.
- Slotted page: slot directory grows forward from header; tuple data grows backward from page end.
- Slot (4 bytes): `offset u16 | len u16` (`len=0` = dead).
- Checksum: CRC32C over page bytes with checksum field zeroed.

## Buffer pool

- Fixed-capacity frame table; `page_id -> frame` mapping.
- Eviction: clock (second-chance) over unpinned frames.
- Dirty pages are flushed on eviction/explicit flush; `flush_all` fsyncs the heap file.

## Heap files

- One file of fixed-size pages (`page_id * PAGE_SIZE`).
- RID = `(page_id, slot_id)`.
- Insert scans pages for free space (naive FSM), allocates new page when needed.
- `insert_with_images`, `update_in_place_with_images`, and `delete_with_images`
  return `(before_image, after_image)` page images for WAL logging.

## Fault injection (`faultfs`)

- Test-only controller can inject write errors, sync errors, torn writes (partial
  bytes persisted), and crash-after-N-writes.
- Used by storage/WAL/recovery tests to simulate torn pages and mid-operation crashes.

## B+tree

- Slotted B+tree pages with separator keys and leaf links.
- Tree-level latch (single lock per tree); latch-crabbing is deferred.
- Property tests cover inserts/splits/iteration and search correctness.

## Row format (MVCC)

- Binary header (18 bytes): `b"MV" | xmin u64 | xmax u64`, followed by a JSON array of values.
- Fixed-width header allows in-place `xmax` patching for `DELETE`/`UPDATE` without
  relocating the tuple. `INVALID_TXN = 0` means "no deleter".
- Legacy JSON-encoded rows (`RowVersion` JSON or plain `Vec<Value>` JSON) are still
  decoded with `xmin = xmax = 0` for compatibility with earlier on-disk data.
- Executor visibility uses `TxnManager` commit/abort/active state plus the active
  transaction's snapshot. On open, WAL transaction ids seed `TxnManager::with_next_txn`
  so ids are never reused across restarts, and commit/abort outcomes are restored
  from WAL records.

## WAL and recovery

- `wal.log` holds length-prefixed records: `lsn`, `prev_lsn`, `txn_id`, `rtype`,
  `page_id`, `payload`, `undo_next_lsn`.
- `RecordType`: `Begin`, `Commit`, `Abort`, `HeapInsert`, `HeapDelete`, `HeapUpdate`,
  `Clr`, `Checkpoint`.
- Page-image payload: `table_name_len u32 | table_name bytes | before image (8192) | after image (8192)`.
- Executor WAL transaction id equals the `TxnManager` transaction id. `BEGIN` appends
  `Begin`; DML appends page-image records and stamps the page LSN; `COMMIT`/`ROLLBACK`
  append `Commit`/`Abort` and flush WAL before flushing heaps (WAL-before-data).
- Recovery (`Database::recover`): `analyze` identifies winner and loser (still-active)
  txns; REDO replays all page-image records (including CLRs) in LSN order to
  reconstruct the durable page state, then UNDO applies before-images of active
  losers in reverse LSN order. Explicit `ROLLBACK` physically restores before-images
  and logs `Clr` compensation records before writing `Abort`, so crash replay
  reproduces the rolled-back state. Checkpoints are defined in `wal` but not emitted
  by the executor yet.

## Known limitations

- Serializable isolation is strict 2PL as documented in `crates/txn`, not SSI.
- Savepoints undo page images back to the savepoint's LSN and log `Clr` compensation
  records so REDO replays the rolled-back state (repeated rollback to the same
  savepoint is idempotent).
- `DELETE`/`UPDATE` perform a first-updater-wins check against `xmax` committed or
  active after the transaction's snapshot (`check_write_conflict`).
- Qualified column names (`a.id` vs `b.id`) resolve by table/alias in joins;
  correlated subqueries, recursive CTEs, window functions, and SQL constraints
  (beyond `NOT NULL` checks on insert and declared `PRIMARY KEY`) are not
  implemented.
- B+tree is not wired into the SQL executor; table scans are always heap scans.
- No pgwire server, authentication, replication, backups, PITR, optimizer/statistics,
  EXPLAIN, or console/observability stack yet.

## Next milestones

- Savepoint row-undo, snapshot conflict detection, persistent txn status.
- Recursive CTEs, correlated subqueries, window functions, full join semantics.
- Optimizer, statistics, EXPLAIN, differential/concurrency/fuzz suites.
- pgwire protocol, replication/backups/PITR, console, i18n, observability, benchmarks.
