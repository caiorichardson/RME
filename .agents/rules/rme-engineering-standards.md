---
description: Permanent engineering, Windows 11 safety, and architectural integrity rules for REA Memory Expansion (RME).
---

# RME Engineering & Windows 11 Safety Standards

These rules are mandatory for all contributors and AI agents working in the **REA Memory Expansion (RME)** repository (`https://github.com/caiorichardson/RME`).

## 1. Truthfulness & Scientific Integrity

1. **No Fake RAM Claims**: Never claim that RME adds physical DDR4/DDR5 RAM, modifies motherboard hardware capacity, or turns an NVMe SSD into DRAM. Always distinguish **physical RAM**, **Windows virtual memory / commit**, and **RME tiered NVMe page storage**.
2. **No Telemetry or System Spoofing**: Never falsify SMBIOS tables, WMI responses, ACPI tables, or Task Manager memory metrics.
3. **No Fabricated Benchmarks or Features**: Never simulate benchmark numbers, invent unexecuted test passes, or document experimental/planned prototypes as production-ready features.

## 2. Windows 11 Security & Reversibility (Hard Prohibitions)

Every RME component must remain fully reversible and preserve Windows 11 security boundaries:

1. **NEVER disable or weaken** Secure Boot, Windows Defender, Memory Integrity (HVCI), Virtualization-Based Security (VBS), or Kernel Patch Protection (PatchGuard).
2. **NEVER modify** the Windows bootloader, BCD (`bcdedit`), firmware/BIOS/UEFI NVRAM, or original Windows system binaries.
3. **NEVER manipulate undocumented kernel structures**, such as `MmPfnDatabase`, `EPROCESS`, or kernel syscall/page-fault hooks.
4. **NEVER alter `pagefile.sys`** or global Windows Memory Manager registry settings without explicit documented necessity and explicit user authorization.
5. **NEVER perform destructive disk operations**: never partition, format, raw-write physical drive sectors (`\\.\PhysicalDriveN`), or overwrite user partitions. Store backing data strictly in regular, user-confirmed files or isolated non-destructive test paths.
6. **NEVER install drivers or elevated services without explicit consent** and compliance with Windows 11 driver signing (EV + Microsoft attestation/WHQL under HVCI).
7. **Unprivileged by Default**: Core user-mode engine, tests, and benchmarks must run without Administrator privileges. Any future feature needing elevation must explain why, prompt for explicit consent, and remain cleanly removable with zero orphaned files, tasks, services, or drivers.

## 3. Architectural Change Control

1. **ADR Required**: Any change to the chosen architecture (User-Mode Memory Engine vs. Virtualization vs. Kernel Research), on-disk backing format, or security model requires an Architecture Decision Record in `docs/adr/` before implementation.
2. **Repository Isolation**: Never modify external repositories (including `rea-native-recompiler` or host REA installations) as a side effect of RME work.
3. **No Blind Overwrites or Remote Pushes**: Audit existing files and Git state before editing. Never execute `git push`, `git push --force`, or release publication without explicit owner authorization.
4. **Modular Code**: Keep memory cache, eviction policy, compression, NVMe async I/O, integrity/recovery, telemetry, and UI in separate, testable modules/crates. Do not pull unnecessary third-party dependencies.
