//! B+tree index backed by storage pages.
//!
//! Milestone 2: insert/search/range scan/delete with property tests.
//! Concurrency: tree-level latch for now; page-latch/latch-crabbing hooks will
//! be refined in the MVCC/concurrency milestone.

use faultfs::FaultFs;
use parking_lot::Mutex;
use std::path::PathBuf;
use std::sync::Arc;
use storage::{BufferPool, BufferPoolConfig, Page, PageId, PageType, StorageError, StorageResult};

const META_PAGE_ID: PageId = 0;
const INVALID: PageId = u32::MAX;

#[derive(Clone)]
pub struct BTreeConfig {
    pub buffer: BufferPoolConfig,
    /// Max entries per node before split (soft limit; actual fit also checked by page space).
    pub max_leaf_entries: usize,
    pub max_internal_entries: usize,
}

impl Default for BTreeConfig {
    fn default() -> Self {
        Self {
            buffer: BufferPoolConfig { capacity: 256 },
            max_leaf_entries: 64,
            max_internal_entries: 64,
        }
    }
}

pub struct BTree {
    pool: Arc<BufferPool>,
    latch: Mutex<()>, // tree-level latch (latch-crabbing refinement later)
    max_leaf: usize,
    max_internal: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyValue {
    pub key: Vec<u8>,
    pub value: Vec<u8>,
}

impl BTree {
    pub fn create(
        fs: &FaultFs,
        path: impl Into<PathBuf>,
        config: BTreeConfig,
    ) -> StorageResult<Self> {
        let pool = Arc::new(BufferPool::open(fs, path, config.buffer.clone())?);
        // meta page
        let mut meta = pool.new_page(PageType::FreespaceMap)?; // reused type for meta
        debug_assert_eq!(meta.page_id(), META_PAGE_ID);
        meta.write(|p| {
            set_u32_at(p, 24, INVALID); // root
            set_u8_at(p, 28, 1); // is_empty marker
        });
        drop(meta);
        // root leaf
        let mut root = pool.new_page(PageType::BTreeLeaf)?;
        let root_id = root.page_id();
        root.write(|p| {
            set_u32_at(p, 24, INVALID); // prev
            set_u32_at(p, 28, INVALID); // next
        });
        drop(root);
        let mut meta = pool.fetch_page(META_PAGE_ID)?;
        meta.write(|p| set_u32_at(p, 24, root_id));
        drop(meta);
        pool.flush_all()?;
        Ok(Self {
            pool,
            latch: Mutex::new(()),
            max_leaf: config.max_leaf_entries,
            max_internal: config.max_internal_entries,
        })
    }

    pub fn open(
        fs: &FaultFs,
        path: impl Into<PathBuf>,
        config: BTreeConfig,
    ) -> StorageResult<Self> {
        let pool = Arc::new(BufferPool::open(fs, path, config.buffer.clone())?);
        Ok(Self {
            pool,
            latch: Mutex::new(()),
            max_leaf: config.max_leaf_entries,
            max_internal: config.max_internal_entries,
        })
    }

    fn root_id(&self) -> StorageResult<PageId> {
        let meta = self.pool.fetch_page(META_PAGE_ID)?;
        Ok(meta.read(|p| get_u32_at(p, 24)))
    }

    fn set_root(&self, id: PageId) -> StorageResult<()> {
        let mut meta = self.pool.fetch_page(META_PAGE_ID)?;
        meta.write(|p| set_u32_at(p, 24, id));
        Ok(())
    }

    pub fn get(&self, key: &[u8]) -> StorageResult<Option<Vec<u8>>> {
        let _g = self.latch.lock();
        let root = self.root_id()?;
        let leaf_id = self.find_leaf(root, key)?;
        let leaf = self.pool.fetch_page(leaf_id)?;
        let entries = leaf.read(read_leaf_entries);
        Ok(entries
            .into_iter()
            .find(|e| e.key.as_slice() == key)
            .map(|e| e.value))
    }

    pub fn insert(&self, key: &[u8], value: &[u8]) -> StorageResult<()> {
        let _g = self.latch.lock();
        let root = self.root_id()?;
        if let Some((split_key, right_page)) = self.insert_recursive(root, key, value)? {
            // split root
            let mut new_root = self.pool.new_page(PageType::BTreeInternal)?;
            let new_root_id = new_root.page_id();
            new_root.write(|p| {
                set_u32_at(p, 24, root); // leftmost
                let entry = encode_internal(&split_key, right_page);
                p.insert_tuple(&entry).unwrap();
            });
            drop(new_root);
            self.set_root(new_root_id)?;
        }
        Ok(())
    }

