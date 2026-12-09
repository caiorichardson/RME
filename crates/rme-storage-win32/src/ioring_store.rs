//! Windows 11 `CreateIoRing` unbuffered asynchronous NVMe backing store.
//!
//! Dynamically binds `KernelBase.dll` `ioringapi.h` functions (`IORING_VERSION_3`/`4`)
//! so binaries start cleanly on all Windows builds and fall back to IOCP when unavailable.

use crate::async_store::MIN_FREE_HEADROOM_PERCENT;
use crate::probe::{probe_storage_for_path, to_wide_null};
use rme_core::aligned::{AlignedBuffer, SECTOR_ALIGNMENT};
use rme_core::storage::{BackingStore, StorageError};
use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use windows_sys::Win32::Foundation::{CloseHandle, GENERIC_READ, GENERIC_WRITE, HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Storage::FileSystem::{
    CREATE_ALWAYS, CreateFileW, FILE_END_OF_FILE_INFO, FILE_FLAG_NO_BUFFERING,
    FILE_FLAG_OVERLAPPED, FILE_SHARE_READ, FileEndOfFileInfo, FlushFileBuffers, GetFileSizeEx,
    OPEN_ALWAYS, SetEndOfFile, SetFileInformationByHandle, SetFilePointerEx, FILE_BEGIN,
};
use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
use windows_sys::Win32::System::Threading::INFINITE;

const IORING_VERSION_3: u32 = 300;
const IORING_VERSION_4: u32 = 400;
const IORING_OP_READ: i32 = 1;
const IORING_OP_WRITE: i32 = 5;
const IORING_REF_RAW: u32 = 0;
const IORING_CREATE_SKIP_BUILDER_PARAM_CHECKS: u32 = 1;

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct IoringCreateFlags {
    required: u32,
    advisory: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct IoringHandleRef {
    kind: u32,
    handle: HANDLE,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct IoringBufferRef {
    kind: u32,
    address: *mut c_void,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct IoringCqe {
    user_data: usize,
    result_code: i32,
    information: usize,
}

#[repr(C)]
#[derive(Default)]
struct IoringCapabilities {
    max_version: u32,
    max_sq_size: u32,
    max_cq_size: u32,
    feature_flags: u32,
}

type FnQueryIoRingCapabilities = unsafe extern "system" fn(*mut IoringCapabilities) -> i32;
type FnIsIoRingOpSupported = unsafe extern "system" fn(*mut c_void, i32) -> i32;
type FnCreateIoRing =
    unsafe extern "system" fn(u32, IoringCreateFlags, u32, u32, *mut *mut c_void) -> i32;
type FnSubmitIoRing = unsafe extern "system" fn(*mut c_void, u32, u32, *mut u32) -> i32;
type FnCloseIoRing = unsafe extern "system" fn(*mut c_void) -> i32;
type FnPopIoRingCompletion = unsafe extern "system" fn(*mut c_void, *mut IoringCqe) -> i32;
type FnBuildIoRingReadFile = unsafe extern "system" fn(
    *mut c_void,
    IoringHandleRef,
    IoringBufferRef,
    u32,
    u64,
    usize,
    u32,
) -> i32;
type FnBuildIoRingWriteFile = unsafe extern "system" fn(
    *mut c_void,
    IoringHandleRef,
    IoringBufferRef,
    u32,
    u64,
    u32,
    usize,
    u32,
) -> i32;
type FnBuildIoRingFlushFile =
    unsafe extern "system" fn(*mut c_void, IoringHandleRef, u32, usize, u32) -> i32;

struct IoRingApi {
    is_op_supported: FnIsIoRingOpSupported,
    create: FnCreateIoRing,
    submit: FnSubmitIoRing,
    close: FnCloseIoRing,
    pop_completion: FnPopIoRingCompletion,
    build_read: FnBuildIoRingReadFile,
    build_write: FnBuildIoRingWriteFile,
    build_flush: Option<FnBuildIoRingFlushFile>,
    max_version: u32,
    max_sq_size: u32,
    max_cq_size: u32,
}

impl IoRingApi {
    fn load() -> Result<Self, StorageError> {
        let kbase = to_wide_null("KernelBase.dll");
        // SAFETY: `KernelBase.dll` is always loaded in Win32 processes.
        let hmod = unsafe { GetModuleHandleW(kbase.as_ptr()) };
        if hmod.is_null() {
            return Err(StorageError::Io {
                message: "KernelBase.dll handle unavailable".to_string(),
            });
        }

        macro_rules! resolve {
            ($name:expr, $ty:ty) => {{
                // SAFETY: static null-terminated ASCII export name.
                let p = unsafe { GetProcAddress(hmod, $name.as_ptr().cast()) };
                match p {
                    Some(f) => unsafe {
                        std::mem::transmute::<unsafe extern "system" fn() -> isize, $ty>(f)
                    },
                    None => {
                        return Err(StorageError::Io {
                            message: format!("IoRing export {:?} not available on this OS", $name),
                        });
                    }
                }
            }};
        }

        let query_caps: FnQueryIoRingCapabilities =
            resolve!(c"QueryIoRingCapabilities", FnQueryIoRingCapabilities);
        let mut caps = IoringCapabilities::default();
        // SAFETY: `caps` matches `IORING_CAPABILITIES`.
        let hr = unsafe { query_caps(&mut caps) };
        if hr < 0 || caps.max_version < IORING_VERSION_3 {
            return Err(StorageError::Io {
                message: format!(
                    "IoRing v3+ (write support) unavailable (hr={hr:#x}, max_ver={})",
                    caps.max_version
                ),
            });
        }

        let is_op_supported = resolve!(c"IsIoRingOpSupported", FnIsIoRingOpSupported);
        let create = resolve!(c"CreateIoRing", FnCreateIoRing);
        let submit = resolve!(c"SubmitIoRing", FnSubmitIoRing);
        let close = resolve!(c"CloseIoRing", FnCloseIoRing);
        let pop_completion = resolve!(c"PopIoRingCompletion", FnPopIoRingCompletion);
        let build_read = resolve!(c"BuildIoRingReadFile", FnBuildIoRingReadFile);
        let build_write = resolve!(c"BuildIoRingWriteFile", FnBuildIoRingWriteFile);
        let build_flush = unsafe { GetProcAddress(hmod, c"BuildIoRingFlushFile".as_ptr().cast()) }
            .map(|f| unsafe {
                std::mem::transmute::<unsafe extern "system" fn() -> isize, FnBuildIoRingFlushFile>(f)
            });

        Ok(Self {
            is_op_supported,
            create,
            submit,
            close,
            pop_completion,
            build_read,
            build_write,
            build_flush,
            max_version: caps.max_version,
            max_sq_size: caps.max_sq_size,
            max_cq_size: caps.max_cq_size,
        })
    }
}

struct RingState {
    handle: *mut c_void,
    sq_size: u32,
}

// SAFETY: `RingState` is protected by a `Mutex` so `HIORING` queue mutations are serialized.
unsafe impl Send for RingState {}

/// Windows 11 `IoRing` unbuffered aligned NVMe backing store.
pub struct Win32IoRingBackingStore {
    path: PathBuf,
    file_handle: HANDLE,
    api: IoRingApi,
    ring: Mutex<RingState>,
    capacity_bytes: u64,
    sector_size: usize,
    bytes_written: AtomicU64,
    bytes_read: AtomicU64,
}

// SAFETY: `file_handle` is a Win32 kernel handle; `ring` is serialized by `Mutex`.
unsafe impl Send for Win32IoRingBackingStore {}
// SAFETY: `ring` access is exclusively serialized through `Mutex`.
unsafe impl Sync for Win32IoRingBackingStore {}

impl std::fmt::Debug for Win32IoRingBackingStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Win32IoRingBackingStore")
            .field("path", &self.path)
            .field("capacity_bytes", &self.capacity_bytes)
            .finish()
    }
}

impl Win32IoRingBackingStore {
    /// Opens or creates an RME backing file bound to a Windows 11 `HIORING` queue.
    pub fn open_or_create(path: &Path, capacity_bytes: u64, create_fresh: bool) -> Result<Self, StorageError> {
        let sector_size = SECTOR_ALIGNMENT;
        if capacity_bytes == 0 || !capacity_bytes.is_multiple_of(sector_size as u64) {
            return Err(StorageError::InvalidAlignment {
                offset: 0,
                len: capacity_bytes as usize,
                alignment: sector_size,
            });
        }

        let api = IoRingApi::load()?;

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

        let version = if api.max_version >= IORING_VERSION_4 {
            IORING_VERSION_4
        } else {
            IORING_VERSION_3
        };
        let sq_size = 128u32.min(api.max_sq_size).max(16);
        let cq_size = (sq_size * 2).min(api.max_cq_size).max(sq_size);
        let flags = IoringCreateFlags {
            required: 0,
            advisory: IORING_CREATE_SKIP_BUILDER_PARAM_CHECKS,
        };
        let mut ring_handle: *mut c_void = std::ptr::null_mut();
        // SAFETY: valid flags and out pointer matching `CreateIoRing`.
        let hr = unsafe { (api.create)(version, flags, sq_size, cq_size, &mut ring_handle) };
        if hr < 0 || ring_handle.is_null() {
            return Err(StorageError::Io {
                message: format!("CreateIoRing failed (HRESULT {hr:#x})"),
            });
        }

        // Verify read + write opcodes are supported on this ring instance.
        // SAFETY: `ring_handle` was just created successfully.
        let read_ok = unsafe { (api.is_op_supported)(ring_handle, IORING_OP_READ) } != 0;
        // SAFETY: `ring_handle` is valid.
        let write_ok = unsafe { (api.is_op_supported)(ring_handle, IORING_OP_WRITE) } != 0;
        if !read_ok || !write_ok {
            // SAFETY: close handle before returning error.
            unsafe { (api.close)(ring_handle) };
            return Err(StorageError::Io {
                message: "IoRing instance does not support both read and write ops".to_string(),
            });
        }

        let wide_path = to_wide_null(&path.to_string_lossy());
        let disposition = if create_fresh { CREATE_ALWAYS } else { OPEN_ALWAYS };
        // SAFETY: valid wide path and Win32 unbuffered flags.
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
            let err = std::io::Error::last_os_error();
            // SAFETY: close ring handle on file open failure.
            unsafe { (api.close)(ring_handle) };
            return Err(StorageError::Io {
                message: format!("CreateFileW failed: {err}"),
            });
        }

        let mut current_size = 0i64;
        let got_size = unsafe { GetFileSizeEx(file_handle, &mut current_size) };
        if got_size == 0 || (current_size as u64) < capacity_bytes {
            let info = FILE_END_OF_FILE_INFO {
                EndOfFile: capacity_bytes as i64,
            };
            let set_ok = unsafe {
                SetFileInformationByHandle(
                    file_handle,
                    FileEndOfFileInfo,
                    (&raw const info).cast(),
                    std::mem::size_of::<FILE_END_OF_FILE_INFO>() as u32,
                )
            };
            if set_ok == 0 {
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
                    unsafe {
                        CloseHandle(file_handle);
                        (api.close)(ring_handle);
                    }
                    return Err(StorageError::Io {
                        message: format!("failed to reserve {capacity_bytes} bytes: {err}"),
                    });
                }
            }
        }

        Ok(Self {
            path: path.to_path_buf(),
            file_handle,
            api,
            ring: Mutex::new(RingState {
                handle: ring_handle,
                sq_size,
            }),
            capacity_bytes,
            sector_size,
            bytes_written: AtomicU64::new(0),
            bytes_read: AtomicU64::new(0),
        })
    }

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

impl Drop for Win32IoRingBackingStore {
    fn drop(&mut self) {
        if let Ok(guard) = self.ring.lock()
            && !guard.handle.is_null()
        {
            // SAFETY: `CloseIoRing` releases resources created by `CreateIoRing`.
            unsafe { (self.api.close)(guard.handle) };
        }
        if self.file_handle != INVALID_HANDLE_VALUE && !self.file_handle.is_null() {
            // SAFETY: valid file handle owned by `self`.
            unsafe { CloseHandle(self.file_handle) };
        }
    }
}

impl BackingStore for Win32IoRingBackingStore {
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
        let ring = self.ring.lock().expect("ioring lock");
        let file_ref = IoringHandleRef {
            kind: IORING_REF_RAW,
            handle: self.file_handle,
        };
        let buf_ref = IoringBufferRef {
            kind: IORING_REF_RAW,
            address: buf.as_mut_slice().as_mut_ptr().cast(),
        };
        // SAFETY: `ring.handle` and `file_ref` are valid; `buf` remains alive across `SubmitIoRing`.
        let hr_build = unsafe {
            (self.api.build_read)(
                ring.handle,
                file_ref,
                buf_ref,
                buf.len() as u32,
                offset,
                1,
                0,
            )
        };
        if hr_build < 0 {
            return Err(StorageError::Io {
                message: format!("BuildIoRingReadFile failed (HRESULT {hr_build:#x})"),
            });
        }

        let mut submitted = 0u32;
        // SAFETY: waits for the single submitted operation to complete.
        let hr_sub = unsafe { (self.api.submit)(ring.handle, 1, INFINITE, &mut submitted) };
        if hr_sub < 0 {
            return Err(StorageError::Io {
                message: format!("SubmitIoRing(read) failed (HRESULT {hr_sub:#x})"),
            });
        }

        let mut cqe = IoringCqe::default();
        // SAFETY: `ring.handle` has at least one completed CQE.
        let hr_pop = unsafe { (self.api.pop_completion)(ring.handle, &mut cqe) };
        if hr_pop != 0 || cqe.result_code < 0 || cqe.information != buf.len() {
            return Err(StorageError::Io {
                message: format!(
                    "IoRing read completion error (pop={hr_pop:#x}, res={:#x}, bytes={}/{})",
                    cqe.result_code,
                    cqe.information,
                    buf.len()
                ),
            });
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

        let ring = self.ring.lock().expect("ioring lock");
        let max_chunk = ring.sq_size as usize;
        let file_ref = IoringHandleRef {
            kind: IORING_REF_RAW,
            handle: self.file_handle,
        };
        let mut total_written = 0u64;

        for chunk in ops.chunks(max_chunk) {
            for (idx, &(offset, buf)) in chunk.iter().enumerate() {
                let buf_ref = IoringBufferRef {
                    kind: IORING_REF_RAW,
                    address: buf.as_slice().as_ptr().cast_mut().cast(),
                };
                // SAFETY: all `buf` slices in `ops` remain alive and aligned until `SubmitIoRing` finishes.
                let hr = unsafe {
                    (self.api.build_write)(
                        ring.handle,
                        file_ref,
                        buf_ref,
                        buf.len() as u32,
                        offset,
                        0,
                        idx + 1,
                        0,
                    )
                };
                if hr < 0 {
                    return Err(StorageError::Io {
                        message: format!("BuildIoRingWriteFile failed (HRESULT {hr:#x})"),
                    });
                }
            }

            let mut submitted = 0u32;
            // SAFETY: waits for all `chunk.len()` SQEs to finish in one kernel transition.
            let hr_sub = unsafe {
                (self.api.submit)(ring.handle, chunk.len() as u32, INFINITE, &mut submitted)
            };
            if hr_sub < 0 {
                return Err(StorageError::Io {
                    message: format!("SubmitIoRing(write_batch) failed (HRESULT {hr_sub:#x})"),
                });
            }

            let mut first_err: Option<StorageError> = None;
            for _ in 0..chunk.len() {
                let mut cqe = IoringCqe::default();
                let hr_pop = unsafe { (self.api.pop_completion)(ring.handle, &mut cqe) };
                if (hr_pop != 0 || cqe.result_code < 0) && first_err.is_none() {
                    first_err = Some(StorageError::Io {
                        message: format!(
                            "IoRing write completion failed (pop={hr_pop:#x}, res={:#x})",
                            cqe.result_code
                        ),
                    });
                } else {
                    total_written += cqe.information as u64;
                }
            }
            if let Some(err) = first_err {
                return Err(err);
            }
        }

        self.bytes_written.fetch_add(total_written, Ordering::Relaxed);
        Ok(())
    }

    fn flush(&self) -> Result<(), StorageError> {
        if let Some(build_flush) = self.api.build_flush {
            let ring = self.ring.lock().expect("ioring lock");
            let file_ref = IoringHandleRef {
                kind: IORING_REF_RAW,
                handle: self.file_handle,
            };
            let hr_build = unsafe { build_flush(ring.handle, file_ref, 0, 1, 0) };
            if hr_build >= 0 {
                let mut submitted = 0u32;
                let hr_sub = unsafe { (self.api.submit)(ring.handle, 1, INFINITE, &mut submitted) };
                if hr_sub >= 0 {
                    let mut cqe = IoringCqe::default();
                    let hr_pop = unsafe { (self.api.pop_completion)(ring.handle, &mut cqe) };
                    if hr_pop == 0 && cqe.result_code >= 0 {
                        return Ok(());
                    }
                }
            }
        }
        // Fallback to standard FlushFileBuffers if BuildIoRingFlushFile is unavailable.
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
