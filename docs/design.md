# Strata Design (living document)

## Status
Milestone 1 foundation: page format, buffer pool, heap file, fault-injecting IO layer.

## Page layout (8KB)
- Fixed page size: 8192 bytes.
- Header (32 bytes): `page_id u32 | lsn u64 | type u8 | flags u8 | checksum u32 | free_start u16 | free_end u16 | slot_count u16 | reserved u64`.
- Slotted page: slot directory grows forward from header; tuple data grows backward from page end.
- Slot (4 bytes): `offset u16 | len u16` (`len=0` = dead).
- Checksum: CRC32C over page bytes with checksum field zeroed.

## Buffer pool
- Fixed-capacity frame table.
- Page table: `page_id -> frame`.
- Eviction: clock (second-chance) over unpinned frames.
- Dirty pages are flushed on eviction/explicit flush; `flush_all` fsyncs the heap file.

## Heap files
- One file of fixed-size pages (`page_id * PAGE_SIZE`).
- RID = `(page_id, slot_id)`.
- Insert scans pages for free space (naive FSM), allocates new page when needed.
- Delete marks slot dead; compaction reclaims space.

## Fault injection (`faultfs`)
- Test-only controller can inject write errors, sync errors, torn writes (partial bytes persisted), and crash-after-N-writes.
- Used by storage/WAL/recovery tests to simulate torn pages and mid-operation crashes.

## Next milestones
- WAL + ARIES recovery (FPW, checkpoints, redo/undo).
- MVCC tuple headers and visibility.
- B+tree indexes with latch crabbing.
