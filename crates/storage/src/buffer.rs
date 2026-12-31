use crate::error::{StorageError, StorageResult};
use crate::page::{PAGE_SIZE, Page, PageId, PageType};
use faultfs::{FaultFile, FaultFs};
use parking_lot::Mutex;
use std::collections::HashMap;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::PathBuf;
use std::sync::Arc;

#[derive(Debug, Clone)]
pub struct BufferPoolConfig {
    pub capacity: usize,
}

impl Default for BufferPoolConfig {
    fn default() -> Self {
        Self { capacity: 64 }
    }
}

#[derive(Debug)]
struct Frame {
    page: Page,
    page_id: Option<PageId>,
    dirty: bool,
    pin_count: u32,
    ref_bit: bool,
}

impl Frame {
    fn empty() -> Self {
        Self {
            page: Page::new(0, PageType::Free),
            page_id: None,
            dirty: false,
            pin_count: 0,
            ref_bit: false,
        }
    }
}

struct DiskManager {
    path: PathBuf,
    file: FaultFile,
    next_page_id: PageId,
}

impl DiskManager {
    fn open(fs: &FaultFs, path: PathBuf) -> StorageResult<Self> {
        let mut file = fs.open_or_create(&path)?;
        let len = file.metadata()?.len();
        let next_page_id = (len / PAGE_SIZE as u64) as PageId;
        // Ensure file is at end for append; reads seek explicitly.
        file.seek(SeekFrom::Start(len))?;
        Ok(Self {
            path,
            file,
            next_page_id,
        })
    }

    fn allocate_page_id(&mut self) -> PageId {
        let id = self.next_page_id;
        self.next_page_id += 1;
        id
    }

    fn page_count(&self) -> PageId {
        self.next_page_id
    }

    fn read_page(&mut self, page_id: PageId) -> StorageResult<Page> {
        if page_id >= self.next_page_id {
            return Err(StorageError::PageNotFound(page_id));
        }
        let offset = page_id as u64 * PAGE_SIZE as u64;
        let mut buf = [0u8; PAGE_SIZE];
        self.file.seek(SeekFrom::Start(offset))?;
        self.file.read_exact(&mut buf)?;
        Page::from_bytes(buf, true)
    }

    fn write_page(&mut self, page: &mut Page) -> StorageResult<()> {
        if page.page_id() >= self.next_page_id {
            return Err(StorageError::PageNotFound(page.page_id()));
        }
        page.update_checksum();
        let offset = page.page_id() as u64 * PAGE_SIZE as u64;
        self.file.seek(SeekFrom::Start(offset))?;
        self.file.write_all(&page.data)?;
        Ok(())
    }

    fn sync(&mut self) -> StorageResult<()> {
        self.file.sync_all()?;
        Ok(())
    }

    #[allow(dead_code)]
    fn path(&self) -> &PathBuf {
        &self.path
    }
}

struct BufferPoolInner {
    frames: Vec<Frame>,
    page_table: HashMap<PageId, usize>,
    clock_hand: usize,
    disk: DiskManager,
}

pub struct BufferPool {
    inner: Arc<Mutex<BufferPoolInner>>,
    capacity: usize,
}

impl BufferPool {
    pub fn open(
        fs: &FaultFs,
        path: impl Into<PathBuf>,
        config: BufferPoolConfig,
    ) -> StorageResult<Self> {
        let path = path.into();
        let disk = DiskManager::open(fs, path)?;
        let mut frames = Vec::with_capacity(config.capacity);
        for _ in 0..config.capacity {
            frames.push(Frame::empty());
        }
        Ok(Self {
            inner: Arc::new(Mutex::new(BufferPoolInner {
                frames,
                page_table: HashMap::new(),
                clock_hand: 0,
                disk,
            })),
            capacity: config.capacity,
        })
    }

    pub fn capacity(&self) -> usize {
        self.capacity
    }

    pub fn page_count(&self) -> PageId {
        self.inner.lock().disk.page_count()
    }

