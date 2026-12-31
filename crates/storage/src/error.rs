use crate::page::PageId;
use thiserror::Error;

pub type StorageResult<T> = Result<T, StorageError>;

#[derive(Debug, Error)]
pub enum StorageError {
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("page {0} not found")]
    PageNotFound(PageId),
    #[error("buffer pool has no evictable frame (all pages pinned)")]
    BufferPoolFull,
    #[error("page {page_id} is full (need {needed} bytes, have {available})")]
    PageFull {
        page_id: PageId,
        needed: usize,
        available: usize,
    },
    #[error("invalid slot {slot} on page {page_id}")]
    InvalidSlot { page_id: PageId, slot: u16 },
    #[error("tuple too large ({size} bytes) for page size")]
    TupleTooLarge { size: usize },
    #[error("corrupt page {page_id}: {reason}")]
    CorruptPage { page_id: PageId, reason: String },
    #[error("page checksum mismatch for page {page_id}")]
    ChecksumMismatch { page_id: PageId },
}
