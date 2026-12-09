# ADR-0004: Batched Eviction, Partial-Sector I/O, Windows 11 IoRing, VEH Arena, and C ABI

- **Date:** 2026-12-09
- **Status:** Accepted
- **Deciders:** RME Systems, Storage & FFI Engineering

## Context

Phase 1 benchmarks (`v0.1.0-alpha.1`) on `CT1000P3SSD8` revealed three measurable bottlenecks:
1. Single-page synchronous eviction (`QD1`) wrote one data page plus one 4 KiB journal sector per evicted frame (`2×` write amplification, `45.88 MB/s` sequential write).
2. `FastLz` could not cross a 4096-byte sector savings threshold on non-zero 4 KiB pages, adding scan CPU overhead without reducing NVMe bytes written.
3. Host diagnostics confirmed `IoRing v400` is natively exported by `KernelBase.dll` on Windows 11 Build `26300`, enabling single-syscall batched submissions (`SubmitIoRing`).

## Decision

1. **Batched Eviction (`evict_batch_size`):** Evict cold frames in batches via `BackingStore::write_batch`, flushing affected journal blocks once per batch instead of once per evicted frame.
2. **Partial-Sector Aligned I/O + 64 KiB Compression Path:** Align NVMe payload transfers up to `sector_size` (`4096` B) rather than reading/writing the full `page_size` slot when compressed payloads are smaller (`64 KiB` pages), while skipping `FastLz` scanning when `page_size <= sector_size`.
3. **Windows 11 `CreateIoRing` Backend (`Win32IoRingBackingStore`):** Resolve `KernelBase.dll` `ioringapi.h` symbols dynamically at runtime (`IORING_VERSION_3`/`4`) and select `IoRing` via `Win32BestStore` with automatic fallback to `Win32AsyncBackingStore` (IOCP).
4. **Controlled Single-Process Virtual Arena (`RmeVirtualArena`):** Provide a single-process `VirtualAlloc(MEM_RESERVE)` + `MEM_DECOMMIT` + `AddVectoredExceptionHandler` demand-paging arena for direct comparison against explicit `RmeEngine` calls.
5. **C/C++ Interoperability (`rme-ffi` / `rme.h`):** Expose an `extern "C"` ABI (`cdylib` + `staticlib`) with explicit error codes and thread-local `rme_last_error`.

## Consequences

- Multi-queue batched NVMe writes and partial-sector compressed transfers substantially increase throughput and lower NVMe NAND wear on 64 KiB workloads.
- `RmeVirtualArena` remains explicitly scoped to a single process and carries Windows exception-dispatch latency on cold faults, documented transparently alongside explicit handle-API benchmarks.
