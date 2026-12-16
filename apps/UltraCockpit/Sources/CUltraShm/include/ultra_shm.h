#ifndef ULTRA_SHM_H
#define ULTRA_SHM_H

#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

#define ULTRA_SHM_MAGIC 0x554C545241534831ULL
#define ULTRA_SHM_VERSION 3U
#define ULTRA_SHM_PAGE_BYTES 4096U
#define ULTRA_SHM_MAX_ACCOUNTS 4U

#define ULTRA_SHM_ACCOUNT_FLAG_ENABLED 1U
#define ULTRA_SHM_ACCOUNT_FLAG_DUPLICATE 2U

typedef struct {
    int64_t colab_available_mcu;
    int64_t live_rate_mcu_h;
    int64_t observed_wall_s;
    uint8_t short_code[4];
    uint8_t balance_recorded;
    uint8_t stale;
    uint8_t active_assignments;
    uint8_t flags;
} UltraAccountShmCopy;

typedef struct {
    uint32_t daemon_pid;
    uint64_t daemon_instance_id;
    uint64_t snapshot_seq;
    int64_t captured_wall_s;
    uint64_t ledger_age_s;
    int64_t combined_rate_mcu_h;
    int64_t max_combined_rate_mcu_h;
    int64_t colab_available_mcu;
    int64_t colab_floor_mcu;
    int64_t gcp_spent_uusd;
    int64_t gcp_hourly_uusd;
    uint8_t admission_state;
    uint8_t reconciliation_pending;
    uint8_t colab_balance_recorded;
    uint8_t colab_socket_evidence;
    uint8_t active_lease_count;
    uint8_t outbox_pending_count;
    uint8_t account_count;
    uint8_t ledger_age_known;
    UltraAccountShmCopy accounts[ULTRA_SHM_MAX_ACCOUNTS];
} UltraShmCopy;

/// Reads a consistent snapshot from the mapped 4 KiB `status.shm` page using seqlock ordering.
/// Returns 1 on success, 0 if magic/version invalid or a concurrent writer kept seqlock odd.
int ultra_shm_read_consistent(const void *mapped_page, UltraShmCopy *out);

/// Test helper: populates a 4 KiB buffer with an exact seqlock value (even = consistent, odd = torn).
void ultra_shm_write_test_page(void *mapped_page, const UltraShmCopy *src, uint64_t seqlock_value);

#ifdef __cplusplus
}
#endif

#endif
