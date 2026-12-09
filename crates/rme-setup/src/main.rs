//! `rme-setup` — Instalador e Desinstalador Reversível (PT-BR) do REA Memory Expansion (RME).
//!
//! Opera em espaço de usuário (`%LOCALAPPDATA%\RME`) sem privilégios administrativos,
//! sem alterações de boot/BCD, sem modificação de `pagefile.sys` e sem drivers não assinados.

use rme_storage_win32::Win32BestStore;
use rme_storage_win32::async_store::MIN_FREE_HEADROOM_PERCENT;
use rme_storage_win32::probe::{
    StorageBusKind, StorageProbeReport, WindowsBuildInfo, enumerate_storage_volumes,
    query_system_memory, query_windows_build,
};
use std::cell::RefCell;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};
use windows_sys::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Dwm::DwmSetWindowAttribute;
use windows_sys::Win32::Graphics::Gdi::{
    BeginPaint, CreateFontW, CreatePen, CreateSolidBrush, DeleteObject, DrawTextW, EndPaint,
    FillRect, InvalidateRect, PAINTSTRUCT, PS_SOLID, Rectangle, SelectObject, SetBkMode,
    SetTextColor, TRANSPARENT,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Registry::{
    HKEY_CURRENT_USER, KEY_WRITE, REG_OPTION_NON_VOLATILE, REG_SZ, RegCloseKey, RegCreateKeyExW,
    RegDeleteTreeW, RegSetValueExW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    BM_GETCHECK, BS_AUTOCHECKBOX, BS_PUSHBUTTON, CB_ADDSTRING, CB_GETCURSEL, CB_SETCURSEL,
    CBS_DROPDOWNLIST, CreateWindowExW, DefWindowProcW, DispatchMessageW, GetClientRect,
    GetMessageW, IDC_ARROW, LoadCursorW, MB_ICONINFORMATION, MB_ICONWARNING, MB_OK, MSG,
    MessageBoxW, PostQuitMessage, RegisterClassExW, SW_SHOW, SendMessageW, ShowWindow,
    TranslateMessage, WM_COMMAND, WM_CREATE, WM_DESTROY, WM_PAINT, WNDCLASSEXW, WS_CHILD,
    WS_OVERLAPPEDWINDOW, WS_TABSTOP, WS_VISIBLE,
};

const BINARIES_TO_STAGE: [&str; 5] = [
    "rme-ui.exe",
    "rme-cli.exe",
    "rme-bench.exe",
    "rme-setup.exe",
    "rme_ffi.dll",
];

const UNINSTALL_REG_SUBKEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Uninstall\RME";
const CAPACITY_CHOICES_MB: [u64; 4] = [64, 256, 1024, 4096];

#[derive(Clone, Debug)]
pub struct InstallPlan {
    pub install_dir: PathBuf,
    pub source_dir: PathBuf,
    pub backing_path: PathBuf,
    pub reserve_mb: u64,
    pub reserve_now: bool,
    pub register_hkcu: bool,
    pub confirmed: bool,
}

#[derive(Clone, Debug)]
pub struct CompatibilityReport {
    pub build: WindowsBuildInfo,
    pub volumes: Vec<StorageProbeReport>,
    pub has_nvme: bool,
    pub phys_ram_bytes: u64,
    pub compatible: bool,
    pub notes: Vec<String>,
}

pub fn check_compatibility() -> CompatibilityReport {
    let build = query_windows_build();
    let volumes = enumerate_storage_volumes();
    let has_nvme = volumes.iter().any(|v| v.bus_kind == StorageBusKind::Nvme);
    let phys_ram_bytes = query_system_memory()
        .map(|m| m.total_phys_bytes)
        .unwrap_or(0);

    let mut notes = Vec::new();
    if !build.is_windows_11 {
        notes.push(format!(
            "Aviso: Build {} detectada (recomendado Windows 11 Build >= 22000).",
            build.build
        ));
    }
    if !has_nvme {
        notes.push(
            "Aviso: Nenhum volume NVMe detectado; dispositivos SATA/HDD têm latência elevada.".to_string(),
        );
    }
    if volumes.is_empty() {
        notes.push("Erro: Nenhum volume fixo disponível.".to_string());
    }

    let compatible = !volumes.is_empty();
    CompatibilityReport {
        build,
        volumes,
        has_nvme,
        phys_ram_bytes,
        compatible,
        notes,
    }
}

pub fn default_install_dir() -> PathBuf {
    std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join("RME")
}

fn append_operation_log(install_dir: &Path, action: &str, details: &str) {
    let log_dir = install_dir.join("logs");
    let _ = fs::create_dir_all(&log_dir);
    let log_path = log_dir.join("operations.log");
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(log_path) {
        let _ = writeln!(f, "[{ts}] {action}: {details}");
    }
}

pub fn install_rme(plan: &InstallPlan) -> Result<Vec<PathBuf>, String> {
    if !plan.confirmed {
        return Err("Instalação cancelada: confirmação explícita do usuário é obrigatória.".to_string());
    }
    let compat = check_compatibility();
    if !compat.compatible {
        return Err("Sistema incompatível: nenhum volume fixo encontrado.".to_string());
    }

    // Valida espaço no volume alvo do diretório de instalação e do arquivo de reserva.
    fs::create_dir_all(&plan.install_dir).map_err(|e| format!("Falha ao criar pasta: {e}"))?;
    let probe = rme_storage_win32::probe::probe_storage_for_path(
        plan.backing_path.parent().unwrap_or(&plan.install_dir),
    )?;
    let reserve_bytes = plan.reserve_mb * 1024 * 1024;
    let headroom = (probe.total_bytes.saturating_mul(MIN_FREE_HEADROOM_PERCENT)) / 100;
    if probe.free_bytes_available < reserve_bytes.saturating_add(headroom) {
        return Err(format!(
            "Espaço insuficiente em '{}': livres {:.2} GiB, necessário {} MiB + 15% margem.",
            probe.volume_root,
            probe.free_bytes_available as f64 / (1024.0 * 1024.0 * 1024.0),
            plan.reserve_mb
        ));
    }

    let mut installed_files = Vec::new();
    for name in BINARIES_TO_STAGE {
        let src = plan.source_dir.join(name);
        if src.exists() {
            let dst = plan.install_dir.join(name);
            fs::copy(&src, &dst)
                .map_err(|e| format!("Falha ao copiar '{}': {e}", src.display()))?;
            installed_files.push(dst);
        }
    }

    // Regra de segurança: nunca ativar funcionalidade experimental automaticamente na instalação.
    let cfg_path = plan.install_dir.join("config.json");
    let cfg_json = format!(
        "{{\n  \"experimental_enabled\": false,\n  \"target_volume\": \"{}\",\n  \"backing_path\": \"{}\",\n  \"reserved_mb\": {}\n}}\n",
        probe.volume_root.replace('\\', "\\\\"),
        plan.backing_path.to_string_lossy().replace('\\', "\\\\"),
        plan.reserve_mb
    );
    fs::write(&cfg_path, cfg_json).map_err(|e| format!("Falha ao gravar config.json: {e}"))?;
    installed_files.push(cfg_path);

    if plan.reserve_now {
        let store = Win32BestStore::open_or_create(&plan.backing_path, reserve_bytes, true)
            .map_err(|e| format!("Falha ao reservar arquivo NVMe: {e}"))?;
        drop(store);
        installed_files.push(plan.backing_path.clone());
    }

    if plan.register_hkcu {
        register_hkcu_uninstall(&plan.install_dir)?;
    }

    // Manifesto explícito: o desinstalador remove apenas os componentes registrados pelo próprio RME.
    let manifest_path = plan.install_dir.join("install-manifest.json");
    let mut lines = Vec::new();
    lines.push("{".to_string());
    lines.push(format!("  \"hkcu_registered\": {},", plan.register_hkcu));
    lines.push(format!(
        "  \"backing_path\": \"{}\",",
        plan.backing_path.to_string_lossy().replace('\\', "\\\\")
    ));
    lines.push("  \"files\": [".to_string());
    for (idx, p) in installed_files.iter().enumerate() {
        let comma = if idx + 1 < installed_files.len() { "," } else { "" };
        lines.push(format!(
            "    \"{}\"{comma}",
            p.to_string_lossy().replace('\\', "\\\\")
        ));
    }
    lines.push("  ]".to_string());
    lines.push("}".to_string());
    fs::write(&manifest_path, lines.join("\n"))
        .map_err(|e| format!("Falha ao gravar install-manifest.json: {e}"))?;

    append_operation_log(
        &plan.install_dir,
        "INSTALL",
        &format!(
            "dir='{}' reserve_mb={} reserve_now={} hkcu={}",
            plan.install_dir.display(),
            plan.reserve_mb,
            plan.reserve_now,
            plan.register_hkcu
        ),
    );
    Ok(installed_files)
}

pub fn deactivate_rme(install_dir: &Path) -> Result<(), String> {
    let cfg_path = install_dir.join("config.json");
    if cfg_path.exists() {
        let content = fs::read_to_string(&cfg_path).map_err(|e| e.to_string())?;
        let updated = content.replace("\"experimental_enabled\": true", "\"experimental_enabled\": false");
        fs::write(&cfg_path, updated).map_err(|e| e.to_string())?;
        if let Some(bp) = extract_json_string_field(&content, "backing_path") {
            let p = PathBuf::from(bp);
            if p.exists() {
                fs::remove_file(&p).map_err(|e| format!("Falha ao remover reserva '{}': {e}", p.display()))?;
            }
        }
    }
    append_operation_log(install_dir, "DEACTIVATE", "Funcionalidade experimental desativada.");
    Ok(())
}

pub fn uninstall_rme(install_dir: &Path, confirmed: bool) -> Result<usize, String> {
    if !confirmed {
        return Err("Desinstalação cancelada: confirmação explícita obrigatória.".to_string());
    }
    let manifest_path = install_dir.join("install-manifest.json");
    let mut removed_count = 0usize;

    if manifest_path.exists() {
        let content = fs::read_to_string(&manifest_path).map_err(|e| e.to_string())?;
        if content.contains("\"hkcu_registered\": true") {
            let _ = unregister_hkcu_uninstall();
        }
        if let Some(bp) = extract_json_string_field(&content, "backing_path") {
            let p = PathBuf::from(bp);
            if p.exists() && fs::remove_file(&p).is_ok() {
                removed_count += 1;
            }
        }
        let mut in_files = false;
        for line in content.lines() {
            let t = line.trim();
            if t.starts_with("\"files\":") {
                in_files = true;
                continue;
            }
            if in_files && t.starts_with(']') {
                in_files = false;
                continue;
            }
            if !in_files {
                continue;
            }
            let trimmed = t.trim_end_matches(',');
            if trimmed.starts_with('"') && trimmed.ends_with('"') && trimmed.len() >= 2 {
                let unquoted = &trimmed[1..trimmed.len() - 1];
                let file_path = PathBuf::from(unquoted.replace("\\\\", "\\"));
                if file_path.exists() && fs::remove_file(&file_path).is_ok() {
                    removed_count += 1;
                }
            }
        }
        if fs::remove_file(&manifest_path).is_ok() {
            removed_count += 1;
        }
    }

    let log_dir = install_dir.join("logs");
    if log_dir.exists() {
        let _ = fs::remove_dir_all(&log_dir);
    }
    if install_dir.exists() {
        // Remove somente se estiver vazia para jamais destruir arquivos do usuário.
        let _ = fs::remove_dir(install_dir);
    }
    Ok(removed_count)
}

pub fn export_diagnostics(install_dir: Option<&Path>) -> String {
    let compat = check_compatibility();
    let vols_json: Vec<String> = compat
        .volumes
        .iter()
        .map(|v| {
            format!(
                "    {{\"root\": \"{}\", \"bus\": \"{}\", \"total_bytes\": {}, \"free_bytes\": {}, \"ioring\": {}}}",
                v.volume_root.replace('\\', "\\\\"),
                v.bus_kind.as_label(),
                v.total_bytes,
                v.free_bytes_available,
                v.ioring_supported
            )
        })
        .collect();
    let log_tail = install_dir
        .map(|d| d.join("logs").join("operations.log"))
        .and_then(|p| fs::read_to_string(p).ok())
        .unwrap_or_default()
        .replace('\\', "\\\\")
        .replace('"', "'")
        .replace('\n', "\\n")
        .replace('\r', "");

    format!(
        "{{\n  \"tool\": \"rme-setup\",\n  \"windows_build\": {},\n  \"is_windows_11\": {},\n  \"physical_ram_bytes\": {},\n  \"has_nvme\": {},\n  \"volumes\": [\n{}\n  ],\n  \"operations_log\": \"{}\"\n}}\n",
        compat.build.build,
        compat.build.is_windows_11,
        compat.phys_ram_bytes,
        compat.has_nvme,
        vols_json.join(",\n"),
        log_tail
    )
}

fn extract_json_string_field(json: &str, key: &str) -> Option<String> {
    let needle = format!("\"{key}\": \"");
    let start = json.find(&needle)? + needle.len();
    let rest = &json[start..];
    let end = rest.find('"')?;
    Some(rest[..end].replace("\\\\", "\\"))
}

fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn register_hkcu_uninstall(install_dir: &Path) -> Result<(), String> {
    let subkey = to_wide(UNINSTALL_REG_SUBKEY);
    let mut hkey = std::ptr::null_mut();
    let mut disp = 0u32;
    let status = unsafe {
        RegCreateKeyExW(
            HKEY_CURRENT_USER,
            subkey.as_ptr(),
            0,
            std::ptr::null(),
            REG_OPTION_NON_VOLATILE,
            KEY_WRITE,
            std::ptr::null(),
            &mut hkey,
            &mut disp,
        )
    };
    if status != 0 {
        return Err(format!("RegCreateKeyExW falhou (código {status})"));
    }

    let set_sz = |name: &str, val: &str| {
        let wname = to_wide(name);
        let wval = to_wide(val);
        unsafe {
            RegSetValueExW(
                hkey,
                wname.as_ptr(),
                0,
                REG_SZ,
                wval.as_ptr().cast(),
                (wval.len() * 2) as u32,
            )
        };
    };

    let uninst_cmd = format!(
        "\"{}\" --uninstall --dir \"{}\" --confirm",
        install_dir.join("rme-setup.exe").display(),
        install_dir.display()
    );
    set_sz("DisplayName", "REA Memory Expansion (RME) [Experimental]");
    set_sz("DisplayVersion", "0.2.0-alpha.1");
    set_sz("Publisher", "Caio Richardson & RME Contributors");
    set_sz("InstallLocation", &install_dir.to_string_lossy());
    set_sz("UninstallString", &uninst_cmd);
    unsafe { RegCloseKey(hkey) };
    Ok(())
}

fn unregister_hkcu_uninstall() -> Result<(), String> {
    let subkey = to_wide(UNINSTALL_REG_SUBKEY);
    let status = unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, subkey.as_ptr()) };
    if status == 0 || status == 2 {
        Ok(())
    } else {
        Err(format!("RegDeleteTreeW falhou (código {status})"))
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() > 1 {
        std::process::exit(run_cli(&args));
    }
    run_gui();
}

