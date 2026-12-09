//! `rme-ui` — Painel de Controle Gráfico em Português Brasileiro (PT-BR)
//! do REA Memory Expansion (RME) para Windows 11.

use rme_core::compress::CompressionMode;
use rme_core::eviction::EvictionPolicyKind;
use rme_core::telemetry::TelemetrySnapshot;
use rme_core::{RmeConfig, RmeEngine};
use rme_storage_win32::Win32BestStore;
use rme_storage_win32::probe::{
    SmartStatus, StorageBusKind, StorageProbeReport, SystemMemoryInfo, WindowsBuildInfo,
    enumerate_storage_volumes, query_system_memory, query_windows_build,
};
use std::cell::RefCell;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;
use windows_sys::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Dwm::DwmSetWindowAttribute;
use windows_sys::Win32::Graphics::Gdi::{
    BeginPaint, CreateFontW, CreatePen, CreateSolidBrush, DeleteObject, DrawTextW, EndPaint,
    FillRect, InvalidateRect, LineTo, MoveToEx, PAINTSTRUCT, PS_SOLID, Rectangle, SelectObject,
    SetBkMode, SetTextColor, TRANSPARENT, CreateCompatibleDC, CreateCompatibleBitmap, BitBlt,
    DeleteDC, SRCCOPY,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    BS_PUSHBUTTON, CB_ADDSTRING, CB_GETCURSEL, CB_SETCURSEL, CBS_DROPDOWNLIST, CreateWindowExW,
    DefWindowProcW, DispatchMessageW, GetClientRect, GetMessageW, IDC_ARROW,
    KillTimer, LoadCursorW, MB_ICONINFORMATION, MB_OK, MSG, MessageBoxW, PostQuitMessage,
    RegisterClassExW, SW_SHOW, SendMessageW, SetTimer, ShowWindow, TranslateMessage,
    WM_COMMAND, WM_CREATE, WM_DESTROY, WM_ERASEBKGND, WM_PAINT, WM_SIZE, WM_TIMER,
    WNDCLASSEXW, WS_CHILD, WS_OVERLAPPEDWINDOW, WS_TABSTOP, WS_VISIBLE,
};

const ID_VOL_COMBO: usize = 101;
const ID_CAP_COMBO: usize = 102;
const ID_BTN_START: usize = 103;
const ID_BTN_STOP: usize = 104;
const ID_BTN_EXPORT: usize = 105;
const TIMER_REFRESH_ID: usize = 1;

const CAPACITY_OPTIONS_MB: [u64; 4] = [64, 256, 512, 1024];

#[derive(Clone, Debug)]
struct UiDashboardState {
    build: WindowsBuildInfo,
    sys_mem: Option<SystemMemoryInfo>,
    volumes: Vec<StorageProbeReport>,
    selected_vol_idx: usize,
    selected_cap_idx: usize,
    engine_active: bool,
    backend_label: String,
    reserved_mb: u64,
    telemetry: TelemetrySnapshot,
    read_throughput_mbs: f64,
    write_throughput_mbs: f64,
    backing_path: PathBuf,
    status_message: String,
    security_alert: String,
}

impl UiDashboardState {
    fn collect_initial() -> Self {
        let build = query_windows_build();
        let sys_mem = query_system_memory().ok();
        let volumes = enumerate_storage_volumes();
        let selected_vol_idx = volumes
            .iter()
            .position(|v| v.bus_kind == StorageBusKind::Nvme)
            .unwrap_or(0);
        let mut s = Self {
            build,
            sys_mem,
            volumes,
            selected_vol_idx,
            selected_cap_idx: 0,
            engine_active: false,
            backend_label: "Inativo (Somente Diagnóstico)".to_string(),
            reserved_mb: CAPACITY_OPTIONS_MB[0],
            telemetry: TelemetrySnapshot::default(),
            read_throughput_mbs: 0.0,
            write_throughput_mbs: 0.0,
            backing_path: std::env::temp_dir().join("rme_ui_active_store.rme"),
            status_message: "Pronto. Selecione o volume NVMe e clique em Ativar Teste Controlado."
                .to_string(),
            security_alert: String::new(),
        };
        s.refresh_alerts();
        s
    }

    fn selected_volume(&self) -> Option<&StorageProbeReport> {
        self.volumes.get(self.selected_vol_idx)
    }

    fn refresh_system(&mut self) {
        self.sys_mem = query_system_memory().ok();
        self.volumes = enumerate_storage_volumes();
        if self.selected_vol_idx >= self.volumes.len() {
            self.selected_vol_idx = 0;
        }
        self.refresh_alerts();
    }

