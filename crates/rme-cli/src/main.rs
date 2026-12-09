//! `rme-cli` — Painel de Diagnóstico e Protótipo Controlado em Português Brasileiro (PT-BR)
//! do REA Memory Expansion (RME).

use rme_core::compress::CompressionMode;
use rme_core::eviction::EvictionPolicyKind;
use rme_core::{RmeConfig, RmeEngine};
use rme_storage_win32::Win32BestStore;
use rme_storage_win32::probe::{
    SmartStatus, StorageBusKind, probe_storage_for_path, query_system_memory,
};
use std::path::PathBuf;
use std::sync::Arc;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|a| a == "--help" || a == "-h") {
        print_help();
        return;
    }

    let path = args
        .windows(2)
        .find(|w| w[0] == "--path")
        .map(|w| PathBuf::from(&w[1]))
        .unwrap_or_else(|| std::env::temp_dir().join("rme_prototype_store.rme"));

    let reserve_mb: u64 = args
        .windows(2)
        .find(|w| w[0] == "--reserve-mb")
        .and_then(|w| w[1].parse().ok())
        .unwrap_or(64);

    let ram_cache_mb: usize = args
        .windows(2)
        .find(|w| w[0] == "--ram-cache-mb")
        .and_then(|w| w[1].parse().ok())
        .unwrap_or(16);

    let confirm_reserve = args.iter().any(|a| a == "--confirm-reserve");
    let cleanup = args.iter().any(|a| a == "--cleanup");

    if cleanup {
        if path.exists() {
            match std::fs::remove_file(&path) {
                Ok(()) => println!("[RME] Arquivo de armazenamento removido com segurança: {}", path.display()),
                Err(e) => eprintln!("[RME] Falha ao remover '{}': {e}", path.display()),
            }
        } else {
            println!("[RME] Nenhum arquivo residual encontrado em: {}", path.display());
        }
        return;
    }

    print_header_and_diagnostics(&path, reserve_mb);

    if !confirm_reserve {
        println!("\n[ESTADO DO MECANISMO] Modo somente diagnóstico (nenhum espaço foi reservado no disco).");
        println!("Para executar o protótipo controlado e reservar espaço no NVMe, execute com:");
        println!(
            "  rme-cli --reserve-mb {reserve_mb} --ram-cache-mb {ram_cache_mb} --path \"{}\" --confirm-reserve",
            path.display()
        );
        return;
    }

    run_controlled_prototype(&path, reserve_mb, ram_cache_mb);
}

fn print_header_and_diagnostics(path: &std::path::Path, reserve_mb: u64) {
    println!("=========================================================================");
    println!(" REA Memory Expansion (RME) — Painel Experimental v0.1.0-alpha.1 (PT-BR)");
    println!("=========================================================================");
    println!("AVISO DE TRANSPARÊNCIA:");
    println!("  • O RME utiliza armazenamento NVMe como camada adicional de páginas");
    println!("    em espaço de usuário. NVMe NÃO é memória física DDR4/DDR5.");
    println!("  • Capacidade reservada no SSD NÃO altera a RAM física instalada.");
    println!("-------------------------------------------------------------------------");

    match query_system_memory() {
        Ok(mem) => {
            println!(
                "RAM Física Detectada      : {:.2} GiB total | {:.2} GiB livre ({}% em uso)",
                mem.total_phys_bytes as f64 / (1024.0 * 1024.0 * 1024.0),
                mem.avail_phys_bytes as f64 / (1024.0 * 1024.0 * 1024.0),
                mem.memory_load_percent
            );
            println!(
                "Memória Virtual (Commit)  : {:.2} GiB limite | {:.2} GiB disponível",
                mem.total_commit_limit_bytes as f64 / (1024.0 * 1024.0 * 1024.0),
                mem.avail_commit_bytes as f64 / (1024.0 * 1024.0 * 1024.0)
            );
        }
        Err(e) => eprintln!("RAM Física Detectada      : Erro ao consultar ({e})"),
    }

    let probe_target = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(path);
    match probe_storage_for_path(probe_target) {
        Ok(probe) => {
            println!(
                "Dispositivo / Volume      : {} (Barramento: {}, Setor: {} B)",
                probe.volume_root,
                probe.bus_kind.as_label(),
                probe.bytes_per_sector
            );
            println!(
                "Espaço Disponível no Disco: {:.2} GiB livres de {:.2} GiB",
                probe.free_bytes_available as f64 / (1024.0 * 1024.0 * 1024.0),
                probe.total_bytes as f64 / (1024.0 * 1024.0 * 1024.0)
            );
            println!("Capacidade Planejada RME  : {} MiB (em '{}')", reserve_mb, path.display());
            println!(
                "Suporte Windows 11 IoRing : {}",
                if probe.ioring_supported {
                    format!("Disponível (versão máxima {})", probe.ioring_max_version)
                } else {
                    "Indisponível (usando fallback IOCP)".to_string()
                }
            );
            match probe.smart_status {
                SmartStatus::UnavailableUnprivileged => println!(
                    "Saúde e Temperatura SSD   : Indisponível sem privilégios administrativos (modo seguro)"
                ),
                SmartStatus::Reported {
                    temperature_c,
                    wear_percent,
                } => println!(
                    "Saúde e Temperatura SSD   : Temp {:?} °C | Desgaste {:?}%",
                    temperature_c, wear_percent
                ),
            }
            if probe.bus_kind != StorageBusKind::Nvme {
                println!(
                    "[ALERTA DE SEGURANÇA/DESEMPENHO] O volume '{}' não foi identificado como NVMe ({}).",
                    probe.volume_root,
                    probe.bus_kind.as_label()
                );
                println!("  Armazenamento SATA/USB/HDD apresenta latência muito superior ao NVMe.");
            }
            if probe.incurs_seek_penalty == Some(true) {
                println!("[ALERTA] Penalidade de busca mecânica detectada (disco rotacional).");
            }
        }
        Err(e) => eprintln!("Diagnóstico de Disco      : Erro ({e})"),
    }
}

