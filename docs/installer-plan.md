# RME Windows 11 Installer & Uninstaller Plan (Phase 3 Design)

**Status:** Design Specification (Not yet built — awaiting Phase 2 stabilization and Windows 11 VM snapshot testing)

---

## 1. Design Philosophy: 100% Reversible, User-Scoped First

The future RME Windows 11 installer must behave like a transparent, reversible user-space tool—never modifying boot configuration, Windows system files, `pagefile.sys`, or kernel state.

## 2. Planned Installation Flow

1. **Compatibility & Pre-Flight Check (Read-Only):**
   - Verify Windows 11 x86-64 (Build >= 22621).
   - Detect physical RAM (`GlobalMemoryStatusEx`), available NVMe devices (`BusType = NVMe`, `SeekPenalty = false`), and active security posture (VBS / HVCI / Defender status — display as *compatible*, never prompt to disable!).
   - Warn explicitly if only SATA/USB/HDD drives are present.
2. **Explicit Device & Capacity Selection:**
   - User selects target volume and desired experimental reservation (e.g., 16 GiB / 32 GiB).
   - Enforce a hard **>= 15% free volume headroom** rule so Windows OS/system volume stability is never jeopardized.
   - Require explicit confirmation before creating the backing directory/file.
   - **No Auto-Activation:** Experimental features remain disabled until the user explicitly starts a session in the Control Panel.
3. **Target Install Scope (Per-User Default):**
   - Default install path: `%LOCALAPPDATA%\RME\` (no Administrator prompt required).
   - Optional MSIX / signed InnoSetup or WiX v4 user-scoped installer; zero system-wide DLLs or kernel drivers.
4. **Operation Logging & Diagnostics:**
   - Every installation, reservation, resize, deactivation, and removal step appends to `%LOCALAPPDATA%\RME\logs\operations.log`.
   - One-click **Diagnostic Bundle Export** (`.json`/`.txt` excluding user page payloads) for issue reporting.

## 3. Planned Uninstallation & Recovery Flow

1. **Clean Teardown:**
   - Gracefully flush or close any active RME control panel process.
   - Delete only RME-owned artifacts: binaries under `%LOCALAPPDATA%\RME\`, user-confirmed `.rme` backing files, shortcuts, and the single HKCU uninstall/settings registry key.
   - Never touch unrelated user files, `pagefile.sys`, `bcdedit`, or Windows services.
2. **VM Snapshot Verification Matrix (Required Before Any Public Installer Release):**
   - Execute inside an isolated **Windows 11 VM with clean snapshots** covering:
     1. Clean install + first launch
     2. Upgrade over previous version
     3. Feature deactivation without uninstall
     4. Full uninstall + reboot
     5. Unexpected crash / power-off recovery
     6. Post-uninstall audit confirming **0 residual files**, **0 orphaned services**, **0 orphaned drivers**, and intact Windows Defender / VBS / HVCI / Secure Boot state.
