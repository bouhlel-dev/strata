use crate::buffer::{BufferPool, BufferPoolConfig};
use crate::error::{StorageError, StorageResult};
use crate::page::{PageId, PageType, SlotId};
use faultfs::FaultFs;
use std::path::PathBuf;
use std::sync::Arc;

/// Record identifier: (page_id, slot_id).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Rid {
    pub page_id: PageId,
    pub slot: SlotId,
}

impl Rid {
    pub fn new(page_id: PageId, slot: SlotId) -> Self {
        Self { page_id, slot }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeapTuple {
    pub rid: Rid,
    pub data: Vec<u8>,
}

/// Heap file backed by a buffer pool over a single file.
pub struct HeapFile {
    pool: Arc<BufferPool>,
}

impl HeapFile {
    pub fn create(
        fs: &FaultFs,
        path: impl Into<PathBuf>,
        config: BufferPoolConfig,
    ) -> StorageResult<Self> {
        let pool = Arc::new(BufferPool::open(fs, path, config)?);
        Ok(Self { pool })
    }

    pub fn open(
        fs: &FaultFs,
        path: impl Into<PathBuf>,
        config: BufferPoolConfig,
    ) -> StorageResult<Self> {
        Self::create(fs, path, config)
    }

    pub fn pool(&self) -> &Arc<BufferPool> {
        &self.pool
    }

    pub fn page_count(&self) -> PageId {
        self.pool.page_count()
    }

    pub fn insert(&self, tuple: &[u8]) -> StorageResult<Rid> {
        self.insert_with_images(tuple).map(|(rid, _, _)| rid)
    }

    /// Insert and return (rid, before_image, after_image) for WAL logging.
    pub fn insert_with_images(
        &self,
        tuple: &[u8],
    ) -> StorageResult<(
        Rid,
        [u8; crate::page::PAGE_SIZE],
        [u8; crate::page::PAGE_SIZE],
    )> {
        let count = self.pool.page_count();
        for page_id in (0..count).rev() {
            let mut guard = self.pool.fetch_page(page_id)?;
            let can_fit = guard.read(|p| p.free_space() >= tuple.len() + 4);
            if !can_fit {
                continue;
            }
            let before = guard.read(|p| p.data);
            let res = guard.write(|p| p.insert_tuple(tuple).map(|slot| (slot, p.data)));
            match res {
                Ok((slot, after)) => return Ok((Rid::new(page_id, slot), before, after)),
                Err(StorageError::PageFull { .. }) => continue,
                Err(e) => return Err(e),
            }
        }
        let mut guard = self.pool.new_page(PageType::Heap)?;
        let page_id = guard.page_id();
        let before = guard.read(|p| p.data);
        let (slot, after) = guard.write(|p| p.insert_tuple(tuple).map(|slot| (slot, p.data)))?;
        Ok((Rid::new(page_id, slot), before, after))
    }

    pub fn get(&self, rid: Rid) -> StorageResult<Option<Vec<u8>>> {
        let guard = self.pool.fetch_page(rid.page_id)?;
        let v = guard.read(|p| p.get_tuple(rid.slot).map(|o| o.map(|b| b.to_vec())))?;
        Ok(v)
    }

    pub fn delete(&self, rid: Rid) -> StorageResult<()> {
        let mut guard = self.pool.fetch_page(rid.page_id)?;
        guard.write(|p| p.delete_tuple(rid.slot))
    }

    pub fn update(&self, rid: Rid, new_tuple: &[u8]) -> StorageResult<Rid> {
        let mut guard = self.pool.fetch_page(rid.page_id)?;
        let same = guard.write(|p| p.update_tuple(rid.slot, new_tuple));
        match same {
            Ok(slot) => Ok(Rid::new(rid.page_id, slot)),
            Err(StorageError::PageFull { .. }) => {
                drop(guard);
                self.delete(rid)?;
                self.insert(new_tuple)
            }
            Err(e) => Err(e),
        }
    }

    /// Update tuple bytes in place; errors if page cannot fit (no relocate).
    pub fn update_in_place(&self, rid: Rid, new_tuple: &[u8]) -> StorageResult<()> {
        self.update_in_place_with_images(rid, new_tuple).map(|_| ())
    }

    /// Update tuple bytes in place and return (before_image, after_image) for WAL logging.
    pub fn update_in_place_with_images(
        &self,
        rid: Rid,
        new_tuple: &[u8],
    ) -> StorageResult<([u8; crate::page::PAGE_SIZE], [u8; crate::page::PAGE_SIZE])> {
        let mut guard = self.pool.fetch_page(rid.page_id)?;
        let before = guard.read(|p| p.data);
        let slot = guard.write(|p| p.update_tuple(rid.slot, new_tuple))?;
        debug_assert_eq!(slot, rid.slot);
        let after = guard.read(|p| p.data);
        Ok((before, after))
    }

    /// Physically delete a tuple and return (before_image, after_image) for WAL logging.
    pub fn delete_with_images(
        &self,
        rid: Rid,
    ) -> StorageResult<([u8; crate::page::PAGE_SIZE], [u8; crate::page::PAGE_SIZE])> {
        let mut guard = self.pool.fetch_page(rid.page_id)?;
        let before = guard.read(|p| p.data);
        guard.write(|p| p.delete_tuple(rid.slot))?;
        let after = guard.read(|p| p.data);
        Ok((before, after))
    }

    pub fn scan(&self) -> StorageResult<Vec<HeapTuple>> {
        let mut out = Vec::new();
        let count = self.pool.page_count();
        for page_id in 0..count {
            let guard = self.pool.fetch_page(page_id)?;
            let tuples = guard.read(|p| {
                p.iter_tuples()
                    .map(|(slot, bytes)| HeapTuple {
                        rid: Rid::new(page_id, slot),
                        data: bytes.to_vec(),
                    })
                    .collect::<Vec<_>>()
            });
            out.extend(tuples);
        }
        Ok(out)
    }

    pub fn flush(&self) -> StorageResult<()> {
        self.pool.flush_all()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn heap_insert_get_scan_delete() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("heap.db");
        let fs = FaultFs::new(Default::default());
        let heap = HeapFile::create(&fs, &path, BufferPoolConfig { capacity: 8 }).unwrap();

        let mut rids = Vec::new();
        for i in 0..200u32 {
            let rid = heap.insert(format!("row-{i}").as_bytes()).unwrap();
            rids.push(rid);
        }
        assert_eq!(heap.scan().unwrap().len(), 200);
        assert_eq!(heap.get(rids[42]).unwrap().unwrap(), b"row-42".to_vec());

        heap.delete(rids[42]).unwrap();
        assert_eq!(heap.get(rids[42]).unwrap(), None);
        assert_eq!(heap.scan().unwrap().len(), 199);
        heap.flush().unwrap();
    }

    #[test]
    fn heap_persists_across_reopen() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("heap.db");
        let fs = FaultFs::new(Default::default());
        let rid;
        {
            let heap = HeapFile::create(&fs, &path, BufferPoolConfig { capacity: 4 }).unwrap();
            rid = heap.insert(b"persistent").unwrap();
            heap.flush().unwrap();
        }
        {
            let heap = HeapFile::open(&fs, &path, BufferPoolConfig { capacity: 4 }).unwrap();
            assert_eq!(heap.get(rid).unwrap().unwrap(), b"persistent".to_vec());
        }
    }
}
