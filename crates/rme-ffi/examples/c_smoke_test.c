#include "rme.h"
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

int main(void) {
    const char* temp_dir = getenv("TEMP");
    char path[512];
    snprintf(path, sizeof(path), "%s\\rme_c_smoke_test.rme", temp_dir ? temp_dir : ".");

    RmeFfiConfig cfg;
    memset(&cfg, 0, sizeof(cfg));
    cfg.page_size = 65536;
    cfg.max_ram_pages = 4;
    cfg.evict_batch_size = 2;
    cfg.eviction_policy = RME_POLICY_CLOCK;
    cfg.compression = RME_COMPRESS_FAST_LZ;
    cfg.prefetch_window = 2;
    cfg.reserved_nvme_bytes = 4ull * 1024ull * 1024ull;

    RmeHandle* h = NULL;
    if (rme_create_win32(path, &cfg, &h) != RME_OK || h == NULL) {
        char err[256];
        rme_last_error(err, sizeof(err));
        fprintf(stderr, "rme_create_win32 failed: %s\n", err);
        return 1;
    }

    uint8_t* page = (uint8_t*)malloc(cfg.page_size);
    uint8_t* check = (uint8_t*)malloc(cfg.page_size);
    if (!page || !check) {
        rme_destroy(h, 1);
        free(page);
        free(check);
        return 2;
    }

    for (uint64_t p = 0; p < 12; ++p) {
        for (size_t i = 0; i < cfg.page_size; ++i) {
            page[i] = (uint8_t)((p + (i % 32)) & 0xFF);
        }
        if (rme_write_page(h, p, page, cfg.page_size) != RME_OK) {
            fprintf(stderr, "rme_write_page failed on page %llu\n", (unsigned long long)p);
            rme_destroy(h, 1);
            free(page);
            free(check);
            return 3;
        }
    }

    if (rme_flush(h) != RME_OK) {
        fprintf(stderr, "rme_flush failed\n");
        rme_destroy(h, 1);
        free(page);
        free(check);
        return 4;
    }

    for (uint64_t p = 0; p < 12; ++p) {
        if (rme_read_page(h, p, check, cfg.page_size) != RME_OK) {
            fprintf(stderr, "rme_read_page failed on page %llu\n", (unsigned long long)p);
            rme_destroy(h, 1);
            free(page);
            free(check);
            return 5;
        }
        for (size_t i = 0; i < cfg.page_size; ++i) {
            uint8_t expected = (uint8_t)((p + (i % 32)) & 0xFF);
            if (check[i] != expected) {
                fprintf(stderr, "mismatch on page %llu byte %zu\n", (unsigned long long)p, i);
                rme_destroy(h, 1);
                free(page);
                free(check);
                return 6;
            }
        }
    }

    RmeFfiTelemetry tel;
    if (rme_telemetry(h, &tel) == RME_OK) {
        printf("[C Smoke Test] PASS: pages=%llu evictions=%llu prefetches=%llu nvme_written=%llu B integrity_errors=%llu\n",
               (unsigned long long)tel.total_allocated_pages,
               (unsigned long long)tel.evictions,
               (unsigned long long)tel.prefetches_issued,
               (unsigned long long)tel.nvme_bytes_written,
               (unsigned long long)tel.integrity_errors);
    }

    rme_destroy(h, 1);
    free(page);
    free(check);
    return 0;
}
