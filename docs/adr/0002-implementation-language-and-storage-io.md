# ADR-0002: Implementation Language (Rust) and NVMe Storage I/O Path

- **Date:** 2026-12-09
- **Status:** Accepted
- **Deciders:** RME Systems & Storage Engineering

## Context

The user-mode memory engine requires strict memory-safety invariants across concurrent page-table lookups, aligned buffer allocations (`FILE_FLAG_NO_BUFFERING`), asynchronous Win32 I/O (`OVERLAPPED` / IOCP / `CreateIoRing`), and crash-recovery metadata parsing—while maintaining low CPU overhead and clean C/C++ interoperability.

On the target workstation, `rustc 1.100.1` (`stable-x86_64-pc-windows-msvc`), `cargo`, and VS 2022 Build Tools + Windows SDK `10.1.26100` are installed.

## Decision

1. **Primary Language — Rust (2024 edition):** Implement `rme-core`, `rme-storage-win32`, `rme-cli`, and `rme-bench` in Rust using `windows-sys` for direct, zero-overhead Win32 API calls. Provide a clean C ABI crate (`rme-ffi`) in later phases so C/C++ applications can link against RME cleanly.
2. **Primary NVMe I/O Path — `FILE_FLAG_OVERLAPPED` + `FILE_FLAG_NO_BUFFERING` + IOCP:** Use sector/page-aligned (`4096`-byte) unbuffered asynchronous file I/O managed via Windows I/O Completion Ports (`CreateIoCompletionPort` / `GetQueuedCompletionStatusEx`) as the universal baseline, avoiding OS file-cache double-buffering.
3. **Windows 11 `IoRing` Path:** Probe `QueryIoRingCapabilities` at runtime as an optional future fast-path rather than a hard requirement, ensuring compatibility across all Windows 11 builds.

## Consequences

### Positive
- Ownership and borrow checking eliminate dangling page references across concurrent eviction and I/O threads; `unsafe` is isolated to Win32 FFI and aligned page buffer boundaries with documented `// SAFETY:` invariants.
- Unbuffered I/O yields honest NVMe measurements rather than measuring Windows System File Cache RAM hits.
- Minimal external crate footprint reduces supply-chain risk and compile times.

### Negative / Trade-offs
- Unbuffered I/O mandates strict 4 KiB sector alignment for memory buffers, file offsets, and transfer sizes.
- Any C++ UI/DirectStorage consumer must go through the C ABI boundary (`extern "C"`).
