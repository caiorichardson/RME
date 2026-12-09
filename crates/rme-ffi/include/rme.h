#ifndef RME_H
#define RME_H

#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

typedef struct RmeHandle RmeHandle;

/* Status codes returned by RME C ABI functions. */
#define RME_OK                0
#define RME_ERR_INVALID_ARG  -1
#define RME_ERR_NOT_FOUND    -2
#define RME_ERR_NO_EVICTABLE -3
#define RME_ERR_BACKING_FULL -4
#define RME_ERR_CORRUPTED    -5
#define RME_ERR_IO           -6
#define RME_ERR_INTERNAL     -7

/* Eviction policy constants. */
#define RME_POLICY_CLOCK 0u
#define RME_POLICY_LRU   1u

/* Compression constants. */
#define RME_COMPRESS_NONE    0u
#define RME_COMPRESS_FAST_LZ 1u

typedef struct RmeFfiConfig {
    uint32_t page_size;
    uint32_t max_ram_pages;
    uint32_t evict_batch_size;
    uint32_t eviction_policy;
    uint32_t compression;
    uint32_t prefetch_window;
    uint64_t reserved_nvme_bytes;
} RmeFfiConfig;

typedef struct RmeFfiTelemetry {
    uint64_t ram_resident_pages;
    uint64_t nvme_resident_pages;
    uint64_t total_allocated_pages;
    uint64_t pinned_pages;
    uint64_t cache_hits;
    uint64_t cache_misses;
    uint64_t evictions;
    uint64_t prefetches_issued;
    uint64_t nvme_reads;
    uint64_t nvme_writes;
    uint64_t nvme_bytes_read;
    uint64_t nvme_bytes_written;
    uint64_t read_errors;
    uint64_t write_errors;
    uint64_t integrity_errors;
    uint64_t p50_nvme_read_us;
    uint64_t p95_nvme_read_us;
    uint64_t p99_nvme_read_us;
} RmeFfiTelemetry;

int32_t rme_create_win32(const char* path_utf8, const RmeFfiConfig* config, RmeHandle** out_handle);
int32_t rme_recover_win32(const char* path_utf8, const RmeFfiConfig* config, RmeHandle** out_handle);
void    rme_destroy(RmeHandle* handle, uint8_t delete_backing_file);

int32_t rme_write_page(RmeHandle* handle, uint64_t page_id, const uint8_t* data, size_t len);
int32_t rme_read_page(RmeHandle* handle, uint64_t page_id, uint8_t* out_data, size_t len);
int32_t rme_pin_page(RmeHandle* handle, uint64_t page_id);
int32_t rme_unpin_page(RmeHandle* handle, uint64_t page_id);
int32_t rme_free_page(RmeHandle* handle, uint64_t page_id);
int32_t rme_flush(RmeHandle* handle);
int32_t rme_telemetry(RmeHandle* handle, RmeFfiTelemetry* out_telemetry);

size_t  rme_last_error(char* out_buf, size_t cap);

#ifdef __cplusplus
}
#endif

#endif /* RME_H */
