# Contributing to REA Memory Expansion (RME)

Thank you for your interest in contributing to **RME** (`https://github.com/caiorichardson/RME`)!

Because RME explores operating-system memory tiers, high-performance NVMe I/O, and Windows 11 internals, we hold all contributions to strict technical, safety, and scientific standards.

## Mandatory Ground Rules

1. **Read the Standards First:** Review [.agents/rules/rme-engineering-standards.md](.agents/rules/rme-engineering-standards.md) and [SECURITY.md](SECURITY.md) before writing code.
2. **Never Compromise Windows 11 Security:** Pull requests that disable Secure Boot, VBS, HVCI, or Defender, modify `bcdedit` / `pagefile.sys`, or inject undocumented kernel hooks (`MmPfnDatabase`, PatchGuard bypasses) will be rejected immediately.
3. **Truthfulness Over Hype:** Never present NVMe storage as physical DDR4/DDR5 RAM, never spoof SMBIOS/WMI/Task Manager memory values, and never submit fabricated benchmark data.
4. **License Compatibility:** RME is licensed under the **MIT License**. Only introduce dependencies under compatible permissive licenses (e.g., `MIT`, `Apache-2.0`, `BSD-3-Clause`, `ISC`, `Zlib`).

## Development Workflow

### Prerequisites
- Windows 11 (x86-64)
- Rust toolchain (`rustc` / `cargo`, 2024 edition) + `clippy`
- Visual Studio Build Tools 2022 + Windows SDK (for MSVC linker)

### Local Verification Checklist

Before opening a pull request, run:

```powershell
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo run --release -p rme-bench -- --dataset-mb 32 --ram-cache-mb 8
```

### Pull Request Expectations
- Keep modules focused and decoupled (`rme-core` must remain OS-agnostic and cleanly testable).
- Document every `unsafe` block with an explicit `// SAFETY:` comment explaining the upheld invariants.
- Any architectural shift or on-disk format change requires a new ADR in `docs/adr/`.
- Include hardware specs (CPU, RAM, NVMe model, Windows 11 build) alongside any benchmark numbers you report.