    fn insert_recursive(
        &self,
        page_id: PageId,
        key: &[u8],
        value: &[u8],
    ) -> StorageResult<Option<(Vec<u8>, PageId)>> {
        let page = self.pool.fetch_page(page_id)?;
        let ptype = page.read(|p| p.page_type())?;
        match ptype {
            PageType::BTreeLeaf => {
                drop(page);
                self.insert_into_leaf(page_id, key, value)
            }
            PageType::BTreeInternal => {
                let child = page.read(|p| find_internal_child(p, key));
                drop(page);
                if let Some((split_key, right_child)) = self.insert_recursive(child, key, value)? {
                    self.insert_into_internal(page_id, &split_key, right_child)
                } else {
                    Ok(None)
                }
            }
            _ => Err(StorageError::CorruptPage {
                page_id,
                reason: "not a btree page".into(),
            }),
        }
    }

    fn insert_into_leaf(
        &self,
        page_id: PageId,
        key: &[u8],
        value: &[u8],
    ) -> StorageResult<Option<(Vec<u8>, PageId)>> {
        let mut page = self.pool.fetch_page(page_id)?;
        let mut entries = page.read(read_leaf_entries);
        match entries.binary_search_by(|e| e.key.as_slice().cmp(key)) {
            Ok(pos) => entries[pos].value = value.to_vec(), // upsert
            Err(pos) => entries.insert(
                pos,
                KeyValue {
                    key: key.to_vec(),
                    value: value.to_vec(),
                },
            ),
        }
        if entries.len() <= self.max_leaf && can_fit_leaf(&entries) {
            page.write(|p| write_leaf_entries(p, &entries));
            return Ok(None);
        }
        // split
        let mid = entries.len() / 2;
        let right_entries = entries.split_off(mid);
        let split_key = right_entries[0].key.clone();
        let mut right = self.pool.new_page(PageType::BTreeLeaf)?;
        let right_id = right.page_id();
        let old_next = page.read(|p| get_u32_at(p, 28));
        page.write(|p| {
            write_leaf_entries(p, &entries);
            set_u32_at(p, 28, right_id);
        });
        right.write(|p| {
            write_leaf_entries(p, &right_entries);
            set_u32_at(p, 24, page_id); // prev
            set_u32_at(p, 28, old_next); // next
        });
        drop(right);
        if old_next != INVALID {
            let mut next = self.pool.fetch_page(old_next)?;
            next.write(|p| set_u32_at(p, 24, right_id));
        }
        Ok(Some((split_key, right_id)))
    }

    fn insert_into_internal(
        &self,
        page_id: PageId,
        key: &[u8],
        right_child: PageId,
    ) -> StorageResult<Option<(Vec<u8>, PageId)>> {
        // Read current state, but don't persist the in-memory mutation unless it fits.
        let page = self.pool.fetch_page(page_id)?;
        let leftmost = page.read(|p| get_u32_at(p, 24));
        let mut entries = page.read(read_internal_entries);
        drop(page);
        match entries.binary_search_by(|e| e.key.as_slice().cmp(key)) {
            Ok(pos) => {
                entries[pos] = InternalEntry {
                    key: key.to_vec(),
                    child: right_child,
                }
            }
            Err(pos) => entries.insert(
                pos,
                InternalEntry {
                    key: key.to_vec(),
                    child: right_child,
                },
            ),
        }
        if entries.len() <= self.max_internal && can_fit_internal(&entries) {
            let mut page = self.pool.fetch_page(page_id)?;
            page.write(|p| {
                set_u32_at(p, 24, leftmost);
                write_internal_entries(p, &entries);
            });
            return Ok(None);
        }
        // Split: promote middle key; its child becomes right node's leftmost.
        let mid = entries.len() / 2;
        let promote = entries[mid].key.clone();
        let promote_child = entries[mid].child;
        let left_entries = entries[..mid].to_vec();
        let right_entries = entries[mid + 1..].to_vec();

        let mut left_page = self.pool.fetch_page(page_id)?;
        left_page.write(|p| {
            set_u32_at(p, 24, leftmost);
            write_internal_entries(p, &left_entries);
        });
        drop(left_page);

        let mut right = self.pool.new_page(PageType::BTreeInternal)?;
        let right_id = right.page_id();
        right.write(|p| {
            set_u32_at(p, 24, promote_child);
            write_internal_entries(p, &right_entries);
        });
        Ok(Some((promote, right_id)))
    }

