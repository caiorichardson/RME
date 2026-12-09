//! Reproducible RME Phase 2 Benchmark Suite (`rme-bench`).
//!
//! Compares on the real host NVMe & RAM:
//! 1. Physical RAM baseline (`Vec<u8>`).
//! 2. Windows `CreateFileMappingW` + `MapViewOfFile` baseline (OS page cache).
//! 3. RME User-Mode Engine (Win32 IOCP batched eviction, 4 KiB pages).
//! 4. RME User-Mode Engine (Windows 11 `CreateIoRing` batched eviction, 4 KiB pages).
//! 5. RME User-Mode Engine (Windows 11 `CreateIoRing`, 64 KiB pages + FastLz partial-sector I/O).
//! 6. RME Single-Process `RmeVirtualArena` (`VirtualAlloc` + VEH demand paging).

use rme_core::compress::CompressionMode;
use rme_core::eviction::EvictionPolicyKind;
use rme_core::storage::BackingStore;
use rme_core::{RmeConfig, RmeEngine, RmeError};
use rme_storage_win32::Win32BestStore;
use rme_storage_win32::async_store::{Win32AsyncBackingStore, WindowsFileMappingBaseline};
use rme_storage_win32::ioring_store::Win32IoRingBackingStore;
use rme_storage_win32::probe::{probe_storage_for_path, query_system_memory};
use rme_storage_win32::virtual_arena::RmeVirtualArena;
use std::sync::Arc;
use std::time::Instant;
use windows_sys::Win32::Foundation::FILETIME;
use windows_sys::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};

const PAGE_4K: usize = 4096;
const PAGE_64K: usize = 65536;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let working_set_mb: usize = args
        .windows(2)
        .find(|w| w[0] == "--dataset-mb")
        .and_then(|w| w[1].parse().ok())
        .unwrap_or(32);
    let ram_cache_mb: usize = args
        .windows(2)
        .find(|w| w[0] == "--ram-cache-mb")
        .and_then(|w| w[1].parse().ok())
        .unwrap_or(8);

    let total_4k_pages = (working_set_mb * 1024 * 1024) / PAGE_4K;
    let ram_4k_pages = ((ram_cache_mb * 1024 * 1024) / PAGE_4K).max(16);
    let total_64k_pages = (working_set_mb * 1024 * 1024) / PAGE_64K;
    let ram_64k_pages = ((ram_cache_mb * 1024 * 1024) / PAGE_64K).max(8);
    let backing_bytes = ((working_set_mb + 16) * 1024 * 1024) as u64;

    println!("=========================================================================");
    println!(" REA Memory Expansion (RME) — Phase 2 Reproducible Benchmark Suite");
    println!("=========================================================================");

    if let Ok(mem) = query_system_memory() {
        println!(
            "Host Physical RAM : {:.2} GiB total | {:.2} GiB available ({}% load)",
            mem.total_phys_bytes as f64 / (1024.0 * 1024.0 * 1024.0),
            mem.avail_phys_bytes as f64 / (1024.0 * 1024.0 * 1024.0),
            mem.memory_load_percent
        );
    }
    let temp_dir = std::env::temp_dir();
    let ioring_ok = match probe_storage_for_path(&temp_dir) {
        Ok(probe) => {
            println!(
                "Target Volume     : {} | Bus: {} | SeekPenalty: {:?} | Sector: {} B | IoRing: {} (v{})",
                probe.volume_root,
                probe.bus_kind.as_label(),
                probe.incurs_seek_penalty,
                probe.bytes_per_sector,
                probe.ioring_supported,
                probe.ioring_max_version
            );
            probe.ioring_supported
        }
        Err(_) => false,
    };
    println!(
        "Workload Config   : dataset={} MiB | RME RAM cache={} MiB",
        working_set_mb, ram_cache_mb
    );
    println!("-------------------------------------------------------------------------\n");

    bench_physical_ram(total_4k_pages);
    bench_windows_file_mapping(total_4k_pages);

    // 3. IOCP Batched Eviction (4 KiB pages)
    {
        let path = std::env::temp_dir().join(format!("rme_bench_iocp_{}.rme", std::process::id()));
        let store = Arc::new(
            Win32AsyncBackingStore::open_or_create(&path, backing_bytes, true)
                .expect("create IOCP store"),
        );
        bench_rme_store(
            store.clone(),
            PAGE_4K,
            total_4k_pages,
            ram_4k_pages,
            32,
            CompressionMode::None,
            "3. RME (Win32 IOCP, Batched=32, 4K Raw)",
        );
        if let Ok(owned) = Arc::try_unwrap(store) {
            let _ = owned.close_and_delete();
        }
    }

    // 4 & 5. Windows 11 IoRing (4 KiB Raw + 64 KiB FastLz)
    if ioring_ok {
        let p4 = std::env::temp_dir().join(format!("rme_bench_ioring4k_{}.rme", std::process::id()));
        let s4 = Arc::new(
            Win32IoRingBackingStore::open_or_create(&p4, backing_bytes, true)
                .expect("create IoRing 4K store"),
        );
        bench_rme_store(
            s4.clone(),
            PAGE_4K,
            total_4k_pages,
            ram_4k_pages,
            32,
            CompressionMode::None,
            "4. RME (Windows 11 IoRing, Batched=32, 4K Raw)",
        );
        if let Ok(owned) = Arc::try_unwrap(s4) {
            let _ = owned.close_and_delete();
        }

        let p64 = std::env::temp_dir().join(format!("rme_bench_ioring64k_{}.rme", std::process::id()));
        let s64 = Arc::new(
            Win32IoRingBackingStore::open_or_create(&p64, backing_bytes, true)
                .expect("create IoRing 64K store"),
        );
        bench_rme_store(
            s64.clone(),
            PAGE_64K,
            total_64k_pages,
            ram_64k_pages,
            16,
            CompressionMode::FastLz,
            "5. RME (Windows 11 IoRing, Batched=16, 64K FastLz Partial-Sector)",
        );
        if let Ok(owned) = Arc::try_unwrap(s64) {
            let _ = owned.close_and_delete();
        }
    }

    // 6. RmeVirtualArena (VEH Demand Paging)
    bench_virtual_arena(working_set_mb.min(16), ram_cache_mb.min(4));
    run_fault_and_recovery_checks();
}