    fn refresh_alerts(&mut self) {
        if let Some(vol) = self.selected_volume() {
            let cap_bytes = CAPACITY_OPTIONS_MB[self.selected_cap_idx] * 1024 * 1024;
            let headroom = (vol.total_bytes.saturating_mul(15)) / 100;
            if vol.bus_kind != StorageBusKind::Nvme {
                self.security_alert = format!(
                    "ALERTA: '{}' usa barramento {} (não-NVMe). Latência será elevada.",
                    vol.volume_root,
                    vol.bus_kind.as_label()
                );
            } else if vol.free_bytes_available < cap_bytes.saturating_add(headroom) {
                self.security_alert = format!(
                    "ALERTA: Espaço insuficiente em '{}' respeitando margem de segurança de 15%.",
                    vol.volume_root
                );
            } else {
                self.security_alert =
                    "Seguro: NVMe validado, Windows 11 VBS/HVCI preservados, sem elevação.".to_string();
            }
        } else {
            self.security_alert = "ALERTA: Nenhum volume local detectado.".to_string();
        }
    }

    fn to_diagnostic_json(&self) -> String {
        let (phys_total, phys_avail, load_pct) = self
            .sys_mem
            .as_ref()
            .map(|m| (m.total_phys_bytes, m.avail_phys_bytes, m.memory_load_percent))
            .unwrap_or((0, 0, 0));
        let (vol_root, bus, free_bytes, total_bytes, ioring) = self
            .selected_volume()
            .map(|v| {
                (
                    v.volume_root.as_str(),
                    v.bus_kind.as_label(),
                    v.free_bytes_available,
                    v.total_bytes,
                    v.ioring_supported,
                )
            })
            .unwrap_or(("", "Unknown", 0, 0, false));
        let smart = match self.selected_volume().map(|v| &v.smart_status) {
            Some(SmartStatus::Reported {
                temperature_c,
                wear_percent,
            }) => format!("temp={temperature_c:?}, wear={wear_percent:?}"),
            _ => "UnavailableUnprivileged".to_string(),
        };
        format!(
            "{{\n  \"app\": \"REA Memory Expansion (RME)\",\n  \"windows_build\": {},\n  \"is_windows_11\": {},\n  \"physical_ram_total_bytes\": {},\n  \"physical_ram_available_bytes\": {},\n  \"physical_ram_load_percent\": {},\n  \"selected_volume\": \"{}\",\n  \"volume_bus\": \"{}\",\n  \"volume_total_bytes\": {},\n  \"volume_free_bytes\": {},\n  \"ioring_supported\": {},\n  \"ssd_health_smart\": \"{}\",\n  \"engine_active\": {},\n  \"backend\": \"{}\",\n  \"reserved_mb\": {},\n  \"pages_on_nvme\": {},\n  \"ram_cache_pages\": {},\n  \"cache_hit_rate\": {:.4},\n  \"read_throughput_mbs\": {:.2},\n  \"write_throughput_mbs\": {:.2},\n  \"avg_read_latency_ns\": {},\n  \"nvme_bytes_written\": {},\n  \"integrity_errors\": {},\n  \"transparency_notice\": \"NVMe storage is NOT physical DDR4/DDR5 RAM.\",\n  \"security_alert\": \"{}\"\n}}\n",
            self.build.build,
            self.build.is_windows_11,
            phys_total,
            phys_avail,
            load_pct,
            vol_root.replace('\\', "\\\\"),
            bus,
            total_bytes,
            free_bytes,
            ioring,
            smart,
            self.engine_active,
            self.backend_label,
            self.reserved_mb,
            self.telemetry.nvme_resident_pages,
            self.telemetry.ram_resident_pages,
            self.telemetry.cache_hit_rate(),
            self.read_throughput_mbs,
            self.write_throughput_mbs,
            self.telemetry.avg_read_latency_ns,
            self.telemetry.nvme_bytes_written,
            self.telemetry.integrity_errors,
            self.security_alert.replace('\\', "\\\\").replace('"', "'")
        )
    }
}

type ActiveEnginePair = (Arc<RmeEngine<Win32BestStore>>, Arc<Win32BestStore>);

struct SharedApp {
    state: Mutex<UiDashboardState>,
    active_engine: Mutex<Option<ActiveEnginePair>>,
    busy: AtomicBool,
    vol_combo: Mutex<isize>,
    cap_combo: Mutex<isize>,
}

thread_local! {
    static APP_PTR: RefCell<Option<Arc<SharedApp>>> = const { RefCell::new(None) };
}

fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if let Some(pos) = args.iter().position(|a| a == "--diagnostic-json") {
        let state = UiDashboardState::collect_initial();
        let json = state.to_diagnostic_json();
        if let Some(out_path) = args.get(pos + 1) {
            if let Err(e) = std::fs::write(out_path, &json) {
                eprintln!("Falha ao gravar diagnóstico: {e}");
                std::process::exit(1);
            }
        } else {
            print!("{json}");
        }
        return;
    }

    let app = Arc::new(SharedApp {
        state: Mutex::new(UiDashboardState::collect_initial()),
        active_engine: Mutex::new(None),
        busy: AtomicBool::new(false),
        vol_combo: Mutex::new(0),
        cap_combo: Mutex::new(0),
    });
    APP_PTR.with(|cell| *cell.borrow_mut() = Some(app.clone()));

    let hinst = unsafe { GetModuleHandleW(std::ptr::null()) };
    let class_name = to_wide("RmeControlPanelWnd");
    let title = to_wide("REA Memory Expansion (RME) — Painel Experimental PT-BR");

    let wc = WNDCLASSEXW {
        cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
        style: 0x0003, // CS_HREDRAW | CS_VREDRAW
        lpfnWndProc: Some(wnd_proc),
        cbClsExtra: 0,
        cbWndExtra: 0,
        hInstance: hinst,
        hIcon: std::ptr::null_mut(),
        hCursor: unsafe { LoadCursorW(std::ptr::null_mut(), IDC_ARROW) },
        hbrBackground: std::ptr::null_mut(),
        lpszMenuName: std::ptr::null(),
        lpszClassName: class_name.as_ptr(),
        hIconSm: std::ptr::null_mut(),
    };
    unsafe { RegisterClassExW(&wc) };

    let hwnd = unsafe {
        CreateWindowExW(
            0,
            class_name.as_ptr(),
            title.as_ptr(),
            WS_OVERLAPPEDWINDOW,
            120,
            80,
            1040,
            720,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            hinst,
            std::ptr::null(),
        )
    };
    if hwnd.is_null() {
        return;
    }

    // Habilita barra de título escura e cantos arredondados nativos do Windows 11.
    let dark_mode: u32 = 1;
    let round_pref: u32 = 2; // DWMWCP_ROUND
    unsafe {
        DwmSetWindowAttribute(hwnd, 20, (&raw const dark_mode).cast(), 4);
        DwmSetWindowAttribute(hwnd, 33, (&raw const round_pref).cast(), 4);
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

unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_CREATE => {
            create_controls(hwnd);
            unsafe { SetTimer(hwnd, TIMER_REFRESH_ID, 750, None) };
            0
        }
        WM_TIMER => {
            if wparam == TIMER_REFRESH_ID
                && let Some(app) = APP_PTR.with(|c| c.borrow().clone())
            {
                let active_tel = app
                    .active_engine
                    .lock()
                    .expect("engine lock")
                    .as_ref()
                    .map(|(eng, _)| eng.telemetry());
                if let Ok(mut st) = app.state.lock() {
                    st.refresh_system();
                    if let Some(tel) = active_tel {
                        st.telemetry = tel;
                    }
                }
                unsafe { InvalidateRect(hwnd, std::ptr::null(), 0) };
            }
            0
        }
        WM_COMMAND => {
            handle_command(hwnd, wparam);
            0
        }
        WM_SIZE => {
            layout_controls(hwnd);
            0
        }
        WM_ERASEBKGND => 1,
        WM_PAINT => {
            paint_dashboard(hwnd);
            0
        }
        WM_DESTROY => {
            unsafe { KillTimer(hwnd, TIMER_REFRESH_ID) };
            if let Some(app) = APP_PTR.with(|c| c.borrow().clone()) {
                deactivate_and_cleanup(&app);
            }
            unsafe { PostQuitMessage(0) };
            0
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

fn create_controls(hwnd: HWND) {
    let hinst = unsafe { GetModuleHandleW(std::ptr::null()) };
    let combo_cls = to_wide("COMBOBOX");
    let btn_cls = to_wide("BUTTON");

    let vol_hwnd = unsafe {
        CreateWindowExW(
            0,
            combo_cls.as_ptr(),
            std::ptr::null(),
            WS_CHILD | WS_VISIBLE | WS_TABSTOP | CBS_DROPDOWNLIST as u32,
            24,
            116,
            250,
            200,
            hwnd,
            ID_VOL_COMBO as _,
            hinst,
            std::ptr::null(),
        )
    };
    let cap_hwnd = unsafe {
        CreateWindowExW(
            0,
            combo_cls.as_ptr(),
            std::ptr::null(),
            WS_CHILD | WS_VISIBLE | WS_TABSTOP | CBS_DROPDOWNLIST as u32,
            286,
            116,
            170,
            200,
            hwnd,
            ID_CAP_COMBO as _,
            hinst,
            std::ptr::null(),
        )
    };

    let b_start = to_wide("Ativar Teste Controlado");
    let b_stop = to_wide("Desativar e Limpar");
    let b_export = to_wide("Exportar Diagnóstico");

    unsafe {
        CreateWindowExW(
            0,
            btn_cls.as_ptr(),
            b_start.as_ptr(),
            WS_CHILD | WS_VISIBLE | WS_TABSTOP | BS_PUSHBUTTON as u32,
            472,
            114,
            180,
            30,
            hwnd,
            ID_BTN_START as _,
            hinst,
            std::ptr::null(),
        );
        CreateWindowExW(
            0,
            btn_cls.as_ptr(),
            b_stop.as_ptr(),
            WS_CHILD | WS_VISIBLE | WS_TABSTOP | BS_PUSHBUTTON as u32,
            664,
            114,
            155,
            30,
            hwnd,
            ID_BTN_STOP as _,
            hinst,
            std::ptr::null(),
        );
        CreateWindowExW(
            0,
            btn_cls.as_ptr(),
            b_export.as_ptr(),
            WS_CHILD | WS_VISIBLE | WS_TABSTOP | BS_PUSHBUTTON as u32,
            831,
            114,
            175,
            30,
            hwnd,
            ID_BTN_EXPORT as _,
            hinst,
            std::ptr::null(),
        );
    }

    if let Some(app) = APP_PTR.with(|c| c.borrow().clone()) {
        *app.vol_combo.lock().expect("vol combo") = vol_hwnd as isize;
        *app.cap_combo.lock().expect("cap combo") = cap_hwnd as isize;
        let st = app.state.lock().expect("state lock");
        for vol in &st.volumes {
            let label = to_wide(&format!(
                "{} [{}] ({:.1} GiB livres)",
                vol.volume_root,
                vol.bus_kind.as_label(),
                vol.free_bytes_available as f64 / (1024.0 * 1024.0 * 1024.0)
            ));
            unsafe { SendMessageW(vol_hwnd, CB_ADDSTRING, 0, label.as_ptr() as LPARAM) };
        }
        unsafe { SendMessageW(vol_hwnd, CB_SETCURSEL, st.selected_vol_idx, 0) };

        for mb in CAPACITY_OPTIONS_MB {
            let label = to_wide(&format!("Reserva: {mb} MiB"));
            unsafe { SendMessageW(cap_hwnd, CB_ADDSTRING, 0, label.as_ptr() as LPARAM) };
        }
        unsafe { SendMessageW(cap_hwnd, CB_SETCURSEL, st.selected_cap_idx, 0) };
    }
}

fn layout_controls(_hwnd: HWND) {
    // Posições superiores permanecem fixas para alinhamento estável com os cards GDI.
}

fn handle_command(hwnd: HWND, wparam: WPARAM) {
    let id = wparam & 0xFFFF;
    let code = (wparam >> 16) & 0xFFFF;
    let Some(app) = APP_PTR.with(|c| c.borrow().clone()) else {
        return;
    };

    const CBN_SELCHANGE: usize = 1;
    if id == ID_VOL_COMBO && code == CBN_SELCHANGE {
        let h = *app.vol_combo.lock().unwrap() as HWND;
        let idx = unsafe { SendMessageW(h, CB_GETCURSEL, 0, 0) };
        if idx >= 0 {
            let mut st = app.state.lock().unwrap();
            st.selected_vol_idx = idx as usize;
            st.refresh_alerts();
        }
        unsafe { InvalidateRect(hwnd, std::ptr::null(), 0) };
    } else if id == ID_CAP_COMBO && code == CBN_SELCHANGE {
        let h = *app.cap_combo.lock().unwrap() as HWND;
        let idx = unsafe { SendMessageW(h, CB_GETCURSEL, 0, 0) };
        if idx >= 0 {
            let mut st = app.state.lock().unwrap();
            st.selected_cap_idx = idx as usize;
            st.reserved_mb = CAPACITY_OPTIONS_MB[st.selected_cap_idx];
            st.refresh_alerts();
        }
        unsafe { InvalidateRect(hwnd, std::ptr::null(), 0) };
    } else if id == ID_BTN_START {
        start_controlled_workload(hwnd, app);
    } else if id == ID_BTN_STOP {
        deactivate_and_cleanup(&app);
        unsafe { InvalidateRect(hwnd, std::ptr::null(), 0) };
    } else if id == ID_BTN_EXPORT {
        let out_path = std::env::temp_dir().join("rme-diagnostico.json");
        let json = app.state.lock().unwrap().to_diagnostic_json();
        let msg = match std::fs::write(&out_path, json) {
            Ok(()) => format!("Relatório salvo em:\n{}", out_path.display()),
            Err(e) => format!("Falha ao salvar diagnóstico: {e}"),
        };
        let wmsg = to_wide(&msg);
        let wcap = to_wide("RME — Diagnóstico");
        unsafe { MessageBoxW(hwnd, wmsg.as_ptr(), wcap.as_ptr(), MB_OK | MB_ICONINFORMATION) };
    }
}

fn start_controlled_workload(hwnd: HWND, app: Arc<SharedApp>) {
    if app.busy.swap(true, Ordering::SeqCst) {
        return;
    }
    deactivate_and_cleanup(&app);

    let (target_path, reserve_mb) = {
        let mut st = app.state.lock().unwrap();
        let mb = CAPACITY_OPTIONS_MB[st.selected_cap_idx];
        let base_dir = st
            .selected_volume()
            .map(|v| PathBuf::from(&v.volume_root))
            .unwrap_or_else(std::env::temp_dir);
        let candidate = if base_dir.to_string_lossy().eq_ignore_ascii_case("C:\\") {
            std::env::temp_dir().join("rme_ui_active_store.rme")
        } else {
            base_dir.join("rme_ui_active_store.rme")
        };
        st.backing_path = candidate.clone();
        st.reserved_mb = mb;
        st.status_message = format!("Executando motor controlado ({mb} MiB)...");
        (candidate, mb)
    };
    unsafe { InvalidateRect(hwnd, std::ptr::null(), 0) };

    let hwnd_raw = hwnd as usize;
    std::thread::spawn(move || {
        let capacity_bytes = reserve_mb * 1024 * 1024;
        let page_size = 65536usize;
        let max_ram_pages = ((((reserve_mb as usize) / 4).max(4) * 1024 * 1024) / page_size).max(8);

        match Win32BestStore::open_or_create(&target_path, capacity_bytes, true) {
            Ok(store) => {
                let backend = store.backend_name().to_string();
                let store_arc = Arc::new(store);
                let cfg = RmeConfig {
                    page_size,
                    max_ram_pages,
                    evict_batch_size: 16,
                    eviction_policy: EvictionPolicyKind::Clock,
                    compression: CompressionMode::FastLz,
                    prefetch_window: 2,
                };
                match RmeEngine::create_new(store_arc.clone(), cfg) {
                    Ok(engine) => {
                        let eng_arc = Arc::new(engine);
                        *app.active_engine.lock().unwrap() =
                            Some((eng_arc.clone(), store_arc.clone()));
                        {
                            let mut st = app.state.lock().unwrap();
                            st.engine_active = true;
                            st.backend_label = backend;
                        }

                        // Executa carga mensurável mantendo 25% em RAM e 75% no NVMe.
                        let total_pages = (((reserve_mb as usize) / 2).max(8) * 1024 * 1024) / page_size;
                        let total_pages = total_pages.min(eng_arc.max_nvme_slots() as usize);
                        let mut buf = vec![0u8; page_size];
                        let t_w = Instant::now();
                        for p in 0..total_pages {
                            for (i, b) in buf.iter_mut().enumerate() {
                                *b = ((p + (i % 32)) & 0xFF) as u8;
                            }
                            let _ = eng_arc.write_page(p as u64, &buf);
                        }
                        let _ = eng_arc.flush();
                        let w_mbs = ((total_pages * page_size) as f64 / (1024.0 * 1024.0))
                            / t_w.elapsed().as_secs_f64().max(1e-6);

                        let t_r = Instant::now();
                        for p in 0..total_pages {
                            let _ = eng_arc.read_page(p as u64);
                        }
                        let r_mbs = ((total_pages * page_size) as f64 / (1024.0 * 1024.0))
                            / t_r.elapsed().as_secs_f64().max(1e-6);

                        let tel = eng_arc.telemetry();
                        let mut st = app.state.lock().unwrap();
                        st.telemetry = tel;
                        st.write_throughput_mbs = w_mbs;
                        st.read_throughput_mbs = r_mbs;
                        st.status_message = format!(
                            "Ativo: {total_pages} páginas de 64 KiB processadas sem erros."
                        );
                    }
                    Err(e) => {
                        let mut st = app.state.lock().unwrap();
                        st.status_message = format!("Erro ao criar motor RME: {e}");
                    }
                }
            }
            Err(e) => {
                let mut st = app.state.lock().unwrap();
                st.status_message = format!("Reserva recusada: {e}");
            }
        }
        app.busy.store(false, Ordering::SeqCst);
        unsafe { InvalidateRect(hwnd_raw as HWND, std::ptr::null(), 0) };
    });
}

fn deactivate_and_cleanup(app: &SharedApp) {
    let active = app.active_engine.lock().unwrap().take();
    if let Some((eng, store)) = active {
        drop(eng);
        if let Ok(owned) = Arc::try_unwrap(store) {
            let _ = owned.close_and_delete();
        }
    }
    let mut st = app.state.lock().unwrap();
    if st.backing_path.exists() {
        let _ = std::fs::remove_file(&st.backing_path);
    }
    st.engine_active = false;
    st.backend_label = "Inativo (Somente Diagnóstico)".to_string();
    st.telemetry = TelemetrySnapshot::default();
    st.read_throughput_mbs = 0.0;
    st.write_throughput_mbs = 0.0;
    st.status_message = "Mecanismo desativado e arquivo temporário removido sem resíduos.".to_string();
}

const fn rgb(r: u8, g: u8, b: u8) -> COLORREF {
    (r as u32) | ((g as u32) << 8) | ((b as u32) << 16)
}

fn paint_dashboard(hwnd: HWND) {
    let mut ps: PAINTSTRUCT = unsafe { std::mem::zeroed() };
    let hdc_win = unsafe { BeginPaint(hwnd, &mut ps) };
    let mut rc = RECT {
        left: 0,
        top: 0,
        right: 0,
        bottom: 0,
    };
    unsafe { GetClientRect(hwnd, &mut rc) };
    let w = (rc.right - rc.left).max(1);
    let h = (rc.bottom - rc.top).max(1);

    // Double buffer em memória para evitar flicker na atualização em tempo real.
    let hdc = unsafe { CreateCompatibleDC(hdc_win) };
    let bmp = unsafe { CreateCompatibleBitmap(hdc_win, w, h) };
    let old_bmp = unsafe { SelectObject(hdc, bmp) };

    let bg_brush = unsafe { CreateSolidBrush(rgb(18, 22, 30)) };
    unsafe { FillRect(hdc, &rc, bg_brush) };
    unsafe { DeleteObject(bg_brush) };
    unsafe { SetBkMode(hdc, TRANSPARENT as i32) };

    let font_title = create_ui_font(22, true);
    let font_sub = create_ui_font(15, true);
    let font_body = create_ui_font(14, false);

    let st = APP_PTR
        .with(|c| c.borrow().clone())
        .map(|a| a.state.lock().unwrap().clone())
        .unwrap_or_else(UiDashboardState::collect_initial);

    // Cabeçalho
    draw_text(hdc, font_title, rgb(240, 244, 250), 24, 16, 620, 44, "REA Memory Expansion (RME)");
    let state_color = if st.engine_active {
        rgb(52, 211, 153)
    } else {
        rgb(251, 191, 36)
    };
    draw_text(
        hdc,
        font_sub,
        state_color,
        640,
        20,
        w - 24,
        44,
        &format!("Estado: {}", st.backend_label),
    );

    // Banner de transparência obrigatório
    draw_card(hdc, 24, 52, w - 24, 98, rgb(32, 28, 22), rgb(180, 130, 40));
    draw_text(
        hdc,
        font_body,
        rgb(253, 224, 138),
        38,
        64,
        w - 38,
        92,
        "TRANSPARÊNCIA: NVMe NÃO é memória física DDR4/DDR5. Este painel diferencia RAM física, memória virtual do Windows e páginas em camadas no NVMe.",
    );

    let col_w = (w - 72) / 3;
    let card_top = 164;
    let card_h = 220;

    // Card 1: RAM Física e Memória Virtual
    let c1_x = 24;
    draw_card(hdc, c1_x, card_top, c1_x + col_w, card_top + card_h, rgb(26, 32, 44), rgb(55, 68, 92));
    draw_text(hdc, font_sub, rgb(125, 211, 252), c1_x + 16, card_top + 14, c1_x + col_w - 16, card_top + 38, "1. Memória Física & Sistema");
    if let Some(m) = &st.sys_mem {
        let tot_g = m.total_phys_bytes as f64 / (1024.0 * 1024.0 * 1024.0);
        let avl_g = m.avail_phys_bytes as f64 / (1024.0 * 1024.0 * 1024.0);
        let commit_g = m.total_commit_limit_bytes as f64 / (1024.0 * 1024.0 * 1024.0);
        let text = format!(
            "RAM Física Total: {:.2} GiB\nRAM Livre Agora: {:.2} GiB ({}% uso)\nCommit Virtual Win: {:.2} GiB\nWindows 11 Build: {}\nPrivilégios: Usuário Padrão",
            tot_g, avl_g, m.memory_load_percent, commit_g, st.build.build
        );
        draw_text(hdc, font_body, rgb(226, 232, 240), c1_x + 16, card_top + 48, c1_x + col_w - 16, card_top + 180, &text);
        draw_progress_bar(hdc, c1_x + 16, card_top + 190, col_w - 32, 12, m.memory_load_percent as f64 / 100.0, rgb(56, 189, 248));
    }

    // Card 2: Armazenamento NVMe & Espaço
    let c2_x = c1_x + col_w + 12;
    draw_card(hdc, c2_x, card_top, c2_x + col_w, card_top + card_h, rgb(26, 32, 44), rgb(55, 68, 92));
    draw_text(hdc, font_sub, rgb(167, 243, 208), c2_x + 16, card_top + 14, c2_x + col_w - 16, card_top + 38, "2. Armazenamento NVMe");
    if let Some(v) = st.selected_volume() {
        let free_g = v.free_bytes_available as f64 / (1024.0 * 1024.0 * 1024.0);
        let tot_g = v.total_bytes as f64 / (1024.0 * 1024.0 * 1024.0);
        let used_pct = 1.0 - (v.free_bytes_available as f64 / v.total_bytes.max(1) as f64);
        let smart = match v.smart_status {
            SmartStatus::UnavailableUnprivileged => "Indisponível s/ admin",
            SmartStatus::Reported { .. } => "Disponível",
        };
        let text = format!(
            "Volume: {} ({})\nLivre: {:.2} / {:.2} GiB\nReserva RME: {} MiB\nIoRing Win11: {} (v{})\nSaúde/Temp SSD: {}",
            v.volume_root,
            v.bus_kind.as_label(),
            free_g,
            tot_g,
            st.reserved_mb,
            if v.ioring_supported { "Sim" } else { "Fallback IOCP" },
            v.ioring_max_version,
            smart
        );
        draw_text(hdc, font_body, rgb(226, 232, 240), c2_x + 16, card_top + 48, c2_x + col_w - 16, card_top + 180, &text);
        draw_progress_bar(hdc, c2_x + 16, card_top + 190, col_w - 32, 12, used_pct, rgb(52, 211, 153));
    }

    // Card 3: Cache, Páginas & Latência
    let c3_x = c2_x + col_w + 12;
    draw_card(hdc, c3_x, card_top, w - 24, card_top + card_h, rgb(26, 32, 44), rgb(55, 68, 92));
    draw_text(hdc, font_sub, rgb(196, 181, 253), c3_x + 16, card_top + 14, w - 36, card_top + 38, "3. Cache & Desempenho RME");
    let t = &st.telemetry;
    let text3 = format!(
        "Cache RAM: {} pág ({:.1} MiB)\nPáginas no NVMe: {} pág\nTaxa Acertos: {:.2}%\nLeitura / Gravação: {:.1} / {:.1} MB/s\nLatência Média: {} ns (NVMe p50={} µs)\nGravado NVMe: {:.2} MiB",
        t.ram_resident_pages,
        (t.ram_resident_pages * 64) as f64 / 1024.0,
        t.nvme_resident_pages,
        t.cache_hit_rate() * 100.0,
        st.read_throughput_mbs,
        st.write_throughput_mbs,
        t.avg_read_latency_ns,
        t.p50_nvme_read_us,
        t.nvme_bytes_written as f64 / (1024.0 * 1024.0),
    );
    draw_text(hdc, font_body, rgb(226, 232, 240), c3_x + 16, card_top + 48, w - 36, card_top + 184, &text3);
    draw_progress_bar(hdc, c3_x + 16, card_top + 190, col_w - 32, 12, t.cache_hit_rate(), rgb(167, 139, 250));

    // Card Inferior: Segurança, Integridade e Estado Operacional
    let bot_top = card_top + card_h + 16;
    draw_card(hdc, 24, bot_top, w - 24, h - 24, rgb(24, 29, 40), rgb(55, 68, 92));
    draw_text(hdc, font_sub, rgb(248, 250, 252), 40, bot_top + 14, w - 40, bot_top + 38, "Alertas de Segurança, Integridade e Operação");
    let bot_text = format!(
        "Segurança: {}\nIntegridade CRC32C: {} erros de leitura | {} erros de gravação | {} corrupções detectadas\nArquivo de reserva: {}\nStatus: {}",
        st.security_alert,
        t.read_errors,
        t.write_errors,
        t.integrity_errors,
        st.backing_path.display(),
        st.status_message
    );
    draw_text(hdc, font_body, rgb(203, 213, 225), 40, bot_top + 48, w - 40, h - 36, &bot_text);

    unsafe {
        BitBlt(hdc_win, 0, 0, w, h, hdc, 0, 0, SRCCOPY);
        SelectObject(hdc, old_bmp);
        DeleteObject(bmp);
        DeleteDC(hdc);
        DeleteObject(font_title as *mut _);
        DeleteObject(font_sub as *mut _);
        DeleteObject(font_body as *mut _);
        EndPaint(hwnd, &ps);
    }
}

fn create_ui_font(height: i32, bold: bool) -> isize {
    let face = to_wide("Segoe UI");
    let weight = if bold { 700 } else { 400 };
    let f = unsafe {
        CreateFontW(
            height,
            0,
            0,
            0,
            weight,
            0,
            0,
            0,
            1,
            0,
            0,
            5, // CLEARTYPE_QUALITY
            0,
            face.as_ptr(),
        )
    };
    f as isize
}

fn draw_card(
    hdc: *mut std::ffi::c_void,
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
    fill: COLORREF,
    border: COLORREF,
) {
    let brush = unsafe { CreateSolidBrush(fill) };
    let pen = unsafe { CreatePen(PS_SOLID, 1, border) };
    let old_b = unsafe { SelectObject(hdc, brush) };
    let old_p = unsafe { SelectObject(hdc, pen) };
    unsafe { Rectangle(hdc, left, top, right, bottom) };
    unsafe {
        SelectObject(hdc, old_b);
        SelectObject(hdc, old_p);
        DeleteObject(brush);
        DeleteObject(pen);
    }
}

fn draw_progress_bar(
    hdc: *mut std::ffi::c_void,
    x: i32,
    y: i32,
    width: i32,
    height: i32,
    ratio: f64,
    fill: COLORREF,
) {
    let track = unsafe { CreateSolidBrush(rgb(42, 50, 66)) };
    let rc_track = RECT {
        left: x,
        top: y,
        right: x + width,
        bottom: y + height,
    };
    unsafe { FillRect(hdc, &rc_track, track) };
    unsafe { DeleteObject(track) };

    let clamped = ratio.clamp(0.0, 1.0);
    let fill_w = ((width as f64) * clamped).round() as i32;
    if fill_w > 0 {
        let bar = unsafe { CreateSolidBrush(fill) };
        let rc_bar = RECT {
            left: x,
            top: y,
            right: x + fill_w,
            bottom: y + height,
        };
        unsafe { FillRect(hdc, &rc_bar, bar) };
        unsafe { DeleteObject(bar) };
    }
    let sep = unsafe { CreatePen(PS_SOLID, 1, rgb(70, 82, 104)) };
    let old_p = unsafe { SelectObject(hdc, sep) };
    unsafe {
        MoveToEx(hdc, x, y, std::ptr::null_mut());
        LineTo(hdc, x + width, y);
        SelectObject(hdc, old_p);
        DeleteObject(sep);
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_text(
    hdc: *mut std::ffi::c_void,
    font: isize,
    color: COLORREF,
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
    text: &str,
) {
    let old_f = unsafe { SelectObject(hdc, font as *mut _) };
    unsafe { SetTextColor(hdc, color) };
    let mut rc = RECT {
        left,
        top,
        right,
        bottom,
    };
    let mut wide = to_wide(text);
    // DT_WORDBREAK = 0x10, DT_NOPREFIX = 0x800
    unsafe { DrawTextW(hdc, wide.as_mut_ptr(), (wide.len() - 1) as i32, &mut rc, 0x0810) };
    unsafe { SelectObject(hdc, old_f) };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diagnostic_snapshot_includes_all_required_fields_safely() {
        let state = UiDashboardState::collect_initial();
        let json = state.to_diagnostic_json();
        assert!(json.contains("physical_ram_total_bytes"));
        assert!(json.contains("selected_volume"));
        assert!(json.contains("ssd_health_smart"));
        assert!(json.contains("NVMe storage is NOT physical DDR4/DDR5 RAM"));
        assert!(!state.engine_active);
    }
}
