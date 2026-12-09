//! Unbuffered sector-aligned asynchronous Win32 NVMe backing store (`FILE_FLAG_OVERLAPPED`
//! + `FILE_FLAG_NO_BUFFERING` + IOCP `CreateIoCompletionPort`) and OS file-mapping baseline.

use crate::probe::{probe_storage_for_path, to_wide_null};
use rme_core::aligned::{AlignedBuffer, SECTOR_ALIGNMENT};
use rme_core::storage::{BackingStore, StorageError};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_IO_PENDING, GENERIC_READ, GENERIC_WRITE, GetLastError, HANDLE,
    INVALID_HANDLE_VALUE, WAIT_OBJECT_0,
};
use windows_sys::Win32::Storage::FileSystem::{
    CREATE_ALWAYS, CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_BEGIN, FILE_END_OF_FILE_INFO,
    FILE_FLAG_NO_BUFFERING, FILE_FLAG_OVERLAPPED, FILE_SHARE_READ, FlushFileBuffers,
    FileEndOfFileInfo, GetFileSizeEx, OPEN_ALWAYS, ReadFile, SetEndOfFile,
    SetFileInformationByHandle, SetFilePointerEx, WriteFile,
};
use windows_sys::Win32::System::IO::{
    CreateIoCompletionPort, GetQueuedCompletionStatus, OVERLAPPED,
};
use windows_sys::Win32::System::Memory::{
    CreateFileMappingW, FILE_MAP_ALL_ACCESS, MapViewOfFile, MEMORY_MAPPED_VIEW_ADDRESS,
    PAGE_READWRITE, UnmapViewOfFile,
};
use windows_sys::Win32::System::Threading::{CreateEventW, INFINITE, WaitForSingleObject};

/// Minimum free volume headroom preserved after RME reservation (15%).
pub const MIN_FREE_HEADROOM_PERCENT: u64 = 15;

/// Asynchronous, unbuffered, sector-aligned Win32 file store backed by an I/O Completion Port.
#[derive(Debug)]
pub struct Win32AsyncBackingStore {
    path: PathBuf,
    file_handle: HANDLE,
    iocp_handle: HANDLE,
    capacity_bytes: u64,
    sector_size: usize,
    bytes_written: AtomicU64,
    bytes_read: AtomicU64,
}

// SAFETY: Win32 `HANDLE`s (`file_handle` and `iocp_handle`) are thread-safe kernel handles;
// all async operations allocate per-op `OVERLAPPED` structures on the stack.
unsafe impl Send for Win32AsyncBackingStore {}
// SAFETY: concurrent `ReadFile`/`WriteFile` with explicit `OVERLAPPED` offsets are thread-safe on Windows.
unsafe impl Sync for Win32AsyncBackingStore {}

