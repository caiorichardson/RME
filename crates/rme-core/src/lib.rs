//! `rme-core` — User-Mode Tiered RAM/NVMe Memory Engine for REA Memory Expansion (RME).
//!
//! Manages logical fixed-size pages across:
//! - Tier 0: Bounded physical RAM frame cache with `CLOCK` or `LRU` eviction and pin/unpin counts.
//! - Tier 1: Sector-aligned backing store (`NVMe` via `rme-storage-win32` or test stores),
//!   protected by CRC32C checksums, optional lossless FastLz compression, stride prefetching,
//!   and a double-buffered superblock + journal for recovery after unexpected termination.

pub mod aligned;
pub mod compress;
pub mod eviction;
pub mod integrity;
pub mod prefetcher;
pub mod storage;
pub mod telemetry;

use aligned::{AlignedBuffer, SECTOR_ALIGNMENT};
use compress::{CODEC_RAW, CompressionMode, compress_page, decompress_page};
use eviction::{EvictionPolicyKind, ReplacementTracker, create_tracker};
use integrity::{
    FORMAT_VERSION, JOURNAL_ENTRY_BYTES, SLOT_FLAG_COMPRESSED, SLOT_FLAG_VALID,
    SUPERBLOCK_BLOCK_BYTES, SlotJournalEntry, Superblock, crc32c,
};
use prefetcher::StridePrefetcher;
use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::Instant;
use storage::{BackingStore, StorageError};
use telemetry::{EngineCounters, TelemetrySnapshot};

#[derive(Clone, Debug)]
pub struct RmeConfig {
    /// Logical page size in bytes (must be a non-zero multiple of 4096).
    pub page_size: usize,
    /// Maximum number of pages resident in the physical RAM cache tier.
    pub max_ram_pages: usize,
    /// Number of cold frames to evict in a single batched NVMe I/O sweep (`>= 1`).
    pub evict_batch_size: usize,
    /// Eviction algorithm (`Clock` or `Lru`).
    pub eviction_policy: EvictionPolicyKind,
    /// Optional lossless page compression prior to NVMe write.
    pub compression: CompressionMode,
    /// Sequential cold-page prefetch lookahead window (`0` disables prefetching).
    pub prefetch_window: usize,
}

impl Default for RmeConfig {
    fn default() -> Self {
        Self {
            page_size: 4096,
            max_ram_pages: 1024,
            evict_batch_size: 32,
            eviction_policy: EvictionPolicyKind::Clock,
            compression: CompressionMode::FastLz,
            prefetch_window: 2,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RmeError {
    InvalidConfig(String),
    PageNotFound(u64),
    InvalidPageSize { expected: usize, actual: usize },
    NoEvictableRamFrame,
    BackingFull,
    CorruptedPage { page_id: u64, reason: String },
    CorruptedStore(String),
    Storage(StorageError),
}

impl fmt::Display for RmeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidConfig(msg) => write!(f, "invalid RME configuration: {msg}"),
            Self::PageNotFound(id) => write!(f, "page {id} is not allocated"),
            Self::InvalidPageSize { expected, actual } => {
                write!(f, "invalid page payload size {actual} (expected {expected})")
            }
            Self::NoEvictableRamFrame => {
                write!(f, "all RAM cache frames are pinned; cannot evict")
            }
            Self::BackingFull => write!(f, "reserved NVMe backing space exhausted"),
            Self::CorruptedPage { page_id, reason } => {
                write!(f, "integrity failure on page {page_id}: {reason}")
            }
            Self::CorruptedStore(msg) => write!(f, "backing store metadata corrupt: {msg}"),
            Self::Storage(err) => write!(f, "{err}"),
        }
    }
}

impl std::error::Error for RmeError {}

impl From<StorageError> for RmeError {
    fn from(value: StorageError) -> Self {
        match value {
            StorageError::OutOfSpace => Self::BackingFull,
            other => Self::Storage(other),
        }
    }
}

struct RamFrame {
    data: AlignedBuffer,
    dirty: bool,
    pin_count: u32,
}

#[derive(Clone, Copy, Debug)]
struct NvmeLocation {
    slot_index: usize,
    entry: SlotJournalEntry,
}

enum PageState {
    InRam(RamFrame),
    OnNvme(NvmeLocation),
}

struct EngineInner {
    config: RmeConfig,
    superblock: Superblock,
    pages: HashMap<u64, PageState>,
    tracker: Box<dyn ReplacementTracker>,
    prefetcher: StridePrefetcher,
    free_slots: VecDeque<usize>,
    /// Tracks which NVMe slot currently holds each page's last persisted copy (if any).
    persisted_slots: HashMap<u64, NvmeLocation>,
    /// Journal entries indexed by slot_index.
    journal: Vec<SlotJournalEntry>,
    /// Dirty journal block indices awaiting flush to backing store.
    dirty_journal_blocks: Vec<bool>,
    ram_count: usize,
    pinned_count: usize,
    next_page_id: u64,
    generation: u64,
}

/// Thread-safe User-Mode Tiered RAM/NVMe Memory Engine.
pub struct RmeEngine<S: BackingStore> {
    store: Arc<S>,
    inner: Mutex<EngineInner>,
    counters: EngineCounters,
}

impl<S: BackingStore> RmeEngine<S> {
    /// Formats a new backing store and creates a fresh RME engine instance.
    pub fn create_new(store: Arc<S>, config: RmeConfig) -> Result<Self, RmeError> {
        validate_config(&config, store.sector_size())?;
        let layout = compute_layout(store.capacity_bytes(), config.page_size, store.sector_size())?;

        // Write clean double-buffered superblocks and zeroed journal blocks.
        let mut sb_buf = AlignedBuffer::new_zeroed(SUPERBLOCK_BLOCK_BYTES, store.sector_size());
        layout.encode_block(&mut sb_buf);
        store.write_aligned(0, &sb_buf)?;
        store.write_aligned(SUPERBLOCK_BLOCK_BYTES as u64, &sb_buf)?;

        let zero_block = AlignedBuffer::new_zeroed(SUPERBLOCK_BLOCK_BYTES, store.sector_size());
        for jb in 0..layout.journal_blocks {
            let off = (2 * SUPERBLOCK_BLOCK_BYTES as u64) + jb * (SUPERBLOCK_BLOCK_BYTES as u64);
            store.write_aligned(off, &zero_block)?;
        }
        store.flush()?;

        Ok(Self::from_layout(store, config, layout, Vec::new()))
    }

