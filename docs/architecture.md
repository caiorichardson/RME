# RME Architecture Analysis & Design

**Status:** Experimental Research Prototype (Phase 1)  
**Target OS:** Windows 11 (x86-64, Build 22621+ / verified on Build 26300)  
**Repository:** `https://github.com/caiorichardson/RME`

---

## 1. Problem Statement & Core Principle

Physical DDR4/DDR5 RAM upgrades have become disproportionately expensive on many consumer systems, while modern NVMe SSDs offer multi-gigabyte-per-second sequential bandwidth and hundreds of thousands of random IOPS at a fraction of the cost per gigabyte.

**REA Memory Expansion (RME)** researches how NVMe storage can act as an **explicit, measurable, bounded cold-page tier** beneath a fixed physical RAM cache.

> [!IMPORTANT]
> **What RME Is NOT:**  
> NVMe flash is **not** DDR4/DDR5 DRAM. RME does **not** add physical DIMMs, does **not** spoof SMBIOS/WMI/Task Manager RAM totals, and does **not** turn an NVMe SSD into transparent global system RAM for unmodified Windows processes in its user-mode phase.

---

## 2. Host & Windows 11 Baseline Observed

The initial architecture evaluation was anchored on a real Windows 11 workstation:
- **OS:** Microsoft Windows 11 Pro `10.0.26300` (Build 26300)
- **CPU:** AMD Ryzen 7 5700X (8C / 16T, `VirtualizationFirmwareEnabled = True`, `HypervisorPresent = True`)
- **Physical RAM:** 16 GiB DDR4-2667 (2× 8 GiB Kingston DIMMs)
- **NVMe Device:** `CT1000P3SSD8` (1 TB NVMe SSD, `BusType = NVMe`, `HealthStatus = Healthy`)
- **Security Posture (`Win32_DeviceGuard`):** VBS Running (`2`), HVCI / Memory Integrity Running (`{2}`)
- **Verified Exports:** `KernelBase.dll` exports `CreateIoRing`, `QueryIoRingCapabilities`, `SubmitIoRing`, `VirtualAlloc2`, `AllocateUserPhysicalPages2`; `WinHvPlatform.dll` exports `WHvCreatePartition`, `WHvMapGpaRange2`, `WHvUnmapGpaRange`, `WHvQueryGpaRangeDirtyBitmap`.

---

## 3. Comparative Evaluation of the Three Architectures

### Architecture A — RME User-Mode Memory Engine

A user-space tiered page storage engine (`rme-core` + `rme-storage-win32`) that manages a bounded hot cache in physical RAM and spills evicted cold pages asynchronously to a pre-reserved, sector-aligned NVMe backing file.

- **Key Mechanisms:** `VirtualAlloc` / aligned heap frames in RAM; `CLOCK` and `LRU` eviction policies; `FILE_FLAG_OVERLAPPED` + `FILE_FLAG_NO_BUFFERING` + IOCP (with future runtime-probed Windows 11 `CreateIoRing` path); optional fast page compression; per-page CRC32C/checksum verification; write-ahead slot metadata journal for crash recovery; stride-based prefetching.
- **Limitation:** Applications must use the RME API (or C ABI / future virtual-address placeholder fault handler) explicitly; it does not globally expand RAM for arbitrary third-party `.exe` processes.

### Architecture B — RME Virtualization Engine (Hypervisor / WHP)

Using Windows Hypervisor Platform (`WHvMapGpaRange` / `WHvUnmapGpaRange`) or QEMU WHPX / Hyper-V to back a guest VM's physical address space (GPA) from NVMe-backed host paging.

- **Key Findings:**
  - Native **Hyper-V** does **not** provide an arbitrary API to present NVMe blocks as physical guest DIMMs; Hyper-V *Smart Paging* is strictly scoped to VM boot/restart transitions when host memory is temporarily constrained, and intentionally avoids continuous runtime swapping to prevent severe guest OS stalls.
  - A custom VMM built on **WHP (`WinHvPlatform.dll`)** can map/unmap GPA ranges (`WHvMapGpaRange` / `WHvUnmapGpaRange`) and trap guest page accesses via `WHvRunVpExitReasonMemoryAccess` (Intel EPT / AMD NPT).
  - However, every cold-page access triggers a **VM Exit** to user-mode VMM, plus NVMe roundtrip latency, plus full VMM device emulation requirements (virtio, ACPI, UEFI). It only benefits workloads running *inside a guest VM*, not native Windows 11 desktop applications.

### Architecture C — RME Kernel Research

Researching documented Windows Kernel Memory Manager (`Mm*`), WDF/KMDF drivers, `DMA_ADAPTER` / IOMMU, and `pagefile.sys` / Memory Compression internals.

