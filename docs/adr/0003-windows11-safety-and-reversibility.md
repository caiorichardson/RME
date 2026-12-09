# ADR-0003: Windows 11 Security, Privilege Boundaries, and Reversibility

- **Date:** 2026-12-09
- **Status:** Accepted
- **Deciders:** RME Security & Open Source Maintenance

## Context

Experimental memory/storage tools on Windows often resort to disabling HVCI, loading test-signed drivers, modifying `bcdedit`, resizing `pagefile.sys`, or writing raw disk sectors—causing boot failures, security degradation, or unrecoverable data loss.

## Decision

Adopt a **Zero-System-Tampering Policy** across all RME releases:
1. RME core engines, benchmarks, and diagnostics operate **without Administrator privileges** by default.
2. No component may alter Secure Boot, Windows Defender, VBS, HVCI, `bcdedit`, UEFI NVRAM, `pagefile.sys`, or raw physical disk devices (`\\.\PhysicalDriveN`).
3. Backing stores are regular, explicitly bounded NTFS files created only after explicit user confirmation of path, device type, and reserved size, preserving a minimum 15% free volume margin.
4. Every operation that reserves disk space or tears down an active store must be logged and 100% reversible by deleting RME's own backing/journal files.
5. Whenever an unprivileged query (such as `MSFT_StorageReliabilityCounter` SMART wear/temperature on some Windows 11 configurations) returns access denied, RME reports `"Unavailable without elevation"` instead of demanding elevation or faking values.

## Consequences

### Positive
- Safe to evaluate on real developer and user Windows 11 machines with VBS/HVCI active.
- Zero risk of bricking Windows boot or leaving orphaned kernel drivers/services.

### Negative / Trade-offs
- Certain hardware telemetry fields (raw NVMe SMART temperature/wear via WMI/IOCTL) may be unavailable under standard non-admin tokens and must be marked `unavailable` in telemetry and UI.
