//! `rme-ffi` — C/C++ ABI wrapper for `RmeEngine<Win32BestStore>`.

#![allow(clippy::not_unsafe_ptr_arg_deref)]

use rme_core::compress::CompressionMode;
use rme_core::eviction::EvictionPolicyKind;
use rme_core::{RmeConfig, RmeEngine, RmeError};
use rme_storage_win32::Win32BestStore;
use std::cell::RefCell;
use std::ffi::{CStr, c_char};
use std::path::PathBuf;
use std::sync::Arc;

pub const RME_OK: i32 = 0;
pub const RME_ERR_INVALID_ARG: i32 = -1;
pub const RME_ERR_NOT_FOUND: i32 = -2;
pub const RME_ERR_NO_EVICTABLE: i32 = -3;
pub const RME_ERR_BACKING_FULL: i32 = -4;
pub const RME_ERR_CORRUPTED: i32 = -5;
pub const RME_ERR_IO: i32 = -6;
pub const RME_ERR_INTERNAL: i32 = -7;

thread_local! {
    static LAST_ERROR: RefCell<String> = const { RefCell::new(String::new()) };
}

fn set_last_error(msg: impl Into<String>) {
    let s = msg.into();
    LAST_ERROR.with(|cell| {
        *cell.borrow_mut() = s;
    });
}