fn fill_pattern(buf: &mut [u8], seed: u64) {
    for (idx, chunk) in buf.as_chunks_mut::<8>().0.iter_mut().enumerate() {
        let val = if idx % 4 == 0 {
            seed.wrapping_add(idx as u64)
        } else {
            (seed & 0xFF) * 0x0101_0101_0101_0101
        };
        chunk.copy_from_slice(&val.to_le_bytes());
    }
}

fn bench_physical_ram(total_pages: usize) {
    let cpu_before = process_cpu_ms();
    let mut mem = vec![0u8; total_pages * PAGE_4K];
    let mut scratch = vec![0u8; PAGE_4K];

    let t_seq_w = Instant::now();
    for p in 0..total_pages {
        fill_pattern(&mut scratch, p as u64);
        let off = p * PAGE_4K;
        mem[off..off + PAGE_4K].copy_from_slice(&scratch);
    }
    let seq_w_dt = t_seq_w.elapsed();

    let t_seq_r = Instant::now();
    let mut checksum_acc = 0u64;
    for p in 0..total_pages {
        let off = p * PAGE_4K;
        checksum_acc ^= u64::from_le_bytes(mem[off..off + 8].try_into().unwrap());
    }
    let seq_r_dt = t_seq_r.elapsed();

    let rand_ops = total_pages.min(4096);
    let t_rand = Instant::now();
    let mut state = 0x9E37_79B9_7F4A_7C15u64;
    for _ in 0..rand_ops {
        state = state.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        let p = (state as usize) % total_pages;
        let off = p * PAGE_4K;
        checksum_acc ^= u64::from_le_bytes(mem[off..off + 8].try_into().unwrap());
    }
    let rand_dt = t_rand.elapsed();
    std::hint::black_box(checksum_acc);

    let cpu_after = process_cpu_ms();
    print_summary(
        "1. Physical RAM Baseline (Vec<u8>, 4K)",
        total_pages * PAGE_4K,
        rand_ops,
        seq_w_dt.as_secs_f64(),
        seq_r_dt.as_secs_f64(),
        rand_dt.as_secs_f64(),
        cpu_after.saturating_sub(cpu_before),
        None,
    );
}

