# Security Policy — REA Memory Expansion (RME)

## Security & Platform Integrity Principles

RME is designed from the ground up to explore NVMe-backed memory expansion **without weakening Windows 11 platform security**.

### Non-Negotiable Safety Guarantees

1. **No Kernel Tampering:** The current user-mode engine (`rme-core` / `rme-storage-win32`) runs entirely in unprivileged user space. No unsigned drivers, no PatchGuard bypasses, no `MmPfnDatabase` manipulation.
2. **Preserves Windows 11 Security Posture:** RME never requests or performs disabling of:
   - Secure Boot
   - Windows Defender / SmartScreen
   - Virtualization-Based Security (VBS)
   - Memory Integrity (HVCI)
3. **No Boot or System File Changes:** RME never edits `bcdedit`, UEFI NVRAM, `pagefile.sys`, or Windows system binaries.
4. **No Destructive Disk I/O:** RME never opens `\\.\PhysicalDriveN` for raw sector writes, never partitions or formats drives, and enforces a minimum **15% free volume headroom** before reserving a regular NTFS backing file.
5. **Memory & Storage Scrubbing:** Freed `AlignedBuffer` frames are explicitly zeroed via `write_volatile` on drop to reduce stale heap leakage. Page payloads written to NVMe are protected by Castagnoli CRC32C checksums and generation-stamped journal entries.

### Honest Risk Disclosure (We Never Claim "Zero Risk")

- **Confidentiality at Rest:** In `v0.1.0-alpha.1`, page payloads stored inside a user-mode `.rme` backing file are **not encrypted** at rest by RME itself (relying on NTFS/BitLocker if enabled on the host volume). Do not place unencrypted secrets into experimental RME pools on untrusted shared storage.
- **NVMe Wear (TBW):** High eviction churn writes to flash storage. RME exposes cumulative `nvme_bytes_written` and optional `FastLz` compression to measure and reduce write amplification, but sustained heavy workloads consume SSD endurance.
- **Crash Boundary:** Committed pages flushed via `flush()` or completed evictions survive unexpected termination via the double-buffered superblock and journal; in-flight dirty RAM pages that were never flushed are lost on power loss/SIGKILL.

## Reporting a Vulnerability

If you discover a memory safety bug, data corruption edge case, path traversal issue, or privilege boundary defect:

1. **Do not** open a public issue with exploit details before triage.
2. Report privately to the maintainer via GitHub Security Advisories at:
   `https://github.com/caiorichardson/RME/security/advisories/new`
3. Include affected commit/version, reproduction steps, and observed vs. expected behavior.
