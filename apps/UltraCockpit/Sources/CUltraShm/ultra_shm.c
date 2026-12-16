#include "ultra_shm.h"

#include <stdatomic.h>
#include <stddef.h>
#include <string.h>

#if defined(__arm64__) || defined(__aarch64__)
#define ULTRA_CPU_PAUSE() __asm__ volatile("yield" ::: "memory")
#elif defined(__x86_64__)
#define ULTRA_CPU_PAUSE() __asm__ volatile("pause" ::: "memory")
#else
#define ULTRA_CPU_PAUSE() do {} while (0)
#endif

typedef struct {
    _Atomic int64_t colab_available_mcu;
    _Atomic int64_t live_rate_mcu_h;
    _Atomic int64_t observed_wall_s;
    _Atomic uint8_t short_code[4];
    _Atomic uint8_t balance_recorded;
    _Atomic uint8_t stale;
    _Atomic uint8_t active_assignments;
    _Atomic uint8_t flags;
} UltraAccountShmSlot;

_Static_assert(sizeof(UltraAccountShmSlot) == 32, "UltraAccountShmSlot must be exactly 32 bytes");

typedef struct __attribute__((aligned(64))) {
    _Atomic uint64_t magic;
    _Atomic uint32_t version;
    _Atomic uint32_t daemon_pid;
    _Atomic uint64_t seqlock;
    _Atomic uint64_t daemon_instance_id;
    _Atomic uint64_t snapshot_seq;
    _Atomic int64_t captured_wall_s;
    _Atomic uint64_t ledger_age_s;
    _Atomic int64_t combined_rate_mcu_h;
    _Atomic int64_t max_combined_rate_mcu_h;
    _Atomic int64_t colab_available_mcu;
    _Atomic int64_t colab_floor_mcu;
    _Atomic int64_t gcp_spent_uusd;
    _Atomic int64_t gcp_hourly_uusd;
    _Atomic uint8_t admission_state;
    _Atomic uint8_t reconciliation_pending;
    _Atomic uint8_t colab_balance_recorded;
    _Atomic uint8_t colab_socket_evidence;
    _Atomic uint8_t active_lease_count;
    _Atomic uint8_t outbox_pending_count;
    _Atomic uint8_t account_count;
    _Atomic uint8_t ledger_age_known;
    UltraAccountShmSlot accounts[ULTRA_SHM_MAX_ACCOUNTS];
    uint8_t reserved[ULTRA_SHM_PAGE_BYTES - 240];
} UltraShmPage;

// Keep this list equal to the `assert!` list in `crates/ultra-contract/src/shm.rs`.
_Static_assert(sizeof(UltraShmPage) == ULTRA_SHM_PAGE_BYTES, "UltraShmPage must be exactly 4096 bytes");
_Static_assert(offsetof(UltraShmPage, seqlock) == 16, "seqlock offset mismatch");
_Static_assert(offsetof(UltraShmPage, daemon_instance_id) == 24, "daemon_instance_id offset mismatch");
_Static_assert(offsetof(UltraShmPage, gcp_hourly_uusd) == 96, "gcp_hourly_uusd offset mismatch");
_Static_assert(offsetof(UltraShmPage, admission_state) == 104, "admission_state offset mismatch");
_Static_assert(offsetof(UltraShmPage, outbox_pending_count) == 109, "outbox_pending_count offset mismatch");
_Static_assert(offsetof(UltraShmPage, account_count) == 110, "account_count offset mismatch");
_Static_assert(offsetof(UltraShmPage, ledger_age_known) == 111, "ledger_age_known offset mismatch");
_Static_assert(offsetof(UltraShmPage, accounts) == 112, "accounts offset mismatch");

