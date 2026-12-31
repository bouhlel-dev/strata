//! Storage engine primitives: pages, buffer pool, heap files.

pub mod buffer;
pub mod error;
pub mod heap;
pub mod page;

pub use buffer::{BufferPool, BufferPoolConfig, PageGuard};
pub use error::{StorageError, StorageResult};
pub use heap::{HeapFile, HeapTuple, Rid};
pub use page::{PAGE_SIZE, Page, PageId, PageType, SlotId};