fn run_cli(args: &[String]) -> i32 {
    let get_arg = |flag: &str| -> Option<String> {
        args.windows(2).find(|w| w[0] == flag).map(|w| w[1].clone())
    };
    let has_flag = |flag: &str| args.iter().any(|a| a == flag);

    if has_flag("--check") {
        let rep = check_compatibility();
        println!(
            "Build: {} (Win11={}) | RAM: {:.2} GiB | NVMe: {} | Compatível: {}",
            rep.build.build,
            rep.build.is_windows_11,
            rep.phys_ram_bytes as f64 / (1024.0 * 1024.0 * 1024.0),
            rep.has_nvme,
            rep.compatible
        );
        for v in rep.volumes {
            println!(
                "  Volume {} | Bus: {} | Livre: {:.2} GiB | IoRing: {}",
                v.volume_root,
                v.bus_kind.as_label(),
                v.free_bytes_available as f64 / (1024.0 * 1024.0 * 1024.0),
                v.ioring_supported
            );
        }
        return 0;
    }

    if let Some(out) = get_arg("--diagnostics") {
        let dir = get_arg("--dir").map(PathBuf::from);
        let json = export_diagnostics(dir.as_deref());
        if let Err(e) = fs::write(&out, json) {
            eprintln!("Erro ao salvar diagnóstico: {e}");
            return 1;
        }
        println!("Diagnóstico exportado para: {out}");
        return 0;
    }

    let install_dir = get_arg("--dir")
        .map(PathBuf::from)
        .unwrap_or_else(default_install_dir);

    if has_flag("--install") {
        let exe_dir = std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(Path::to_path_buf))
            .unwrap_or_else(|| PathBuf::from("."));
        let source_dir = get_arg("--source-dir")
            .map(PathBuf::from)
            .unwrap_or(exe_dir);
        let reserve_mb: u64 = get_arg("--reserve-mb")
            .and_then(|s| s.parse().ok())
            .unwrap_or(256);
        let backing_path = get_arg("--backing-path")
            .map(PathBuf::from)
            .unwrap_or_else(|| install_dir.join("rme_backing.rme"));
        let plan = InstallPlan {
            install_dir,
            source_dir,
            backing_path,
            reserve_mb,
            reserve_now: has_flag("--reserve-now"),
            register_hkcu: has_flag("--register-hkcu"),
            confirmed: has_flag("--confirm"),
        };
        match install_rme(&plan) {
            Ok(files) => {
                println!(
                    "[rme-setup] Instalação concluída ({} arquivos, ativação automática DESABILITADA).",
                    files.len()
                );
                return 0;
            }
            Err(e) => {
                eprintln!("[rme-setup] {e}");
                return 1;
            }
        }
    }

    if has_flag("--deactivate") {
        return match deactivate_rme(&install_dir) {
            Ok(()) => {
                println!("[rme-setup] Funcionalidade desativada em '{}'.", install_dir.display());
                0
            }
            Err(e) => {
                eprintln!("[rme-setup] {e}");
                1
            }
        };
    }

    if has_flag("--uninstall") {
        return match uninstall_rme(&install_dir, has_flag("--confirm")) {
            Ok(n) => {
                println!("[rme-setup] Desinstalação limpa concluída ({n} artefatos removidos).");
                0
            }
            Err(e) => {
                eprintln!("[rme-setup] {e}");
                1
            }
        };
    }

    eprintln!("Uso: rme-setup [--check | --install --confirm | --deactivate | --uninstall --confirm | --diagnostics <arq>]");
    1
}

