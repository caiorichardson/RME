---
name: rme-windows-internals
description: >-
  Research and apply documented Windows 11 Memory Manager, VirtualAlloc2, AWE, I/O, and
  kernel-boundary interfaces safely. Use when evaluating Win32/NT APIs or Windows 11 internals for RME.
---

# RME Windows 11 Internals Research

## Objective

Analyze documented Windows 11 user-mode and kernel-mode memory/storage interfaces to determine exact capabilities, privilege requirements, and safety boundaries without violating Windows security guarantees.

## When to Use

- Evaluating Win32 memory APIs (`VirtualAlloc2`, `MEM_RESERVE_PLACEHOLDER`, `CreateFileMapping`, `MapViewOfFile`, `AllocateUserPhysicalPages`).
- Investigating Windows 11 Memory Compression, `pagefile.sys` behavior, or kernel-mode driver feasibility (`KMDF`, `Mm*`, `DMA`, `IOMMU`).
- Verifying compatibility with VBS, HVCI, and PatchGuard.

## Technical Procedures

1. **User-Mode Virtual Memory Mapping**:
   - Evaluate `VirtualAlloc2` placeholders (`MEM_RESERVE_PLACEHOLDER`, `MEM_REPLACE_PLACEHOLDER`) and section mappings (`CreateFileMappingW` / `MapViewOfFile3`) for virtual address reservation vs. explicit backing control.
   - Verify whether Vectored Exception Handling (`AddVectoredExceptionHandler`) + `PAGE_NOACCESS` / `PAGE_GUARD` can trap cold page faults safely inside a single process, and measure trap overhead vs. explicit handle APIs.
2. **Kernel Boundary Assessment (Read-Only Research)**:
   - Document why `MmPfnDatabase` and internal PFN lists are protected by PatchGuard and inaccessible via documented WDK DDIs.
   - Document HVCI (`Code Integrity`) and EV/WHQL signing requirements before any kernel component is even considered.
3. **Privilege & Compatibility Verification**:
   - Test every proposed Win32 API under a standard non-elevated user token first (e.g., `SeLockMemoryPrivilege` is NOT granted to standard users by default, limiting AWE).

## Validation Criteria

- Every API cited is verified against Windows SDK `10.1.26100` / `windows-sys` signatures or Microsoft Learn documentation.
- Privilege requirements (`SeLockMemoryPrivilege`, Administrator, HVCI signing) are explicitly recorded per API.

## Restrictions & Errors to Avoid

- Never implement undocumented kernel hooks, SSDT/IDT patches, or PFN list manipulation.
- Never assume `AllocateUserPhysicalPages` works for unprivileged users or allows page aliasing.
- Never alter `pagefile.sys` or BCD settings on the host machine.
