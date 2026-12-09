# Changelog

All notable changes to **REA Memory Expansion (RME)** are documented in this file.

The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [0.3.0-alpha.1] - 2026-12-09

### Added
- **PT-BR Graphical Control Panel (`rme-ui`):** Native Windows 11 dark-mode Win32 dashboard showing physical RAM, NVMe volume/bus detection, cache hit rate, throughput, latency percentiles, integrity errors, transparency warnings, and `--diagnostic-json` export.
- **Reversible User-Space Installer & Uninstaller (`rme-setup`):** Graphical & CLI installer targeting `%LOCALAPPDATA%\RME` without admin privileges, with explicit confirmation, zero auto-activation, manifest-tracked zero-residue uninstallation, and `scripts/verify-vm-lifecycle.ps1`.
- **Storage Enumeration & OS Build Check (`rme-storage-win32`):** Added `enumerate_storage_volumes()` and `ntdll!RtlGetVersion` `query_windows_build()`.

## [0.2.0-alpha.1] - 2026-12-09

### Added / Changed
- **Batched Eviction & Partial-Sector I/O (`rme-core`):** Added `evict_batch_size` multi-page eviction via `write_batch`, partial-sector aligned reads/writes for compressed payloads, and opportunistic stride prefetching (`69.03%` hit rate on mixed bench, `99.93%` on sequential `rme-cli`).
- **Windows 11 `CreateIoRing` Backend (`rme-storage-win32`):** Added `Win32IoRingBackingStore` dynamically bound to `KernelBase.dll` (`IORING_VERSION_3`/`4`) and `Win32BestStore` with automatic IOCP fallback (`288.88 MB/s` seq write, `6.13 MiB` NVMe written for `32 MiB` 64K `FastLz` workload).
- **Single-Process Virtual Arena (`rme-storage-win32`):** Added `RmeVirtualArena` using `VirtualAlloc(MEM_RESERVE)` + `MEM_DECOMMIT` + VEH demand paging (`236.87 MB/s` write, `289.57 MB/s` read).
- **C/C++ ABI (`rme-ffi`):** Added `cdylib`/`staticlib` crate and `crates/rme-ffi/include/rme.h`, verified with MSVC `cl.exe` (`examples/c_smoke_test.c`).
- **ADR-0004:** Documented batched eviction, partial-sector I/O, `IoRing`, VEH arena, and C ABI decisions.

## [0.1.0-alpha.1] - 2026-12-09

### Added
- **Governance & Agent Tooling:** `.agents/rules/rme-engineering-standards.md` and 8 specialized skills under `.agents/skills/`.
- **Architecture & ADRs:** Comprehensive research comparison (`docs/architecture.md`), host/REA audit (`docs/audit-report.md`), installer plan (`docs/installer-plan.md`), and ADRs `0001`–`0003`.
- **`rme-core`:**
  - 4 KiB `AlignedBuffer` with volatile zeroing on `Drop`.
  - Pure-Rust Castagnoli `crc32c` + double-buffered `Superblock` and 32-byte `SlotJournalEntry` metadata for crash recovery.
  - Pure-Rust `FastLz` + zero-page compression with automatic raw fallback.
  - Pin-aware `ClockTracker` and `LruTracker` eviction policies.
  - Sequential `StridePrefetcher` and logarithmic `LatencyHistogram` (`p50`/`p95`/`p99`).
- **`rme-storage-win32`:**
  - Read-only `GlobalMemoryStatusEx`, `GetDiskFreeSpaceExW`, `IOCTL_STORAGE_QUERY_PROPERTY` (`BusType`, `SeekPenalty`), and runtime `QueryIoRingCapabilities` probing.
  - `Win32AsyncBackingStore` using `FILE_FLAG_OVERLAPPED | FILE_FLAG_NO_BUFFERING` + `CreateIoCompletionPort` with 15% volume free-space headroom enforcement.
  - `WindowsFileMappingBaseline` (`CreateFileMappingW`) for controlled benchmarking.
- **`rme-bench` & `rme-cli`:**
  - Reproducible benchmark suite comparing Physical RAM, Windows File Mapping, and RME User-Mode Engine + crash recovery & headroom tests.
  - Brazilian Portuguese (`PT-BR`) diagnostic & experimental control CLI.
- **Repository Documentation:** `README.md`, `README.pt-BR.md`, `ROADMAP.md`, `CONTRIBUTING.md`, `SECURITY.md`, and MIT `LICENSE`.
