//! `rme-storage-win32` — Windows 11 NVMe probing, IOCP + IoRing async backing stores,
//! and controlled single-process Virtual Address Arena.

pub mod async_store;
pub mod ioring_store;
pub mod probe;
pub mod virtual_arena;

use async_store::Win32AsyncBackingStore;
use ioring_store::Win32IoRingBackingStore;
use rme_core::aligned::AlignedBuffer;
use rme_core::storage::{BackingStore, StorageError};
use std::path::Path;

/// Unified enum over Windows 11 `IoRing` (preferred when supported) and `IOCP` fallback.
#[derive(Debug)]
pub enum Win32BestStore {
    IoRing(Win32IoRingBackingStore),
    Iocp(Win32AsyncBackingStore),
}

impl Win32BestStore {
    /// Opens an `IoRing` backing store when supported on the host Windows 11 build,
    /// falling back transparently to `Win32AsyncBackingStore` (IOCP).
    pub fn open_or_create(path: &Path, capacity_bytes: u64, create_fresh: bool) -> Result<Self, StorageError> {
        match Win32IoRingBackingStore::open_or_create(path, capacity_bytes, create_fresh) {
            Ok(ring) => Ok(Self::IoRing(ring)),
            Err(_) => Win32AsyncBackingStore::open_or_create(path, capacity_bytes, create_fresh).map(Self::Iocp),
        }
    }

    pub fn backend_name(&self) -> &'static str {
        match self {
            Self::IoRing(_) => "Windows 11 IoRing (Unbuffered)",
            Self::Iocp(_) => "Win32 IOCP (Unbuffered)",
        }
    }

    pub fn close_and_delete(self) -> std::io::Result<()> {
        match self {
            Self::IoRing(s) => s.close_and_delete(),
            Self::Iocp(s) => s.close_and_delete(),
        }
    }
}

impl BackingStore for Win32BestStore {
    fn sector_size(&self) -> usize {
        match self {
            Self::IoRing(s) => s.sector_size(),
            Self::Iocp(s) => s.sector_size(),
        }
    }

    fn capacity_bytes(&self) -> u64 {
        match self {
            Self::IoRing(s) => s.capacity_bytes(),
            Self::Iocp(s) => s.capacity_bytes(),
        }
    }

    fn write_aligned(&self, offset: u64, buf: &AlignedBuffer) -> Result<(), StorageError> {
        match self {
            Self::IoRing(s) => s.write_aligned(offset, buf),
            Self::Iocp(s) => s.write_aligned(offset, buf),
        }
    }

    fn read_aligned(&self, offset: u64, buf: &mut AlignedBuffer) -> Result<(), StorageError> {
        match self {
            Self::IoRing(s) => s.read_aligned(offset, buf),
            Self::Iocp(s) => s.read_aligned(offset, buf),
        }
    }

    fn write_batch(&self, ops: &[(u64, &AlignedBuffer)]) -> Result<(), StorageError> {
        match self {
            Self::IoRing(s) => s.write_batch(ops),
            Self::Iocp(s) => s.write_batch(ops),
        }
    }

    fn flush(&self) -> Result<(), StorageError> {
        match self {
            Self::IoRing(s) => s.flush(),
            Self::Iocp(s) => s.flush(),
        }
    }

    fn total_bytes_written(&self) -> u64 {
        match self {
            Self::IoRing(s) => s.total_bytes_written(),
            Self::Iocp(s) => s.total_bytes_written(),
        }
    }