int ultra_shm_read_consistent(const void *mapped_page, UltraShmCopy *out) {
    if (mapped_page == NULL || out == NULL) {
        return 0;
    }
    const UltraShmPage *p = (const UltraShmPage *)mapped_page;
    for (int attempt = 0; attempt < 16; attempt++) {
        uint64_t s1 = atomic_load_explicit(&p->seqlock, memory_order_acquire);
        if ((s1 & 1ULL) != 0ULL) {
            ULTRA_CPU_PAUSE();
            continue;
        }
        uint64_t magic = atomic_load_explicit(&p->magic, memory_order_relaxed);
        uint32_t version = atomic_load_explicit(&p->version, memory_order_relaxed);
        if (magic != ULTRA_SHM_MAGIC || version != ULTRA_SHM_VERSION) {
            return 0;
        }

        UltraShmCopy copy;
        memset(&copy, 0, sizeof(copy));
        copy.daemon_pid = atomic_load_explicit(&p->daemon_pid, memory_order_relaxed);
        copy.daemon_instance_id = atomic_load_explicit(&p->daemon_instance_id, memory_order_relaxed);
        copy.snapshot_seq = atomic_load_explicit(&p->snapshot_seq, memory_order_relaxed);
        copy.captured_wall_s = atomic_load_explicit(&p->captured_wall_s, memory_order_relaxed);
        copy.ledger_age_s = atomic_load_explicit(&p->ledger_age_s, memory_order_relaxed);
        copy.combined_rate_mcu_h = atomic_load_explicit(&p->combined_rate_mcu_h, memory_order_relaxed);
        copy.max_combined_rate_mcu_h = atomic_load_explicit(&p->max_combined_rate_mcu_h, memory_order_relaxed);
        copy.colab_available_mcu = atomic_load_explicit(&p->colab_available_mcu, memory_order_relaxed);
        copy.colab_floor_mcu = atomic_load_explicit(&p->colab_floor_mcu, memory_order_relaxed);
        copy.gcp_spent_uusd = atomic_load_explicit(&p->gcp_spent_uusd, memory_order_relaxed);
        copy.gcp_hourly_uusd = atomic_load_explicit(&p->gcp_hourly_uusd, memory_order_relaxed);
        copy.admission_state = atomic_load_explicit(&p->admission_state, memory_order_relaxed);
        copy.reconciliation_pending = atomic_load_explicit(&p->reconciliation_pending, memory_order_relaxed);
        copy.colab_balance_recorded = atomic_load_explicit(&p->colab_balance_recorded, memory_order_relaxed);
        copy.colab_socket_evidence = atomic_load_explicit(&p->colab_socket_evidence, memory_order_relaxed);
        copy.active_lease_count = atomic_load_explicit(&p->active_lease_count, memory_order_relaxed);
        copy.outbox_pending_count = atomic_load_explicit(&p->outbox_pending_count, memory_order_relaxed);
        uint8_t count = atomic_load_explicit(&p->account_count, memory_order_relaxed);
        copy.account_count = count > ULTRA_SHM_MAX_ACCOUNTS ? ULTRA_SHM_MAX_ACCOUNTS : count;
        copy.ledger_age_known = atomic_load_explicit(&p->ledger_age_known, memory_order_relaxed);
        for (uint32_t i = 0; i < ULTRA_SHM_MAX_ACCOUNTS; i++) {
            const UltraAccountShmSlot *slot = &p->accounts[i];
            UltraAccountShmCopy *dst = &copy.accounts[i];
            dst->colab_available_mcu = atomic_load_explicit(&slot->colab_available_mcu, memory_order_relaxed);
            dst->live_rate_mcu_h = atomic_load_explicit(&slot->live_rate_mcu_h, memory_order_relaxed);
            dst->observed_wall_s = atomic_load_explicit(&slot->observed_wall_s, memory_order_relaxed);
            for (uint32_t j = 0; j < 4; j++) {
                dst->short_code[j] = atomic_load_explicit(&slot->short_code[j], memory_order_relaxed);
            }
            dst->balance_recorded = atomic_load_explicit(&slot->balance_recorded, memory_order_relaxed);
            dst->stale = atomic_load_explicit(&slot->stale, memory_order_relaxed);
            dst->active_assignments = atomic_load_explicit(&slot->active_assignments, memory_order_relaxed);
            dst->flags = atomic_load_explicit(&slot->flags, memory_order_relaxed);
        }

        atomic_thread_fence(memory_order_acquire);
        uint64_t s2 = atomic_load_explicit(&p->seqlock, memory_order_relaxed);
        if (s1 == s2) {
            *out = copy;
            return 1;
        }
        ULTRA_CPU_PAUSE();
    }
    return 0;
}