    /// Recovers engine state from an existing backing store after a clean shutdown or crash.
    ///
    /// Inspects both superblock copies, selects the highest valid generation, replays valid
    /// journal entries, and ignores torn/corrupt slots.
    pub fn recover(store: Arc<S>, config: RmeConfig) -> Result<(Self, RecoveryReport), RmeError> {
        validate_config(&config, store.sector_size())?;
        let mut sb0 = AlignedBuffer::new_zeroed(SUPERBLOCK_BLOCK_BYTES, store.sector_size());
        let mut sb1 = AlignedBuffer::new_zeroed(SUPERBLOCK_BLOCK_BYTES, store.sector_size());
        store.read_aligned(0, &mut sb0)?;
        store.read_aligned(SUPERBLOCK_BLOCK_BYTES as u64, &mut sb1)?;

        let decoded = match (Superblock::decode_block(&sb0), Superblock::decode_block(&sb1)) {
            (Some(a), Some(b)) => Some(if a.generation >= b.generation { a } else { b }),
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        };

        let Some(sb) = decoded else {
            return Err(RmeError::CorruptedStore(
                "no valid superblock copy found".to_string(),
            ));
        };
        if sb.page_size as usize != config.page_size {
            return Err(RmeError::InvalidConfig(format!(
                "backing store page_size ({}) differs from config ({})",
                sb.page_size, config.page_size
            )));
        }

        let entries_per_block = SUPERBLOCK_BLOCK_BYTES / JOURNAL_ENTRY_BYTES;
        let mut recovered_slots = Vec::new();
        let mut corrupt_journal_entries = 0u64;
        let mut jbuf = AlignedBuffer::new_zeroed(SUPERBLOCK_BLOCK_BYTES, store.sector_size());

        for jb in 0..sb.journal_blocks {
            let off = (2 * SUPERBLOCK_BLOCK_BYTES as u64) + jb * (SUPERBLOCK_BLOCK_BYTES as u64);
            store.read_aligned(off, &mut jbuf)?;
            for idx_in_blk in 0..entries_per_block {
                let slot_index = (jb as usize) * entries_per_block + idx_in_blk;
                if slot_index >= sb.total_slots as usize {
                    break;
                }
                let start = idx_in_blk * JOURNAL_ENTRY_BYTES;
                match SlotJournalEntry::decode(&jbuf[start..start + JOURNAL_ENTRY_BYTES]) {
                    Some(entry) if entry.is_valid() => {
                        recovered_slots.push((slot_index, entry));
                    }
                    Some(_) => {}
                    None => {
                        corrupt_journal_entries += 1;
                    }
                }
            }
        }

        // Deduplicate by page_id keeping highest generation in case a torn replacement left two slots.
        let mut latest_by_page: HashMap<u64, (usize, SlotJournalEntry)> = HashMap::new();
        for (slot_index, entry) in recovered_slots {
            match latest_by_page.get(&entry.page_id) {
                Some((_, existing)) if existing.generation >= entry.generation => {}
                _ => {
                    latest_by_page.insert(entry.page_id, (slot_index, entry));
                }
            }
        }

        let active: Vec<(usize, SlotJournalEntry)> = latest_by_page.into_values().collect();
        let recovered_pages = active.len() as u64;
        let engine = Self::from_layout(store, config, sb, active);
        Ok((
            engine,
            RecoveryReport {
                superblock_generation: sb.generation,
                recovered_pages,
                corrupt_journal_entries,
            },
        ))
    }

    fn from_layout(
        store: Arc<S>,
        config: RmeConfig,
        sb: Superblock,
        active_slots: Vec<(usize, SlotJournalEntry)>,
    ) -> Self {
        let total_slots = sb.total_slots as usize;
        let mut journal = vec![SlotJournalEntry::empty(); total_slots];
        let mut pages = HashMap::new();
        let mut persisted_slots = HashMap::new();
        let mut used = vec![false; total_slots];
        let mut max_page_id = 0u64;
        let mut max_gen = sb.generation;

        for (slot_idx, entry) in active_slots {
            if slot_idx < total_slots {
                used[slot_idx] = true;
                journal[slot_idx] = entry;
                let loc = NvmeLocation {
                    slot_index: slot_idx,
                    entry,
                };
                persisted_slots.insert(entry.page_id, loc);
                pages.insert(entry.page_id, PageState::OnNvme(loc));
                max_page_id = max_page_id.max(entry.page_id + 1);
                max_gen = max_gen.max(entry.generation);
            }
        }

        let mut free_slots = VecDeque::with_capacity(total_slots);
        for (idx, &is_used) in used.iter().enumerate() {
            if !is_used {
                free_slots.push_back(idx);
            }
        }

        let tracker = create_tracker(config.eviction_policy);
        let prefetcher = StridePrefetcher::new(config.prefetch_window);
        let dirty_journal_blocks = vec![false; sb.journal_blocks as usize];

        Self {
            store,
            inner: Mutex::new(EngineInner {
                config,
                superblock: sb,
                pages,
                tracker,
                prefetcher,
                free_slots,
                persisted_slots,
                journal,
                dirty_journal_blocks,
                ram_count: 0,
                pinned_count: 0,
                next_page_id: max_page_id,
                generation: max_gen + 1,
            }),
            counters: EngineCounters::default(),
        }
    }

    /// Allocates a new logical `PageId` initialized with zeros in the RAM tier (evicting if full).
    pub fn allocate_page(&self) -> Result<u64, RmeError> {
        let page_size = self.inner.lock().expect("engine lock").config.page_size;
        let zeros = vec![0u8; page_size];
        let page_id = {
            let mut guard = self.inner.lock().expect("engine lock");
            let id = guard.next_page_id;
            guard.next_page_id += 1;
            id
        };
        self.write_page(page_id, &zeros)?;
        Ok(page_id)
    }

