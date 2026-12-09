---
name: rme-security-validation
description: >-
  Verify Windows 11 security posture, privilege boundaries, reversible installation/uninstallation,
  data corruption protection, and threat-model compliance for RME. Use before releases or security-sensitive edits.
---

# RME Security & Reversibility Validation

## Objective

Guarantee that RME preserves Windows 11 platform security (Secure Boot, Defender, VBS, HVCI), operates least-privilege by default, protects stored page data against corruption/leakage, and uninstalls without leaving residual artifacts.

## When to Use

- Reviewing any code that touches filesystem paths, Win32 privileges, IPC/FFI boundaries, installers, or crash recovery.
- Running pre-release security audits (`SECURITY.md` threat model alignment).

## Technical Procedures

1. **Windows 11 Security Posture Check**:
   - Verify VBS/HVCI (`Win32_DeviceGuard`), Secure Boot state (`Confirm-SecureBootUEFI` when applicable), and Windows Defender remain untouched before and after RME runs.
2. **Least-Privilege & Reversibility Audit**:
   - Confirm core engine execution requires zero Administrator privileges.
   - Audit backing file creation, lockfiles, temp/WAL artifacts, and verify clean removal deletes 100% of RME-created files with zero registry/service/driver leftovers.
3. **Data Integrity & Threat Modeling**:
   - Review page buffer zeroing on free/evict/drop (preventing stale plaintext page leakage across allocations or on backing-file teardown).
   - Inject synthetic bit-flips and truncated writes in backing files to verify checksum failure detection (`Corrupted` / `IntegrityError`) rather than silent stale data return.
   - Audit `Cargo.lock` / crate dependencies for minimal attack surface and `unsafe` block invariants (`// SAFETY:` comments required on every `unsafe` block).

## Validation Criteria

- Zero unauthorized `unsafe` blocks lacking documented invariants.
- Corruption injection tests deterministically catch flipped bytes and truncated metadata headers.
- Clean teardown leaves zero residual RME files, tasks, services, or registry keys.

## Restrictions & Errors to Avoid

- Never declare "zero risk" in documentation or UI alerts.
- Never ask users to disable Defender, SmartScreen, Secure Boot, or Memory Integrity.
- Never leave sensitive unzeroed page files behind after explicit backing-store deletion.
