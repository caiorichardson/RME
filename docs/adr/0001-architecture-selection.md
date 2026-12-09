# ADR-0001: Selection of User-Mode Tiered Memory Engine (Architecture A)

- **Date:** 2026-12-09
- **Status:** Accepted
- **Deciders:** RME Systems Architecture Team

## Context

RME aims to research using NVMe SSDs as an additional page storage tier on Windows 11 to expand usable capacity for memory-intensive workloads without purchasing additional DDR4/DDR5 DIMMs. Three architectural directions were evaluated:
1. **Architecture A:** User-mode tiered memory engine managing a bounded RAM working set and an async NVMe backing store.
2. **Architecture B:** Hypervisor-backed guest physical memory overcommitment via Windows Hypervisor Platform (`WHvMapGpaRange` / `WHvUnmapGpaRange`) or QEMU/WHPX.
3. **Architecture C:** Windows kernel-mode driver research (`KMDF`, `Mm*`, `DMA`/`IOMMU`).

Host inspection confirmed Windows 11 Pro Build `26300` runs with **VBS** and **HVCI (Memory Integrity)** active (`SecurityServicesRunning = {2}`), and without a WDK installation or EV/WHQL signing infrastructure.

## Decision

Adopt **Architecture A (User-Mode Tiered Memory Engine)** as the primary implementation architecture for RME Phase 1 and Phase 2.

Keep **Architecture B** documented as a future Phase 3 virtualization research track (inside isolated VMs), and keep **Architecture C** strictly confined to read-only Windows Memory Manager documentation without kernel-mode hooks or unsigned drivers.

## Consequences

### Positive
- Runs unprivileged on standard Windows 11 systems without disabling Secure Boot, VBS, HVCI, or Defender.
- 100% reversible: removing RME deletes user-space files with zero residual drivers, services, or boot modifications.
- Enables deterministic, reproducible benchmarking of `CLOCK`/`LRU`, compression, prefetching, and async NVMe I/O against standard RAM and `CreateFileMapping`.

### Negative / Trade-offs
- Does not transparently expand system RAM for unmodified third-party applications; target workloads must integrate the RME API (or future C ABI / `VirtualAlloc2` arena wrappers).
- Incurs user-to-kernel syscall transitions on NVMe page faults.