    /// Writes `data` (must equal `config.page_size`) to `page_id`, creating it if absent.
    pub fn write_page(&self, page_id: u64, data: &[u8]) -> Result<(), RmeError> {
        let t0 = Instant::now();
        let mut guard = self.inner.lock().expect("engine lock");
        let page_size = guard.config.page_size;
        if data.len() != page_size {
            return Err(RmeError::InvalidPageSize {
                expected: page_size,
                actual: data.len(),
            });
        }

        if let Some(PageState::InRam(frame)) = guard.pages.get_mut(&page_id) {
            frame.data.as_mut_slice().copy_from_slice(data);
            frame.dirty = true;
            guard.tracker.touch(page_id);
            self.counters.cache_hits.fetch_add(1, Ordering::Relaxed);
            self.counters
                .api_write_lat
                .record_ns(t0.elapsed().as_nanos() as u64);
            return Ok(());
        }

        // Page is either new or currently cold on NVMe; ensure RAM capacity first.
        if guard.ram_count >= guard.config.max_ram_pages {
            let batch_n = guard.config.evict_batch_size.min(guard.ram_count);
            self.evict_batch_locked(&mut guard, batch_n)?;
        }

        // If the page previously existed on NVMe, reclaim its old slot lazily on next write or keep clean.
        let is_new = !guard.pages.contains_key(&page_id);
        if is_new && guard.next_page_id <= page_id {
            guard.next_page_id = page_id + 1;
        }

        let buf = AlignedBuffer::from_slice_padded(data, page_size, self.store.sector_size());
        guard.pages.insert(
            page_id,
            PageState::InRam(RamFrame {
                data: buf,
                dirty: true,
                pin_count: 0,
            }),
        );
        guard.tracker.admit(page_id);
        guard.ram_count += 1;

        self.counters
            .api_write_lat
            .record_ns(t0.elapsed().as_nanos() as u64);
        Ok(())
    }

    /// Reads `page_id` into a newly allocated `Vec<u8>`, promoting from NVMe on cache miss.
    pub fn read_page(&self, page_id: u64) -> Result<Vec<u8>, RmeError> {
        let t0 = Instant::now();
        let mut guard = self.inner.lock().expect("engine lock");
        let prefetch_candidates = guard.prefetcher.observe(page_id);

        if let Some(PageState::InRam(frame)) = guard.pages.get(&page_id) {
            let out = frame.data.as_slice().to_vec();
            guard.tracker.touch(page_id);
            self.counters.cache_hits.fetch_add(1, Ordering::Relaxed);
            self.try_prefetch_locked(&mut guard, &prefetch_candidates);
            self.counters
                .api_read_lat
                .record_ns(t0.elapsed().as_nanos() as u64);
            return Ok(out);
        }

        let Some(PageState::OnNvme(loc)) = guard.pages.get(&page_id) else {
            return Err(RmeError::PageNotFound(page_id));
        };
        let loc = *loc;

        self.counters.cache_misses.fetch_add(1, Ordering::Relaxed);
        let decoded = self.load_from_nvme_locked(&guard, page_id, loc)?;

        if guard.ram_count >= guard.config.max_ram_pages {
            let batch_n = guard.config.evict_batch_size.min(guard.ram_count);
            self.evict_batch_locked(&mut guard, batch_n)?;
        }

        let buf = AlignedBuffer::from_slice_padded(
            &decoded,
            guard.config.page_size,
            self.store.sector_size(),
        );
        guard.pages.insert(
            page_id,
            PageState::InRam(RamFrame {
                data: buf,
                dirty: false,
                pin_count: 0,
            }),
        );
        guard.tracker.admit(page_id);
        guard.ram_count += 1;

        self.try_prefetch_locked(&mut guard, &prefetch_candidates);
        self.counters
            .api_read_lat
            .record_ns(t0.elapsed().as_nanos() as u64);
        Ok(decoded)
    }

    /// Pins a page in the RAM tier (promoting from NVMe first if needed) so it cannot be evicted.
    pub fn pin_page(&self, page_id: u64) -> Result<(), RmeError> {
        let mut guard = self.inner.lock().expect("engine lock");
        if let Some(&PageState::OnNvme(loc)) = guard.pages.get(&page_id) {
            let decoded = self.load_from_nvme_locked(&guard, page_id, loc)?;
            if guard.ram_count >= guard.config.max_ram_pages {
                let batch_n = guard.config.evict_batch_size.min(guard.ram_count);
                self.evict_batch_locked(&mut guard, batch_n)?;
            }
            let buf = AlignedBuffer::from_slice_padded(
                &decoded,
                guard.config.page_size,
                self.store.sector_size(),
            );
            guard.pages.insert(
                page_id,
                PageState::InRam(RamFrame {
                    data: buf,
                    dirty: false,
                    pin_count: 0,
                }),
            );
            guard.tracker.admit(page_id);
            guard.ram_count += 1;
        }

        let Some(PageState::InRam(frame)) = guard.pages.get_mut(&page_id) else {
            return Err(RmeError::PageNotFound(page_id));
        };
        let became_pinned = frame.pin_count == 0;
        frame.pin_count += 1;
        if became_pinned {
            guard.pinned_count += 1;
            guard.tracker.set_pinned(page_id, true);
        }
        Ok(())
    }

    /// Decrements a page's pin count, allowing eviction once `pin_count` reaches zero.
    pub fn unpin_page(&self, page_id: u64) -> Result<(), RmeError> {
        let mut guard = self.inner.lock().expect("engine lock");
        let Some(PageState::InRam(frame)) = guard.pages.get_mut(&page_id) else {
            return Err(RmeError::PageNotFound(page_id));
        };
        let mut became_unpinned = false;
        if frame.pin_count > 0 {
            frame.pin_count -= 1;
            became_unpinned = frame.pin_count == 0;
        }
        if became_unpinned {
            guard.pinned_count = guard.pinned_count.saturating_sub(1);
            guard.tracker.set_pinned(page_id, false);
        }
        Ok(())
    }

    /// Frees a logical page from both RAM and NVMe backing slots.
    pub fn free_page(&self, page_id: u64) -> Result<(), RmeError> {
        let mut guard = self.inner.lock().expect("engine lock");
        let Some(state) = guard.pages.remove(&page_id) else {
            return Err(RmeError::PageNotFound(page_id));
        };
        if let PageState::InRam(frame) = state {
            guard.ram_count = guard.ram_count.saturating_sub(1);
            if frame.pin_count > 0 {
                guard.pinned_count = guard.pinned_count.saturating_sub(1);
            }
            guard.tracker.remove(page_id);
        }
        if let Some(loc) = guard.persisted_slots.remove(&page_id) {
            Self::release_slot_locked(&mut guard, loc.slot_index);
        }
        Ok(())
    }