    fn rebuild_internal_after_split(
        &self,
        page_id: PageId,
        leftmost: PageId,
        key: &[u8],
        right_child: PageId,
    ) -> StorageResult<Option<(Vec<u8>, PageId)>> {
        let mut page = self.pool.fetch_page(page_id)?;
        let mut entries = page.read(read_internal_entries);
        match entries.binary_search_by(|e| e.key.as_slice().cmp(key)) {
            Ok(pos) => {
                entries[pos] = InternalEntry {
                    key: key.to_vec(),
                    child: right_child,
                }
            }
            Err(pos) => entries.insert(
                pos,
                InternalEntry {
                    key: key.to_vec(),
                    child: right_child,
                },
            ),
        }
        if entries.len() <= self.max_internal && can_fit_internal(&entries) {
            page.write(|p| {
                set_u32_at(p, 24, leftmost);
                write_internal_entries(p, &entries);
            });
            return Ok(None);
        }
        let mid = entries.len() / 2;
        let promote = entries[mid].key.clone();
        let promote_child = entries[mid].child;
        let left_entries = entries[..mid].to_vec();
        let right_entries = entries[mid + 1..].to_vec();
        let mut right = self.pool.new_page(PageType::BTreeInternal)?;
        let right_id = right.page_id();
        page.write(|p| {
            set_u32_at(p, 24, leftmost);
            write_internal_entries(p, &left_entries);
        });
        right.write(|p| {
            set_u32_at(p, 24, promote_child);
            write_internal_entries(p, &right_entries);
        });
        Ok(Some((promote, right_id)))
    }

    fn find_leaf(&self, mut page_id: PageId, key: &[u8]) -> StorageResult<PageId> {
        loop {
            let page = self.pool.fetch_page(page_id)?;
            let ptype = page.read(|p| p.page_type())?;
            match ptype {
                PageType::BTreeLeaf => return Ok(page_id),
                PageType::BTreeInternal => {
                    page_id = page.read(|p| find_internal_child(p, key));
                }
                _ => {
                    return Err(StorageError::CorruptPage {
                        page_id,
                        reason: "not a btree page".into(),
                    });
                }
            }
        }
    }

    pub fn delete(&self, key: &[u8]) -> StorageResult<bool> {
        let _g = self.latch.lock();
        let root = self.root_id()?;
        let leaf_id = self.find_leaf(root, key)?;
        let mut page = self.pool.fetch_page(leaf_id)?;
        let mut entries = page.read(read_leaf_entries);
        let before = entries.len();
        entries.retain(|e| e.key.as_slice() != key);
        let deleted = entries.len() != before;
        if deleted {
            page.write(|p| write_leaf_entries(p, &entries));
        }
        Ok(deleted)
    }

    pub fn range(&self, start: Option<&[u8]>, end: Option<&[u8]>) -> StorageResult<Vec<KeyValue>> {
        let _g = self.latch.lock();
        let root = self.root_id()?;
        // find leftmost leaf for start
        let mut leaf_id = match start {
            Some(k) => self.find_leaf(root, k)?,
            None => self.leftmost_leaf(root)?,
        };
        let mut out = Vec::new();
        loop {
            let page = self.pool.fetch_page(leaf_id)?;
            let entries = page.read(read_leaf_entries);
            let next = page.read(|p| get_u32_at(p, 28));
            for e in entries {
                if let Some(s) = start {
                    if e.key.as_slice() < s {
                        continue;
                    }
                }
                if let Some(eend) = end {
                    if e.key.as_slice() >= eend {
                        return Ok(out);
                    }
                }
                out.push(e);
            }
            if next == INVALID {
                break;
            }
            leaf_id = next;
        }
        Ok(out)
    }

