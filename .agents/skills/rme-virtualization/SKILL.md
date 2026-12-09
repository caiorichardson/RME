---
name: rme-virtualization
description: >-
  Evaluate hypervisor-based memory expansion architectures on Windows 11 (WHP, Hyper-V, QEMU WHPX,
  AMD NPT/Intel EPT, ballooning, and GPA backing). Use when researching Architecture B or VM test setups.
---

# RME Virtualization & Hypervisor Research

## Objective

Assess what is genuinely feasible with Windows 11 virtualization stacks (Hyper-V, Windows Hypervisor Platform `WHP`, QEMU/WHPX) for NVMe-backed guest memory, and manage safe Windows 11 VM test environments.

## When to Use

- Researching Architecture B (hypervisor-managed guest physical memory overcommitment/backing).
- Designing VM-based installation/uninstallation verification matrices for Windows 11 guests.

## Technical Procedures

1. **WHP & EPT/NPT Feasibility Analysis**:
   - Inspect WHP APIs (`WHvCreatePartition`, `WHvMapGpaRange`, `WHvUnmapGpaRange`, `WHvQueryGpaRangeDirtyBitmap`, `WHvRunVpExitReasonMemoryAccess`).
   - Measure the cost of VM exits on cold GPA faults vs. host-managed `VirtualAlloc` + NVMe pager threads.
2. **Hyper-V & QEMU Capabilities Audit**:
   - Document Hyper-V Dynamic Memory and Smart Paging limitations (Smart Paging is restricted to VM boot/restart transitions, not general runtime NVMe RAM extension).
   - Verify host virtualization state (`VirtualizationFirmwareEnabled`, `HypervisorPresent`, VBS coexistence with WHP/Nested Virtualization).
3. **VM Snapshot Test Matrix**:
   - Define clean-snapshot checkpoints before testing any future installer, elevated service, or driver research inside an isolated Windows 11 VM.

## Validation Criteria

- Architectural claims cite exact WHP functions, Hyper-V behaviors, and observed host CPU/VBS flags.
- Latency overhead of EPT/NPT VM exits + NVMe roundtrip is clearly contrasted against native RAM and user-mode engine paths.

## Restrictions & Errors to Avoid

- Never claim Hyper-V natively exposes NVMe storage as physical guest DIMMs.
- Never disable VBS/HVCI on the host workstation just to run an unverified nested hypervisor experiment.
- Never test experimental kernel or boot-time software outside an isolated VM with snapshots.