    /// Flushes all dirty RAM pages and metadata journal blocks to the NVMe backing store,
    /// advancing the superblock generation cleanly.
    pub fn flush(&self) -> Result<(), RmeError> {
        let mut guard = self.inner.lock().expect("engine lock");
        let dirty_ids: Vec<u64> = guard
            .pages
            .iter()
            .filter_map(|(&id, st)| match st {
                PageState::InRam(f) if f.dirty => Some(id),
                _ => None,
            })
            .collect();

        if !dirty_ids.is_empty() {
            let page_size = guard.config.page_size;
            let comp_mode = guard.config.compression;
            let sector = self.store.sector_size();
            let mut prepared: Vec<(u64, usize, SlotJournalEntry, AlignedBuffer)> =
                Vec::with_capacity(dirty_ids.len());

            for pid in dirty_ids {
                let raw = match guard.pages.get(&pid) {
                    Some(PageState::InRam(f)) => f.data.as_slice().to_vec(),
                    _ => continue,
                };
                let slot_idx = Self::acquire_slot_for_page_locked(&mut guard, pid)?;
                let compressed = compress_page(&raw, comp_mode, sector);
                let payload_crc = crc32c(&compressed.data);
                let io_len = (align_up(compressed.data.len().max(1) as u64, sector as u64) as usize)
                    .min(page_size);
                let padded = AlignedBuffer::from_slice_padded(&compressed.data, io_len, sector);

                guard.generation += 1;
                let mut flags = SLOT_FLAG_VALID;
                if compressed.codec_id != CODEC_RAW {
                    flags |= SLOT_FLAG_COMPRESSED;
                }
                let entry = SlotJournalEntry {
                    page_id: pid,
                    generation: guard.generation,
                    payload_len: compressed.data.len() as u32,
                    payload_crc32: payload_crc,
                    flags,
                    codec_id: compressed.codec_id,
                };
                self.counters
                    .uncompressed_bytes_evicted
                    .fetch_add(raw.len() as u64, Ordering::Relaxed);
                self.counters
                    .compressed_bytes_evicted
                    .fetch_add(compressed.data.len() as u64, Ordering::Relaxed);
                prepared.push((pid, slot_idx, entry, padded));
            }

            let data_base = guard.superblock.data_offset_bytes;
            let batch: Vec<(u64, &AlignedBuffer)> = prepared
                .iter()
                .map(|(_, slot_idx, _, buf)| (data_base + (*slot_idx as u64) * (page_size as u64), buf))
                .collect();

            if let Err(err) = self.store.write_batch(&batch) {
                self.counters.write_errors.fetch_add(1, Ordering::Relaxed);
                // Roll back acquired slots on batch write failure.
                for (pid, slot_idx, _, _) in prepared {
                    if !guard.persisted_slots.contains_key(&pid) {
                        Self::release_slot_locked(&mut guard, slot_idx);
                    }
                }
                return Err(err.into());
            }

            self.counters
                .nvme_writes
                .fetch_add(prepared.len() as u64, Ordering::Relaxed);

            for (pid, slot_idx, entry, _) in prepared {
                Self::commit_journal_entry_locked(&mut guard, slot_idx, entry);
                guard.persisted_slots.insert(
                    pid,
                    NvmeLocation {
                        slot_index: slot_idx,
                        entry,
                    },
                );
                if let Some(PageState::InRam(f)) = guard.pages.get_mut(&pid) {
                    f.dirty = false;
                }
            }
        }

        self.flush_journal_and_superblock_locked(&mut guard)?;
        self.store.flush().map_err(|e| {
            self.counters.write_errors.fetch_add(1, Ordering::Relaxed);
            RmeError::from(e)
        })
    }

    /// Scans all cold NVMe-resident pages and verifies their CRC32C checksums.
    pub fn verify_nvme_integrity(&self) -> Result<usize, RmeError> {
        let guard = self.inner.lock().expect("engine lock");
        let mut verified = 0usize;
        for (&pid, state) in &guard.pages {
            if let PageState::OnNvme(loc) = state {
                let _ = self.load_from_nvme_locked(&guard, pid, *loc)?;
                verified += 1;
            }
        }
        Ok(verified)
    }

    pub fn telemetry(&self) -> TelemetrySnapshot {
        let guard = self.inner.lock().expect("engine lock");
        let total = guard.pages.len() as u64;
        let ram = guard.ram_count as u64;
        TelemetrySnapshot {
            ram_resident_pages: ram,
            nvme_resident_pages: total.saturating_sub(ram),
            total_allocated_pages: total,
            pinned_pages: guard.pinned_count as u64,
            cache_hits: self.counters.cache_hits.load(Ordering::Relaxed),
            cache_misses: self.counters.cache_misses.load(Ordering::Relaxed),
            evictions: self.counters.evictions.load(Ordering::Relaxed),
            prefetches_issued: self.counters.prefetches_issued.load(Ordering::Relaxed),
            nvme_reads: self.counters.nvme_reads.load(Ordering::Relaxed),
            nvme_writes: self.counters.nvme_writes.load(Ordering::Relaxed),
            nvme_bytes_read: self.store.total_bytes_read(),
            nvme_bytes_written: self.store.total_bytes_written(),
            uncompressed_bytes_evicted: self
                .counters
                .uncompressed_bytes_evicted
                .load(Ordering::Relaxed),
            compressed_bytes_evicted: self
                .counters
                .compressed_bytes_evicted
                .load(Ordering::Relaxed),
            read_errors: self.counters.read_errors.load(Ordering::Relaxed),
            write_errors: self.counters.write_errors.fetch_add(0, Ordering::Relaxed),
            integrity_errors: self.counters.integrity_errors.load(Ordering::Relaxed),
            avg_read_latency_ns: self.counters.api_read_lat.avg_ns(),
            avg_write_latency_ns: self.counters.api_write_lat.avg_ns(),
            p50_nvme_read_us: self.counters.nvme_read_lat.percentile_us(0.50),
            p95_nvme_read_us: self.counters.nvme_read_lat.percentile_us(0.95),
            p99_nvme_read_us: self.counters.nvme_read_lat.percentile_us(0.99),
        }
    }

    pub fn config(&self) -> RmeConfig {
        self.inner.lock().expect("engine lock").config.clone()
    }

    pub fn max_nvme_slots(&self) -> u64 {
        self.inner.lock().expect("engine lock").superblock.total_slots
    }

