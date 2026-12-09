# REA Memory Expansion (RME)

[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](LICENSE)
[![Platform: Windows 11](https://img.shields.io/badge/Platform-Windows%2011%20x64-0078D4.svg)](#requirements)
[![Status: Experimental Alpha](https://img.shields.io/badge/Status-Experimental%20v0.1.0--alpha.1-orange.svg)](#limitations)

> **Language:** English | [Português (Brasil)](README.pt-BR.md)

**REA Memory Expansion (RME)** is an open-source systems research project for **Windows 11** exploring how high-speed **NVMe storage** can operate as a safe, bounded, measurable cold-page storage tier beneath physical RAM.

---

## Motivation

The rising cost of DDR4 and DDR5 memory makes hardware RAM upgrades inaccessible for many users, even though modern PCs frequently already contain fast PCIe NVMe SSDs with hundreds of gigabytes of unused capacity.

RME exists to investigate practical, safe, and measurable ways to leverage existing NVMe hardware as a **tiered page storage layer**—democratizing capacity for memory-intensive workloads without hardware illusions or dangerous OS tampering.

---

## What RME Is (and Is Not)

> [!IMPORTANT]
> **Scientific Honesty:**  
> - NVMe flash is **not** DDR4/DDR5 DRAM. Its latency is orders of magnitude slower (~32–64 µs vs. ~70 ns).  
> - RME does **not** add physical RAM modules to your motherboard.  
> - RME does **not** spoof SMBIOS, WMI, BIOS, or Windows Task Manager RAM capacity.  
> - In its current `v0.1.0-alpha.1` user-mode phase, RME does **not** transparently expand global RAM for arbitrary unmodified `.exe` applications; workloads interact with the RME engine API.

---

## Architecture

After auditing three architectural candidates ([docs/architecture.md](docs/architecture.md)) and formalizing Architecture Decision Records ([docs/adr/](docs/adr/)), RME selected **Architecture A — User-Mode Tiered Memory Engine** implemented in **Rust**:

| Crate | Purpose |
| :--- | :--- |
| [`rme-core`](crates/rme-core) | OS-agnostic tiered page engine: bounded RAM cache, batched `CLOCK`/`LRU` eviction, pin/unpin, `FastLz` partial-sector compression, stride prefetcher, Castagnoli `CRC32C` integrity, and double-buffered superblock + journal crash recovery |
| [`rme-storage-win32`](crates/rme-storage-win32) | Windows 11 hardware probes, runtime-probed **`CreateIoRing`** + **IOCP** unbuffered aligned backing stores (`Win32BestStore`), and single-process **`RmeVirtualArena`** (`VirtualAlloc` + VEH demand paging) |
| [`rme-ffi`](crates/rme-ffi) | C/C++ ABI library (`cdylib` / `staticlib`) and [`rme.h`](crates/rme-ffi/include/rme.h) |
| [`rme-ui`](crates/rme-ui) | Native Windows 11 dark-mode PT-BR graphical control panel & diagnostic exporter |
| [`rme-setup`](crates/rme-setup) | Per-user reversible graphical/CLI installer, deactivator & zero-residue uninstaller |
| [`rme-bench`](crates/rme-bench) | Reproducible benchmark suite comparing Physical RAM, Windows `CreateFileMappingW`, IOCP, `IoRing`, `64K FastLz`, and `RmeVirtualArena` |
| [`rme-cli`](crates/rme-cli) | Brazilian Portuguese (`PT-BR`) diagnostic and controlled prototype CLI |

### Why User-Mode First (vs. Virtualization or Kernel Drivers)?
- **100% Compatible with Windows 11 Security:** Runs cleanly with **Secure Boot**, **Windows Defender**, **VBS**, and **HVCI (Memory Integrity)** enabled.
- **Unprivileged by Default:** Requires zero Administrator privileges for core execution and benchmarks.
- **100% Reversible:** Deleting the RME directory and `.rme` backing file leaves zero drivers, zero services, and zero boot/registry artifacts.

---

## Measured Prototype Performance (`Phase 2`)

Measured on Windows 11 Pro Build `26300` (AMD Ryzen 7 5700X, 16 GiB DDR4-2667, `CT1000P3SSD8` 1 TB NVMe, 32 MiB working set / 8 MiB RME RAM cache):

- **RME (Windows 11 `IoRing`, Batched=32, 4 KiB Raw):** `80.97 MB/s` seq write | `45.60 MB/s` seq read | `11,059 IOPS` 4K random read (`p50 = 64 µs`, `p95 = 64 µs`), `69.03%` cache hit (`468 ms` CPU).
- **RME (Windows 11 `IoRing`, Batched=16, 64 KiB `FastLz` Partial-Sector):** **`288.88 MB/s` seq write | `288.40 MB/s` seq read**, `6.13 MiB` NVMe written (`6.41×` compression ratio).
- **RME (`RmeVirtualArena` VEH, 64 KiB windows, 16M/4M hot):** `236.87 MB/s` seq write | `289.57 MB/s` seq read (`512` VEH page faults handled).
- **C ABI (`c_smoke_test.c`) & Safety Checks:** Passed MSVC `cl.exe` FFI test, superblock/journal crash recovery (`32/32` pages), checksum corruption detection, and disk-headroom guard.

Full numbers and baselines are documented in [docs/benchmarks.md](docs/benchmarks.md).

---

## Requirements

- **OS:** Windows 11 (64-bit, Build 22621+ recommended; tested on Build 26300)
- **Storage:** NVMe SSD recommended (SATA/HDD triggers explicit performance warning) with at least 15% free volume headroom
- **Build Toolchain:** Rust (`rustc` / `cargo` 2024 edition) + Visual Studio Build Tools 2022 & Windows 11 SDK (MSVC linker)

---

## Build, Test & Run

```powershell
# Clone repository
git clone https://github.com/caiorichardson/RME.git
cd RME

# Run static checks and all unit/integration tests
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace

# Run read-only system & NVMe diagnostics (PT-BR CLI, reserves nothing on disk)
cargo run --release -p rme-cli

# Run controlled prototype (explicitly confirms temporary 32 MiB reservation and cleans up)
cargo run --release -p rme-cli -- --reserve-mb 32 --ram-cache-mb 8 --confirm-reserve

# Launch PT-BR graphical control panel or reversible installer
cargo run --release -p rme-ui
cargo run --release -p rme-setup

# Verify clean install -> upgrade -> deactivate -> zero-residue uninstall lifecycle
powershell -ExecutionPolicy Bypass -File scripts/verify-vm-lifecycle.ps1

# Run reproducible benchmarks
cargo run --release -p rme-bench -- --dataset-mb 32 --ram-cache-mb 8
```

---

## Installation & Uninstallation

- **Current Alpha (`v0.1.0-alpha.1`):** Portable build from source. No system installation, services, or drivers are registered.
- **To Uninstall:** Delete the cloned `RME` directory and run `rme-cli --cleanup` (if a manual backing file path was created). Zero Windows files, BCD entries, or `pagefile.sys` settings are modified.
- **Planned Graphical Installer:** See [docs/installer-plan.md](docs/installer-plan.md) (scheduled for Phase 3 after Windows 11 VM snapshot testing).

---

## Security

RME enforces strict platform safety guarantees—never disabling Secure Boot, Defender, VBS, or HVCI, and never writing raw physical disk sectors. Read [SECURITY.md](SECURITY.md) for the complete threat model and honest risk disclosures.

---

## Limitations

1. Explicit user-mode API only (no transparent OS-wide RAM expansion in Phase 1).
2. Unbuffered `QD1` single-page eviction currently incurs a `~2×` metadata write overhead (tracked for Phase 2 batched eviction + `CreateIoRing`).
3. NVMe SMART temperature/wear counters are marked unavailable under unprivileged Windows tokens rather than demanding elevation.
4. Backing files are not encrypted by RME itself (rely on BitLocker/NTFS EFS if storing sensitive data).

---

## Contributing

Contributions grounded in real systems engineering, reproducible tests, and Windows 11 safety are welcome! Please read [CONTRIBUTING.md](CONTRIBUTING.md) and [ROADMAP.md](ROADMAP.md) before opening a pull request.

## License

Licensed under the [MIT License](LICENSE).