    fn leftmost_leaf(&self, mut page_id: PageId) -> StorageResult<PageId> {
        loop {
            let page = self.pool.fetch_page(page_id)?;
            let ptype = page.read(|p| p.page_type())?;
            match ptype {
                PageType::BTreeLeaf => return Ok(page_id),
                PageType::BTreeInternal => {
                    page_id = page.read(|p| get_u32_at(p, 24));
                }
                _ => {
                    return Err(StorageError::CorruptPage {
                        page_id,
                        reason: "not btree page".into(),
                    });
                }
            }
        }
    }

    pub fn flush(&self) -> StorageResult<()> {
        self.pool.flush_all()
    }
}

// --- page helpers ---

fn get_u32_at(p: &Page, off: usize) -> u32 {
    u32::from_le_bytes(p.data[off..off + 4].try_into().unwrap())
}
fn set_u32_at(p: &mut Page, off: usize, v: u32) {
    p.data[off..off + 4].copy_from_slice(&v.to_le_bytes());
}
fn set_u8_at(p: &mut Page, off: usize, v: u8) {
    p.data[off] = v;
}

fn encode_leaf(kv: &KeyValue) -> Vec<u8> {
    let mut out = Vec::with_capacity(4 + kv.key.len() + kv.value.len());
    out.extend_from_slice(&(kv.key.len() as u16).to_le_bytes());
    out.extend_from_slice(&kv.key);
    out.extend_from_slice(&(kv.value.len() as u16).to_le_bytes());
    out.extend_from_slice(&kv.value);
    out
}

fn decode_leaf(bytes: &[u8]) -> Option<KeyValue> {
    if bytes.len() < 4 {
        return None;
    }
    let klen = u16::from_le_bytes(bytes[0..2].try_into().ok()?) as usize;
    if bytes.len() < 2 + klen + 2 {
        return None;
    }
    let key = bytes[2..2 + klen].to_vec();
    let vlen_off = 2 + klen;
    let vlen = u16::from_le_bytes(bytes[vlen_off..vlen_off + 2].try_into().ok()?) as usize;
    if bytes.len() < vlen_off + 2 + vlen {
        return None;
    }
    let value = bytes[vlen_off + 2..vlen_off + 2 + vlen].to_vec();
    Some(KeyValue { key, value })
}

#[derive(Debug, Clone)]
struct InternalEntry {
    key: Vec<u8>,
    child: PageId,
}

fn encode_internal(key: &[u8], child: PageId) -> Vec<u8> {
    let mut out = Vec::with_capacity(2 + key.len() + 4);
    out.extend_from_slice(&(key.len() as u16).to_le_bytes());
    out.extend_from_slice(key);
    out.extend_from_slice(&child.to_le_bytes());
    out
}

fn decode_internal(bytes: &[u8]) -> Option<InternalEntry> {
    if bytes.len() < 6 {
        return None;
    }
    let klen = u16::from_le_bytes(bytes[0..2].try_into().ok()?) as usize;
    if bytes.len() < 2 + klen + 4 {
        return None;
    }
    let key = bytes[2..2 + klen].to_vec();
    let child = u32::from_le_bytes(bytes[2 + klen..2 + klen + 4].try_into().ok()?);
    Some(InternalEntry { key, child })
}

fn read_leaf_entries(p: &Page) -> Vec<KeyValue> {
    p.iter_tuples()
        .filter_map(|(_, b)| decode_leaf(b))
        .collect()
}

fn write_leaf_entries(p: &mut Page, entries: &[KeyValue]) {
    // rebuild page slots
    let page_id = p.page_id();
    let next = get_u32_at(p, 28);
    let prev = get_u32_at(p, 24);
    *p = Page::new(page_id, PageType::BTreeLeaf);
    set_u32_at(p, 24, prev);
    set_u32_at(p, 28, next);
    for e in entries {
        let _ = p.insert_tuple(&encode_leaf(e));
    }
}

fn can_fit_leaf(entries: &[KeyValue]) -> bool {
    let mut p = Page::new(0, PageType::BTreeLeaf);
    for e in entries {
        if p.insert_tuple(&encode_leaf(e)).is_err() {
            return false;
        }
    }
    true
}

fn read_internal_entries(p: &Page) -> Vec<InternalEntry> {
    let mut v: Vec<InternalEntry> = p
        .iter_tuples()
        .filter_map(|(_, b)| decode_internal(b))
        .collect();
    v.sort_by(|a, b| a.key.cmp(&b.key));
    v
}

fn write_internal_entries(p: &mut Page, entries: &[InternalEntry]) {
    let page_id = p.page_id();
    let leftmost = get_u32_at(p, 24);
    *p = Page::new(page_id, PageType::BTreeInternal);
    set_u32_at(p, 24, leftmost);
    for e in entries {
        let _ = p.insert_tuple(&encode_internal(&e.key, e.child));
    }
}

fn can_fit_internal(entries: &[InternalEntry]) -> bool {
    let mut p = Page::new(0, PageType::BTreeInternal);
    for e in entries {
        if p.insert_tuple(&encode_internal(&e.key, e.child)).is_err() {
            return false;
        }
    }
    true
}

fn find_internal_child(p: &Page, key: &[u8]) -> PageId {
    let leftmost = get_u32_at(p, 24);
    let entries = read_internal_entries(p);
    let mut child = leftmost;
    for e in entries {
        if key < e.key.as_slice() {
            break;
        }
        child = e.child;
    }
    child
}

#[cfg(test)]
mod tests {
    use super::*;
    use rand::Rng;
    use rand::seq::SliceRandom;
    use std::collections::BTreeMap;
    use tempfile::tempdir;

