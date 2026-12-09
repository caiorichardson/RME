---
name: rme-repository-audit
description: >-
  Audit the RME repository, host environment, available toolchains, and external REA components
  before modifying code or planning changes. Use at session start or before any major refactor.
---

# RME Repository & Environment Audit

## Objective

Establish verifiable ground truth about the RME workspace, Git state, local hardware (RAM, NVMe drives, Windows 11 security features), installed compilers/SDKs, and any reusable REA components before writing code.

## When to Use

- At the start of a new RME engineering phase or session.
- Before modifying core crates, build scripts, or documentation.
- When verifying hardware or Windows 11 compatibility assumptions on a new machine.

## Technical Procedures

1. **Git & Workspace State**:
   - Run `git status`, `git branch -a`, `git log -n 5 --oneline`, and `git remote -v` inside the RME repo.
   - Record SHA-256 hashes (`Get-FileHash -Algorithm SHA256`) of critical manifests, lockfiles, and binary outputs before structural edits.
2. **REA Component Audit**:
   - Distinguish between the `rea` MCP/CLI reverse-engineering toolkit (`rea-agents`) and any separate local workspaces (e.g., `rea-native-recompiler`).
   - Read `Cargo.toml` / source headers directly before claiming a component is reusable; never assume cross-project compatibility.
3. **Host Hardware & OS Inspection (Read-Only)**:
   - Query OS build via `Win32_OperatingSystem`, physical DIMMs via `Win32_PhysicalMemory`, and storage bus types (`BusType = NVMe`) via `MSFT_PhysicalDisk`.
   - Query VBS and HVCI status via `root\Microsoft\Windows\DeviceGuard` (`Win32_DeviceGuard`).
4. **Toolchain Inventory**:
   - Verify exact versions of `rustc`, `cargo`, `clippy`, `git`, MSVC Build Tools (`vcvars64.bat`), Windows SDK, and WDK (note explicitly if WDK is absent).

## Validation Criteria

- Every reported file path, tool version, hardware spec, and Git ref comes directly from observed command output in the current session.
- Missing tools (e.g., WDK, `cl.exe` off PATH) and unprivileged CIM access errors are documented explicitly rather than guessed.

## Restrictions & Errors to Avoid

- Do not assume `rea-native-recompiler` or unrelated scratch projects are part of RME.
- Do not modify files outside the RME workspace during an audit.
- Do not extrapolate hardware capabilities (e.g., SMART wear or Hyper-V features) when unprivileged queries return access-denied errors.