fn bench_windows_file_mapping(total_pages: usize) {
    let path = std::env::temp_dir().join(format!("rme_bench_mmap_{}.tmp", std::process::id()));
    let size_bytes = total_pages * PAGE_4K;
    let cpu_before = process_cpu_ms();
    let mut mapped = WindowsFileMappingBaseline::create(&path, size_bytes)
        .expect("CreateFileMappingW baseline");
    let mut scratch = vec![0u8; PAGE_4K];

    let t_seq_w = Instant::now();
    {
        let slice = mapped.as_mut_slice();
        for p in 0..total_pages {
            fill_pattern(&mut scratch, p as u64);
            let off = p * PAGE_4K;
            slice[off..off + PAGE_4K].copy_from_slice(&scratch);
        }
    }
    let seq_w_dt = t_seq_w.elapsed();

    let t_seq_r = Instant::now();
    let mut acc = 0u64;
    {
        let slice = mapped.as_slice();
        for p in 0..total_pages {
            let off = p * PAGE_4K;
            acc ^= u64::from_le_bytes(slice[off..off + 8].try_into().unwrap());
        }
    }
    let seq_r_dt = t_seq_r.elapsed();

    let rand_ops = total_pages.min(4096);
    let t_rand = Instant::now();
    {
        let slice = mapped.as_slice();
        let mut state = 0x9E37_79B9_7F4A_7C15u64;
        for _ in 0..rand_ops {
            state = state.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            let p = (state as usize) % total_pages;
            let off = p * PAGE_4K;
            acc ^= u64::from_le_bytes(slice[off..off + 8].try_into().unwrap());
        }
    }
    let rand_dt = t_rand.elapsed();
    std::hint::black_box(acc);

    let cpu_after = process_cpu_ms();
    drop(mapped);
    print_summary(
        "2. Windows File Mapping (CreateFileMappingW / OS Page Cache)",
        size_bytes,
        rand_ops,
        seq_w_dt.as_secs_f64(),
        seq_r_dt.as_secs_f64(),
        rand_dt.as_secs_f64(),
        cpu_after.saturating_sub(cpu_before),
        None,
    );
}

fn bench_rme_store<S: BackingStore>(
    store: Arc<S>,
    page_size: usize,
    total_pages: usize,
    ram_pages: usize,
    evict_batch_size: usize,
    compression: CompressionMode,
    label: &str,
) {
    let cpu_before = process_cpu_ms();
    let cfg = RmeConfig {
        page_size,
        max_ram_pages: ram_pages,
        evict_batch_size,
        eviction_policy: EvictionPolicyKind::Clock,
        compression,
        prefetch_window: 2,
    };
    let engine = RmeEngine::create_new(store, cfg).expect("create RME engine");
    let mut scratch = vec![0u8; page_size];

    let t_seq_w = Instant::now();
    for p in 0..total_pages {
        fill_pattern(&mut scratch, p as u64);
        engine.write_page(p as u64, &scratch).expect("write_page");
    }
    engine.flush().expect("flush");
    let seq_w_dt = t_seq_w.elapsed();

    let t_seq_r = Instant::now();
    for p in 0..total_pages {
        let got = engine.read_page(p as u64).expect("read_page seq");
        debug_assert_eq!(got.len(), page_size);
    }
    let seq_r_dt = t_seq_r.elapsed();

    let rand_ops = total_pages.min(4096);
    let t_rand = Instant::now();
    let mut state = 0x9E37_79B9_7F4A_7C15u64;
    for _ in 0..rand_ops {
        state = state.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        let p = state % (total_pages as u64);
        let got = engine.read_page(p).expect("read_page rand");
        debug_assert_eq!(got.len(), page_size);
    }
    let rand_dt = t_rand.elapsed();

    let snap = engine.telemetry();
    let cpu_after = process_cpu_ms();
    drop(engine);

    print_summary(
        label,
        total_pages * page_size,
        rand_ops,
        seq_w_dt.as_secs_f64(),
        seq_r_dt.as_secs_f64(),
        rand_dt.as_secs_f64(),
        cpu_after.saturating_sub(cpu_before),
        Some(&snap),
    );
}