    fn total_bytes_read(&self) -> u64 {
        match self {
            Self::IoRing(s) => s.total_bytes_read(),
            Self::Iocp(s) => s.total_bytes_read(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Win32BestStore;
    use super::async_store::Win32AsyncBackingStore;
    use super::ioring_store::Win32IoRingBackingStore;
    use super::probe::{StorageBusKind, probe_storage_for_path, query_system_memory};
    use super::virtual_arena::RmeVirtualArena;
    use rme_core::{RmeConfig, RmeEngine};
    use std::sync::Arc;

    #[test]
    fn probes_host_memory_and_nvme_volume() {
        let mem = query_system_memory().expect("GlobalMemoryStatusEx should succeed");
        assert!(mem.total_phys_bytes > 0);
        let temp_dir = std::env::temp_dir();
        let probe = probe_storage_for_path(&temp_dir).expect("storage probe should succeed");
        assert!(probe.total_bytes > 0);
        assert!(probe.bytes_per_sector >= 512);
        assert_ne!(probe.bus_kind, StorageBusKind::Unknown);
    }

    #[test]
    fn win32_async_store_roundtrip_and_cleanup() {
        let path = std::env::temp_dir().join(format!("rme_win32_iocp_{}.rme", std::process::id()));
        let store = Arc::new(
            Win32AsyncBackingStore::open_or_create(&path, 512 * 1024, true)
                .expect("create async backing store"),
        );
        let cfg = RmeConfig {
            page_size: 4096,
            max_ram_pages: 4,
            evict_batch_size: 2,
            ..Default::default()
        };
        let engine = RmeEngine::create_new(store.clone(), cfg).expect("create engine");
        for i in 0..12u64 {
            let pattern = vec![(i as u8).wrapping_mul(17); 4096];
            engine.write_page(i, &pattern).unwrap();
        }
        engine.flush().unwrap();
        for i in 0..12u64 {
            let got = engine.read_page(i).unwrap();
            assert_eq!(got, vec![(i as u8).wrapping_mul(17); 4096]);
        }
        drop(engine);
        let owned = Arc::try_unwrap(store).expect("single owner");
        owned.close_and_delete().expect("clean delete");
        assert!(!path.exists());
    }

    #[test]
    fn win32_ioring_store_roundtrip_and_batch() {
        let path = std::env::temp_dir().join(format!("rme_win32_ioring_{}.rme", std::process::id()));
        let probe = probe_storage_for_path(&path).expect("probe");
        if !probe.ioring_supported {
            return;
        }
        let store = Arc::new(
            Win32IoRingBackingStore::open_or_create(&path, 1024 * 1024, true)
                .expect("create IoRing backing store"),
        );
        let cfg = RmeConfig {
            page_size: 4096,
            max_ram_pages: 8,
            evict_batch_size: 4,
            ..Default::default()
        };
        let engine = RmeEngine::create_new(store.clone(), cfg).expect("create engine");
        for i in 0..24u64 {
            let pattern = vec![(i as u8).wrapping_mul(29); 4096];
            engine.write_page(i, &pattern).unwrap();
        }
        engine.flush().unwrap();
        for i in 0..24u64 {
            let got = engine.read_page(i).unwrap();
            assert_eq!(got, vec![(i as u8).wrapping_mul(29); 4096]);
        }
        drop(engine);
        let owned = Arc::try_unwrap(store).expect("single owner");
        owned.close_and_delete().expect("clean delete");
        assert!(!path.exists());
    }

    #[test]
    fn virtual_arena_veh_demand_paging_roundtrip() {
        let path = std::env::temp_dir().join(format!("rme_win32_arena_{}.rme", std::process::id()));
        let store = Arc::new(
            Win32BestStore::open_or_create(&path, 1024 * 1024, true).expect("create best store"),
        );
        let cfg = RmeConfig {
            page_size: 4096,
            max_ram_pages: 4,
            evict_batch_size: 2,
            ..Default::default()
        };
        let engine = Arc::new(RmeEngine::create_new(store.clone(), cfg).expect("create engine"));
        // Reserve 16 pages (64 KiB) virtual space while allowing only 4 committed virtual windows!
        let mut arena = RmeVirtualArena::new(engine.clone(), 16, 4).expect("create virtual arena");
        {
            let mem = arena.as_mut_slice();
            for p in 0..16usize {
                mem[p * 4096] = (p + 10) as u8;
                mem[p * 4096 + 4095] = (p * 3) as u8;
            }
        }
        arena.flush().expect("flush arena");
        assert!(arena.faults_handled() >= 16);
        {
            let mem = arena.as_slice();
            for p in 0..16usize {
                assert_eq!(mem[p * 4096], (p + 10) as u8);
                assert_eq!(mem[p * 4096 + 4095], (p * 3) as u8);
            }
        }
        drop(arena);
        drop(engine);
        let owned = Arc::try_unwrap(store).expect("single owner");
        owned.close_and_delete().expect("clean delete");
    }
}