// =========================================================================
// Interface Gráfica Win32 PT-BR (Instalador / Painel de Manutenção)
// =========================================================================

const ID_CB_VOL: usize = 201;
const ID_CB_CAP: usize = 202;
const ID_CHK_CONFIRM: usize = 203;
const ID_BTN_INSTALL: usize = 204;
const ID_BTN_DEACTIVATE: usize = 205;
const ID_BTN_UNINSTALL: usize = 206;
const ID_BTN_DIAG: usize = 207;

struct GuiState {
    compat: CompatibilityReport,
    install_dir: PathBuf,
    status_line: String,
    cb_vol: isize,
    cb_cap: isize,
    chk_confirm: isize,
}

thread_local! {
    static SETUP_GUI: RefCell<Option<Arc<Mutex<GuiState>>>> = const { RefCell::new(None) };
}

fn run_gui() {
    let compat = check_compatibility();
    let gui = Arc::new(Mutex::new(GuiState {
        compat,
        install_dir: default_install_dir(),
        status_line: "Modo seguro: nenhuma alteração foi feita no sistema.".to_string(),
        cb_vol: 0,
        cb_cap: 1,
        chk_confirm: 0,
    }));
    SETUP_GUI.with(|c| *c.borrow_mut() = Some(gui));

    let hinst = unsafe { GetModuleHandleW(std::ptr::null()) };
    let cls = to_wide("RmeSetupWizardWnd");
    let title = to_wide("Instalador Reversível — REA Memory Expansion (RME)");
    let wc = WNDCLASSEXW {
        cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
        style: 0x0003,
        lpfnWndProc: Some(setup_wnd_proc),
        cbClsExtra: 0,
        cbWndExtra: 0,
        hInstance: hinst,
        hIcon: std::ptr::null_mut(),
        hCursor: unsafe { LoadCursorW(std::ptr::null_mut(), IDC_ARROW) },
        hbrBackground: std::ptr::null_mut(),
        lpszMenuName: std::ptr::null(),
        lpszClassName: cls.as_ptr(),
        hIconSm: std::ptr::null_mut(),
    };
    unsafe { RegisterClassExW(&wc) };
    let hwnd = unsafe {
        CreateWindowExW(
            0,
            cls.as_ptr(),
            title.as_ptr(),
            WS_OVERLAPPEDWINDOW,
            180,
            120,
            780,
            520,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            hinst,
            std::ptr::null(),
        )
    };
    if hwnd.is_null() {
        return;
    }
    let dark = 1u32;
    let round = 2u32;
    unsafe {
        DwmSetWindowAttribute(hwnd, 20, (&raw const dark).cast(), 4);
        DwmSetWindowAttribute(hwnd, 33, (&raw const round).cast(), 4);
        ShowWindow(hwnd, SW_SHOW);
    }

    let mut msg: MSG = unsafe { std::mem::zeroed() };
    while unsafe { GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) } > 0 {
        unsafe {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

unsafe extern "system" fn setup_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_CREATE => {
            create_setup_controls(hwnd);
            0
        }
        WM_COMMAND => {
            handle_setup_command(hwnd, wparam);
            0
        }
        WM_PAINT => {
            paint_setup_ui(hwnd);
            0
        }
        WM_DESTROY => {
            unsafe { PostQuitMessage(0) };
            0
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

fn create_setup_controls(hwnd: HWND) {
    let hinst = unsafe { GetModuleHandleW(std::ptr::null()) };
    let combo = to_wide("COMBOBOX");
    let btn = to_wide("BUTTON");

    let cb_vol = unsafe {
        CreateWindowExW(
            0,
            combo.as_ptr(),
            std::ptr::null(),
            WS_CHILD | WS_VISIBLE | WS_TABSTOP | CBS_DROPDOWNLIST as u32,
            24,
            210,
            340,
            180,
            hwnd,
            ID_CB_VOL as _,
            hinst,
            std::ptr::null(),
        )
    };
    let cb_cap = unsafe {
        CreateWindowExW(
            0,
            combo.as_ptr(),
            std::ptr::null(),
            WS_CHILD | WS_VISIBLE | WS_TABSTOP | CBS_DROPDOWNLIST as u32,
            380,
            210,
            210,
            180,
            hwnd,
            ID_CB_CAP as _,
            hinst,
            std::ptr::null(),
        )
    };
    let chk_txt = to_wide("Confirmo a reserva experimental (não ativa automaticamente e é 100% reversível)");
    let chk = unsafe {
        CreateWindowExW(
            0,
            btn.as_ptr(),
            chk_txt.as_ptr(),
            WS_CHILD | WS_VISIBLE | WS_TABSTOP | BS_AUTOCHECKBOX as u32,
            24,
            254,
            680,
            26,
            hwnd,
            ID_CHK_CONFIRM as _,
            hinst,
            std::ptr::null(),
        )
    };

    let t_inst = to_wide("Instalar RME");
    let t_deact = to_wide("Desativar Recurso");
    let t_uninst = to_wide("Desinstalar Tudo");
    let t_diag = to_wide("Exportar Diagnóstico");
    unsafe {
        CreateWindowExW(0, btn.as_ptr(), t_inst.as_ptr(), WS_CHILD | WS_VISIBLE | WS_TABSTOP | BS_PUSHBUTTON as u32, 24, 300, 150, 34, hwnd, ID_BTN_INSTALL as _, hinst, std::ptr::null());
        CreateWindowExW(0, btn.as_ptr(), t_deact.as_ptr(), WS_CHILD | WS_VISIBLE | WS_TABSTOP | BS_PUSHBUTTON as u32, 188, 300, 160, 34, hwnd, ID_BTN_DEACTIVATE as _, hinst, std::ptr::null());
        CreateWindowExW(0, btn.as_ptr(), t_uninst.as_ptr(), WS_CHILD | WS_VISIBLE | WS_TABSTOP | BS_PUSHBUTTON as u32, 362, 300, 165, 34, hwnd, ID_BTN_UNINSTALL as _, hinst, std::ptr::null());
        CreateWindowExW(0, btn.as_ptr(), t_diag.as_ptr(), WS_CHILD | WS_VISIBLE | WS_TABSTOP | BS_PUSHBUTTON as u32, 541, 300, 180, 34, hwnd, ID_BTN_DIAG as _, hinst, std::ptr::null());
    }

    if let Some(arc) = SETUP_GUI.with(|c| c.borrow().clone()) {
        let mut st = arc.lock().unwrap();
        st.cb_vol = cb_vol as isize;
        st.cb_cap = cb_cap as isize;
        st.chk_confirm = chk as isize;
        let default_idx = st
            .compat
            .volumes
            .iter()
            .position(|v| v.bus_kind == StorageBusKind::Nvme)
            .unwrap_or(0);
        for v in &st.compat.volumes {
            let lbl = to_wide(&format!(
                "{} [{}] ({:.1} GiB livres)",
                v.volume_root,
                v.bus_kind.as_label(),
                v.free_bytes_available as f64 / (1024.0 * 1024.0 * 1024.0)
            ));
            unsafe { SendMessageW(cb_vol, CB_ADDSTRING, 0, lbl.as_ptr() as LPARAM) };
        }
        unsafe { SendMessageW(cb_vol, CB_SETCURSEL, default_idx, 0) };
        for mb in CAPACITY_CHOICES_MB {
            let lbl = to_wide(&format!("Capacidade: {mb} MiB"));
            unsafe { SendMessageW(cb_cap, CB_ADDSTRING, 0, lbl.as_ptr() as LPARAM) };
        }
        unsafe { SendMessageW(cb_cap, CB_SETCURSEL, 1, 0) };
    }
}

fn handle_setup_command(hwnd: HWND, wparam: WPARAM) {
    let id = wparam & 0xFFFF;
    let Some(arc) = SETUP_GUI.with(|c| c.borrow().clone()) else {
        return;
    };

    if id == ID_BTN_INSTALL {
        let (install_dir, source_dir, backing_path, reserve_mb, confirmed) = {
            let st = arc.lock().unwrap();
            let vol_idx = unsafe { SendMessageW(st.cb_vol as HWND, CB_GETCURSEL, 0, 0) }.max(0) as usize;
            let cap_idx = unsafe { SendMessageW(st.cb_cap as HWND, CB_GETCURSEL, 0, 0) }.max(0) as usize;
            let checked = unsafe { SendMessageW(st.chk_confirm as HWND, BM_GETCHECK, 0, 0) } == 1;
            let vol_root = st
                .compat
                .volumes
                .get(vol_idx)
                .map(|v| PathBuf::from(&v.volume_root))
                .unwrap_or_else(|| st.install_dir.clone());
            let backing = if vol_root.to_string_lossy().eq_ignore_ascii_case("C:\\") {
                st.install_dir.join("rme_backing.rme")
            } else {
                vol_root.join("RME").join("rme_backing.rme")
            };
            let exe_dir = std::env::current_exe()
                .ok()
                .and_then(|p| p.parent().map(Path::to_path_buf))
                .unwrap_or_else(|| PathBuf::from("."));
            (
                st.install_dir.clone(),
                exe_dir,
                backing,
                CAPACITY_CHOICES_MB.get(cap_idx).copied().unwrap_or(256),
                checked,
            )
        };
        let plan = InstallPlan {
            install_dir,
            source_dir,
            backing_path,
            reserve_mb,
            reserve_now: false,
            register_hkcu: true,
            confirmed,
        };
        let msg = match install_rme(&plan) {
            Ok(files) => format!("Instalado com sucesso ({} arquivos). Recurso experimental permanece desativado.", files.len()),
            Err(e) => e,
        };
        arc.lock().unwrap().status_line = msg;
        unsafe { InvalidateRect(hwnd, std::ptr::null(), 1) };
    } else if id == ID_BTN_DEACTIVATE {
        let dir = arc.lock().unwrap().install_dir.clone();
        let msg = match deactivate_rme(&dir) {
            Ok(()) => "Funcionalidade experimental desativada com segurança.".to_string(),
            Err(e) => e,
        };
        arc.lock().unwrap().status_line = msg;
        unsafe { InvalidateRect(hwnd, std::ptr::null(), 1) };
    } else if id == ID_BTN_UNINSTALL {
        let (dir, checked) = {
            let st = arc.lock().unwrap();
            let c = unsafe { SendMessageW(st.chk_confirm as HWND, BM_GETCHECK, 0, 0) } == 1;
            (st.install_dir.clone(), c)
        };
        if !checked {
            let wmsg = to_wide("Marque a caixa de confirmação antes de desinstalar.");
            let wcap = to_wide("Confirmação Necessária");
            unsafe { MessageBoxW(hwnd, wmsg.as_ptr(), wcap.as_ptr(), MB_OK | MB_ICONWARNING) };
            return;
        }
        let msg = match uninstall_rme(&dir, true) {
            Ok(n) => format!("Desinstalação completa: {n} artefatos do RME removidos."),
            Err(e) => e,
        };
        arc.lock().unwrap().status_line = msg;
        unsafe { InvalidateRect(hwnd, std::ptr::null(), 1) };
    } else if id == ID_BTN_DIAG {
        let dir = arc.lock().unwrap().install_dir.clone();
        let out = std::env::temp_dir().join("rme-setup-diagnostico.json");
        let json = export_diagnostics(Some(&dir));
        let msg = match fs::write(&out, json) {
            Ok(()) => format!("Relatório exportado para:\n{}", out.display()),
            Err(e) => format!("Erro ao exportar: {e}"),
        };
        let wmsg = to_wide(&msg);
        let wcap = to_wide("RME Setup — Diagnóstico");
        unsafe { MessageBoxW(hwnd, wmsg.as_ptr(), wcap.as_ptr(), MB_OK | MB_ICONINFORMATION) };
    }
}

fn paint_setup_ui(hwnd: HWND) {
    let mut ps: PAINTSTRUCT = unsafe { std::mem::zeroed() };
    let hdc = unsafe { BeginPaint(hwnd, &mut ps) };
    let mut rc = RECT { left: 0, top: 0, right: 0, bottom: 0 };
    unsafe { GetClientRect(hwnd, &mut rc) };

    let bg = unsafe { CreateSolidBrush(rgb(20, 24, 34)) };
    unsafe { FillRect(hdc, &rc, bg) };
    unsafe { DeleteObject(bg) };
    unsafe { SetBkMode(hdc, TRANSPARENT as i32) };

    let f_title = create_font(20, true);
    let f_body = create_font(14, false);

    if let Some(arc) = SETUP_GUI.with(|c| c.borrow().clone()) {
        let st = arc.lock().unwrap();
        let box_brush = unsafe { CreateSolidBrush(rgb(28, 34, 48)) };
        let box_pen = unsafe { CreatePen(PS_SOLID, 1, rgb(60, 74, 98)) };
        let old_b = unsafe { SelectObject(hdc, box_brush) };
        let old_p = unsafe { SelectObject(hdc, box_pen) };
        unsafe { Rectangle(hdc, 24, 58, rc.right - 24, 190) };
        unsafe { Rectangle(hdc, 24, 356, rc.right - 24, rc.bottom - 20) };
        unsafe {
            SelectObject(hdc, old_b);
            SelectObject(hdc, old_p);
            DeleteObject(box_brush);
            DeleteObject(box_pen);
        }

        draw_str(hdc, f_title, rgb(240, 245, 255), 24, 18, rc.right - 24, 48, "Instalador Reversível — REA Memory Expansion (RME)");
        let info = format!(
            "Compatibilidade: Windows Build {} (Win11={}) | RAM Física: {:.2} GiB | NVMe: {}\nPasta de Instalação (Usuário): {}\nGarantias: Não altera Secure Boot, Defender, VBS, HVCI, BCD nem pagefile.sys.\nAtivação automática: DESABILITADA (o usuário decide quando iniciar no painel).",
            st.compat.build.build,
            st.compat.build.is_windows_11,
            st.compat.phys_ram_bytes as f64 / (1024.0 * 1024.0 * 1024.0),
            if st.compat.has_nvme { "Detectado" } else { "Não detectado" },
            st.install_dir.display()
        );
        draw_str(hdc, f_body, rgb(220, 228, 240), 38, 70, rc.right - 38, 180, &info);
        draw_str(hdc, f_body, rgb(167, 243, 208), 38, 372, rc.right - 38, rc.bottom - 28, &format!("Status: {}", st.status_line));
    }

    unsafe {
        DeleteObject(f_title as *mut _);
        DeleteObject(f_body as *mut _);
        EndPaint(hwnd, &ps);
    }
}

const fn rgb(r: u8, g: u8, b: u8) -> COLORREF {
    (r as u32) | ((g as u32) << 8) | ((b as u32) << 16)
}

fn create_font(height: i32, bold: bool) -> isize {
    let face = to_wide("Segoe UI");
    let w = if bold { 700 } else { 400 };
    unsafe { CreateFontW(height, 0, 0, 0, w, 0, 0, 0, 1, 0, 0, 5, 0, face.as_ptr()) as isize }
}

#[allow(clippy::too_many_arguments)]
fn draw_str(hdc: *mut std::ffi::c_void, font: isize, color: COLORREF, l: i32, t: i32, r: i32, b: i32, s: &str) {
    let old = unsafe { SelectObject(hdc, font as *mut _) };
    unsafe { SetTextColor(hdc, color) };
    let mut rc = RECT { left: l, top: t, right: r, bottom: b };
    let mut w = to_wide(s);
    unsafe { DrawTextW(hdc, w.as_mut_ptr(), (w.len() - 1) as i32, &mut rc, 0x0810) };
    unsafe { SelectObject(hdc, old) };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn install_deactivate_and_clean_uninstall_leaves_zero_residue() {
        let base = std::env::temp_dir().join(format!("rme_setup_test_{}", std::process::id()));
        let src_dir = base.join("src");
        let install_dir = base.join("install");
        let backing_path = install_dir.join("test_store.rme");
        fs::create_dir_all(&src_dir).unwrap();
        fs::write(src_dir.join("rme-ui.exe"), b"stub-ui").unwrap();
        fs::write(src_dir.join("rme-cli.exe"), b"stub-cli").unwrap();

        // Must reject unconfirmed install.
        let unconfirmed = InstallPlan {
            install_dir: install_dir.clone(),
            source_dir: src_dir.clone(),
            backing_path: backing_path.clone(),
            reserve_mb: 16,
            reserve_now: true,
            register_hkcu: false,
            confirmed: false,
        };
        assert!(install_rme(&unconfirmed).is_err());

        // Confirmed install creates files, logs, and backing reserve without auto-enabling.
        let plan = InstallPlan {
            confirmed: true,
            ..unconfirmed
        };
        let files = install_rme(&plan).expect("confirmed install succeeds");
        assert!(files.len() >= 3);
        assert!(install_dir.join("config.json").exists());
        assert!(backing_path.exists());
        let cfg = fs::read_to_string(install_dir.join("config.json")).unwrap();
        assert!(cfg.contains("\"experimental_enabled\": false"));

        // Deactivate removes backing reserve while keeping installation.
        deactivate_rme(&install_dir).expect("deactivate succeeds");
        assert!(!backing_path.exists());
        assert!(install_dir.join("rme-ui.exe").exists());

        // Clean uninstall removes all RME files and directory.
        let removed = uninstall_rme(&install_dir, true).expect("uninstall succeeds");
        assert!(removed >= 3);
        assert!(!install_dir.exists());

        let _ = fs::remove_dir_all(&base);
    }
}