void ultra_shm_write_test_page(void *mapped_page, const UltraShmCopy *src, uint64_t seqlock_value) {
    if (mapped_page == NULL || src == NULL) {
        return;
    }
    UltraShmPage *p = (UltraShmPage *)mapped_page;
    memset(p, 0, sizeof(UltraShmPage));
    atomic_store_explicit(&p->seqlock, seqlock_value | 1ULL, memory_order_release);
    atomic_thread_fence(memory_order_release);

    atomic_store_explicit(&p->magic, ULTRA_SHM_MAGIC, memory_order_relaxed);
    atomic_store_explicit(&p->version, ULTRA_SHM_VERSION, memory_order_relaxed);
    atomic_store_explicit(&p->daemon_pid, src->daemon_pid, memory_order_relaxed);
    atomic_store_explicit(&p->daemon_instance_id, src->daemon_instance_id, memory_order_relaxed);
    atomic_store_explicit(&p->snapshot_seq, src->snapshot_seq, memory_order_relaxed);
    atomic_store_explicit(&p->captured_wall_s, src->captured_wall_s, memory_order_relaxed);
    atomic_store_explicit(&p->ledger_age_s, src->ledger_age_s, memory_order_relaxed);
    atomic_store_explicit(&p->combined_rate_mcu_h, src->combined_rate_mcu_h, memory_order_relaxed);
    atomic_store_explicit(&p->max_combined_rate_mcu_h, src->max_combined_rate_mcu_h, memory_order_relaxed);
    atomic_store_explicit(&p->colab_available_mcu, src->colab_available_mcu, memory_order_relaxed);
    atomic_store_explicit(&p->colab_floor_mcu, src->colab_floor_mcu, memory_order_relaxed);
    atomic_store_explicit(&p->gcp_spent_uusd, src->gcp_spent_uusd, memory_order_relaxed);
    atomic_store_explicit(&p->gcp_hourly_uusd, src->gcp_hourly_uusd, memory_order_relaxed);
    atomic_store_explicit(&p->admission_state, src->admission_state, memory_order_relaxed);
    atomic_store_explicit(&p->reconciliation_pending, src->reconciliation_pending, memory_order_relaxed);
    atomic_store_explicit(&p->colab_balance_recorded, src->colab_balance_recorded, memory_order_relaxed);
    atomic_store_explicit(&p->colab_socket_evidence, src->colab_socket_evidence, memory_order_relaxed);
    atomic_store_explicit(&p->active_lease_count, src->active_lease_count, memory_order_relaxed);
    atomic_store_explicit(&p->outbox_pending_count, src->outbox_pending_count, memory_order_relaxed);
    uint8_t count = src->account_count > ULTRA_SHM_MAX_ACCOUNTS ? ULTRA_SHM_MAX_ACCOUNTS : src->account_count;
    atomic_store_explicit(&p->account_count, count, memory_order_relaxed);
    atomic_store_explicit(&p->ledger_age_known, src->ledger_age_known, memory_order_relaxed);
    for (uint32_t i = 0; i < ULTRA_SHM_MAX_ACCOUNTS; i++) {
        UltraAccountShmSlot *slot = &p->accounts[i];
        const UltraAccountShmCopy *a = &src->accounts[i];
        atomic_store_explicit(&slot->colab_available_mcu, a->colab_available_mcu, memory_order_relaxed);
        atomic_store_explicit(&slot->live_rate_mcu_h, a->live_rate_mcu_h, memory_order_relaxed);
        atomic_store_explicit(&slot->observed_wall_s, a->observed_wall_s, memory_order_relaxed);
        for (uint32_t j = 0; j < 4; j++) {
            atomic_store_explicit(&slot->short_code[j], a->short_code[j], memory_order_relaxed);
        }
        atomic_store_explicit(&slot->balance_recorded, a->balance_recorded, memory_order_relaxed);
        atomic_store_explicit(&slot->stale, a->stale, memory_order_relaxed);
        atomic_store_explicit(&slot->active_assignments, a->active_assignments, memory_order_relaxed);
        atomic_store_explicit(&slot->flags, a->flags, memory_order_relaxed);
    }

    atomic_thread_fence(memory_order_release);
    atomic_store_explicit(&p->seqlock, seqlock_value, memory_order_release);
}
