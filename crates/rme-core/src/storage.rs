//! Storage backend abstraction, standard file fallback, and fault-injectable memory store.

use crate::aligned::{AlignedBuffer, SECTOR_ALIGNMENT};
use std::fmt;
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StorageError {
    OutOfSpace,
    InvalidAlignment { offset: u64, len: usize, alignment: usize },
    Io { message: String },
}

impl fmt::Display for StorageError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::OutOfSpace => write!(f, "backing store out of reserved space"),
            Self::InvalidAlignment { offset, len, alignment } => write!(
                f,
                "unaligned I/O (offset={offset}, len={len}, required_alignment={alignment})"
            ),
            Self::Io { message } => write!(f, "storage I/O error: {message}"),
        }
    }
}

impl std::error::Error for StorageError {}

/// Abstraction over NVMe/file/simulated aligned page backing stores.
pub trait BackingStore: Send + Sync {
    fn sector_size(&self) -> usize;
    fn capacity_bytes(&self) -> u64;
    fn write_aligned(&self, offset: u64, buf: &AlignedBuffer) -> Result<(), StorageError>;
    fn read_aligned(&self, offset: u64, buf: &mut AlignedBuffer) -> Result<(), StorageError>;

    /// Submits a batch of aligned writes. Async backends (IOCP / IoRing) overlap these in flight.
    fn write_batch(&self, ops: &[(u64, &AlignedBuffer)]) -> Result<(), StorageError> {
        for &(offset, buf) in ops {
            self.write_aligned(offset, buf)?;
        }
        Ok(())
    }

    fn flush(&self) -> Result<(), StorageError>;
    fn total_bytes_written(&self) -> u64;
    fn total_bytes_read(&self) -> u64;
}

/// Fault-injectable in-memory backing store used for deterministic unit & corruption testing.
pub struct MemoryBackingStore {
    data: Mutex<Vec<u8>>,
    sector_size: usize,
    capacity: u64,
    bytes_written: AtomicU64,
    bytes_read: AtomicU64,
    pub fail_writes: AtomicBool,
    pub fail_reads: AtomicBool,
}

impl MemoryBackingStore {
    pub fn new(capacity_bytes: u64, sector_size: usize) -> Self {
        let sector = sector_size.max(SECTOR_ALIGNMENT);
        assert!(capacity_bytes.is_multiple_of(sector as u64));
        Self {
            data: Mutex::new(vec![0u8; capacity_bytes as usize]),
            sector_size: sector,
            capacity: capacity_bytes,
            bytes_written: AtomicU64::new(0),
            bytes_read: AtomicU64::new(0),
            fail_writes: AtomicBool::new(false),
            fail_reads: AtomicBool::new(false),
        }
    }

    /// Simulates silent bit rot or torn write at an exact byte offset in the backing store.
    pub fn corrupt_byte(&self, offset: usize) {
        let mut guard = self.data.lock().expect("memory store lock");
        if offset < guard.len() {
            guard[offset] ^= 0x5A;
        }
    }

    fn validate_range(&self, offset: u64, len: usize) -> Result<(), StorageError> {
        if !offset.is_multiple_of(self.sector_size as u64) || !len.is_multiple_of(self.sector_size) {
            return Err(StorageError::InvalidAlignment {
                offset,
                len,
                alignment: self.sector_size,
            });
        }
        if offset.saturating_add(len as u64) > self.capacity {
            return Err(StorageError::OutOfSpace);
        }
        Ok(())
    }
}

impl BackingStore for MemoryBackingStore {
    fn sector_size(&self) -> usize {
        self.sector_size
    }

    fn capacity_bytes(&self) -> u64 {
        self.capacity
    }

    fn write_aligned(&self, offset: u64, buf: &AlignedBuffer) -> Result<(), StorageError> {
        if self.fail_writes.load(Ordering::Relaxed) {
            return Err(StorageError::Io {
                message: "injected write failure".to_string(),
            });
        }
        self.validate_range(offset, buf.len())?;
        let mut guard = self.data.lock().expect("memory store lock");
        let start = offset as usize;
        guard[start..start + buf.len()].copy_from_slice(buf.as_slice());
        self.bytes_written.fetch_add(buf.len() as u64, Ordering::Relaxed);
        Ok(())
    }

