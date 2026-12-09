---
name: rme-nvme-research
description: >-
  Research, detect, and optimize Windows 11 NVMe storage paths (Overlapped/IOCP, unbuffered aligned I/O,
  IoRing, DirectStorage, device capability detection, and wear mitigation). Use when building or tuning RME storage backends.
---

# RME NVMe Storage Research & I/O Backends

## Objective

Verify target storage hardware (NVMe vs. SATA SSD vs. HDD), implement high-throughput/low-latency asynchronous Win32 file I/O backends, and monitor/minimize NVMe NAND write amplification.

## When to Use

- Detecting NVMe devices, sector sizes, seek penalty, and free space on Windows 11.
- Implementing or benchmarking `FILE_FLAG_OVERLAPPED` + IOCP, `FILE_FLAG_NO_BUFFERING`, `CreateIoRing`, or DirectStorage backends.
- Designing space reservation and write-amplification mitigation strategies.

## Technical Procedures

1. **Device Verification (Non-Destructive)**:
   - Query `IOCTL_STORAGE_QUERY_PROPERTY` (`StorageDeviceProperty` for `BusTypeNvme` = 17, `StorageAccessAlignmentProperty` for physical sector alignment, and `StorageDeviceSeekPenaltyProperty`) or read-only WMI `MSFT_PhysicalDisk`.
   - Reject or clearly warn when a user selects an HDD (`BusType` != NVMe or seek penalty present) or a volume with insufficient free margin (enforce >= 15% free volume headroom).
2. **Aligned Asynchronous I/O (`FILE_FLAG_NO_BUFFERING`)**:
   - Query `GetDiskFreeSpaceW` / alignment properties to enforce buffer address, file offset, and transfer length alignment (4096-byte page/sector multiples) using aligned Rust allocators (`std::alloc::Layout`).
   - Pair `FILE_FLAG_OVERLAPPED` with `CreateIoCompletionPort` (`GetQueuedCompletionStatusEx`) for batched async completions without Windows File Cache double-buffering.
3. **Windows 11 I/O Ring & DirectStorage Evaluation**:
   - Probe `QueryIoRingCapabilities` / `IsIoRingOpSupported` at runtime on Windows 11 builds before using `CreateIoRing`; fall back gracefully to IOCP when unavailable.
   - Evaluate DirectStorage only for read-heavy GPU/asset streaming paths (note: DirectStorage is read-focused and does not replace bidirectional page-eviction writes).
4. **Wear & Space Protection**:
   - Pre-allocate bounded backing files explicitly via `SetFileInformationByHandle` (`FileEndOfFileInfo`) or `SetFileValidData` (only if privileged, otherwise zero-filled or sparse-safe sequential init) after user confirmation.
   - Track cumulative bytes written per session to estimate DWPD impact; support optional compression and dirty-page coalescing to cut writes.

## Validation Criteria

- Aligned `FILE_FLAG_NO_BUFFERING` + `OVERLAPPED` reads/writes succeed with zero `ERROR_INVALID_PARAMETER` on Windows 11 NTFS.
- Non-NVMe devices are accurately distinguished and flagged; SMART/health unavailability under non-admin tokens is handled gracefully without crashing.

## Restrictions & Errors to Avoid

- Never open `\\.\PhysicalDriveN` for raw sector writes or bypass NTFS filesystems.
- Never format, shrink, or repartition NVMe volumes.
- Never mask `ERROR_DISK_FULL` or silent write truncation; surface I/O errors immediately to the engine.
