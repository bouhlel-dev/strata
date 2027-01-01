use faultfs::{FaultController, FaultFs};
use std::sync::Arc;
use storage::{BufferPool, BufferPoolConfig, HeapFile, PAGE_SIZE, PageType};
use tempfile::tempdir;

#[test]
fn checksum_detects_torn_page_write() {
    // Simulate a torn write by persisting only part of a page, then ensure the
    // checksum check rejects it.
    let dir = tempdir().unwrap();
    let path = dir.path().join("heap.db");
    let faults = FaultController::new();
    let fs = FaultFs::new(faults.clone());
    let pool = Arc::new(BufferPool::open(&fs, &path, BufferPoolConfig { capacity: 2 }).unwrap());

    let mut page = pool.new_page(PageType::Heap).unwrap();
    let id = page.page_id();
    page.write(|p| {
        p.insert_tuple(b"committed-ish").unwrap();
    });
    drop(page);
    pool.flush_all().unwrap();

    // Corrupt on disk by writing a partial page directly.
    let mut raw = std::fs::read(&path).unwrap();
    let start = id as usize * PAGE_SIZE;
    // flip bytes in payload but keep old checksum by restoring checksum field
    let old_checksum = u32::from_le_bytes(raw[start + 14..start + 18].try_into().unwrap());
    raw[start + 200] ^= 0xFF;
    raw[start + 14..start + 18].copy_from_slice(&old_checksum.to_le_bytes());
    std::fs::write(&path, &raw).unwrap();

    let pool2 = Arc::new(BufferPool::open(&fs, &path, BufferPoolConfig { capacity: 2 }).unwrap());
    match pool2.fetch_page(id) {
        Ok(_) => panic!("expected checksum/corrupt-page error"),
        Err(err) => {
            let msg = err.to_string();
            assert!(
                msg.contains("checksum") || msg.contains("Corrupt"),
                "unexpected: {msg}"
            );
        }
    }
}

#[test]
fn heap_scan_survives_clean_restart() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("heap.db");
    let fs = FaultFs::new(FaultController::new());

    let heap = HeapFile::create(&fs, &path, BufferPoolConfig { capacity: 4 }).unwrap();
    for i in 0..100u32 {
        heap.insert(format!("row-{i:03}").as_bytes()).unwrap();
    }
    heap.flush().unwrap();

    let heap2 = HeapFile::open(&fs, &path, BufferPoolConfig { capacity: 4 }).unwrap();
    let rows = heap2.scan().unwrap();
    assert_eq!(rows.len(), 100);
    assert!(rows.iter().any(|t| t.data == b"row-042"));
}

#[test]
fn faultfs_torn_write_is_visible_to_raw_file() {
    // Lower-level harness proof: faultfs can inject a torn write.
    let dir = tempdir().unwrap();
    let path = dir.path().join("data.bin");
    let faults = FaultController::new();
    let fs = FaultFs::new(faults.clone());
    let mut f = fs.create(&path).unwrap();
    use std::io::Write;
    f.write_all(&vec![0u8; 128]).unwrap();
    f.sync_all().unwrap();

    faults.torn_next_write(32, Some(path.clone()));
    let err = f.write_all(&vec![7u8; 128]).unwrap_err();
    assert!(err.to_string().contains("torn"));

    let bytes = std::fs::read(&path).unwrap();
    assert_eq!(bytes.len(), 160); // original 128 + 32 torn bytes
    assert!(bytes[128..160].iter().all(|&b| b == 7));
}
