//! Windows 11 physical memory, volume geometry, NVMe bus detection, and IoRing capability probing.
//!
//! All probes are read-only and designed to run under a standard unprivileged user token.

use std::ffi::c_void;
use std::path::Path;
use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, GetDiskFreeSpaceExW,
    GetDiskFreeSpaceW, GetDriveTypeW, GetLogicalDrives, GetVolumePathNameW, OPEN_EXISTING,
};
use windows_sys::Win32::System::IO::DeviceIoControl;
use windows_sys::Win32::System::Ioctl::{
    DEVICE_SEEK_PENALTY_DESCRIPTOR, IOCTL_STORAGE_QUERY_PROPERTY, PropertyStandardQuery,
    STORAGE_DEVICE_DESCRIPTOR, STORAGE_PROPERTY_QUERY, StorageDeviceProperty,
    StorageDeviceSeekPenaltyProperty,
};
use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};

#[derive(Clone, Debug)]
pub struct SystemMemoryInfo {
    pub total_phys_bytes: u64,
    pub avail_phys_bytes: u64,
    pub total_commit_limit_bytes: u64,
    pub avail_commit_bytes: u64,
    pub memory_load_percent: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StorageBusKind {
    Nvme,
    Sata,
    Usb,
    Other(u32),
    Unknown,
}

impl StorageBusKind {
    pub fn as_label(self) -> &'static str {
        match self {
            Self::Nvme => "NVMe",
            Self::Sata => "SATA",
            Self::Usb => "USB",
            Self::Other(_) => "Other",
            Self::Unknown => "Unknown",
        }
    }
}

#[derive(Clone, Debug)]
pub enum SmartStatus {
    UnavailableUnprivileged,
    Reported {
        temperature_c: Option<u32>,
        wear_percent: Option<u32>,
    },
}

#[derive(Clone, Debug)]
pub struct StorageProbeReport {
    pub volume_root: String,
    pub total_bytes: u64,
    pub free_bytes_available: u64,
    pub bytes_per_sector: u32,
    pub bus_kind: StorageBusKind,
    pub incurs_seek_penalty: Option<bool>,
    pub ioring_supported: bool,
    pub ioring_max_version: u32,
    pub smart_status: SmartStatus,
}

pub fn query_system_memory() -> Result<SystemMemoryInfo, String> {
    // SAFETY: `MEMORYSTATUSEX` is a plain C struct; `dwLength` is initialized immediately.
    let mut status: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
    status.dwLength = std::mem::size_of::<MEMORYSTATUSEX>() as u32;
    // SAFETY: `status.dwLength` is initialized to the exact struct size.
    let ok = unsafe { GlobalMemoryStatusEx(&mut status) };
    if ok == 0 {
        return Err(format!(
            "GlobalMemoryStatusEx failed: OS error {}",
            std::io::Error::last_os_error()
        ));
    }
    Ok(SystemMemoryInfo {
        total_phys_bytes: status.ullTotalPhys,
        avail_phys_bytes: status.ullAvailPhys,
        total_commit_limit_bytes: status.ullTotalPageFile,
        avail_commit_bytes: status.ullAvailPageFile,
        memory_load_percent: status.dwMemoryLoad,
    })
}

pub fn probe_storage_for_path(path: &Path) -> Result<StorageProbeReport, String> {
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map_err(|e| e.to_string())?
            .join(path)
    };
    let target_str = abs.to_string_lossy();
    let wide_target = to_wide_null(&target_str);

    let mut root_buf = [0u16; 260];
    // SAFETY: valid wide pointers and output buffer length.
    let got_root = unsafe {
        GetVolumePathNameW(
            wide_target.as_ptr(),
            root_buf.as_mut_ptr(),
            root_buf.len() as u32,
        )
    };
    if got_root == 0 {
        return Err(format!(
            "GetVolumePathNameW failed for '{}': {}",
            target_str,
            std::io::Error::last_os_error()
        ));
    }
    let root_len = root_buf.iter().position(|&c| c == 0).unwrap_or(root_buf.len());
    let volume_root = String::from_utf16_lossy(&root_buf[..root_len]);
    let wide_root = to_wide_null(&volume_root);

    let mut free_avail = 0u64;
    let mut total_bytes = 0u64;
    let mut total_free = 0u64;
    // SAFETY: valid wide root string and output pointers.
    let ok_space = unsafe {
        GetDiskFreeSpaceExW(
            wide_root.as_ptr(),
            &mut free_avail,
            &mut total_bytes,
            &mut total_free,
        )
    };
    if ok_space == 0 {
        return Err(format!(
            "GetDiskFreeSpaceExW failed for '{volume_root}': {}",
            std::io::Error::last_os_error()
        ));
    }

    let mut sectors_per_cluster = 0u32;
    let mut bytes_per_sector = 0u32;
    let mut free_clusters = 0u32;
    let mut total_clusters = 0u32;
    // SAFETY: valid wide root string and output pointers.
    let ok_geom = unsafe {
        GetDiskFreeSpaceW(
            wide_root.as_ptr(),
            &mut sectors_per_cluster,
            &mut bytes_per_sector,
            &mut free_clusters,
            &mut total_clusters,
        )
    };
    if ok_geom == 0 || bytes_per_sector == 0 {
        bytes_per_sector = 4096;
    }

    let (bus_kind, incurs_seek_penalty) = query_volume_storage_properties(&volume_root);
    let (ioring_supported, ioring_max_version) = probe_ioring_capabilities();

    Ok(StorageProbeReport {
        volume_root,
        total_bytes,
        free_bytes_available: free_avail,
        bytes_per_sector,
        bus_kind,
        incurs_seek_penalty,
        ioring_supported,
        ioring_max_version,
        // Unprivileged Win32 tokens do not expose raw NVMe SMART logs without admin/vendor IOCTLs.
        smart_status: SmartStatus::UnavailableUnprivileged,
    })
}