    #[test]
    fn insert_get_basic() {
        let dir = tempdir().unwrap();
        let fs = FaultFs::new(Default::default());
        let t = BTree::create(&fs, dir.path().join("idx.db"), BTreeConfig::default()).unwrap();
        t.insert(b"b", b"2").unwrap();
        t.insert(b"a", b"1").unwrap();
        t.insert(b"c", b"3").unwrap();
        assert_eq!(t.get(b"a").unwrap().unwrap(), b"1");
        assert_eq!(t.get(b"b").unwrap().unwrap(), b"2");
        assert_eq!(t.get(b"c").unwrap().unwrap(), b"3");
        assert!(t.get(b"d").unwrap().is_none());
    }

    #[test]
    fn range_scan() {
        let dir = tempdir().unwrap();
        let fs = FaultFs::new(Default::default());
        let t = BTree::create(&fs, dir.path().join("idx.db"), BTreeConfig::default()).unwrap();
        for i in 0..100u32 {
            t.insert(format!("k{i:03}").as_bytes(), format!("v{i}").as_bytes())
                .unwrap();
        }
        let rows = t.range(Some(b"k010"), Some(b"k020")).unwrap();
        let keys: Vec<String> = rows
            .iter()
            .map(|kv| String::from_utf8(kv.key.clone()).unwrap())
            .collect();
        assert_eq!(keys.first().unwrap(), "k010");
        assert_eq!(keys.last().unwrap(), "k019");
        assert_eq!(keys.len(), 10);
    }

    #[test]
    fn property_random_ops_match_btreemap() {
        let dir = tempdir().unwrap();
        let fs = FaultFs::new(Default::default());
        let cfg = BTreeConfig {
            buffer: BufferPoolConfig { capacity: 128 },
            max_leaf_entries: 8,
            max_internal_entries: 8,
        };
        let t = BTree::create(&fs, dir.path().join("idx.db"), cfg).unwrap();
        let mut model: BTreeMap<Vec<u8>, Vec<u8>> = BTreeMap::new();
        let mut rng = rand::thread_rng();
        for _ in 0..1000 {
            let k = rng.gen_range(0..200u16);
            let key = format!("k{k:04}").into_bytes();
            match rng.gen_range(0..3) {
                0 => {
                    // insert
                    let val = format!("v{}", rng.gen_range(0..10000u32)).into_bytes();
                    t.insert(&key, &val).unwrap();
                    model.insert(key, val);
                }
                1 => {
                    // delete
                    let got = t.delete(&key).unwrap();
                    let expected = model.remove(&key).is_some();
                    assert_eq!(got, expected);
                }
                _ => {
                    // get
                    let got = t.get(&key).unwrap();
                    let expected = model.get(&key).cloned();
                    assert_eq!(got, expected);
                }
            }
        }
        // full scan compare
        let all = t.range(None, None).unwrap();
        let model_all: Vec<(Vec<u8>, Vec<u8>)> =
            model.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
        let tree_all: Vec<(Vec<u8>, Vec<u8>)> =
            all.into_iter().map(|kv| (kv.key, kv.value)).collect();
        assert_eq!(tree_all, model_all);
    }
}
