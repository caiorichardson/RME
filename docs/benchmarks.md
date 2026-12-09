# RME Benchmark Report (`Phase 2`)

**Test Date:** 2026-12-09  
**Command:** `target\release\rme-bench.exe --dataset-mb 32 --ram-cache-mb 8`  
**Privileges:** Standard non-elevated user token

## 1. Test Environment (Observed)

- **OS:** Microsoft Windows 11 Pro `10.0.26300` (Build 26300), VBS + HVCI Active
- **CPU:** AMD Ryzen 7 5700X (8C / 16T)
- **Physical RAM:** 15.93 GiB total (2× 8 GiB Kingston DDR4-2667), 6.79 GiB available during run
- **NVMe Device:** `CT1000P3SSD8` (1 TB NVMe SSD, Volume `C:\`, 512 B logical sector, `SeekPenalty = false`, `IoRing = true (v400)`)
- **Workload:** 32 MiB dataset with RME hot RAM budget capped at 8 MiB (and 16 MiB virtual / 4 MiB hot for `RmeVirtualArena`)

## 2. Measured Phase 2 Results

| Configuration | Seq Write | Seq Read | Rand Read | CPU Time | NVMe Written | Comp Ratio | Cache Hit |
| :--- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| **1. Physical RAM (`Vec<u8>`, 4K)** | 5,493.09 MB/s | 365,296.80 MB/s | 305,671,642 IOPS | 0 ms | 0 MiB | — | — |
| **2. Windows `CreateFileMappingW`** | 2,507.44 MB/s | 368,239.36 MB/s | 379,259,259 IOPS | 15 ms | 0 MiB (OS Page Cache) | — | — |
| **3. RME IOCP (Batched=32, 4K Raw)** | 74.49 MB/s | 44.86 MB/s | 11,007 IOPS | 610 ms | 33.20 MiB | 1.00× | 69.03% |
| **4. RME Windows 11 `IoRing` (Batched=32, 4K Raw)** | 80.97 MB/s | 45.60 MB/s | 11,059 IOPS | 468 ms | 33.20 MiB | 1.00× | 69.03% |
| **5. RME `IoRing` (Batched=16, 64K FastLz Partial-Sector)** | **288.88 MB/s** | **288.40 MB/s** | 4,406 IOPS (64K) | **203 ms** | **6.13 MiB** | **6.41×** | 50.98% |
| **6. RME `RmeVirtualArena` (VEH, 64K, 16M/4M hot)** | 236.87 MB/s | 289.57 MB/s | N/A | 78 ms | — | — | 512 VEH faults |

### Latency & Verification Details

- **4K `IoRing` NVMe Read Latency:** `p50 = 64 µs`, `p95 = 64 µs`, `p99 = 64 µs`.
- **64K `IoRing` + `FastLz` NVMe Read Latency:** `p50 = 64 µs`, `p95 = 128 µs`, `p99 = 128 µs`.
- **C ABI Consumer (`c_smoke_test.c` compiled with MSVC `cl.exe`):** `PASS` (`pages=12`, `evictions=20`, `nvme_written=86016 B`, `integrity_errors=0`).
- **Crash Recovery, Headroom Guard & Teardown:** All `PASS` with zero leftover temp files.

## 3. Phase 1 → Phase 2 Measured Gains

1. **Batched Eviction (`32` pages):** Cut 4K NVMe write amplification from `56.45 MiB` (Phase 1) down to `33.20 MiB` and boosted 4K sequential write from `45.88 MB/s` to `74.49 MB/s` (IOCP) and `80.97 MB/s` (`IoRing`).
2. **Windows 11 `CreateIoRing`:** Reduced CPU time on the identical 4K workload from `610 ms` (IOCP) to `468 ms` (`-23.3%` vs. IOCP, `-50%` vs. Phase 1).
3. **64 KiB `FastLz` + Partial-Sector Transfers:** Increased sequential throughput to **`288.88 MB/s` write / `288.40 MB/s` read** (`6.3×` faster write vs. Phase 1) while cutting NVMe bytes written from `56.45 MiB` down to **`6.13 MiB`** (`9.2×` wear reduction on compressible data).
4. **Opportunistic Stride Prefetching:** Lifted 4K sequential+random workload cache hit rate from `2.49%` (Phase 1) to `69.03%` (`99.93%` on pure sequential `rme-cli` readback).
5. **Single-Process `RmeVirtualArena` (VEH):** Achieved `236.87 MB/s` write and `289.57 MB/s` read across 64 KiB virtual windows with 512 transparent page-fault transitions handled cleanly in user space.