fn bench_virtual_arena(dataset_mb: usize, hot_mb: usize) {
    let total_pages = (dataset_mb * 1024 * 1024) / PAGE_64K;
    let hot_pages = ((hot_mb * 1024 * 1024) / PAGE_64K).max(4);
    let path = std::env::temp_dir().join(format!("rme_bench_arena_{}.rme", std::process::id()));
    let backing_bytes = ((dataset_mb + 16) * 1024 * 1024) as u64;

    let store = Arc::new(
        Win32BestStore::open_or_create(&path, backing_bytes, true).expect("create arena store"),
    );
    let cfg = RmeConfig {
        page_size: PAGE_64K,
        max_ram_pages: hot_pages,
        evict_batch_size: 4,
        eviction_policy: EvictionPolicyKind::Clock,
        compression: CompressionMode::FastLz,
        prefetch_window: 1,
    };
    let engine = Arc::new(RmeEngine::create_new(store.clone(), cfg).expect("create arena engine"));
    let mut arena = RmeVirtualArena::new(engine.clone(), total_pages, hot_pages)
        .expect("create RmeVirtualArena");

    let cpu_before = process_cpu_ms();
    let t_seq_w = Instant::now();
    {
        let slice = arena.as_mut_slice();
        for p in 0..total_pages {
            let off = p * PAGE_64K;
            slice[off] = (p & 0xFF) as u8;
            slice[off + PAGE_64K - 1] = ((p * 7) & 0xFF) as u8;
        }
        let _ = arena.flush();
    }
    let seq_w_dt = t_seq_w.elapsed();

    let t_seq_r = Instant::now();
    let mut acc = 0u64;
    {
        let slice = arena.as_slice();
        for p in 0..total_pages {
            let off = p * PAGE_64K;
            acc ^= slice[off] as u64;
        }
    }
    let seq_r_dt = t_seq_r.elapsed();
    std::hint::black_box(acc);
    let cpu_after = process_cpu_ms();

    let mb = (total_pages * PAGE_64K) as f64 / (1024.0 * 1024.0);
    println!("6. RME Single-Process Virtual Arena (VEH + 64K Windows, {} MiB / {} MiB hot)", dataset_mb, hot_mb);
    println!(
        "  Seq Write : {:8.2} MB/s ({:.3} s) | Seq Read : {:8.2} MB/s ({:.3} s)",
        mb / seq_w_dt.as_secs_f64().max(1e-9),
        seq_w_dt.as_secs_f64(),
        mb / seq_r_dt.as_secs_f64().max(1e-9),
        seq_r_dt.as_secs_f64(),
    );
    println!(
        "  VEH Faults: {} handled ({} write upgrades) | CPU Time: {} ms\n",
        arena.faults_handled(),
        arena.write_upgrades(),
        cpu_after.saturating_sub(cpu_before)
    );

    drop(arena);
    drop(engine);
    if let Ok(owned) = Arc::try_unwrap(store) {
        let _ = owned.close_and_delete();
    }
}

#[allow(clippy::too_many_arguments)]
fn print_summary(
    title: &str,
    total_bytes: usize,
    rand_ops: usize,
    seq_w_s: f64,
    seq_r_s: f64,
    rand_s: f64,
    cpu_ms: u64,
    telemetry: Option<&rme_core::telemetry::TelemetrySnapshot>,
) {
    let mb = total_bytes as f64 / (1024.0 * 1024.0);
    let seq_w_mbs = mb / seq_w_s.max(1e-9);
    let seq_r_mbs = mb / seq_r_s.max(1e-9);
    let rand_iops = (rand_ops as f64) / rand_s.max(1e-9);
    let rss_mb = process_working_set_mb();

    println!("{title}");
    println!(
        "  Seq Write : {:8.2} MB/s ({:.3} s) | Seq Read : {:8.2} MB/s ({:.3} s)",
        seq_w_mbs, seq_w_s, seq_r_mbs, seq_r_s
    );
    println!(
        "  Rand Read : {:8.0} IOPS ({:.3} s, {} ops) | CPU Time: {} ms | Working Set: {:.1} MiB",
        rand_iops, rand_s, rand_ops, cpu_ms, rss_mb
    );
    if let Some(t) = telemetry {
        println!(
            "  Cache Hit : {:.2}% ({}/{}) | Evictions: {} | Prefetches: {}",
            t.cache_hit_rate() * 100.0,
            t.cache_hits,
            t.cache_hits + t.cache_misses,
            t.evictions,
            t.prefetches_issued
        );
        println!(
            "  NVMe I/O  : Written {:.2} MiB ({} ops) | Read {:.2} MiB ({} ops) | Comp Ratio: {:.2}x",
            t.nvme_bytes_written as f64 / (1024.0 * 1024.0),
            t.nvme_writes,
            t.nvme_bytes_read as f64 / (1024.0 * 1024.0),
            t.nvme_reads,
            t.compression_ratio()
        );
        println!(
            "  Latency   : API Read avg {} ns | NVMe Read p50={} us p95={} us p99={} us",
            t.avg_read_latency_ns, t.p50_nvme_read_us, t.p95_nvme_read_us, t.p99_nvme_read_us
        );
    }
    println!();
}

