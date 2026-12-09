---
name: rme-performance-testing
description: >-
  Design and execute reproducible Windows 11 benchmarks comparing physical RAM, RME user-mode engine,
  and OS memory-mapped/file I/O across latency, IOPS, throughput, CPU, and failure modes. Use when benchmarking RME.
---

# RME Performance Testing & Benchmarking

## Objective

Measure real, reproducible performance metrics on target hardware (comparing Physical RAM, RME User-Mode Engine, and OS `CreateFileMapping`/page-cache baselines) without fabricating or extrapolating numbers.

## When to Use

- Running latency, throughput, IOPS, cache-hit-rate, CPU, or working-set RAM benchmarks.
- Executing fault-injection and stress suites (disk full, read/write error, crash recovery, overload spikes).

## Technical Procedures

1. **Controlled Comparison Baselines**:
   - **Baseline 1 (Physical RAM)**: In-memory `Vec<u8>` / `VirtualAlloc` sequential and random 4K/64K access within physical RAM.
   - **Baseline 2 (Windows File Mapping / OS Page Cache)**: `CreateFileMappingW` + `MapViewOfFile` on the same NVMe volume.
   - **Target (RME Engine)**: Unbuffered/async NVMe backing + bounded RAM cache (e.g., 25% hot RAM / 75% NVMe working set) with `CLOCK` eviction, with and without compression.
2. **Metrics Captured**:
   - Read/Write Throughput (MB/s), 4K/64K Random & Sequential IOPS.
   - Latency percentiles (`p50`, `p95`, `p99`, `max` in microseconds via `QueryPerformanceCounter` / `Instant`).
   - Cache hit ratio, total NVMe bytes written (write amplification factor), process working set RSS, and CPU time (`GetProcessTimes`).
3. **Fault & Stress Scenarios**:
   - Simulate and measure: quota/space exhaustion, corrupted page checksums, unexpected process termination + WAL recovery, concurrent multi-thread spikes, and non-NVMe fallback warnings.

## Validation Criteria

- Every published benchmark report records exact hardware specs (CPU, RAM, NVMe model, OS build), dataset size, cache budget, and raw command output.
- Benchmarks run against real files and real timers; no synthetic sleep-based or mocked numbers are reported as real NVMe results.

## Restrictions & Errors to Avoid

- Never extrapolate small-cache results to claim linear scaling without measuring.
- Never compare OS-cached file writes (dirty RAM pages) to unbuffered NVMe writes without labeling OS file-cache effects clearly.
- Never overwrite production user data during stress tests; run benchmarks in isolated temporary directories and clean up afterward.