    pub fn fetch_page(self: &Arc<Self>, page_id: PageId) -> StorageResult<PageGuard> {
        let mut inner = self.inner.lock();
        if let Some(&frame_idx) = inner.page_table.get(&page_id) {
            inner.frames[frame_idx].pin_count += 1;
            inner.frames[frame_idx].ref_bit = true;
            return Ok(PageGuard {
                pool: Arc::clone(self),
                frame_idx,
                page_id,
            });
        }

        let frame_idx = Self::find_victim(&mut inner)?;
        Self::evict_frame(&mut inner, frame_idx)?;

        // Read page from disk.
        let page = inner.disk.read_page(page_id)?;
        let frame = &mut inner.frames[frame_idx];
        frame.page = page;
        frame.page_id = Some(page_id);
        frame.dirty = false;
        frame.pin_count = 1;
        frame.ref_bit = true;
        inner.page_table.insert(page_id, frame_idx);
        Ok(PageGuard {
            pool: Arc::clone(self),
            frame_idx,
            page_id,
        })
    }

    pub fn new_page(self: &Arc<Self>, page_type: PageType) -> StorageResult<PageGuard> {
        let mut inner = self.inner.lock();
        let frame_idx = Self::find_victim(&mut inner)?;
        Self::evict_frame(&mut inner, frame_idx)?;

        let page_id = inner.disk.allocate_page_id();
        let mut page = Page::new(page_id, page_type);
        page.update_checksum();
        // Extend file with zeroed page then write.
        inner.disk.write_page(&mut page)?;

        let frame = &mut inner.frames[frame_idx];
        frame.page = page;
        frame.page_id = Some(page_id);
        frame.dirty = true; // new page is dirty
        frame.pin_count = 1;
        frame.ref_bit = true;
        inner.page_table.insert(page_id, frame_idx);
        Ok(PageGuard {
            pool: Arc::clone(self),
            frame_idx,
            page_id,
        })
    }

    pub fn flush_page(&self, page_id: PageId) -> StorageResult<()> {
        let mut inner = self.inner.lock();
        let Some(&frame_idx) = inner.page_table.get(&page_id) else {
            return Ok(());
        };
        if inner.frames[frame_idx].dirty {
            let mut page = inner.frames[frame_idx].page.clone();
            inner.disk.write_page(&mut page)?;
            inner.frames[frame_idx].page = page;
            inner.frames[frame_idx].dirty = false;
        }
        Ok(())
    }

    pub fn flush_all(&self) -> StorageResult<()> {
        let mut inner = self.inner.lock();
        let frame_count = inner.frames.len();
        for i in 0..frame_count {
            if inner.frames[i].page_id.is_some() && inner.frames[i].dirty {
                let mut page = inner.frames[i].page.clone();
                inner.disk.write_page(&mut page)?;
                inner.frames[i].page = page;
                inner.frames[i].dirty = false;
            }
        }
        inner.disk.sync()?;
        Ok(())
    }

    fn find_victim(inner: &mut BufferPoolInner) -> StorageResult<usize> {
        let n = inner.frames.len();
        // Clock sweep: up to 2*n iterations.
        for _ in 0..(2 * n) {
            let idx = inner.clock_hand;
            inner.clock_hand = (inner.clock_hand + 1) % n;
            let frame = &inner.frames[idx];
            if frame.page_id.is_none() {
                return Ok(idx);
            }
            if frame.pin_count == 0 {
                if frame.ref_bit {
                    // give second chance
                    let frame = &mut inner.frames[idx];
                    frame.ref_bit = false;
                    continue;
                }
                return Ok(idx);
            }
        }
        Err(StorageError::BufferPoolFull)
    }

    fn evict_frame(inner: &mut BufferPoolInner, frame_idx: usize) -> StorageResult<()> {
        let (old_page_id, dirty) = {
            let frame = &inner.frames[frame_idx];
            (frame.page_id, frame.dirty)
        };
        if let Some(old_id) = old_page_id {
            if dirty {
                let mut page = inner.frames[frame_idx].page.clone();
                inner.disk.write_page(&mut page)?;
                inner.frames[frame_idx].page = page;
            }
            inner.page_table.remove(&old_id);
            let frame = &mut inner.frames[frame_idx];
            frame.page_id = None;
            frame.dirty = false;
            frame.pin_count = 0;
            frame.ref_bit = false;
        }
        Ok(())
    }