- **Key Findings:**
  - Windows 11 already compresses cold private pages in RAM (`MemCompression`) and pages overflow to `C:\pagefile.sys` on NVMe via the Modified Page Writer.
  - Documented WDK DDIs do **not** permit injecting synthetic physical frames into `MmPfnDatabase` or spoofing DIMM capacity. Modifying undocumented kernel structures triggers **Kernel Patch Protection (PatchGuard)** and violates **HVCI**.
  - On Windows 11 with **VBS + HVCI active** (verified running on this host) and Secure Boot, loading any kernel driver requires an **EV Code Signing Certificate + Microsoft Hardware Dev Center attestation/WHQL signing**, making kernel-mode experimentation high-risk and impractical for early open-source distribution.

### Comparison Matrix

| Criterion | Arch A: User-Mode Engine | Arch B: Virtualization (WHP/VM) | Arch C: Kernel Driver Research |
| :--- | :--- | :--- | :--- |
| **Technical Feasibility** | **High** (100% documented Win32) | **Medium** (Guest VMs only; full VMM needed) | **Low** (No documented PFN/RAM-extension DDI) |
| **Throughput** | **High** (Batched async NVMe, 4K/64K aligned) | **Medium-Low** (VM exit penalty on faults) | **High** (In-kernel, but duplicates OS `pagefile.sys`) |
| **Hot-Hit Latency** | **~50–150 ns** (RAM cache hit + lock) | **~50–150 ns** (EPT/NPT hit) | **Native RAM** |
| **Cold-Miss Latency** | **~40–250 µs** (NVMe + syscall) | **~80–500 µs+** (VM exit + VMM + NVMe) | **~40–200 µs** (Kernel page fault) |
| **Windows 11 Compatibility** | **Full** (Works with VBS, HVCI, Secure Boot) | **Partial** (Requires Hyper-V/WHP enabled; guest only) | **Restricted** (Blocked without EV/WHQL signing under HVCI) |
| **Security & Integrity** | **Maximum** (No privileges required) | **High** (Hypervisor isolated, complex TCB) | **High Risk** (BSOD, PatchGuard, attack surface) |
| **Reversibility** | **100%** (Delete user files) | **High** (Delete VM/VMM files) | **Low** (Requires driver uninstall / reboot) |
| **Implementation Complexity** | **Low–Medium** | **Very High** | **Extreme** |
| **CPU Consumption** | **Low–Medium** (Async IOCP / optional compression) | **High** (VM exit handling + emulation) | **Low** (Direct interrupts) |
| **NVMe Wear Control** | **Explicit** (Compression + dirty coalescing + byte counters) | **Harder** (Guest writes opaque without dirty bitmaps) | **Managed by OS MM** |
| **Open Source Distribution** | **Easy** (Standard binary / crate / MSIX) | **Hard** (Large VMM + guest images) | **Very Hard** (EV cert + WHQL fees + WDK) |

---

## 4. Selected Architecture: Architecture A (Modular Tiered Engine)

RME selects **Architecture A** as its primary engineering path, structured into decoupled Rust crates:

```text
+-------------------------------------------------------------------+
|  rme-cli / rme-bench / (future rme-ui PT-BR + C ABI)              |
+-------------------------------------------------------------------+
|  rme-core (Tiered Page Engine)                                    |
|   ├── PageTable (Logical PageId -> RamResident | NvmeResident)    |
|   ├── RamPool (Aligned 4K/64K Frames + Pin/Unpin Refcounts)       |
|   ├── EvictionPolicy (CLOCK & LRU + Hit/Miss/Evict Telemetry)     |
|   ├── Compression (Fast LZ4-style pure-Rust codec + raw fallback) |
|   ├── Prefetcher (Sequential stride detector)                     |
|   └── Integrity (CRC32C checksums + WAL slot recovery journal)    |
+-------------------------------------------------------------------+
|  rme-storage-win32 (NVMe & OS Hardware Abstraction)               |
|   ├── DeviceProbe (BusType=NVMe, SeekPenalty, Sector Alignment)   |
|   ├── AsyncFileStore (OVERLAPPED + NO_BUFFERING + IOCP)           |
|   └── IoRingProbe (Runtime probe for Windows 11 IoRing support)   |
+-------------------------------------------------------------------+
```

### Key Design Properties

1. **Unbuffered Aligned NVMe I/O (`FILE_FLAG_NO_BUFFERING` + `FILE_FLAG_OVERLAPPED` + IOCP):** Avoids polluting the Windows System File Cache with double-buffered cold pages, giving truthful, measurable NVMe latency and throughput.
2. **Data Integrity & Crash Recovery:** Every slot written to the NVMe backing file includes a 64-byte aligned slot header (or dedicated metadata table + slot payload) protected by CRC32C checksums and generation numbers. Unexpected termination invalidates uncommitted slots without corrupting prior committed generations.
3. **Zeroing & Privacy:** Evicted/freed RAM frames are explicitly zeroed when released so stale application data does not leak across logical page allocations.
4. **Wear Mitigation:** Compression skips expansion if savings are below threshold (`< 12.5%`), dirty flags prevent rewriting unmodified clean pages on eviction, and cumulative bytes written are exposed live to telemetry.