fn map_error(err: RmeError) -> i32 {
    let code = match &err {
        RmeError::InvalidConfig(_) | RmeError::InvalidPageSize { .. } => RME_ERR_INVALID_ARG,
        RmeError::PageNotFound(_) => RME_ERR_NOT_FOUND,
        RmeError::NoEvictableRamFrame => RME_ERR_NO_EVICTABLE,
        RmeError::BackingFull => RME_ERR_BACKING_FULL,
        RmeError::CorruptedPage { .. } | RmeError::CorruptedStore(_) => RME_ERR_CORRUPTED,
        RmeError::Storage(_) => RME_ERR_IO,
    };
    set_last_error(err.to_string());
    code
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct RmeFfiConfig {
    pub page_size: u32,
    pub max_ram_pages: u32,
    pub evict_batch_size: u32,
    pub eviction_policy: u32,
    pub compression: u32,
    pub prefetch_window: u32,
    pub reserved_nvme_bytes: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct RmeFfiTelemetry {
    pub ram_resident_pages: u64,
    pub nvme_resident_pages: u64,
    pub total_allocated_pages: u64,
    pub pinned_pages: u64,
    pub cache_hits: u64,
    pub cache_misses: u64,
    pub evictions: u64,
    pub prefetches_issued: u64,
    pub nvme_reads: u64,
    pub nvme_writes: u64,
    pub nvme_bytes_read: u64,
    pub nvme_bytes_written: u64,
    pub read_errors: u64,
    pub write_errors: u64,
    pub integrity_errors: u64,
    pub p50_nvme_read_us: u64,
    pub p95_nvme_read_us: u64,
    pub p99_nvme_read_us: u64,
}

/// Opaque handle passed across the C ABI boundary.
pub struct RmeHandle {
    engine: RmeEngine<Win32BestStore>,
    store: Arc<Win32BestStore>,
    path: PathBuf,
}

fn parse_config(cfg: &RmeFfiConfig) -> Result<(RmeConfig, u64), i32> {
    let policy = match cfg.eviction_policy {
        0 => EvictionPolicyKind::Clock,
        1 => EvictionPolicyKind::Lru,
        _ => {
            set_last_error("invalid eviction_policy (expected 0=CLOCK, 1=LRU)");
            return Err(RME_ERR_INVALID_ARG);
        }
    };
    let compression = match cfg.compression {
        0 => CompressionMode::None,
        1 => CompressionMode::FastLz,
        _ => {
            set_last_error("invalid compression (expected 0=None, 1=FastLz)");
            return Err(RME_ERR_INVALID_ARG);
        }
    };
    Ok((
        RmeConfig {
            page_size: cfg.page_size as usize,
            max_ram_pages: cfg.max_ram_pages as usize,
            evict_batch_size: cfg.evict_batch_size.max(1) as usize,
            eviction_policy: policy,
            compression,
            prefetch_window: cfg.prefetch_window as usize,
        },
        cfg.reserved_nvme_bytes,
    ))
}

fn open_internal(
    path_utf8: *const c_char,
    config: *const RmeFfiConfig,
    out_handle: *mut *mut RmeHandle,
    create_fresh: bool,
) -> i32 {
    if path_utf8.is_null() || config.is_null() || out_handle.is_null() {
        set_last_error("null pointer argument passed to rme_create_win32/recover");
        return RME_ERR_INVALID_ARG;
    }
    // SAFETY: caller guarantees valid null-terminated UTF-8 C string and valid pointers.
    let path_str = match unsafe { CStr::from_ptr(path_utf8) }.to_str() {
        Ok(s) if !s.is_empty() => s,
        _ => {
            set_last_error("invalid or empty UTF-8 path");
            return RME_ERR_INVALID_ARG;
        }
    };
    // SAFETY: `config` was checked non-null.
    let raw_cfg = unsafe { *config };
    let (cfg, reserved_bytes) = match parse_config(&raw_cfg) {
        Ok(v) => v,
        Err(code) => return code,
    };

    let path = PathBuf::from(path_str);
    let store = match Win32BestStore::open_or_create(&path, reserved_bytes, create_fresh) {
        Ok(s) => Arc::new(s),
        Err(err) => {
            set_last_error(err.to_string());
            return RME_ERR_IO;
        }
    };

    let engine = if create_fresh {
        match RmeEngine::create_new(store.clone(), cfg) {
            Ok(e) => e,
            Err(err) => return map_error(err),
        }
    } else {
        match RmeEngine::recover(store.clone(), cfg) {
            Ok((e, _report)) => e,
            Err(err) => return map_error(err),
        }
    };

    let boxed = Box::new(RmeHandle {
        engine,
        store,
        path,
    });
    // SAFETY: `out_handle` was verified non-null.
    unsafe { *out_handle = Box::into_raw(boxed) };
    RME_OK
}

#[unsafe(no_mangle)]
pub extern "C" fn rme_create_win32(
    path_utf8: *const c_char,
    config: *const RmeFfiConfig,
    out_handle: *mut *mut RmeHandle,
) -> i32 {
    open_internal(path_utf8, config, out_handle, true)
}

#[unsafe(no_mangle)]
pub extern "C" fn rme_recover_win32(
    path_utf8: *const c_char,
    config: *const RmeFfiConfig,
    out_handle: *mut *mut RmeHandle,
) -> i32 {
    open_internal(path_utf8, config, out_handle, false)
}

#[unsafe(no_mangle)]
pub extern "C" fn rme_destroy(handle: *mut RmeHandle, delete_backing_file: u8) {
    if handle.is_null() {
        return;
    }
    // SAFETY: `handle` was allocated via `Box::into_raw` and is freed once here.
    let boxed = unsafe { Box::from_raw(handle) };
    let path = boxed.path;
    let store = boxed.store;
    drop(boxed.engine);
    if delete_backing_file != 0 {
        if let Ok(owned) = Arc::try_unwrap(store) {
            let _ = owned.close_and_delete();
        } else if path.exists() {
            let _ = std::fs::remove_file(path);
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn rme_write_page(
    handle: *mut RmeHandle,
    page_id: u64,
    data: *const u8,
    len: usize,
) -> i32 {
    if handle.is_null() || data.is_null() {
        set_last_error("null handle or data pointer in rme_write_page");
        return RME_ERR_INVALID_ARG;
    }
    // SAFETY: caller provides a valid `RmeHandle` and `len`-byte readable buffer.
    let h = unsafe { &*handle };
    let slice = unsafe { std::slice::from_raw_parts(data, len) };
    match h.engine.write_page(page_id, slice) {
        Ok(()) => RME_OK,
        Err(err) => map_error(err),
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn rme_read_page(
    handle: *mut RmeHandle,
    page_id: u64,
    out_data: *mut u8,
    len: usize,
) -> i32 {
    if handle.is_null() || out_data.is_null() {
        set_last_error("null handle or out_data pointer in rme_read_page");
        return RME_ERR_INVALID_ARG;
    }
    // SAFETY: `handle` is valid; `out_data` points to `len` writable bytes.
    let h = unsafe { &*handle };
    match h.engine.read_page(page_id) {
        Ok(bytes) => {
            if bytes.len() != len {
                set_last_error(format!(
                    "buffer length mismatch: expected {}, got {len}",
                    bytes.len()
                ));
                return RME_ERR_INVALID_ARG;
            }
            // SAFETY: lengths match and `out_data` is writable.
            unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), out_data, len) };
            RME_OK
        }
        Err(err) => map_error(err),
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn rme_pin_page(handle: *mut RmeHandle, page_id: u64) -> i32 {
    if handle.is_null() {
        return RME_ERR_INVALID_ARG;
    }
    // SAFETY: non-null handle.
    let h = unsafe { &*handle };
    match h.engine.pin_page(page_id) {
        Ok(()) => RME_OK,
        Err(err) => map_error(err),
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn rme_unpin_page(handle: *mut RmeHandle, page_id: u64) -> i32 {
    if handle.is_null() {
        return RME_ERR_INVALID_ARG;
    }
    let h = unsafe { &*handle };
    match h.engine.unpin_page(page_id) {
        Ok(()) => RME_OK,
        Err(err) => map_error(err),
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn rme_free_page(handle: *mut RmeHandle, page_id: u64) -> i32 {
    if handle.is_null() {
        return RME_ERR_INVALID_ARG;
    }
    let h = unsafe { &*handle };
    match h.engine.free_page(page_id) {
        Ok(()) => RME_OK,
        Err(err) => map_error(err),
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn rme_flush(handle: *mut RmeHandle) -> i32 {
    if handle.is_null() {
        return RME_ERR_INVALID_ARG;
    }
    let h = unsafe { &*handle };
    match h.engine.flush() {
        Ok(()) => RME_OK,
        Err(err) => map_error(err),
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn rme_telemetry(
    handle: *mut RmeHandle,
    out_telemetry: *mut RmeFfiTelemetry,
) -> i32 {
    if handle.is_null() || out_telemetry.is_null() {
        return RME_ERR_INVALID_ARG;
    }
    let h = unsafe { &*handle };
    let t = h.engine.telemetry();
    // SAFETY: `out_telemetry` is checked non-null.
    unsafe {
        *out_telemetry = RmeFfiTelemetry {
            ram_resident_pages: t.ram_resident_pages,
            nvme_resident_pages: t.nvme_resident_pages,
            total_allocated_pages: t.total_allocated_pages,
            pinned_pages: t.pinned_pages,
            cache_hits: t.cache_hits,
            cache_misses: t.cache_misses,
            evictions: t.evictions,
            prefetches_issued: t.prefetches_issued,
            nvme_reads: t.nvme_reads,
            nvme_writes: t.nvme_writes,
            nvme_bytes_read: t.nvme_bytes_read,
            nvme_bytes_written: t.nvme_bytes_written,
            read_errors: t.read_errors,
            write_errors: t.write_errors,
            integrity_errors: t.integrity_errors,
            p50_nvme_read_us: t.p50_nvme_read_us,
            p95_nvme_read_us: t.p95_nvme_read_us,
            p99_nvme_read_us: t.p99_nvme_read_us,
        };
    }
    RME_OK
}

#[unsafe(no_mangle)]
pub extern "C" fn rme_last_error(out_buf: *mut c_char, cap: usize) -> usize {
    LAST_ERROR.with(|cell| {
        let msg = cell.borrow();
        let bytes = msg.as_bytes();
        if !out_buf.is_null() && cap > 0 {
            let copy_len = bytes.len().min(cap - 1);
            // SAFETY: `out_buf` is valid for `cap` bytes.
            unsafe {
                std::ptr::copy_nonoverlapping(bytes.as_ptr(), out_buf.cast::<u8>(), copy_len);
                *out_buf.add(copy_len) = 0;
            }
        }
        bytes.len()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::CString;

    #[test]
    fn ffi_c_abi_roundtrip_and_cleanup() {
        let path = std::env::temp_dir().join(format!("rme_ffi_test_{}.rme", std::process::id()));
        let c_path = CString::new(path.to_string_lossy().as_bytes()).unwrap();
        let cfg = RmeFfiConfig {
            page_size: 4096,
            max_ram_pages: 4,
            evict_batch_size: 2,
            eviction_policy: 0,
            compression: 1,
            prefetch_window: 1,
            reserved_nvme_bytes: 512 * 1024,
        };
        let mut handle: *mut RmeHandle = std::ptr::null_mut();
        assert_eq!(rme_create_win32(c_path.as_ptr(), &cfg, &mut handle), RME_OK);
        assert!(!handle.is_null());

        let mut buf = [0u8; 4096];
        for p in 0..10u64 {
            buf.fill((p as u8).wrapping_mul(19));
            assert_eq!(rme_write_page(handle, p, buf.as_ptr(), buf.len()), RME_OK);
        }
        assert_eq!(rme_flush(handle), RME_OK);

        let mut read_buf = [0u8; 4096];
        for p in 0..10u64 {
            assert_eq!(rme_read_page(handle, p, read_buf.as_mut_ptr(), read_buf.len()), RME_OK);
            assert!(read_buf.iter().all(|&b| b == (p as u8).wrapping_mul(19)));
        }

        let mut tel = RmeFfiTelemetry::default();
        assert_eq!(rme_telemetry(handle, &mut tel), RME_OK);
        assert_eq!(tel.total_allocated_pages, 10);
        assert_eq!(tel.integrity_errors, 0);

        rme_destroy(handle, 1);
        assert!(!path.exists());
    }
}