    fn load_from_nvme_locked(
        &self,
        guard: &EngineInner,
        page_id: u64,
        loc: NvmeLocation,
    ) -> Result<Vec<u8>, RmeError> {
        let t0 = Instant::now();
        let page_size = guard.config.page_size;
        let sector = self.store.sector_size();
        let payload_len = loc.entry.payload_len as usize;
        if payload_len > page_size {
            self.counters.integrity_errors.fetch_add(1, Ordering::Relaxed);
            return Err(RmeError::CorruptedPage {
                page_id,
                reason: format!("payload_len ({payload_len}) exceeds page_size ({page_size})"),
            });
        }
        let read_len = (align_up(payload_len.max(1) as u64, sector as u64) as usize).min(page_size);
        let offset = guard.superblock.data_offset_bytes + (loc.slot_index as u64) * (page_size as u64);
        let mut buf = AlignedBuffer::new_zeroed(read_len, sector);
        if let Err(err) = self.store.read_aligned(offset, &mut buf) {
            self.counters.read_errors.fetch_add(1, Ordering::Relaxed);
            return Err(err.into());
        }
        self.counters.nvme_reads.fetch_add(1, Ordering::Relaxed);
        self.counters
            .nvme_read_lat
            .record_ns(t0.elapsed().as_nanos() as u64);

        let payload = &buf[..payload_len];
        let actual_crc = crc32c(payload);
        if actual_crc != loc.entry.payload_crc32 {
            self.counters.integrity_errors.fetch_add(1, Ordering::Relaxed);
            return Err(RmeError::CorruptedPage {
                page_id,
                reason: format!(
                    "CRC32C mismatch (expected {:#010x}, got {:#010x})",
                    loc.entry.payload_crc32, actual_crc
                ),
            });
        }

        decompress_page(payload, loc.entry.codec_id, page_size).map_err(|reason| {
            self.counters.integrity_errors.fetch_add(1, Ordering::Relaxed);
            RmeError::CorruptedPage {
                page_id,
                reason: reason.to_string(),
            }
        })
    }

    fn evict_batch_locked(&self, guard: &mut EngineInner, max_victims: usize) -> Result<usize, RmeError> {
        let target_n = max_victims.max(1);
        let mut picked_ids = Vec::with_capacity(target_n);
        for _ in 0..target_n {
            match guard.tracker.evict_victim() {
                Some(id) => picked_ids.push(id),
                None => break,
            }
        }
        if picked_ids.is_empty() {
            return Err(RmeError::NoEvictableRamFrame);
        }

        let page_size = guard.config.page_size;
        let comp_mode = guard.config.compression;
        let sector = self.store.sector_size();
        let mut clean_victims: Vec<(u64, NvmeLocation)> = Vec::new();
        struct PreparedEviction {
            page_id: u64,
            slot_idx: usize,
            entry: SlotJournalEntry,
            buf: AlignedBuffer,
            raw_len: u64,
            comp_len: u64,
            was_new_slot: bool,
        }
        let mut dirty_prepared: Vec<PreparedEviction> = Vec::new();

        for (idx, &vid) in picked_ids.iter().enumerate() {
            let Some(PageState::InRam(frame)) = guard.pages.get(&vid) else {
                continue;
            };
            let needs_write = frame.dirty || !guard.persisted_slots.contains_key(&vid);
            if !needs_write {
                let loc = *guard
                    .persisted_slots
                    .get(&vid)
                    .expect("clean evicted frame must have persisted NVMe slot");
                clean_victims.push((vid, loc));
                continue;
            }

            let raw = frame.data.as_slice().to_vec();
            let was_new_slot = !guard.persisted_slots.contains_key(&vid);
            let slot_idx = match Self::acquire_slot_for_page_locked(guard, vid) {
                Ok(s) => s,
                Err(e) => {
                    // Roll back previously acquired slots and re-admit all un-evicted picks.
                    for p in dirty_prepared {
                        if p.was_new_slot {
                            Self::release_slot_locked(guard, p.slot_idx);
                        }
                    }
                    for &rem_id in &picked_ids[idx..] {
                        guard.tracker.admit(rem_id);
                    }
                    // Still evict clean/already-picked frames if any? No, preserve atomic error if no slot exists.
                    if clean_victims.is_empty() {
                        for &(cid, _) in &clean_victims {
                            guard.tracker.admit(cid);
                        }
                        return Err(e);
                    }
                    return Err(e);
                }
            };

            let compressed = compress_page(&raw, comp_mode, sector);
            let payload_crc = crc32c(&compressed.data);
            let io_len = (align_up(compressed.data.len().max(1) as u64, sector as u64) as usize)
                .min(page_size);
            let padded = AlignedBuffer::from_slice_padded(&compressed.data, io_len, sector);
            guard.generation += 1;
            let mut flags = SLOT_FLAG_VALID;
            if compressed.codec_id != CODEC_RAW {
                flags |= SLOT_FLAG_COMPRESSED;
            }
            let entry = SlotJournalEntry {
                page_id: vid,
                generation: guard.generation,
                payload_len: compressed.data.len() as u32,
                payload_crc32: payload_crc,
                flags,
                codec_id: compressed.codec_id,
            };
            dirty_prepared.push(PreparedEviction {
                page_id: vid,
                slot_idx,
                entry,
                buf: padded,
                raw_len: raw.len() as u64,
                comp_len: compressed.data.len() as u64,
                was_new_slot,
            });
        }

        if !dirty_prepared.is_empty() {
            let data_base = guard.superblock.data_offset_bytes;
            let batch: Vec<(u64, &AlignedBuffer)> = dirty_prepared
                .iter()
                .map(|p| (data_base + (p.slot_idx as u64) * (page_size as u64), &p.buf))
                .collect();

            if let Err(err) = self.store.write_batch(&batch) {
                self.counters.write_errors.fetch_add(1, Ordering::Relaxed);
                for p in dirty_prepared {
                    if p.was_new_slot {
                        Self::release_slot_locked(guard, p.slot_idx);
                    }
                }
                for &vid in &picked_ids {
                    guard.tracker.admit(vid);
                }
                return Err(err.into());
            }

            self.counters
                .nvme_writes
                .fetch_add(dirty_prepared.len() as u64, Ordering::Relaxed);

            let entries_per_block = SUPERBLOCK_BLOCK_BYTES / JOURNAL_ENTRY_BYTES;
            let mut touched_jblocks = Vec::new();
            for p in &dirty_prepared {
                self.counters
                    .uncompressed_bytes_evicted
                    .fetch_add(p.raw_len, Ordering::Relaxed);
                self.counters
                    .compressed_bytes_evicted
                    .fetch_add(p.comp_len, Ordering::Relaxed);
                Self::commit_journal_entry_locked(guard, p.slot_idx, p.entry);
                let new_loc = NvmeLocation {
                    slot_index: p.slot_idx,
                    entry: p.entry,
                };
                guard.persisted_slots.insert(p.page_id, new_loc);
                let blk = p.slot_idx / entries_per_block;
                if !touched_jblocks.contains(&blk) {
                    touched_jblocks.push(blk);
                }
            }

            if let Err(err) = self.write_journal_blocks_batch_locked(guard, &touched_jblocks) {
                self.counters.write_errors.fetch_add(1, Ordering::Relaxed);
                for &vid in &picked_ids {
                    guard.tracker.admit(vid);
                }
                return Err(err);
            }

            for p in dirty_prepared {
                let loc = NvmeLocation {
                    slot_index: p.slot_idx,
                    entry: p.entry,
                };
                guard.pages.insert(p.page_id, PageState::OnNvme(loc));
                guard.ram_count = guard.ram_count.saturating_sub(1);
                self.counters.evictions.fetch_add(1, Ordering::Relaxed);
            }
        }

        for (vid, loc) in clean_victims {
            guard.pages.insert(vid, PageState::OnNvme(loc));
            guard.ram_count = guard.ram_count.saturating_sub(1);
            self.counters.evictions.fetch_add(1, Ordering::Relaxed);
        }

        Ok(picked_ids.len())
    }