fn run_controlled_prototype(path: &std::path::Path, reserve_mb: u64, ram_cache_mb: usize) {
    let capacity_bytes = reserve_mb * 1024 * 1024;
    let page_size = 4096usize;
    let max_ram_pages = ((ram_cache_mb * 1024 * 1024) / page_size).max(8);

    println!("\n[ESTADO DO MECANISMO] Inicializando motor experimental em espaço de usuário...");
    let store = match Win32BestStore::open_or_create(path, capacity_bytes, true) {
        Ok(s) => Arc::new(s),
        Err(e) => {
            eprintln!("[ERRO] Falha ao reservar armazenamento NVMe: {e}");
            return;
        }
    };
    let backend_name = store.backend_name();

    let cfg = RmeConfig {
        page_size,
        max_ram_pages,
        evict_batch_size: 32,
        eviction_policy: EvictionPolicyKind::Clock,
        compression: CompressionMode::FastLz,
        prefetch_window: 2,
    };
    let engine = match RmeEngine::create_new(store.clone(), cfg) {
        Ok(e) => e,
        Err(e) => {
            eprintln!("[ERRO] Falha ao inicializar RmeEngine: {e}");
            return;
        }
    };

    let test_pages = (max_ram_pages * 2).min(engine.max_nvme_slots() as usize);
    let mut payload = vec![0u8; page_size];
    for i in 0..test_pages {
        for (j, b) in payload.iter_mut().enumerate() {
            *b = ((i + j) & 0xFF) as u8;
        }
        if let Err(e) = engine.write_page(i as u64, &payload) {
            eprintln!("[ERRO] Falha na gravação da página {i}: {e}");
            break;
        }
    }
    if let Err(e) = engine.flush() {
        eprintln!("[ERRO] Falha ao sincronizar flush no NVMe: {e}");
    }
    for i in 0..test_pages {
        let _ = engine.read_page(i as u64);
    }

    let snap = engine.telemetry();
    println!("-------------------------------------------------------------------------");
    println!(" Métricas em Tempo Real (Protótipo Controlado)");
    println!("-------------------------------------------------------------------------");
    println!("Estado do Mecanismo       : ATIVO ({backend_name})");
    println!("Páginas Totais Alocadas   : {}", snap.total_allocated_pages);
    println!("Cache Utilizado (RAM)     : {} páginas ({:.2} MiB)", snap.ram_resident_pages, (snap.ram_resident_pages * page_size as u64) as f64 / (1024.0 * 1024.0));
    println!("Páginas Armazenadas NVMe  : {} páginas ({:.2} MiB)", snap.nvme_resident_pages, (snap.nvme_resident_pages * page_size as u64) as f64 / (1024.0 * 1024.0));
    println!("Taxa de Acertos do Cache  : {:.2}% ({} hits / {} misses)", snap.cache_hit_rate() * 100.0, snap.cache_hits, snap.cache_misses);
    println!("Leituras NVMe / Gravações : {} leituras ({:.2} MiB) | {} gravações ({:.2} MiB)", snap.nvme_reads, snap.nvme_bytes_read as f64 / (1024.0 * 1024.0), snap.nvme_writes, snap.nvme_bytes_written as f64 / (1024.0 * 1024.0));
    println!("Latência Média Leitura API: {} ns | NVMe p50={} µs p95={} µs p99={} µs", snap.avg_read_latency_ns, snap.p50_nvme_read_us, snap.p95_nvme_read_us, snap.p99_nvme_read_us);
    println!("Alertas de Integridade    : {} erros de leitura | {} gravação | {} checksum", snap.read_errors, snap.write_errors, snap.integrity_errors);

    drop(engine);
    if let Ok(owned) = Arc::try_unwrap(store) {
        if let Err(e) = owned.close_and_delete() {
            eprintln!("[AVISO] Falha ao remover arquivo temporário de teste: {e}");
        } else {
            println!("[REVERSIBILIDADE] Arquivo temporário '{}' removido sem resíduos.", path.display());
        }
    }
}

fn print_help() {
    println!("REA Memory Expansion (RME) CLI v0.1.0-alpha.1");
    println!("Uso:");
    println!("  rme-cli [--path <arquivo.rme>] [--reserve-mb <MB>] [--ram-cache-mb <MB>] [--confirm-reserve] [--cleanup]");
}