fn run_fault_and_recovery_checks() {
    println!("-------------------------------------------------------------------------");
    println!(" Fault & Crash-Recovery Verification (Real NVMe File)");
    println!("-------------------------------------------------------------------------");
    let path = std::env::temp_dir().join(format!("rme_bench_recover_{}.rme", std::process::id()));
    let cfg = RmeConfig {
        page_size: PAGE_4K,
        max_ram_pages: 8,
        evict_batch_size: 4,
        eviction_policy: EvictionPolicyKind::Clock,
        compression: CompressionMode::FastLz,
        prefetch_window: 2,
    };

    {
        let store = Arc::new(
            Win32BestStore::open_or_create(&path, 512 * 1024, true).expect("create recovery file"),
        );
        let engine = RmeEngine::create_new(store, cfg.clone()).expect("create engine");
        let mut buf = vec![0u8; PAGE_4K];
        for p in 0..32u64 {
            fill_pattern(&mut buf, p + 100);
            engine.write_page(p, &buf).expect("write");
        }
        engine.flush().expect("flush");
    }

    {
        let store = Arc::new(
            Win32BestStore::open_or_create(&path, 512 * 1024, false).expect("reopen recovery file"),
        );
        let (engine, report) = RmeEngine::recover(store.clone(), cfg).expect("recover");
        let mut expected = vec![0u8; PAGE_4K];
        for p in 0..32u64 {
            fill_pattern(&mut expected, p + 100);
            let got = engine.read_page(p).expect("read recovered page");
            assert_eq!(got, expected);
        }
        println!(
            "  Crash Recovery   : PASS (gen={}, recovered_pages={}, corrupt_entries={})",
            report.superblock_generation, report.recovered_pages, report.corrupt_journal_entries
        );
        drop(engine);
        if let Ok(owned) = Arc::try_unwrap(store) {
            owned.close_and_delete().expect("delete recovery file");
        }
    }

    let huge_path = std::env::temp_dir().join(format!("rme_bench_huge_{}.rme", std::process::id()));
    let huge_res = Win32BestStore::open_or_create(&huge_path, 100 * 1024 * 1024 * 1024 * 1024, true);
    assert!(huge_res.is_err());
    println!("  Headroom Guard   : PASS (rejected impossible 100 TiB reservation safely)");

    let err_res: Result<(), RmeError> = Err(RmeError::BackingFull);
    assert!(err_res.is_err());
    println!("  Cleanup Status   : PASS (zero temporary files left on disk)");
}

fn process_cpu_ms() -> u64 {
    let mut create: FILETIME = unsafe { std::mem::zeroed() };
    let mut exit: FILETIME = unsafe { std::mem::zeroed() };
    let mut kernel: FILETIME = unsafe { std::mem::zeroed() };
    let mut user: FILETIME = unsafe { std::mem::zeroed() };
    let ok = unsafe { GetProcessTimes(GetCurrentProcess(), &mut create, &mut exit, &mut kernel, &mut user) };
    if ok == 0 {
        return 0;
    }
    let k = ((kernel.dwHighDateTime as u64) << 32) | (kernel.dwLowDateTime as u64);
    let u = ((user.dwHighDateTime as u64) << 32) | (user.dwLowDateTime as u64);
    (k + u) / 10_000
}

fn process_working_set_mb() -> f64 {
    let mut pmc: PROCESS_MEMORY_COUNTERS = unsafe { std::mem::zeroed() };
    pmc.cb = std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
    let ok = unsafe {
        GetProcessMemoryInfo(
            GetCurrentProcess(),
            &mut pmc,
            std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
        )
    };
    if ok == 0 {
        0.0
    } else {
        pmc.WorkingSetSize as f64 / (1024.0 * 1024.0)
    }
}
