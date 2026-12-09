//! Single-process Virtual Address Arena (`VirtualAlloc` + `MEM_DECOMMIT` + Vectored Exception Handler)
//! backed by an `RmeEngine<S>`.
//!
//! Allows controlled experimentation with transparent pointer-level page faults inside one
//! process and direct latency comparison against the explicit `RmeEngine` handle API.

use rme_core::RmeEngine;
use rme_core::storage::BackingStore;
use std::collections::{HashMap, VecDeque};
use std::ffi::c_void;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use windows_sys::Win32::Foundation::EXCEPTION_ACCESS_VIOLATION;
use windows_sys::Win32::System::Diagnostics::Debug::{
    AddVectoredExceptionHandler, EXCEPTION_POINTERS, RemoveVectoredExceptionHandler,
};
use windows_sys::Win32::System::Memory::{
    MEM_COMMIT, MEM_DECOMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_NOACCESS, PAGE_READONLY,
    PAGE_READWRITE, VirtualAlloc, VirtualFree, VirtualProtect,
};

const EXCEPTION_CONTINUE_EXECUTION: i32 = -1;
const EXCEPTION_CONTINUE_SEARCH: i32 = 0;

trait FaultableArena: Send + Sync {
    fn base_addr(&self) -> usize;
    fn size_bytes(&self) -> usize;
    fn handle_fault(&self, fault_addr: usize, is_write: bool) -> bool;
}

static ARENA_REGISTRY: OnceLock<Mutex<Vec<Arc<dyn FaultableArena>>>> = OnceLock::new();
static VEH_HANDLE: OnceLock<usize> = OnceLock::new();

fn ensure_veh_registered() {
    VEH_HANDLE.get_or_init(|| {
        // SAFETY: installs a process-wide vectored exception handler that only handles faults
        // inside registered `RmeVirtualArena` ranges and passes everything else to `CONTINUE_SEARCH`.
        let h = unsafe { AddVectoredExceptionHandler(1, Some(arena_veh_handler)) };
        h as usize
    });
}

unsafe extern "system" fn arena_veh_handler(info: *mut EXCEPTION_POINTERS) -> i32 {
    if info.is_null() {
        return EXCEPTION_CONTINUE_SEARCH;
    }
    // SAFETY: `info` and `ExceptionRecord` are provided by Windows exception dispatch.
    let record = unsafe { &*(*info).ExceptionRecord };
    if record.ExceptionCode != EXCEPTION_ACCESS_VIOLATION || record.NumberParameters < 2 {
        return EXCEPTION_CONTINUE_SEARCH;
    }
    let is_write = record.ExceptionInformation[0] == 1;
    let fault_addr = record.ExceptionInformation[1];

    let Some(reg) = ARENA_REGISTRY.get() else {
        return EXCEPTION_CONTINUE_SEARCH;
    };
    let target: Option<Arc<dyn FaultableArena>> = {
        let guard = reg.lock().expect("arena registry lock");
        guard
            .iter()
            .find(|a| {
                let base = a.base_addr();
                fault_addr >= base && fault_addr < base + a.size_bytes()
            })
            .cloned()
    };

    if let Some(arena) = target
        && arena.handle_fault(fault_addr, is_write)
    {
        return EXCEPTION_CONTINUE_EXECUTION;
    }
    EXCEPTION_CONTINUE_SEARCH
}

struct ArenaInner<S: BackingStore> {
    engine: Arc<RmeEngine<S>>,
    page_size: usize,
    total_pages: usize,
    max_committed_pages: usize,
    /// Ordered queue of currently committed virtual page indices + dirty flag.
    committed_order: VecDeque<usize>,
    committed_dirty: HashMap<usize, bool>,
    initialized_in_engine: Vec<bool>,
}

struct ArenaState<S: BackingStore> {
    base: usize,
    size_bytes: usize,
    inner: Mutex<ArenaInner<S>>,
    faults_handled: AtomicU64,
    write_upgrades: AtomicU64,
}

// SAFETY: `base` is an exclusive `VirtualAlloc(MEM_RESERVE)` range managed by `inner` Mutex.
unsafe impl<S: BackingStore> Send for ArenaState<S> {}
unsafe impl<S: BackingStore> Sync for ArenaState<S> {}