    fn try_prefetch_locked(&self, guard: &mut EngineInner, candidates: &[u64]) {
        if candidates.is_empty() || guard.config.max_ram_pages <= candidates.len() * 2 {
            return;
        }
        let cold_targets: Vec<(u64, NvmeLocation)> = candidates
            .iter()
            .filter_map(|&cid| match guard.pages.get(&cid) {
                Some(&PageState::OnNvme(loc)) => Some((cid, loc)),
                _ => None,
            })
            .collect();
        if cold_targets.is_empty() {
            return;
        }
        let free_frames = guard.config.max_ram_pages.saturating_sub(guard.ram_count);
        if free_frames < cold_targets.len() {
            let need = cold_targets.len() - free_frames;
            if self.evict_batch_locked(guard, need).is_err() {
                return;
            }
        }
        for (cid, loc) in cold_targets {
            if guard.ram_count >= guard.config.max_ram_pages {
                break;
            }
            if let Ok(decoded) = self.load_from_nvme_locked(guard, cid, loc) {
                let buf = AlignedBuffer::from_slice_padded(
                    &decoded,
                    guard.config.page_size,
                    self.store.sector_size(),
                );
                guard.pages.insert(
                    cid,
                    PageState::InRam(RamFrame {
                        data: buf,
                        dirty: false,
                        pin_count: 0,
                    }),
                );
                guard.tracker.admit(cid);
                guard.ram_count += 1;
                self.counters.prefetches_issued.fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    fn acquire_slot_for_page_locked(guard: &mut EngineInner, page_id: u64) -> Result<usize, RmeError> {
        if let Some(existing) = guard.persisted_slots.get(&page_id) {
            return Ok(existing.slot_index);
        }
        guard.free_slots.pop_front().ok_or(RmeError::BackingFull)
    }

    fn release_slot_locked(guard: &mut EngineInner, slot_idx: usize) {
        if slot_idx < guard.journal.len() {
            guard.journal[slot_idx] = SlotJournalEntry::empty();
            let blk = slot_idx / (SUPERBLOCK_BLOCK_BYTES / JOURNAL_ENTRY_BYTES);
            if blk < guard.dirty_journal_blocks.len() {
                guard.dirty_journal_blocks[blk] = true;
            }
            guard.free_slots.push_back(slot_idx);
        }
    }

    fn commit_journal_entry_locked(guard: &mut EngineInner, slot_idx: usize, entry: SlotJournalEntry) {
        guard.journal[slot_idx] = entry;
        let blk = slot_idx / (SUPERBLOCK_BLOCK_BYTES / JOURNAL_ENTRY_BYTES);
        if blk < guard.dirty_journal_blocks.len() {
            guard.dirty_journal_blocks[blk] = true;
        }
    }

    fn write_journal_blocks_batch_locked(
        &self,
        guard: &mut EngineInner,
        blocks: &[usize],
    ) -> Result<(), RmeError> {
        if blocks.is_empty() {
            return Ok(());
        }
        let entries_per_block = SUPERBLOCK_BLOCK_BYTES / JOURNAL_ENTRY_BYTES;
        let sector = self.store.sector_size();
        let mut bufs: Vec<(u64, AlignedBuffer)> = Vec::with_capacity(blocks.len());
        for &blk in blocks {
            let mut jbuf = AlignedBuffer::new_zeroed(SUPERBLOCK_BLOCK_BYTES, sector);
            let start_slot = blk * entries_per_block;
            for i in 0..entries_per_block {
                let slot_idx = start_slot + i;
                if slot_idx >= guard.journal.len() {
                    break;
                }
                guard.journal[slot_idx]
                    .encode(&mut jbuf[i * JOURNAL_ENTRY_BYTES..(i + 1) * JOURNAL_ENTRY_BYTES]);
            }
            let off =
                (2 * SUPERBLOCK_BLOCK_BYTES as u64) + (blk as u64) * (SUPERBLOCK_BLOCK_BYTES as u64);
            bufs.push((off, jbuf));
        }
        let refs: Vec<(u64, &AlignedBuffer)> = bufs.iter().map(|(o, b)| (*o, b)).collect();
        self.store.write_batch(&refs)?;
        for &blk in blocks {
            if blk < guard.dirty_journal_blocks.len() {
                guard.dirty_journal_blocks[blk] = false;
            }
        }
        Ok(())
    }

    fn flush_journal_and_superblock_locked(&self, guard: &mut EngineInner) -> Result<(), RmeError> {
        for blk in 0..guard.dirty_journal_blocks.len() {
            if guard.dirty_journal_blocks[blk] {
                self.write_journal_block_locked(guard, blk)?;
                guard.dirty_journal_blocks[blk] = false;
            }
        }
        guard.superblock.generation = guard.generation;
        let mut sb_buf = AlignedBuffer::new_zeroed(SUPERBLOCK_BLOCK_BYTES, self.store.sector_size());
        guard.superblock.encode_block(&mut sb_buf);
        let sb_slot = (guard.superblock.generation % 2) * (SUPERBLOCK_BLOCK_BYTES as u64);
        self.store.write_aligned(sb_slot, &sb_buf)?;
        Ok(())
    }

    fn write_journal_block_locked(&self, guard: &EngineInner, blk: usize) -> Result<(), RmeError> {
        let entries_per_block = SUPERBLOCK_BLOCK_BYTES / JOURNAL_ENTRY_BYTES;
        let mut jbuf = AlignedBuffer::new_zeroed(SUPERBLOCK_BLOCK_BYTES, self.store.sector_size());
        let start_slot = blk * entries_per_block;
        for i in 0..entries_per_block {
            let slot_idx = start_slot + i;
            if slot_idx >= guard.journal.len() {
                break;
            }
            guard.journal[slot_idx].encode(&mut jbuf[i * JOURNAL_ENTRY_BYTES..(i + 1) * JOURNAL_ENTRY_BYTES]);
        }
        let off = (2 * SUPERBLOCK_BLOCK_BYTES as u64) + (blk as u64) * (SUPERBLOCK_BLOCK_BYTES as u64);
        self.store.write_aligned(off, &jbuf)?;
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RecoveryReport {
    pub superblock_generation: u64,
    pub recovered_pages: u64,
    pub corrupt_journal_entries: u64,
}

fn validate_config(config: &RmeConfig, sector_size: usize) -> Result<(), RmeError> {
    if config.page_size == 0 || !config.page_size.is_multiple_of(sector_size.max(SECTOR_ALIGNMENT)) {
        return Err(RmeError::InvalidConfig(format!(
            "page_size ({}) must be a non-zero multiple of sector alignment ({})",
            config.page_size,
            sector_size.max(SECTOR_ALIGNMENT)
        )));
    }
    if config.max_ram_pages == 0 {
        return Err(RmeError::InvalidConfig(
            "max_ram_pages must be at least 1".to_string(),
        ));
    }
    if config.evict_batch_size == 0 {
        return Err(RmeError::InvalidConfig(
            "evict_batch_size must be at least 1".to_string(),
        ));
    }
    Ok(())
}

fn compute_layout(capacity_bytes: u64, page_size: usize, sector_size: usize) -> Result<Superblock, RmeError> {
    let min_header = 3 * SUPERBLOCK_BLOCK_BYTES as u64;
    if capacity_bytes < min_header + page_size as u64 {
        return Err(RmeError::InvalidConfig(format!(
            "backing capacity ({capacity_bytes} B) too small for metadata + 1 page"
        )));
    }

    let entries_per_block = SUPERBLOCK_BLOCK_BYTES / JOURNAL_ENTRY_BYTES;
    // Iteratively converge on total_slots + journal_blocks aligned to page_size.
    let mut approx_slots = (capacity_bytes - min_header) / page_size as u64;
    let mut journal_blocks = approx_slots.div_ceil(entries_per_block as u64).max(1);
    let mut data_offset = align_up(
        2 * SUPERBLOCK_BLOCK_BYTES as u64 + journal_blocks * SUPERBLOCK_BLOCK_BYTES as u64,
        page_size as u64,
    );
    while data_offset + page_size as u64 <= capacity_bytes {
        let slots = (capacity_bytes - data_offset) / page_size as u64;
        let needed_jb = slots.div_ceil(entries_per_block as u64).max(1);
        if needed_jb <= journal_blocks {
            approx_slots = slots;
            break;
        }
        journal_blocks = needed_jb;
        data_offset = align_up(
            2 * SUPERBLOCK_BLOCK_BYTES as u64 + journal_blocks * SUPERBLOCK_BLOCK_BYTES as u64,
            page_size as u64,
        );
    }

    if approx_slots == 0 || data_offset + approx_slots * page_size as u64 > capacity_bytes {
        return Err(RmeError::InvalidConfig(
            "unable to fit data slots into reserved capacity".to_string(),
        ));
    }

    Ok(Superblock {
        version: FORMAT_VERSION,
        page_size: page_size as u32,
        sector_size: sector_size as u32,
        total_slots: approx_slots,
        generation: 1,
        journal_blocks,
        data_offset_bytes: data_offset,
    })
}

#[inline]
const fn align_up(value: u64, align: u64) -> u64 {
    let rem = value % align;
    if rem == 0 {
        value
    } else {
        value + (align - rem)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::MemoryBackingStore;

    fn make_pattern(seed: u64, len: usize) -> Vec<u8> {
        let mut out = vec![0u8; len];
        for (i, b) in out.iter_mut().enumerate() {
            *b = ((seed.wrapping_mul(31).wrapping_add(i as u64)) & 0xFF) as u8;
        }
        out
    }

    #[test]
    fn clock_and_lru_eviction_roundtrip() {
        for policy in [EvictionPolicyKind::Clock, EvictionPolicyKind::Lru] {
            let store = Arc::new(MemoryBackingStore::new(512 * 1024, 4096));
            let cfg = RmeConfig {
                page_size: 4096,
                max_ram_pages: 4,
                evict_batch_size: 2,
                eviction_policy: policy,
                compression: CompressionMode::FastLz,
                prefetch_window: 0,
            };
            let engine = RmeEngine::create_new(store, cfg).unwrap();

            for id in 0..16u64 {
                let data = make_pattern(id + 1, 4096);
                engine.write_page(id, &data).unwrap();
            }

            let stats = engine.telemetry();
            assert_eq!(stats.ram_resident_pages, 4);
            assert_eq!(stats.nvme_resident_pages, 12);
            assert!(stats.evictions >= 12);

            for id in 0..16u64 {
                let got = engine.read_page(id).unwrap();
                assert_eq!(got, make_pattern(id + 1, 4096));
            }
        }
    }

    #[test]
    fn pin_prevents_eviction_until_unpinned() {
        let store = Arc::new(MemoryBackingStore::new(256 * 1024, 4096));
        let cfg = RmeConfig {
            page_size: 4096,
            max_ram_pages: 2,
            evict_batch_size: 1,
            eviction_policy: EvictionPolicyKind::Clock,
            compression: CompressionMode::None,
            prefetch_window: 0,
        };
        let engine = RmeEngine::create_new(store, cfg).unwrap();
        engine.write_page(0, &make_pattern(10, 4096)).unwrap();
        engine.write_page(1, &make_pattern(20, 4096)).unwrap();
        engine.pin_page(0).unwrap();
        engine.pin_page(1).unwrap();

        let err = engine.write_page(2, &make_pattern(30, 4096)).unwrap_err();
        assert_eq!(err, RmeError::NoEvictableRamFrame);

        engine.unpin_page(1).unwrap();
        engine.write_page(2, &make_pattern(30, 4096)).unwrap();
        assert_eq!(engine.read_page(0).unwrap(), make_pattern(10, 4096));
    }

    #[test]
    fn detects_nvme_data_corruption_deterministically() {
        let store = Arc::new(MemoryBackingStore::new(256 * 1024, 4096));
        let cfg = RmeConfig {
            page_size: 4096,
            max_ram_pages: 1,
            evict_batch_size: 1,
            eviction_policy: EvictionPolicyKind::Clock,
            compression: CompressionMode::None,
            prefetch_window: 0,
        };
        let engine = RmeEngine::create_new(store.clone(), cfg).unwrap();
        engine.write_page(0, &make_pattern(42, 4096)).unwrap();
        // Force eviction of page 0 to NVMe slot 0.
        engine.write_page(1, &make_pattern(43, 4096)).unwrap();

        let data_offset = engine.inner.lock().unwrap().superblock.data_offset_bytes as usize;
        store.corrupt_byte(data_offset + 128);

        let err = engine.read_page(0).unwrap_err();
        assert!(matches!(err, RmeError::CorruptedPage { page_id: 0, .. }));
        assert_eq!(engine.telemetry().integrity_errors, 1);
    }

    #[test]
    fn recovers_flushed_pages_after_unexpected_termination() {
        let store = Arc::new(MemoryBackingStore::new(512 * 1024, 4096));
        let cfg = RmeConfig {
            page_size: 4096,
            max_ram_pages: 4,
            evict_batch_size: 2,
            eviction_policy: EvictionPolicyKind::Lru,
            compression: CompressionMode::FastLz,
            prefetch_window: 0,
        };

        {
            let engine = RmeEngine::create_new(store.clone(), cfg.clone()).unwrap();
            for id in 0..10u64 {
                engine.write_page(id, &make_pattern(id + 7, 4096)).unwrap();
            }
            engine.flush().unwrap();
            // Drop without explicit shutdown call (simulating process termination after flush).
        }

        let (recovered, report) = RmeEngine::recover(store, cfg).unwrap();
        assert_eq!(report.recovered_pages, 10);
        assert_eq!(report.corrupt_journal_entries, 0);
        for id in 0..10u64 {
            assert_eq!(recovered.read_page(id).unwrap(), make_pattern(id + 7, 4096));
        }
    }

    #[test]
    fn detects_nvme_space_exhaustion_and_io_faults() {
        let store = Arc::new(MemoryBackingStore::new(64 * 1024, 4096));
        let cfg = RmeConfig {
            page_size: 4096,
            max_ram_pages: 1,
            evict_batch_size: 1,
            eviction_policy: EvictionPolicyKind::Clock,
            compression: CompressionMode::None,
            prefetch_window: 0,
        };
        let engine = RmeEngine::create_new(store.clone(), cfg).unwrap();
        let slots = engine.max_nvme_slots();
        for id in 0..=slots {
            engine.write_page(id, &make_pattern(id, 4096)).unwrap();
        }
        // One more eviction exceeds NVMe slot capacity.
        let err = engine.write_page(slots + 1, &make_pattern(999, 4096)).unwrap_err();
        assert_eq!(err, RmeError::BackingFull);

        // Read fault injection.
        store.fail_reads.store(true, Ordering::Relaxed);
        let read_err = engine.read_page(0).unwrap_err();
        assert!(matches!(read_err, RmeError::Storage(_)));
    }

    #[test]
    fn compression_handles_zero_and_structured_pages() {
        let zeros = vec![0u8; 65536];
        let c0 = compress_page(&zeros, CompressionMode::FastLz, 4096);
        assert!(c0.data.len() <= 8);
        assert_eq!(decompress_page(&c0.data, c0.codec_id, 65536).unwrap(), zeros);

        let mut repeated = Vec::with_capacity(65536);
        for i in 0..65536 {
            repeated.push((i % 64) as u8);
        }
        let c1 = compress_page(&repeated, CompressionMode::FastLz, 4096);
        assert!(c1.data.len() < repeated.len() / 2);
        assert_eq!(decompress_page(&c1.data, c1.codec_id, 65536).unwrap(), repeated);
    }

    #[test]
    fn batched_eviction_and_64k_partial_sector_io() {
        let store = Arc::new(MemoryBackingStore::new(4 * 1024 * 1024, 4096));
        let cfg = RmeConfig {
            page_size: 65536,
            max_ram_pages: 8,
            evict_batch_size: 4,
            eviction_policy: EvictionPolicyKind::Clock,
            compression: CompressionMode::FastLz,
            prefetch_window: 2,
        };
        let engine = RmeEngine::create_new(store.clone(), cfg).unwrap();

        // Write 24 compressible 64 KiB pages (1.5 MiB logical).
        let mut compressible = vec![0u8; 65536];
        for id in 0..24u64 {
            for (i, b) in compressible.iter_mut().enumerate() {
                *b = ((id as usize + (i % 16)) & 0xFF) as u8;
            }
            engine.write_page(id, &compressible).unwrap();
        }

        let snap = engine.telemetry();
        // Partial-sector compressed writes should consume significantly less NVMe bandwidth than 16 * 64 KiB.
        assert!(snap.evictions >= 16);
        assert!(snap.compression_ratio() > 2.0);
        assert!(snap.nvme_bytes_written < 16 * 65536);

        // Sequential reads should trigger opportunistic cold prefetching.
        for id in 0..24u64 {
            let got = engine.read_page(id).unwrap();
            let mut expected = vec![0u8; 65536];
            for (i, b) in expected.iter_mut().enumerate() {
                *b = ((id as usize + (i % 16)) & 0xFF) as u8;
            }
            assert_eq!(got, expected);
        }
        assert!(engine.telemetry().prefetches_issued > 0);
    }
}