    fn read_aligned(&self, offset: u64, buf: &mut AlignedBuffer) -> Result<(), StorageError> {
        if self.fail_reads.load(Ordering::Relaxed) {
            return Err(StorageError::Io {
                message: "injected read failure".to_string(),
            });
        }
        self.validate_range(offset, buf.len())?;
        let guard = self.data.lock().expect("memory store lock");
        let start = offset as usize;
        let len = buf.len();
        buf.as_mut_slice().copy_from_slice(&guard[start..start + len]);
        self.bytes_read.fetch_add(len as u64, Ordering::Relaxed);
        Ok(())
    }

    fn flush(&self) -> Result<(), StorageError> {
        Ok(())
    }

    fn total_bytes_written(&self) -> u64 {
        self.bytes_written.load(Ordering::Relaxed)
    }

    fn total_bytes_read(&self) -> u64 {
        self.bytes_read.load(Ordering::Relaxed)
    }
}

/// Portable buffered `std::fs::File` store (useful for baseline comparison or non-Windows tests).
pub struct StdFileBackingStore {
    file: Mutex<File>,
    capacity: u64,
    sector_size: usize,
    bytes_written: AtomicU64,
    bytes_read: AtomicU64,
}

impl StdFileBackingStore {
    pub fn open_or_create(path: &Path, capacity_bytes: u64) -> Result<Self, StorageError> {
        let sector_size = SECTOR_ALIGNMENT;
        if !capacity_bytes.is_multiple_of(sector_size as u64) {
            return Err(StorageError::InvalidAlignment {
                offset: 0,
                len: capacity_bytes as usize,
                alignment: sector_size,
            });
        }
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)
            .map_err(|e| StorageError::Io {
                message: e.to_string(),
            })?;
        let meta = file.metadata().map_err(|e| StorageError::Io {
            message: e.to_string(),
        })?;
        if meta.len() < capacity_bytes {
            file.set_len(capacity_bytes).map_err(|e| StorageError::Io {
                message: e.to_string(),
            })?;
        }
        Ok(Self {
            file: Mutex::new(file),
            capacity: capacity_bytes,
            sector_size,
            bytes_written: AtomicU64::new(0),
            bytes_read: AtomicU64::new(0),
        })
    }
}

impl BackingStore for StdFileBackingStore {
    fn sector_size(&self) -> usize {
        self.sector_size
    }

    fn capacity_bytes(&self) -> u64 {
        self.capacity
    }

    fn write_aligned(&self, offset: u64, buf: &AlignedBuffer) -> Result<(), StorageError> {
        if offset.saturating_add(buf.len() as u64) > self.capacity {
            return Err(StorageError::OutOfSpace);
        }
        let mut f = self.file.lock().expect("std file lock");
        f.seek(SeekFrom::Start(offset)).map_err(|e| StorageError::Io {
            message: e.to_string(),
        })?;
        f.write_all(buf.as_slice()).map_err(|e| StorageError::Io {
            message: e.to_string(),
        })?;
        self.bytes_written.fetch_add(buf.len() as u64, Ordering::Relaxed);
        Ok(())
    }

    fn read_aligned(&self, offset: u64, buf: &mut AlignedBuffer) -> Result<(), StorageError> {
        if offset.saturating_add(buf.len() as u64) > self.capacity {
            return Err(StorageError::OutOfSpace);
        }
        let mut f = self.file.lock().expect("std file lock");
        f.seek(SeekFrom::Start(offset)).map_err(|e| StorageError::Io {
            message: e.to_string(),
        })?;
        f.read_exact(buf.as_mut_slice()).map_err(|e| StorageError::Io {
            message: e.to_string(),
        })?;
        self.bytes_read.fetch_add(buf.len() as u64, Ordering::Relaxed);
        Ok(())
    }

    fn flush(&self) -> Result<(), StorageError> {
        let f = self.file.lock().expect("std file lock");
        f.sync_data().map_err(|e| StorageError::Io {
            message: e.to_string(),
        })
    }

    fn total_bytes_written(&self) -> u64 {
        self.bytes_written.load(Ordering::Relaxed)
    }

    fn total_bytes_read(&self) -> u64 {
        self.bytes_read.load(Ordering::Relaxed)
    }
}