impl<S: BackingStore + 'static> FaultableArena for ArenaState<S> {
    fn base_addr(&self) -> usize {
        self.base
    }

    fn size_bytes(&self) -> usize {
        self.size_bytes
    }

    fn handle_fault(&self, fault_addr: usize, is_write: bool) -> bool {
        let mut guard = self.inner.lock().expect("arena inner lock");
        let page_size = guard.page_size;
        let page_idx = (fault_addr - self.base) / page_size;
        if page_idx >= guard.total_pages {
            return false;
        }
        let page_addr = (self.base + page_idx * page_size) as *mut c_void;

        // Case 1: Page is already committed read-only and hit a write fault -> upgrade to RW.
        if let Some(dirty) = guard.committed_dirty.get_mut(&page_idx) {
            if is_write && !*dirty {
                let mut old_prot = 0u32;
                // SAFETY: `page_addr` is committed inside our `VirtualAlloc` reservation.
                let ok = unsafe { VirtualProtect(page_addr, page_size, PAGE_READWRITE, &mut old_prot) };
                if ok != 0 {
                    *dirty = true;
                    self.write_upgrades.fetch_add(1, Ordering::Relaxed);
                    return true;
                }
            }
            return false;
        }

        // Case 2: Page is decommitted -> evict an old committed window if at virtual window cap.
        if guard.committed_order.len() >= guard.max_committed_pages
            && let Some(victim_idx) = guard.committed_order.pop_front()
        {
            let was_dirty = guard.committed_dirty.remove(&victim_idx).unwrap_or(false);
            let victim_addr = (self.base + victim_idx * guard.page_size) as *mut c_void;
            if was_dirty || !guard.initialized_in_engine[victim_idx] {
                // SAFETY: `victim_addr` is currently committed and readable inside `self.base`.
                let slice = unsafe { std::slice::from_raw_parts(victim_addr.cast::<u8>(), guard.page_size) };
                if guard.engine.write_page(victim_idx as u64, slice).is_err() {
                    return false;
                }
                guard.initialized_in_engine[victim_idx] = true;
            }
            // SAFETY: decommits only the victim's `page_size` range inside the reserved arena.
            unsafe { VirtualFree(victim_addr, guard.page_size, MEM_DECOMMIT) };
        }

        // Commit as READWRITE temporarily to populate from engine, then downgrade to READONLY if fault was a read.
        // SAFETY: `page_addr` is within reserved `VirtualAlloc` region and page-aligned.
        let committed = unsafe { VirtualAlloc(page_addr, guard.page_size, MEM_COMMIT, PAGE_READWRITE) };
        if committed.is_null() {
            return false;
        }

        if guard.initialized_in_engine[page_idx] {
            let Ok(data) = guard.engine.read_page(page_idx as u64) else {
                return false;
            };
            // SAFETY: `committed` points to `page_size` writable bytes.
            unsafe {
                std::ptr::copy_nonoverlapping(data.as_ptr(), committed.cast::<u8>(), guard.page_size);
            }
        } else {
            // VirtualAlloc(MEM_COMMIT) already zero-initializes freshly committed pages.
            guard.initialized_in_engine[page_idx] = true;
        }

        if !is_write {
            let mut old_prot = 0u32;
            unsafe { VirtualProtect(page_addr, guard.page_size, PAGE_READONLY, &mut old_prot) };
        }

        guard.committed_order.push_back(page_idx);
        guard.committed_dirty.insert(page_idx, is_write);
        self.faults_handled.fetch_add(1, Ordering::Relaxed);
        true
    }
}

/// Contiguous virtual memory arena backed by `RmeEngine` via Windows VEH demand paging.
pub struct RmeVirtualArena<S: BackingStore + 'static> {
    state: Arc<ArenaState<S>>,
}