impl Win32AsyncBackingStore {
    /// Creates or opens an RME backing file with strict free-space headroom checks.
    pub fn open_or_create(path: &Path, capacity_bytes: u64, create_fresh: bool) -> Result<Self, StorageError> {
        let sector_size = SECTOR_ALIGNMENT;
        if capacity_bytes == 0 || !capacity_bytes.is_multiple_of(sector_size as u64) {
            return Err(StorageError::InvalidAlignment {
                offset: 0,
                len: capacity_bytes as usize,
                alignment: sector_size,
            });
        }

        let probe = probe_storage_for_path(path).map_err(|message| StorageError::Io { message })?;
        let min_keep = (probe.total_bytes.saturating_mul(MIN_FREE_HEADROOM_PERCENT)) / 100;
        let existing_len = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
        let additional_needed = if create_fresh {
            capacity_bytes
        } else {
            capacity_bytes.saturating_sub(existing_len)
        };
        if probe.free_bytes_available < additional_needed.saturating_add(min_keep) {
            return Err(StorageError::Io {
                message: format!(
                    "reservation denied: volume '{}' free={} MiB, requested={} MiB + {}% headroom={} MiB",
                    probe.volume_root,
                    probe.free_bytes_available / (1024 * 1024),
                    additional_needed / (1024 * 1024),
                    MIN_FREE_HEADROOM_PERCENT,
                    min_keep / (1024 * 1024)
                ),
            });
        }

        let wide_path = to_wide_null(&path.to_string_lossy());
        let disposition = if create_fresh { CREATE_ALWAYS } else { OPEN_ALWAYS };
        // SAFETY: valid wide path, Win32 flags for unbuffered overlapped async I/O.
        let file_handle = unsafe {
            CreateFileW(
                wide_path.as_ptr(),
                GENERIC_READ | GENERIC_WRITE,
                FILE_SHARE_READ,
                std::ptr::null(),
                disposition,
                FILE_FLAG_OVERLAPPED | FILE_FLAG_NO_BUFFERING,
                std::ptr::null_mut(),
            )
        };
        if file_handle == INVALID_HANDLE_VALUE {
            return Err(StorageError::Io {
                message: format!("CreateFileW failed: {}", std::io::Error::last_os_error()),
            });
        }

        // Pre-allocate exact reserved size on NTFS.
        let mut current_size = 0i64;
        // SAFETY: `file_handle` is valid.
        let got_size = unsafe { GetFileSizeEx(file_handle, &mut current_size) };
        if got_size == 0 || (current_size as u64) < capacity_bytes {
            let info = FILE_END_OF_FILE_INFO {
                EndOfFile: capacity_bytes as i64,
            };
            // SAFETY: `info` matches `FileEndOfFileInfo` layout.
            let set_ok = unsafe {
                SetFileInformationByHandle(
                    file_handle,
                    FileEndOfFileInfo,
                    (&raw const info).cast(),
                    std::mem::size_of::<FILE_END_OF_FILE_INFO>() as u32,
                )
            };
            if set_ok == 0 {
                // Fallback to SetFilePointerEx + SetEndOfFile.
                let mut new_pos = 0i64;
                let seek_ok = unsafe {
                    SetFilePointerEx(file_handle, capacity_bytes as i64, &mut new_pos, FILE_BEGIN)
                };
                let eof_ok = if seek_ok != 0 {
                    unsafe { SetEndOfFile(file_handle) }
                } else {
                    0
                };
                if eof_ok == 0 {
                    let err = std::io::Error::last_os_error();
                    // SAFETY: closing failed handle.
                    unsafe { CloseHandle(file_handle) };
                    return Err(StorageError::Io {
                        message: format!("failed to reserve {capacity_bytes} bytes: {err}"),
                    });
                }
            }
        }

        // SAFETY: associate `file_handle` with a dedicated IOCP for batched overlapped completions.
        let iocp_handle = unsafe { CreateIoCompletionPort(file_handle, std::ptr::null_mut(), 1, 0) };
        if iocp_handle.is_null() {
            let err = std::io::Error::last_os_error();
            // SAFETY: closing handle on init failure.
            unsafe { CloseHandle(file_handle) };
            return Err(StorageError::Io {
                message: format!("CreateIoCompletionPort failed: {err}"),
            });
        }

        Ok(Self {
            path: path.to_path_buf(),
            file_handle,
            iocp_handle,
            capacity_bytes,
            sector_size,
            bytes_written: AtomicU64::new(0),
            bytes_read: AtomicU64::new(0),
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Closes the Win32 file & IOCP handles and deletes the backing file cleanly.
    pub fn close_and_delete(self) -> std::io::Result<()> {
        let path = self.path.clone();
        drop(self);
        if path.exists() {
            std::fs::remove_file(path)?;
        }
        Ok(())
    }

    fn validate_op(&self, offset: u64, len: usize) -> Result<(), StorageError> {
        if !offset.is_multiple_of(self.sector_size as u64) || !len.is_multiple_of(self.sector_size) {
            return Err(StorageError::InvalidAlignment {
                offset,
                len,
                alignment: self.sector_size,
            });
        }
        if offset.saturating_add(len as u64) > self.capacity_bytes {
            return Err(StorageError::OutOfSpace);
        }
        Ok(())
    }
}

impl Drop for Win32AsyncBackingStore {
    fn drop(&mut self) {
        // SAFETY: handles were created in `open_or_create` and are closed once on drop.
        unsafe {
            if !self.iocp_handle.is_null() {
                CloseHandle(self.iocp_handle);
            }
            if self.file_handle != INVALID_HANDLE_VALUE && !self.file_handle.is_null() {
                CloseHandle(self.file_handle);
            }
        }
    }
}

impl BackingStore for Win32AsyncBackingStore {
    fn sector_size(&self) -> usize {
        self.sector_size
    }

    fn capacity_bytes(&self) -> u64 {
        self.capacity_bytes
    }

    fn write_aligned(&self, offset: u64, buf: &AlignedBuffer) -> Result<(), StorageError> {
        self.write_batch(&[(offset, buf)])
    }

    fn read_aligned(&self, offset: u64, buf: &mut AlignedBuffer) -> Result<(), StorageError> {
        self.validate_op(offset, buf.len())?;

        // Use an explicit manual-reset event in OVERLAPPED (low bit 1 prevents posting to IOCP
        // so single synchronous reads never race with batch IOCP drains).
        // SAFETY: creates an unnamed manual-reset event.
        let event = unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) };
        if event.is_null() {
            return Err(StorageError::Io {
                message: format!("CreateEventW failed: {}", std::io::Error::last_os_error()),
            });
        }

        let mut overlapped: OVERLAPPED = unsafe { std::mem::zeroed() };
        overlapped.Anonymous.Anonymous.Offset = offset as u32;
        overlapped.Anonymous.Anonymous.OffsetHigh = (offset >> 32) as u32;
        overlapped.hEvent = ((event as usize) | 1) as HANDLE;

        let mut bytes_done = 0u32;
        // SAFETY: `buf` is 4096-aligned, `len` is sector-multiple, and `overlapped` stays pinned on stack until completion.
        let ok = unsafe {
            ReadFile(
                self.file_handle,
                buf.as_mut_slice().as_mut_ptr(),
                buf.len() as u32,
                &mut bytes_done,
                &mut overlapped,
            )
        };
        if ok == 0 {
            let err = unsafe { GetLastError() };
            if err != ERROR_IO_PENDING {
                unsafe { CloseHandle(event) };
                return Err(StorageError::Io {
                    message: format!("ReadFile failed (Win32 error {err})"),
                });
            }
            let wait = unsafe { WaitForSingleObject(event, INFINITE) };
            if wait != WAIT_OBJECT_0 {
                unsafe { CloseHandle(event) };
                return Err(StorageError::Io {
                    message: format!("WaitForSingleObject failed: {}", std::io::Error::last_os_error()),
                });
            }
            let mut transferred = 0u32;
            let ov_ok = unsafe {
                windows_sys::Win32::System::IO::GetOverlappedResult(
                    self.file_handle,
                    &overlapped,
                    &mut transferred,
                    0,
                )
            };
            unsafe { CloseHandle(event) };
            if ov_ok == 0 || transferred as usize != buf.len() {
                return Err(StorageError::Io {
                    message: format!(
                        "GetOverlappedResult read incomplete ({transferred}/{}): {}",
                        buf.len(),
                        std::io::Error::last_os_error()
                    ),
                });
            }
        } else {
            unsafe { CloseHandle(event) };
        }

        self.bytes_read.fetch_add(buf.len() as u64, Ordering::Relaxed);
        Ok(())
    }

    fn write_batch(&self, ops: &[(u64, &AlignedBuffer)]) -> Result<(), StorageError> {
        if ops.is_empty() {
            return Ok(());
        }
        for &(offset, buf) in ops {
            self.validate_op(offset, buf.len())?;
        }

        // Keep every OVERLAPPED alive in a fixed Vec until all IOCP completions are drained.
        let mut overlappeds: Vec<OVERLAPPED> = vec![unsafe { std::mem::zeroed() }; ops.len()];
        let mut expected_completions = 0usize;
        let mut total_bytes = 0u64;

        for (i, &(offset, buf)) in ops.iter().enumerate() {
            overlappeds[i].Anonymous.Anonymous.Offset = offset as u32;
            overlappeds[i].Anonymous.Anonymous.OffsetHigh = (offset >> 32) as u32;
            let mut written = 0u32;
            // SAFETY: `overlappeds[i]` and `buf` remain pinned in memory until all completions drain below.
            let ok = unsafe {
                WriteFile(
                    self.file_handle,
                    buf.as_slice().as_ptr(),
                    buf.len() as u32,
                    &mut written,
                    &mut overlappeds[i],
                )
            };
            if ok == 0 {
                let err = unsafe { GetLastError() };
                if err != ERROR_IO_PENDING {
                    // Drain any previously submitted overlapped ops before returning error.
                    let _ = drain_iocp(self.iocp_handle, expected_completions);
                    return Err(StorageError::Io {
                        message: format!("WriteFile failed (Win32 error {err})"),
                    });
                }
            }
            // Note: on IOCP-bound handles without `FILE_SKIP_COMPLETION_PORT_ON_SUCCESS`,
            // both synchronous and ERROR_IO_PENDING completions post a packet to `iocp_handle`.
            expected_completions += 1;
            total_bytes += buf.len() as u64;
        }

        drain_iocp(self.iocp_handle, expected_completions)?;
        self.bytes_written.fetch_add(total_bytes, Ordering::Relaxed);
        Ok(())
    }

    fn flush(&self) -> Result<(), StorageError> {
        // SAFETY: `file_handle` is open for write.
        let ok = unsafe { FlushFileBuffers(self.file_handle) };
        if ok == 0 {
            return Err(StorageError::Io {
                message: format!("FlushFileBuffers failed: {}", std::io::Error::last_os_error()),
            });
        }
        Ok(())
    }

    fn total_bytes_written(&self) -> u64 {
        self.bytes_written.load(Ordering::Relaxed)
    }

    fn total_bytes_read(&self) -> u64 {
        self.bytes_read.load(Ordering::Relaxed)
    }
}

fn drain_iocp(iocp: HANDLE, count: usize) -> Result<(), StorageError> {
    let mut first_err: Option<StorageError> = None;
    for _ in 0..count {
        let mut bytes_transferred = 0u32;
        let mut key = 0usize;
        let mut ov_ptr: *mut OVERLAPPED = std::ptr::null_mut();
        // SAFETY: `iocp` is valid and pointers are valid stack locals.
        let ok = unsafe {
            GetQueuedCompletionStatus(iocp, &mut bytes_transferred, &mut key, &mut ov_ptr, INFINITE)
        };
        if ok == 0 && first_err.is_none() {
            first_err = Some(StorageError::Io {
                message: format!(
                    "IOCP completion error: {}",
                    std::io::Error::last_os_error()
                ),
            });
        }
    }
    match first_err {
        Some(err) => Err(err),
        None => Ok(()),
    }
}

/// Standard Windows `CreateFileMappingW` + `MapViewOfFile` baseline for reproducible comparison.
pub struct WindowsFileMappingBaseline {
    file_handle: HANDLE,
    mapping_handle: HANDLE,
    view: MEMORY_MAPPED_VIEW_ADDRESS,
    size_bytes: usize,
    path: PathBuf,
}

impl WindowsFileMappingBaseline {
    pub fn create(path: &Path, size_bytes: usize) -> Result<Self, String> {
        let wide = to_wide_null(&path.to_string_lossy());
        // SAFETY: opens temporary benchmark mapping file.
        let file_handle = unsafe {
            CreateFileW(
                wide.as_ptr(),
                GENERIC_READ | GENERIC_WRITE,
                0,
                std::ptr::null(),
                CREATE_ALWAYS,
                FILE_ATTRIBUTE_NORMAL,
                std::ptr::null_mut(),
            )
        };
        if file_handle == INVALID_HANDLE_VALUE {
            return Err(format!("CreateFileW failed: {}", std::io::Error::last_os_error()));
        }

        // SAFETY: creates read-write file mapping object backed by `file_handle`.
        let mapping_handle = unsafe {
            CreateFileMappingW(
                file_handle,
                std::ptr::null(),
                PAGE_READWRITE,
                (size_bytes as u64 >> 32) as u32,
                size_bytes as u32,
                std::ptr::null(),
            )
        };
        if mapping_handle.is_null() {
            let err = std::io::Error::last_os_error();
            unsafe { CloseHandle(file_handle) };
            return Err(format!("CreateFileMappingW failed: {err}"));
        }

        // SAFETY: maps entire region into process address space.
        let view = unsafe { MapViewOfFile(mapping_handle, FILE_MAP_ALL_ACCESS, 0, 0, size_bytes) };
        if view.Value.is_null() {
            let err = std::io::Error::last_os_error();
            unsafe {
                CloseHandle(mapping_handle);
                CloseHandle(file_handle);
            }
            return Err(format!("MapViewOfFile failed: {err}"));
        }

        Ok(Self {
            file_handle,
            mapping_handle,
            view,
            size_bytes,
            path: path.to_path_buf(),
        })
    }

    pub fn as_mut_slice(&mut self) -> &mut [u8] {
        // SAFETY: `view.Value` points to `size_bytes` mapped RW bytes for `&mut self` lifetime.
        unsafe { std::slice::from_raw_parts_mut(self.view.Value.cast(), self.size_bytes) }
    }

    pub fn as_slice(&self) -> &[u8] {
        // SAFETY: `view.Value` points to `size_bytes` mapped readable bytes.
        unsafe { std::slice::from_raw_parts(self.view.Value.cast(), self.size_bytes) }
    }
}

impl Drop for WindowsFileMappingBaseline {
    fn drop(&mut self) {
        // SAFETY: unmaps and closes handles in reverse acquisition order, then deletes temp file.
        unsafe {
            if !self.view.Value.is_null() {
                UnmapViewOfFile(self.view);
            }
            if !self.mapping_handle.is_null() {
                CloseHandle(self.mapping_handle);
            }
            if self.file_handle != INVALID_HANDLE_VALUE && !self.file_handle.is_null() {
                CloseHandle(self.file_handle);
            }
        }
        let _ = std::fs::remove_file(&self.path);
    }
}
