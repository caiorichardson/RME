---
name: rme-memory-engine
description: >-
  Design, implement, and verify the RME user-mode tiered memory engine (page table, RAM cache,
  eviction policies, compression, prefetching, checksums, and crash recovery). Use when coding core engine crates.
---

# RME User-Mode Memory Engine

## Objective

Build a deterministic, thread-safe, crash-resilient user-mode tiered page engine that keeps hot pages in a bounded physical RAM pool and spills cold pages asynchronously to an NVMe backing file.

## When to Use

- Designing or modifying RME page descriptors, virtual page tables, RAM cache pools, eviction policies (`CLOCK` / `LRU`), compression codecs, or WAL/integrity verification.

## Technical Procedures

1. **Tiered Page Lifecycle**:
   - Maintain a lock-sharded or atomic Page Table mapping logical `PageId` to state (`RamResident`, `NvmeResident`, `InFlightWrite`, `InFlightRead`, `Corrupted`).
   - Enforce a strict `max_ram_pages` budget; trigger eviction before admitting new resident pages when capacity is reached.
2. **Eviction & Admission Policies**:
   - Implement `CLOCK` (second-chance reference bit) as the low-overhead default and `LRU` for comparison, tracking hit/miss/eviction counters.
   - Support pin/unpin reference counts so pages actively accessed by callers cannot be evicted mid-read/write.
3. **Data Integrity & Crash Recovery**:
   - Compute a fast checksum (e.g., CRC32C or XXH3/FNV-seeded + verified CRC32) on every page before write and verify on every readback.
   - Maintain an append/checkpointed slot metadata journal with magic, version, generation counter, and header checksum so unexpected termination cleanly detects incomplete writes.
4. **Compression & Prefetching**:
   - Compress cold pages before NVMe write only when compressed size saves at least one alignment quantum (e.g., >= 12.5% reduction); otherwise store raw to save CPU.
   - Track sequential access strides to issue non-blocking prefetch hints for `N+1..N+k` cold pages.

## Validation Criteria

- Zero silent data corruption across randomized read/write/evict/reload stress tests and simulated dirty-shutdown recovery tests.
- All pin/unpin invariants hold under concurrent multi-threaded access without deadlocks.

## Restrictions & Errors to Avoid

- Never expose raw dangling pointers across eviction boundaries; return scoped guard/lease handles or copy-out buffers.
- Never mix page-table locking with blocking NVMe I/O under the same mutex.
- Never report compressed or NVMe-backed capacity as physical DDR RAM.