    fn unpin(&self, frame_idx: usize, mark_dirty: bool) {
        let mut inner = self.inner.lock();
        let frame = &mut inner.frames[frame_idx];
        if frame.pin_count > 0 {
            frame.pin_count -= 1;
        }
        if mark_dirty {
            frame.dirty = true;
            frame.ref_bit = true;
        }
    }

    fn with_page<R>(&self, frame_idx: usize, f: impl FnOnce(&Page) -> R) -> R {
        let inner = self.inner.lock();
        f(&inner.frames[frame_idx].page)
    }

    fn with_page_mut<R>(&self, frame_idx: usize, f: impl FnOnce(&mut Page) -> R) -> R {
        let mut inner = self.inner.lock();
        let frame = &mut inner.frames[frame_idx];
        frame.dirty = true;
        frame.ref_bit = true;
        f(&mut frame.page)
    }
}

/// A pinned page. Unpins on drop.
pub struct PageGuard {
    pool: Arc<BufferPool>,
    frame_idx: usize,
    page_id: PageId,
}

impl PageGuard {
    pub fn page_id(&self) -> PageId {
        self.page_id
    }

    pub fn read<R>(&self, f: impl FnOnce(&Page) -> R) -> R {
        self.pool.with_page(self.frame_idx, f)
    }

    pub fn write<R>(&mut self, f: impl FnOnce(&mut Page) -> R) -> R {
        self.pool.with_page_mut(self.frame_idx, f)
    }
}

impl Drop for PageGuard {
    fn drop(&mut self) {
        // Conservative: don't mark dirty on drop; explicit write() does.
        // But write() already marked dirty. Unpin only.
        let mut inner = self.pool.inner.lock();
        let frame = &mut inner.frames[self.frame_idx];
        if frame.pin_count > 0 {
            frame.pin_count -= 1;
        }
    }
}

// Safety note: BufferPoolInner is behind Mutex; PageGuard holds Arc.
unsafe impl Send for BufferPool {}
unsafe impl Sync for BufferPool {}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::page::PageType;
    use tempfile::tempdir;

    #[test]
    fn buffer_pool_allocates_and_fetches() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("heap.db");
        let fs = FaultFs::new(Default::default());
        let pool =
            Arc::new(BufferPool::open(&fs, &path, BufferPoolConfig { capacity: 4 }).unwrap());

        let mut p0 = pool.new_page(PageType::Heap).unwrap();
        let id0 = p0.page_id();
        p0.write(|p| {
            p.insert_tuple(b"hello").unwrap();
        });
        drop(p0);

        pool.flush_all().unwrap();
        let p0b = pool.fetch_page(id0).unwrap();
        let val = p0b.read(|p| p.get_tuple(0).unwrap().map(|s| s.to_vec()));
        assert_eq!(val, Some(b"hello".to_vec()));
    }

    #[test]
    fn eviction_writes_dirty_pages() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("heap.db");
        let fs = FaultFs::new(Default::default());
        let pool =
            Arc::new(BufferPool::open(&fs, &path, BufferPoolConfig { capacity: 2 }).unwrap());

        let mut ids = Vec::new();
        for i in 0..5u8 {
            let mut p = pool.new_page(PageType::Heap).unwrap();
            let id = p.page_id();
            let msg = format!("v{i}");
            p.write(|pg| {
                pg.insert_tuple(msg.as_bytes()).unwrap();
            });
            ids.push(id);
            drop(p);
        }
        pool.flush_all().unwrap();

        for (i, id) in ids.iter().enumerate() {
            let p = pool.fetch_page(*id).unwrap();
            let got =
                p.read(|pg| String::from_utf8(pg.get_tuple(0).unwrap().unwrap().to_vec()).unwrap());
            assert_eq!(got, format!("v{i}"));
        }
    }
}