impl<S: BackingStore + 'static> RmeVirtualArena<S> {
    /// Reserves `total_pages * page_size` bytes of contiguous Windows virtual address space,
    /// keeping at most `max_committed_pages` materialized in RAM virtual mappings at once.
    pub fn new(
        engine: Arc<RmeEngine<S>>,
        total_pages: usize,
        max_committed_pages: usize,
    ) -> Result<Self, String> {
        let cfg = engine.config();
        let page_size = cfg.page_size;
        let size_bytes = total_pages
            .checked_mul(page_size)
            .ok_or_else(|| "arena size overflow".to_string())?;
        if total_pages == 0 || max_committed_pages == 0 {
            return Err("total_pages and max_committed_pages must be >= 1".to_string());
        }

        ensure_veh_registered();

        // SAFETY: reserves virtual address range only (no physical commit yet).
        let base_ptr = unsafe { VirtualAlloc(std::ptr::null(), size_bytes, MEM_RESERVE, PAGE_NOACCESS) };
        if base_ptr.is_null() {
            return Err(format!("VirtualAlloc(MEM_RESERVE) failed: {}", std::io::Error::last_os_error()));
        }

        let state = Arc::new(ArenaState {
            base: base_ptr as usize,
            size_bytes,
            inner: Mutex::new(ArenaInner {
                engine,
                page_size,
                total_pages,
                max_committed_pages,
                committed_order: VecDeque::with_capacity(max_committed_pages),
                committed_dirty: HashMap::with_capacity(max_committed_pages),
                initialized_in_engine: vec![false; total_pages],
            }),
            faults_handled: AtomicU64::new(0),
            write_upgrades: AtomicU64::new(0),
        });

        let reg = ARENA_REGISTRY.get_or_init(|| Mutex::new(Vec::new()));
        reg.lock().expect("arena registry lock").push(state.clone());

        Ok(Self { state })
    }

    /// Exposes the reserved virtual memory as a mutable byte slice; accessing cold pages
    /// transparently triggers VEH demand paging against `RmeEngine`.
    ///
    /// # Safety
    /// The returned slice is only valid while `&mut self` is borrowed and before `Drop`.
    pub fn as_mut_slice(&mut self) -> &mut [u8] {
        // SAFETY: `state.base..state.base + size_bytes` is a reserved virtual arena handled by our VEH.
        unsafe { std::slice::from_raw_parts_mut(self.state.base as *mut u8, self.state.size_bytes) }
    }

    pub fn as_slice(&self) -> &[u8] {
        // SAFETY: `state.base..state.base + size_bytes` is a reserved virtual arena handled by our VEH.
        unsafe { std::slice::from_raw_parts(self.state.base as *const u8, self.state.size_bytes) }
    }

    pub fn faults_handled(&self) -> u64 {
        self.state.faults_handled.load(Ordering::Relaxed)
    }

    pub fn write_upgrades(&self) -> u64 {
        self.state.write_upgrades.load(Ordering::Relaxed)
    }

    /// Flushes all dirty committed virtual windows down to `RmeEngine` and backing store.
    pub fn flush(&self) -> Result<(), rme_core::RmeError> {
        let mut guard = self.state.inner.lock().expect("arena inner lock");
        let dirty_ids: Vec<usize> = guard
            .committed_dirty
            .iter()
            .filter_map(|(&idx, &dirty)| if dirty { Some(idx) } else { None })
            .collect();
        for idx in dirty_ids {
            let addr = (self.state.base + idx * guard.page_size) as *const u8;
            // SAFETY: `idx` is committed and readable inside `self.state.base`.
            let slice = unsafe { std::slice::from_raw_parts(addr, guard.page_size) };
            guard.engine.write_page(idx as u64, slice)?;
            guard.committed_dirty.insert(idx, false);
        }
        guard.engine.flush()
    }
}

impl<S: BackingStore + 'static> Drop for RmeVirtualArena<S> {
    fn drop(&mut self) {
        if let Some(reg) = ARENA_REGISTRY.get() {
            let mut guard = reg.lock().expect("arena registry lock");
            guard.retain(|a| a.base_addr() != self.state.base);
        }
        // SAFETY: releases the entire reserved virtual address range owned by this arena.
        unsafe { VirtualFree(self.state.base as *mut c_void, 0, MEM_RELEASE) };
    }
}

/// Helper to remove the global VEH if manually tearing down a test harness.
pub fn unregister_global_veh() {
    if let Some(&h) = VEH_HANDLE.get()
        && h != 0
    {
        // SAFETY: valid VEH handle returned by `AddVectoredExceptionHandler`.
        unsafe { RemoveVectoredExceptionHandler(h as *mut c_void) };
    }
}
