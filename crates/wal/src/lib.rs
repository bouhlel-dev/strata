//! Write-ahead log (WAL) and ARIES-style recovery primitives.

use crc32c::crc32c;
use faultfs::{FaultFile, FaultFs};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::PathBuf;

pub type Lsn = u64;
pub type TxnId = u64;
pub const INVALID_LSN: Lsn = 0;
pub const INVALID_TXN: TxnId = 0;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[repr(u8)]
pub enum RecordType {
    Begin = 1,
    Commit = 2,
    Abort = 3,
    HeapInsert = 4,
    HeapDelete = 5,
    HeapUpdate = 6,
    Clr = 7,
    Checkpoint = 8,
}

impl RecordType {
    fn from_u8(v: u8) -> Option<Self> {
        Some(match v {
            1 => Self::Begin,
            2 => Self::Commit,
            3 => Self::Abort,
            4 => Self::HeapInsert,
            5 => Self::HeapDelete,
            6 => Self::HeapUpdate,
            7 => Self::Clr,
            8 => Self::Checkpoint,
            _ => return None,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WalRecord {
    pub lsn: Lsn,
    pub prev_lsn: Lsn,
    pub txn_id: TxnId,
    pub rtype: RecordType,
    pub page_id: u32,
    /// For HeapInsert: after image. For HeapDelete: before image. For HeapUpdate: before||after with lengths.
    /// For CLR: undo_next_lsn + compensation payload.
    pub payload: Vec<u8>,
    /// For CLR, points to next record to undo.
    pub undo_next_lsn: Lsn,
}

impl WalRecord {
    pub fn encode(&self) -> Vec<u8> {
        let mut body = Vec::new();
        body.extend_from_slice(&self.lsn.to_le_bytes());
        body.extend_from_slice(&self.prev_lsn.to_le_bytes());
        body.extend_from_slice(&self.txn_id.to_le_bytes());
        body.push(self.rtype as u8);
        body.extend_from_slice(&self.page_id.to_le_bytes());
        body.extend_from_slice(&self.undo_next_lsn.to_le_bytes());
        body.extend_from_slice(&(self.payload.len() as u32).to_le_bytes());
        body.extend_from_slice(&self.payload);
        let checksum = crc32c(&body);
        let mut out = Vec::with_capacity(4 + body.len() + 4);
        out.extend_from_slice(&((body.len() + 4) as u32).to_le_bytes()); // total frame len excluding this len field? we'll use simple framing
        out.extend_from_slice(&body);
        out.extend_from_slice(&checksum.to_le_bytes());
        out
    }

    pub fn decode(frame: &[u8]) -> Result<Self, String> {
        // frame = body + checksum(4)
        if frame.len() < 4 + 8 + 8 + 8 + 1 + 4 + 8 + 4 {
            return Err("short wal record".into());
        }
        let (body, csum_bytes) = frame.split_at(frame.len() - 4);
        let stored = u32::from_le_bytes(csum_bytes.try_into().unwrap());
        let actual = crc32c(body);
        if stored != actual {
            return Err("wal checksum mismatch".into());
        }
        let mut o = 0usize;
        let lsn = u64::from_le_bytes(body[o..o + 8].try_into().unwrap());
        o += 8;
        let prev_lsn = u64::from_le_bytes(body[o..o + 8].try_into().unwrap());
        o += 8;
        let txn_id = u64::from_le_bytes(body[o..o + 8].try_into().unwrap());
        o += 8;
        let rtype = RecordType::from_u8(body[o]).ok_or("bad record type")?;
        o += 1;
        let page_id = u32::from_le_bytes(body[o..o + 4].try_into().unwrap());
        o += 4;
        let undo_next_lsn = u64::from_le_bytes(body[o..o + 8].try_into().unwrap());
        o += 8;
        let plen = u32::from_le_bytes(body[o..o + 4].try_into().unwrap()) as usize;
        o += 4;
        if body.len() < o + plen {
            return Err("truncated wal payload".into());
        }
        let payload = body[o..o + plen].to_vec();
        Ok(Self {
            lsn,
            prev_lsn,
            txn_id,
            rtype,
            page_id,
            payload,
            undo_next_lsn,
        })
    }
}

pub struct WalManager {
    path: PathBuf,
    file: Mutex<FaultFile>,
    next_lsn: Mutex<Lsn>,
    flushed_lsn: Mutex<Lsn>,
}

impl WalManager {
    pub fn create(fs: &FaultFs, path: impl Into<PathBuf>) -> Result<Self, String> {
        let path = path.into();
        let file = fs.create(&path).map_err(|e| e.to_string())?;
        Ok(Self {
            path,
            file: Mutex::new(file),
            next_lsn: Mutex::new(1),
            flushed_lsn: Mutex::new(0),
        })
    }

    pub fn open(fs: &FaultFs, path: impl Into<PathBuf>) -> Result<Self, String> {
        let path = path.into();
        let mut file = fs.open_or_create(&path).map_err(|e| e.to_string())?;
        file.seek(SeekFrom::End(0)).map_err(|e| e.to_string())?;
        // recover next_lsn by scanning
        let records = read_all_records_from_path(&path).unwrap_or_default();
        let next = records.iter().map(|r| r.lsn).max().unwrap_or(0) + 1;
        let flushed = next.saturating_sub(1);
        Ok(Self {
            path,
            file: Mutex::new(file),
            next_lsn: Mutex::new(next),
            flushed_lsn: Mutex::new(flushed),
        })
    }

    pub fn append(&self, mut record: WalRecord) -> Result<Lsn, String> {
        let mut next = self.next_lsn.lock();
        record.lsn = *next;
        *next += 1;
        let bytes = record.encode();
        let mut file = self.file.lock();
        file.write_all(&bytes).map_err(|e| e.to_string())?;
        Ok(record.lsn)
    }

    pub fn flush(&self) -> Result<Lsn, String> {
        let mut file = self.file.lock();
        file.sync_all().map_err(|e| e.to_string())?;
        let last = *self.next_lsn.lock();
        let mut flushed = self.flushed_lsn.lock();
        *flushed = last.saturating_sub(1);
        Ok(*flushed)
    }

    pub fn flushed_lsn(&self) -> Lsn {
        *self.flushed_lsn.lock()
    }

    pub fn path(&self) -> &PathBuf {
        &self.path
    }

    pub fn read_all(&self) -> Result<Vec<WalRecord>, String> {
        read_all_records_from_path(&self.path)
    }
}

pub fn read_all_records_from_path(path: &PathBuf) -> Result<Vec<WalRecord>, String> {
    let mut f = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let mut buf = Vec::new();
    f.read_to_end(&mut buf).map_err(|e| e.to_string())?;
    let mut out = Vec::new();
    let mut off = 0usize;
    while off + 4 <= buf.len() {
        let frame_len = u32::from_le_bytes(buf[off..off + 4].try_into().unwrap()) as usize;
        off += 4;
        if off + frame_len > buf.len() {
            // torn/partial tail record - stop (crash tolerance)
            break;
        }
        let frame = &buf[off..off + frame_len];
        match WalRecord::decode(frame) {
            Ok(r) => out.push(r),
            Err(_) => break, // torn/corrupt tail
        }
        off += frame_len;
    }
    Ok(out)
}

#[derive(Debug, Clone, Default)]
pub struct CheckpointInfo {
    pub active_txns: Vec<(TxnId, Lsn)>, // txn_id, last_lsn
}

/// Minimal recovery helper: returns committed txns and winner/loser sets.
/// Actual page redo/undo is performed by the caller (storage layer) using records.
pub fn analyze(records: &[WalRecord]) -> (Vec<TxnId>, Vec<TxnId>) {
    let mut active = std::collections::BTreeSet::new();
    let mut committed = std::collections::BTreeSet::new();
    for r in records {
        match r.rtype {
            RecordType::Begin => {
                active.insert(r.txn_id);
            }
            RecordType::Commit => {
                active.remove(&r.txn_id);
                committed.insert(r.txn_id);
            }
            RecordType::Abort => {
                active.remove(&r.txn_id);
            }
            _ => {
                if r.txn_id != INVALID_TXN {
                    active.insert(r.txn_id);
                }
            }
        }
    }
    (
        committed.into_iter().collect(),
        active.into_iter().collect(),
    ) // losers = still active
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn append_and_read_back() {
        let dir = tempdir().unwrap();
        let fs = FaultFs::new(Default::default());
        let wal = WalManager::create(&fs, dir.path().join("wal.log")).unwrap();
        let lsn1 = wal
            .append(WalRecord {
                lsn: 0,
                prev_lsn: 0,
                txn_id: 1,
                rtype: RecordType::Begin,
                page_id: 0,
                payload: vec![],
                undo_next_lsn: 0,
            })
            .unwrap();
        let lsn2 = wal
            .append(WalRecord {
                lsn: 0,
                prev_lsn: lsn1,
                txn_id: 1,
                rtype: RecordType::Commit,
                page_id: 0,
                payload: vec![],
                undo_next_lsn: 0,
            })
            .unwrap();
        wal.flush().unwrap();
        let recs = wal.read_all().unwrap();
        assert_eq!(recs.len(), 2);
        assert_eq!(recs[0].lsn, 1);
        assert_eq!(recs[1].prev_lsn, lsn1);
        assert_eq!(recs[1].lsn, lsn2);
    }
}
