//! Real-time engine telemetry: latency percentiles, cache hit rate, NVMe wear counters.

use std::sync::atomic::{AtomicU64, Ordering};

/// Snapshot of current RME engine performance and health counters.
#[derive(Clone, Debug, Default)]
pub struct TelemetrySnapshot {
    pub ram_resident_pages: u64,
    pub nvme_resident_pages: u64,
    pub total_allocated_pages: u64,
    pub pinned_pages: u64,
    pub cache_hits: u64,
    pub cache_misses: u64,
    pub evictions: u64,
    pub prefetches_issued: u64,
    pub nvme_reads: u64,
    pub nvme_writes: u64,
    pub nvme_bytes_read: u64,
    pub nvme_bytes_written: u64,
    pub uncompressed_bytes_evicted: u64,
    pub compressed_bytes_evicted: u64,
    pub read_errors: u64,
    pub write_errors: u64,
    pub integrity_errors: u64,
    pub avg_read_latency_ns: u64,
    pub avg_write_latency_ns: u64,
    pub p50_nvme_read_us: u64,
    pub p95_nvme_read_us: u64,
    pub p99_nvme_read_us: u64,
}

impl TelemetrySnapshot {
    /// Cache hit ratio in `[0.0, 1.0]`.
    pub fn cache_hit_rate(&self) -> f64 {
        let total = self.cache_hits + self.cache_misses;
        if total == 0 {
            0.0
        } else {
            self.cache_hits as f64 / total as f64
        }
    }

    /// Compression ratio `(uncompressed / compressed)`. `1.0` if no compressed writes occurred.
    pub fn compression_ratio(&self) -> f64 {
        if self.compressed_bytes_evicted == 0 {
            1.0
        } else {
            self.uncompressed_bytes_evicted as f64 / self.compressed_bytes_evicted as f64
        }
    }
}

/// Fixed logarithmic microsecond histogram (32 buckets: `<1us` up to `>= 2^30 us`).
#[derive(Debug)]
pub struct LatencyHistogram {
    buckets: [AtomicU64; 32],
    total_ns: AtomicU64,
    count: AtomicU64,
}

impl Default for LatencyHistogram {
    fn default() -> Self {
        Self {
            buckets: std::array::from_fn(|_| AtomicU64::new(0)),
            total_ns: AtomicU64::new(0),
            count: AtomicU64::new(0),
        }
    }
}

impl LatencyHistogram {
    pub fn record_ns(&self, ns: u64) {
        self.total_ns.fetch_add(ns, Ordering::Relaxed);
        self.count.fetch_add(1, Ordering::Relaxed);
        let us = ns / 1000;
        let idx = if us == 0 {
            0
        } else {
            (64 - us.leading_zeros() as usize).min(31)
        };
        self.buckets[idx].fetch_add(1, Ordering::Relaxed);
    }

    pub fn avg_ns(&self) -> u64 {
        let c = self.count.load(Ordering::Relaxed);
        self.total_ns
            .load(Ordering::Relaxed)
            .checked_div(c)
            .unwrap_or(0)
    }

    /// Estimates the `q`th percentile (`0.50`, `0.95`, `0.99`) in microseconds.
    pub fn percentile_us(&self, q: f64) -> u64 {
        let total = self.count.load(Ordering::Relaxed);
        if total == 0 {
            return 0;
        }
        let target = ((total as f64) * q).ceil() as u64;
        let mut seen = 0u64;
        for (idx, bucket) in self.buckets.iter().enumerate() {
            seen += bucket.load(Ordering::Relaxed);
            if seen >= target {
                return if idx == 0 { 1 } else { 1u64 << (idx - 1) };
            }
        }
        1u64 << 30
    }
}

#[derive(Default, Debug)]
pub struct EngineCounters {
    pub cache_hits: AtomicU64,
    pub cache_misses: AtomicU64,
    pub evictions: AtomicU64,
    pub prefetches_issued: AtomicU64,
    pub nvme_reads: AtomicU64,
    pub nvme_writes: AtomicU64,
    pub uncompressed_bytes_evicted: AtomicU64,
    pub compressed_bytes_evicted: AtomicU64,
    pub read_errors: AtomicU64,
    pub write_errors: AtomicU64,
    pub integrity_errors: AtomicU64,
    pub api_read_lat: LatencyHistogram,
    pub api_write_lat: LatencyHistogram,
    pub nvme_read_lat: LatencyHistogram,
}
