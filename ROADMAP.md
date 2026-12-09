# REA Memory Expansion (RME) Roadmap

> **Project Status:** Experimental Research Prototype (`v0.1.0-alpha.1`)  
> **Primary Repository:** `https://github.com/caiorichardson/RME`

---

## Phase 1 — Research, Architecture & Safe User-Mode Prototype (Current)

- [x] Host, toolchain, and REA ecosystem audit ([audit-report.md](docs/audit-report.md))
- [x] Comparative evaluation of Architectures A, B, and C ([architecture.md](docs/architecture.md), [ADRs](docs/adr/))
- [x] `rme-core`: Bounded RAM cache, `CLOCK`/`LRU` eviction, pin/unpin, pure-Rust `FastLz` compression, stride prefetcher, CRC32C integrity, double-buffered superblock + journal crash recovery
- [x] `rme-storage-win32`: NVMe bus detection, free-space headroom protection (15% minimum margin), unbuffered sector-aligned `FILE_FLAG_OVERLAPPED | FILE_FLAG_NO_BUFFERING` + IOCP backing store
- [x] `rme-bench` & `rme-cli`: Reproducible benchmark suite and Portuguese (PT-BR) diagnostic panel

## Phase 2 — High-Concurrency I/O & C/C++ Interoperability (Completed)

- [x] **Batched Eviction & Partial-Sector I/O:** Multi-page `write_batch` eviction reducing journal write amplification + partial-sector transfers on compressed `64 KiB` pages
- [x] **Windows 11 `IoRing` Backend (`CreateIoRing` / `SubmitIoRing`):** Runtime-probed submission/completion ring backend (`Win32IoRingBackingStore` + `Win32BestStore`) with automatic IOCP fallback
- [x] **C ABI Crate (`rme-ffi`):** Stable `extern "C"` header ([rme.h](crates/rme-ffi/include/rme.h)) validated with an MSVC C consumer (`c_smoke_test.c`)
- [x] **Virtual Address Arena Prototype (`RmeVirtualArena`):** Controlled single-process `VirtualAlloc(MEM_RESERVE)` + `MEM_DECOMMIT` + Vectored Exception Handler demand-paging arena benchmarked against explicit handle APIs

## Phase 3 — Desktop UI (PT-BR) & Reversible Installer (Completed — Host Validated)

- [x] **Modern PT-BR Desktop Control Panel (`rme-ui`):** Native Windows 11 dark-mode Win32 GUI displaying RAM, NVMe volume selection, capacity reservation, cache hit rate, throughput, latency, integrity alerts, and diagnostic JSON export
- [x] **Reversible Windows 11 Installer & Uninstaller (`rme-setup`):** Per-user `%LOCALAPPDATA%\RME` installer/uninstaller with compatibility verification, 15% headroom guard, zero auto-activation, manifest-tracked removal, and `verify-vm-lifecycle.ps1`
- [ ] **External Windows 11 VM Snapshot Matrix:** Execute `scripts/verify-vm-lifecycle.ps1` inside an isolated clean-snapshot Windows 11 VM for external release validation

## Phase 4 — Exploratory Virtualization Research (Architecture B)

- [ ] **WHP (`WinHvPlatform.dll`) Guest Backing Study:** Isolated prototype evaluating `WHvMapGpaRange` / `WHvUnmapGpaRange` dirty-page tracking and guest-VM memory overcommitment inside a controlled VM
- [ ] **Architecture C Documentation:** Continued read-only documentation of Windows Memory Manager behavior (`MemCompression`, `pagefile.sys`) with strict prohibition against undocumented kernel modification