fn query_volume_storage_properties(volume_root: &str) -> (StorageBusKind, Option<bool>) {
    // Convert "C:\" -> "\\.\C:" for IOCTL_STORAGE_QUERY_PROPERTY with 0 desired access.
    let trimmed = volume_root.trim_end_matches('\\');
    if trimmed.is_empty() {
        return (StorageBusKind::Unknown, None);
    }
    let dev_path = format!(r"\\.\{trimmed}");
    let wide_dev = to_wide_null(&dev_path);
    // SAFETY: opening volume handle with zero access permits metadata/property IOCTLs safely.
    let handle = unsafe {
        CreateFileW(
            wide_dev.as_ptr(),
            0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            std::ptr::null(),
            OPEN_EXISTING,
            0,
            std::ptr::null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        return (StorageBusKind::Unknown, None);
    }

    let bus = query_bus_type(handle);
    let seek = query_seek_penalty(handle);
    // SAFETY: `handle` is valid and owned by this function.
    unsafe { CloseHandle(handle) };
    (bus, seek)
}

fn query_bus_type(handle: *mut c_void) -> StorageBusKind {
    let query = STORAGE_PROPERTY_QUERY {
        PropertyId: StorageDeviceProperty,
        QueryType: PropertyStandardQuery,
        AdditionalParameters: [0],
    };
    let mut out = [0u8; 1024];
    let mut returned = 0u32;
    // SAFETY: input query struct and output buffer sizes are exact.
    let ok = unsafe {
        DeviceIoControl(
            handle,
            IOCTL_STORAGE_QUERY_PROPERTY,
            (&raw const query).cast(),
            std::mem::size_of::<STORAGE_PROPERTY_QUERY>() as u32,
            out.as_mut_ptr().cast(),
            out.len() as u32,
            &mut returned,
            std::ptr::null_mut(),
        )
    };
    if ok == 0 || (returned as usize) < std::mem::size_of::<STORAGE_DEVICE_DESCRIPTOR>() {
        return StorageBusKind::Unknown;
    }
    // SAFETY: `out` is large enough and aligned/copied via `read_unaligned` for `STORAGE_DEVICE_DESCRIPTOR`.
    let desc = unsafe { std::ptr::read_unaligned(out.as_ptr().cast::<STORAGE_DEVICE_DESCRIPTOR>()) };
    match desc.BusType as u32 {
        17 => StorageBusKind::Nvme,
        11 => StorageBusKind::Sata,
        7 => StorageBusKind::Usb,
        other => StorageBusKind::Other(other),
    }
}

fn query_seek_penalty(handle: *mut c_void) -> Option<bool> {
    let query = STORAGE_PROPERTY_QUERY {
        PropertyId: StorageDeviceSeekPenaltyProperty,
        QueryType: PropertyStandardQuery,
        AdditionalParameters: [0],
    };
    // SAFETY: `DEVICE_SEEK_PENALTY_DESCRIPTOR` is a plain C struct.
    let mut desc: DEVICE_SEEK_PENALTY_DESCRIPTOR = unsafe { std::mem::zeroed() };
    let mut returned = 0u32;
    // SAFETY: exact query and descriptor struct sizes.
    let ok = unsafe {
        DeviceIoControl(
            handle,
            IOCTL_STORAGE_QUERY_PROPERTY,
            (&raw const query).cast(),
            std::mem::size_of::<STORAGE_PROPERTY_QUERY>() as u32,
            (&raw mut desc).cast(),
            std::mem::size_of::<DEVICE_SEEK_PENALTY_DESCRIPTOR>() as u32,
            &mut returned,
            std::ptr::null_mut(),
        )
    };
    if ok == 0 || (returned as usize) < std::mem::size_of::<DEVICE_SEEK_PENALTY_DESCRIPTOR>() {
        None
    } else {
        Some(desc.IncursSeekPenalty != 0)
    }
}

#[repr(C)]
#[derive(Default)]
struct IoRingCapabilitiesProbe {
    max_version: u32,
    max_submission_queue_size: u32,
    max_completion_queue_size: u32,
    feature_flags: u32,
}

fn probe_ioring_capabilities() -> (bool, u32) {
    let kbase = to_wide_null("KernelBase.dll");
    // SAFETY: `KernelBase.dll` is always loaded in Win32 processes; does not increment refcount.
    let hmod = unsafe { GetModuleHandleW(kbase.as_ptr()) };
    if hmod.is_null() {
        return (false, 0);
    }
    // SAFETY: `GetProcAddress` takes a static null-terminated ASCII function name.
    let proc = unsafe { GetProcAddress(hmod, c"QueryIoRingCapabilities".as_ptr().cast()) };
    let Some(fn_ptr) = proc else {
        return (false, 0);
    };
    type QueryIoRingFn = unsafe extern "system" fn(*mut IoRingCapabilitiesProbe) -> i32;
    // SAFETY: signature matches Windows SDK `HRESULT QueryIoRingCapabilities(IORING_CAPABILITIES*)`.
    let query_fn: QueryIoRingFn = unsafe { std::mem::transmute(fn_ptr) };
    let mut caps = IoRingCapabilitiesProbe::default();
    // SAFETY: `caps` is properly initialized and sized.
    let hr = unsafe { query_fn(&mut caps) };
    if hr >= 0 && caps.max_version > 0 {
        (true, caps.max_version)
    } else {
        (false, 0)
    }
}

#[derive(Clone, Debug)]
pub struct WindowsBuildInfo {
    pub major: u32,
    pub minor: u32,
    pub build: u32,
    pub is_windows_11: bool,
}

#[repr(C)]
struct OSVersionInfoExW {
    dw_os_version_info_size: u32,
    dw_major_version: u32,
    dw_minor_version: u32,
    dw_build_number: u32,
    dw_platform_id: u32,
    sz_csd_version: [u16; 128],
    w_service_pack_major: u16,
    w_service_pack_minor: u16,
    w_suite_mask: u16,
    w_product_type: u8,
    w_reserved: u8,
}

/// Queries the real Windows OS build number via `ntdll!RtlGetVersion`.
pub fn query_windows_build() -> WindowsBuildInfo {
    let ntdll = to_wide_null("ntdll.dll");
    // SAFETY: `ntdll.dll` is mapped into every Win32 process.
    let hmod = unsafe { GetModuleHandleW(ntdll.as_ptr()) };
    if !hmod.is_null()
        && let Some(p) = unsafe { GetProcAddress(hmod, c"RtlGetVersion".as_ptr().cast()) }
    {
        type RtlGetVersionFn = unsafe extern "system" fn(*mut OSVersionInfoExW) -> i32;
        let rtl_fn: RtlGetVersionFn = unsafe {
            std::mem::transmute::<unsafe extern "system" fn() -> isize, RtlGetVersionFn>(p)
        };
        let mut info: OSVersionInfoExW = unsafe { std::mem::zeroed() };
        info.dw_os_version_info_size = std::mem::size_of::<OSVersionInfoExW>() as u32;
        if unsafe { rtl_fn(&mut info) } == 0 {
            return WindowsBuildInfo {
                major: info.dw_major_version,
                minor: info.dw_minor_version,
                build: info.dw_build_number,
                is_windows_11: info.dw_major_version >= 10 && info.dw_build_number >= 22000,
            };
        }
    }
    WindowsBuildInfo {
        major: 0,
        minor: 0,
        build: 0,
        is_windows_11: false,
    }
}

/// Enumerates all fixed local volumes (`DRIVE_FIXED`) with storage bus & capacity metadata.
pub fn enumerate_storage_volumes() -> Vec<StorageProbeReport> {
    const DRIVE_FIXED: u32 = 3;
    let mask = unsafe { GetLogicalDrives() };
    let mut reports = Vec::new();
    for letter_idx in 0..26u32 {
        if (mask & (1u32 << letter_idx)) == 0 {
            continue;
        }
        let letter = (b'A' + letter_idx as u8) as char;
        let root = format!("{letter}:\\");
        let wide_root = to_wide_null(&root);
        let drive_type = unsafe { GetDriveTypeW(wide_root.as_ptr()) };
        if drive_type != DRIVE_FIXED {
            continue;
        }
        if let Ok(rep) = probe_storage_for_path(Path::new(&root)) {
            reports.push(rep);
        }
    }
    reports
}

pub(crate) fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}
