use crate::error::{StorageError, StorageResult};

pub const PAGE_SIZE: usize = 8192;
pub const HEADER_SIZE: usize = 32;
pub const SLOT_SIZE: usize = 4;
pub const MAX_TUPLE_SIZE: usize = PAGE_SIZE - HEADER_SIZE - SLOT_SIZE;

pub type PageId = u32;
pub type SlotId = u16;
pub const INVALID_PAGE_ID: PageId = u32::MAX;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum PageType {
    Free = 0,
    Heap = 1,
    BTreeInternal = 2,
    BTreeLeaf = 3,
    Overflow = 4,
    FreespaceMap = 5,
}

impl PageType {
    pub fn from_u8(v: u8) -> StorageResult<Self> {
        match v {
            0 => Ok(Self::Free),
            1 => Ok(Self::Heap),
            2 => Ok(Self::BTreeInternal),
            3 => Ok(Self::BTreeLeaf),
            4 => Ok(Self::Overflow),
            5 => Ok(Self::FreespaceMap),
            _ => Err(StorageError::CorruptPage {
                page_id: INVALID_PAGE_ID,
                reason: format!("unknown page type {v}"),
            }),
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Slot {
    pub offset: u16,
    pub len: u16,
}

impl Slot {
    pub fn is_dead(&self) -> bool {
        self.len == 0
    }
}

/// In-memory page image. The canonical bytes are always `data`.
#[derive(Clone)]
pub struct Page {
    pub data: [u8; PAGE_SIZE],
}

impl std::fmt::Debug for Page {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Page")
            .field("page_id", &self.page_id())
            .field("type", &self.page_type().ok())
            .field("lsn", &self.lsn())
            .field("slot_count", &self.slot_count())
            .field("free_space", &self.free_space())
            .finish()
    }
}

impl Page {
    pub fn new(page_id: PageId, page_type: PageType) -> Self {
        let mut p = Self {
            data: [0u8; PAGE_SIZE],
        };
        p.set_page_id(page_id);
        p.set_page_type(page_type);
        p.set_lsn(0);
        p.set_flags(0);
        p.set_free_start(HEADER_SIZE as u16);
        p.set_free_end(PAGE_SIZE as u16);
        p.set_slot_count(0);
        p.set_checksum(0);
        p
    }

    pub fn from_bytes(bytes: [u8; PAGE_SIZE], verify_checksum: bool) -> StorageResult<Self> {
        let p = Self { data: bytes };
        if verify_checksum {
            let stored = p.checksum();
            let actual = p.compute_checksum();
            if stored != 0 && stored != actual {
                return Err(StorageError::ChecksumMismatch {
                    page_id: p.page_id(),
                });
            }
        }
        // basic sanity
        let fs = p.free_start() as usize;
        let fe = p.free_end() as usize;
        let sc = p.slot_count() as usize;
        if fs < HEADER_SIZE || fe > PAGE_SIZE || fs > fe || fs < HEADER_SIZE + sc * SLOT_SIZE {
            return Err(StorageError::CorruptPage {
                page_id: p.page_id(),
                reason: format!("invalid bounds free_start={fs} free_end={fe} slot_count={sc}"),
            });
        }
        Ok(p)
    }

    pub fn page_id(&self) -> PageId {
        u32::from_le_bytes(self.data[0..4].try_into().unwrap())
    }
    pub fn set_page_id(&mut self, v: PageId) {
        self.data[0..4].copy_from_slice(&v.to_le_bytes());
    }
    pub fn lsn(&self) -> u64 {
        u64::from_le_bytes(self.data[4..12].try_into().unwrap())
    }
    pub fn set_lsn(&mut self, v: u64) {
        self.data[4..12].copy_from_slice(&v.to_le_bytes());
    }
    pub fn page_type(&self) -> StorageResult<PageType> {
        PageType::from_u8(self.data[12])
    }
    pub fn set_page_type(&mut self, v: PageType) {
        self.data[12] = v as u8;
    }
    pub fn flags(&self) -> u8 {
        self.data[13]
    }
    pub fn set_flags(&mut self, v: u8) {
        self.data[13] = v;
    }
    pub fn checksum(&self) -> u32 {
        u32::from_le_bytes(self.data[14..18].try_into().unwrap())
    }
    pub fn set_checksum(&mut self, v: u32) {
        self.data[14..18].copy_from_slice(&v.to_le_bytes());
    }
    pub fn free_start(&self) -> u16 {
        u16::from_le_bytes(self.data[18..20].try_into().unwrap())
    }
    fn set_free_start(&mut self, v: u16) {
        self.data[18..20].copy_from_slice(&v.to_le_bytes());
    }
    pub fn free_end(&self) -> u16 {
        u16::from_le_bytes(self.data[20..22].try_into().unwrap())
    }
    fn set_free_end(&mut self, v: u16) {
        self.data[20..22].copy_from_slice(&v.to_le_bytes());
    }
    pub fn slot_count(&self) -> u16 {
        u16::from_le_bytes(self.data[22..24].try_into().unwrap())
    }
    fn set_slot_count(&mut self, v: u16) {
        self.data[22..24].copy_from_slice(&v.to_le_bytes());
    }

    pub fn free_space(&self) -> usize {
        let fs = self.free_start() as usize;
        let fe = self.free_end() as usize;
        fe.saturating_sub(fs)
    }

    pub fn compute_checksum(&self) -> u32 {
        let mut tmp = self.data;
        // zero checksum field
        tmp[14..18].copy_from_slice(&0u32.to_le_bytes());
        crc32c::crc32c(&tmp)
    }

    pub fn update_checksum(&mut self) {
        let c = self.compute_checksum();
        self.set_checksum(c);
    }

    fn slot_pos(slot: SlotId) -> usize {
        HEADER_SIZE + slot as usize * SLOT_SIZE
    }

    pub fn get_slot(&self, slot: SlotId) -> StorageResult<Slot> {
        if slot >= self.slot_count() {
            return Err(StorageError::InvalidSlot {
                page_id: self.page_id(),
                slot,
            });
        }
        let pos = Self::slot_pos(slot);
        let offset = u16::from_le_bytes(self.data[pos..pos + 2].try_into().unwrap());
        let len = u16::from_le_bytes(self.data[pos + 2..pos + 4].try_into().unwrap());
        Ok(Slot { offset, len })
    }

    fn set_slot(&mut self, slot: SlotId, s: Slot) {
        let pos = Self::slot_pos(slot);
        self.data[pos..pos + 2].copy_from_slice(&s.offset.to_le_bytes());
        self.data[pos + 2..pos + 4].copy_from_slice(&s.len.to_le_bytes());
    }

    /// Insert a tuple and return its slot id. Does not compact; caller should
    /// compact or allocate a new page when space is insufficient.
    pub fn insert_tuple(&mut self, tuple: &[u8]) -> StorageResult<SlotId> {
        if tuple.len() > MAX_TUPLE_SIZE {
            return Err(StorageError::TupleTooLarge { size: tuple.len() });
        }
        let needed = tuple.len() + SLOT_SIZE;
        if self.free_space() < needed {
            // Try compaction before giving up.
            self.compact();
        }
        let needed = tuple.len() + SLOT_SIZE;
        if self.free_space() < needed {
            return Err(StorageError::PageFull {
                page_id: self.page_id(),
                needed,
                available: self.free_space(),
            });
        }
        let slot_id = self.slot_count();
        let new_free_end = self.free_end() as usize - tuple.len();
        let new_free_start = self.free_start() as usize + SLOT_SIZE;
        self.data[new_free_end..new_free_end + tuple.len()].copy_from_slice(tuple);
        self.set_free_end(new_free_end as u16);
        self.set_free_start(new_free_start as u16);
        self.set_slot_count(slot_id + 1);
        self.set_slot(
            slot_id,
            Slot {
                offset: new_free_end as u16,
                len: tuple.len() as u16,
            },
        );
        Ok(slot_id)
    }

    pub fn get_tuple(&self, slot: SlotId) -> StorageResult<Option<&[u8]>> {
        let s = self.get_slot(slot)?;
        if s.is_dead() {
            return Ok(None);
        }
        let start = s.offset as usize;
        let end = start + s.len as usize;
        if end > PAGE_SIZE || start < HEADER_SIZE {
            return Err(StorageError::CorruptPage {
                page_id: self.page_id(),
                reason: format!("slot {slot} points outside page"),
            });
        }
        Ok(Some(&self.data[start..end]))
    }

    /// Marks a slot dead. Space is reclaimed by compaction.
    pub fn delete_tuple(&mut self, slot: SlotId) -> StorageResult<()> {
        let mut s = self.get_slot(slot)?;
        if s.is_dead() {
            return Err(StorageError::InvalidSlot {
                page_id: self.page_id(),
                slot,
            });
        }
        s.len = 0;
        // keep offset for debugging; not required
        self.set_slot(slot, s);
        Ok(())
    }

    /// Update in place when new tuple fits in old slot's space; otherwise
    /// delete + insert (may move). Returns new slot id.
    pub fn update_tuple(&mut self, slot: SlotId, new_tuple: &[u8]) -> StorageResult<SlotId> {
        let s = self.get_slot(slot)?;
        if s.is_dead() {
            return Err(StorageError::InvalidSlot {
                page_id: self.page_id(),
                slot,
            });
        }
        if new_tuple.len() <= s.len as usize {
            let off = s.offset as usize;
            self.data[off..off + new_tuple.len()].copy_from_slice(new_tuple);
            // zero trailing bytes for determinism
            for b in &mut self.data[off + new_tuple.len()..off + s.len as usize] {
                *b = 0;
            }
            self.set_slot(
                slot,
                Slot {
                    offset: s.offset,
                    len: new_tuple.len() as u16,
                },
            );
            return Ok(slot);
        }
        // try append if there is room
        self.delete_tuple(slot)?;
        if self.free_space() < new_tuple.len() + SLOT_SIZE {
            self.compact();
        }
        if self.free_space() < new_tuple.len() {
            // restore old slot as dead? for simplicity fail; caller handles
            return Err(StorageError::PageFull {
                page_id: self.page_id(),
                needed: new_tuple.len(),
                available: self.free_space(),
            });
        }
        let new_free_end = self.free_end() as usize - new_tuple.len();
        self.data[new_free_end..new_free_end + new_tuple.len()].copy_from_slice(new_tuple);
        self.set_free_end(new_free_end as u16);
        self.set_slot(
            slot,
            Slot {
                offset: new_free_end as u16,
                len: new_tuple.len() as u16,
            },
        );
        Ok(slot)
    }

    /// Compact live tuples to the end of the page, reclaiming dead space.
    pub fn compact(&mut self) {
        let slot_count = self.slot_count();
        let mut live: Vec<(SlotId, Vec<u8>)> = Vec::new();
        for slot_id in 0..slot_count {
            if let Ok(s) = self.get_slot(slot_id) {
                if !s.is_dead() {
                    let start = s.offset as usize;
                    let end = start + s.len as usize;
                    if end <= PAGE_SIZE {
                        live.push((slot_id, self.data[start..end].to_vec()));
                    }
                }
            }
        }
        // Zero tuple area then rewrite live tuples densely from the end.
        let tuple_area_start = HEADER_SIZE + slot_count as usize * SLOT_SIZE;
        for b in &mut self.data[tuple_area_start..PAGE_SIZE] {
            *b = 0;
        }
        let mut end = PAGE_SIZE;
        for (slot_id, tuple) in live {
            end -= tuple.len();
            self.data[end..end + tuple.len()].copy_from_slice(&tuple);
            self.set_slot(
                slot_id,
                Slot {
                    offset: end as u16,
                    len: tuple.len() as u16,
                },
            );
        }
        for slot_id in 0..slot_count {
            if let Ok(s) = self.get_slot(slot_id) {
                if s.is_dead() {
                    self.set_slot(slot_id, Slot { offset: 0, len: 0 });
                }
            }
        }
        self.set_free_end(end as u16);
    }

    /// Iterator over live (slot_id, tuple_bytes) pairs.
    pub fn iter_tuples(&self) -> impl Iterator<Item = (SlotId, &[u8])> {
        let count = self.slot_count();
        (0..count).filter_map(move |sid| {
            let s = self.get_slot(sid).ok()?;
            if s.is_dead() {
                return None;
            }
            let start = s.offset as usize;
            let end = start + s.len as usize;
            if end > PAGE_SIZE {
                return None;
            }
            Some((sid, &self.data[start..end]))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn insert_get_delete_roundtrip() {
        let mut p = Page::new(1, PageType::Heap);
        let s0 = p.insert_tuple(b"hello").unwrap();
        let s1 = p.insert_tuple(b"world").unwrap();
        assert_eq!(p.get_tuple(s0).unwrap(), Some(&b"hello"[..]));
        assert_eq!(p.get_tuple(s1).unwrap(), Some(&b"world"[..]));
        p.delete_tuple(s0).unwrap();
        assert_eq!(p.get_tuple(s0).unwrap(), None);
        assert_eq!(p.get_tuple(s1).unwrap(), Some(&b"world"[..]));
    }

    #[test]
    fn compact_reclaims_space() {
        let mut p = Page::new(2, PageType::Heap);
        for i in 0..100u16 {
            let s = p.insert_tuple(format!("tuple-{i:04}").as_bytes()).unwrap();
            if i % 2 == 0 {
                p.delete_tuple(s).unwrap();
            }
        }
        let before = p.free_space();
        p.compact();
        let after = p.free_space();
        assert!(after >= before);
        // live tuples still readable
        let live: Vec<_> = p.iter_tuples().map(|(i, t)| (i, t.to_vec())).collect();
        assert_eq!(live.len(), 50);
        for (_, t) in live {
            let s = std::str::from_utf8(&t).unwrap();
            let n: u16 = s["tuple-".len()..].parse().unwrap();
            assert_eq!(n % 2, 1);
        }
    }

    #[test]
    fn checksum_detects_corruption() {
        let mut p = Page::new(7, PageType::Heap);
        p.insert_tuple(b"abc").unwrap();
        p.update_checksum();
        let mut bytes = p.data;
        bytes[200] ^= 0xFF; // corrupt payload area
        let err = Page::from_bytes(bytes, true).unwrap_err();
        assert!(matches!(err, StorageError::ChecksumMismatch { .. }));
    }
}
