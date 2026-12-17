#define _POSIX_C_SOURCE 200809L

#include "fermix_std.h"

#include <inttypes.h>
#include <stdatomic.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>

/* =========================================================================
 * Internal Helpers
 * ========================================================================= */

static constexpr uint32_t FERMIX_FREE_NONE = UINT32_MAX;
static constexpr uint8_t FERMIX_SLOT_EMPTY = 0;
static constexpr uint8_t FERMIX_SLOT_OCCUPIED = 1;
static constexpr uint8_t FERMIX_SLOT_TOMBSTONE = 2;

[[noreturn]] void fermix_trap(const char *msg) {
    (void)fprintf(stderr, "fermix runtime trap: %s\n", msg != nullptr ? msg : "unknown error");
    abort();
}

static size_t fermix_checked_mul(size_t a, size_t b, const char *msg) {
    if (a != 0 && b > SIZE_MAX / a) {
        fermix_trap(msg);
    }
    return a * b;
}

static void *fermix_xmalloc(size_t bytes) {
    if (bytes == 0) {
        return nullptr;
    }
    void *ptr = malloc(bytes);
    if (ptr == nullptr) {
        fermix_trap("out of memory in malloc");
    }
    return ptr;
}

static void *fermix_xrealloc(void *ptr, size_t bytes) {
    if (bytes == 0) {
        free(ptr);
        return nullptr;
    }
    void *next = realloc(ptr, bytes);
    if (next == nullptr) {
        fermix_trap("out of memory in realloc");
    }
    return next;
}

static uint64_t fermix_hash_i64(int64_t key) {
    uint64_t x = (uint64_t)key;
    x += 0x9e3779b97f4a7c15ULL;
    x = (x ^ (x >> 30U)) * 0xbf58476d1ce4e5b9ULL;
    x = (x ^ (x >> 27U)) * 0x94d049bb133111ebULL;
    return x ^ (x >> 31U);
}

static uint32_t fermix_next_gen(uint32_t g) {
    return (g == UINT32_MAX) ? 1U : (g + 1U);
}

/* =========================================================================
 * FermixVecI64
 * ========================================================================= */

FermixVecI64 fermix_vec_i64_new(void) {
    return (FermixVecI64){ .data = nullptr, .len = 0, .cap = 0 };
}

FermixVecI64 fermix_vec_i64_with_capacity(size_t cap) {
    if (cap == 0) {
        return fermix_vec_i64_new();
    }
    size_t bytes = fermix_checked_mul(cap, sizeof(int64_t), "FermixVecI64 capacity overflow");
    int64_t *data = (int64_t *)fermix_xmalloc(bytes);
    return (FermixVecI64){ .data = data, .len = 0, .cap = cap };
}

static void fermix_vec_i64_grow(FermixVecI64 *v) {
    size_t next_cap = (v->cap == 0) ? 8 : fermix_checked_mul(v->cap, 2, "FermixVecI64 growth overflow");
    size_t bytes = fermix_checked_mul(next_cap, sizeof(int64_t), "FermixVecI64 byte overflow");
    v->data = (int64_t *)fermix_xrealloc(v->data, bytes);
    v->cap = next_cap;
}

void fermix_vec_i64_push(FermixVecI64 *v, int64_t value) {
    if (v == nullptr) {
        fermix_trap("null FermixVecI64 pointer");
    }
    if (v->len == v->cap) {
        fermix_vec_i64_grow(v);
    }
    v->data[v->len++] = value;
}

int64_t fermix_vec_i64_pop(FermixVecI64 *v) {
    if (v == nullptr || v->len == 0) {
        fermix_trap("FermixVecI64 pop on empty vector");
    }
    return v->data[--v->len];
}

int64_t fermix_vec_i64_get(const FermixVecI64 *v, size_t index) {
    if (v == nullptr || index >= v->len) {
        fermix_trap("FermixVecI64 index out of bounds");
    }
    return v->data[index];
}

void fermix_vec_i64_set(FermixVecI64 *v, size_t index, int64_t value) {
    if (v == nullptr || index >= v->len) {
        fermix_trap("FermixVecI64 index out of bounds");
    }
    v->data[index] = value;
}

size_t fermix_vec_i64_len(const FermixVecI64 *v) {
    return (v != nullptr) ? v->len : 0;
}

size_t fermix_vec_i64_cap(const FermixVecI64 *v) {
    return (v != nullptr) ? v->cap : 0;
}

void fermix_vec_i64_free(FermixVecI64 *v) {
    if (v == nullptr) {
        return;
    }
    free(v->data);
    v->data = nullptr;
    v->len = 0;
    v->cap = 0;
}

/* =========================================================================
 * FermixVecF64
 * ========================================================================= */

FermixVecF64 fermix_vec_f64_new(void) {
    return (FermixVecF64){ .data = nullptr, .len = 0, .cap = 0 };
}

FermixVecF64 fermix_vec_f64_with_capacity(size_t cap) {
    if (cap == 0) {
        return fermix_vec_f64_new();
    }
    size_t bytes = fermix_checked_mul(cap, sizeof(double), "FermixVecF64 capacity overflow");
    double *data = (double *)fermix_xmalloc(bytes);
    return (FermixVecF64){ .data = data, .len = 0, .cap = cap };
}

static void fermix_vec_f64_grow(FermixVecF64 *v) {
    size_t next_cap = (v->cap == 0) ? 8 : fermix_checked_mul(v->cap, 2, "FermixVecF64 growth overflow");
    size_t bytes = fermix_checked_mul(next_cap, sizeof(double), "FermixVecF64 byte overflow");
    v->data = (double *)fermix_xrealloc(v->data, bytes);
    v->cap = next_cap;
}

void fermix_vec_f64_push(FermixVecF64 *v, double value) {
    if (v == nullptr) {
        fermix_trap("null FermixVecF64 pointer");
    }
    if (v->len == v->cap) {
        fermix_vec_f64_grow(v);
    }
    v->data[v->len++] = value;
}

double fermix_vec_f64_pop(FermixVecF64 *v) {
    if (v == nullptr || v->len == 0) {
        fermix_trap("FermixVecF64 pop on empty vector");
    }
    return v->data[--v->len];
}

double fermix_vec_f64_get(const FermixVecF64 *v, size_t index) {
    if (v == nullptr || index >= v->len) {
        fermix_trap("FermixVecF64 index out of bounds");
    }
    return v->data[index];
}

void fermix_vec_f64_set(FermixVecF64 *v, size_t index, double value) {
    if (v == nullptr || index >= v->len) {
        fermix_trap("FermixVecF64 index out of bounds");
    }
    v->data[index] = value;
}

size_t fermix_vec_f64_len(const FermixVecF64 *v) {
    return (v != nullptr) ? v->len : 0;
}

size_t fermix_vec_f64_cap(const FermixVecF64 *v) {
    return (v != nullptr) ? v->cap : 0;
}

void fermix_vec_f64_free(FermixVecF64 *v) {
    if (v == nullptr) {
        return;
    }
    free(v->data);
    v->data = nullptr;
    v->len = 0;
    v->cap = 0;
}

/* =========================================================================
 * FermixStr (UTF-8 Owned String)
 * ========================================================================= */

FermixStr fermix_str_new(void) {
    return (FermixStr){ .data = nullptr, .len = 0, .cap = 0 };
}

static void fermix_str_reserve(FermixStr *s, size_t additional) {
    if (additional > SIZE_MAX - s->len - 1) {
        fermix_trap("FermixStr length overflow");
    }
    size_t needed = s->len + additional + 1;
    if (needed <= s->cap) {
        return;
    }
    size_t next_cap = (s->cap == 0) ? 16 : s->cap;
    while (next_cap < needed) {
        next_cap = fermix_checked_mul(next_cap, 2, "FermixStr capacity overflow");
    }
    s->data = (char *)fermix_xrealloc(s->data, next_cap);
    s->cap = next_cap;
}

FermixStr fermix_str_from_cstr(const char *src) {
    FermixStr s = fermix_str_new();
    if (src == nullptr) {
        return s;
    }
    size_t n = strlen(src);
    fermix_str_reserve(&s, n);
    if (n > 0) {
        memcpy(s.data, src, n);
    }
    s.data[n] = '\0';
    s.len = n;
    return s;
}

size_t fermix_str_len(const FermixStr *s) {
    return (s != nullptr) ? s->len : 0;
}

void fermix_str_push_cstr(FermixStr *s, const char *suffix) {
    if (s == nullptr) {
        fermix_trap("null FermixStr pointer");
    }
    if (suffix == nullptr) {
        return;
    }
    size_t n = strlen(suffix);
    if (n == 0) {
        if (s->data == nullptr) {
            fermix_str_reserve(s, 0);
            s->data[0] = '\0';
        }
        return;
    }
    fermix_str_reserve(s, n);
    memcpy(s->data + s->len, suffix, n);
    s->len += n;
    s->data[s->len] = '\0';
}

void fermix_str_push_i64(FermixStr *s, int64_t val) {
    if (s == nullptr) {
        fermix_trap("null FermixStr pointer");
    }
    char buf[32];
    int n = snprintf(buf, sizeof(buf), "%" PRId64, val);
    if (n <= 0) {
        return;
    }
    size_t count = (size_t)n;
    if (count >= sizeof(buf)) {
        count = sizeof(buf) - 1;
    }
    fermix_str_reserve(s, count);
    memcpy(s->data + s->len, buf, count);
    s->len += count;
    s->data[s->len] = '\0';
}

bool fermix_str_eq(const FermixStr *a, const FermixStr *b) {
    size_t len_a = (a != nullptr) ? a->len : 0;
    size_t len_b = (b != nullptr) ? b->len : 0;
    if (len_a != len_b) {
        return false;
    }
    if (len_a == 0) {
        return true;
    }
    return memcmp(a->data, b->data, len_a) == 0;
}

bool fermix_str_contains(const FermixStr *haystack, const char *needle) {
    if (needle == nullptr || needle[0] == '\0') {
        return true;
    }
    if (haystack == nullptr || haystack->data == nullptr) {
        return false;
    }
    size_t needle_len = strlen(needle);
    if (needle_len > haystack->len) {
        return false;
    }
    size_t limit = haystack->len - needle_len;
    for (size_t i = 0; i <= limit; ++i) {
        if (memcmp(haystack->data + i, needle, needle_len) == 0) {
            return true;
        }
    }
    return false;
}

const char *fermix_str_as_cstr(const FermixStr *s) {
    if (s == nullptr || s->data == nullptr) {
        return "";
    }
    return s->data;
}

void fermix_str_free(FermixStr *s) {
    if (s == nullptr) {
        return;
    }
    free(s->data);
    s->data = nullptr;
    s->len = 0;
    s->cap = 0;
}

/* =========================================================================
 * FermixHashMapI64 (Open Addressing with Linear Probing)
 * ========================================================================= */

FermixHashMapI64 fermix_hashmap_i64_new(void) {
    return (FermixHashMapI64){ .entries = nullptr, .len = 0, .tombstones = 0, .cap = 0 };
}

static void fermix_hashmap_i64_rehash(FermixHashMapI64 *m, size_t new_cap) {
    size_t bytes = fermix_checked_mul(new_cap, sizeof(FermixHashMapI64Entry), "FermixHashMapI64 overflow");
    FermixHashMapI64Entry *next = (FermixHashMapI64Entry *)fermix_xmalloc(bytes);
    for (size_t i = 0; i < new_cap; ++i) {
        next[i].key = 0;
        next[i].value = 0;
        next[i].state = FERMIX_SLOT_EMPTY;
    }

    size_t mask = new_cap - 1;
    for (size_t i = 0; i < m->cap; ++i) {
        if (m->entries[i].state != FERMIX_SLOT_OCCUPIED) {
            continue;
        }
        size_t idx = (size_t)(fermix_hash_i64(m->entries[i].key) & mask);
        while (next[idx].state == FERMIX_SLOT_OCCUPIED) {
            idx = (idx + 1) & mask;
        }
        next[idx] = m->entries[i];
    }

    free(m->entries);
    m->entries = next;
    m->cap = new_cap;
    m->tombstones = 0;
}

bool fermix_hashmap_i64_insert(FermixHashMapI64 *m, int64_t key, int64_t value) {
    if (m == nullptr) {
        fermix_trap("null FermixHashMapI64 pointer");
    }
    if (m->cap == 0) {
        fermix_hashmap_i64_rehash(m, 16);
    } else if ((m->len + m->tombstones + 1) * 10 >= m->cap * 7) {
        size_t next_cap = (m->len * 2 >= m->cap)
            ? fermix_checked_mul(m->cap, 2, "FermixHashMapI64 growth overflow")
            : m->cap;
        fermix_hashmap_i64_rehash(m, next_cap);
    }

    size_t mask = m->cap - 1;
    size_t idx = (size_t)(fermix_hash_i64(key) & mask);
    size_t first_tombstone = SIZE_MAX;

    for (size_t probe = 0; probe < m->cap; ++probe) {
        FermixHashMapI64Entry *entry = &m->entries[idx];
        if (entry->state == FERMIX_SLOT_EMPTY) {
            size_t target = (first_tombstone != SIZE_MAX) ? first_tombstone : idx;
            if (m->entries[target].state == FERMIX_SLOT_TOMBSTONE) {
                m->tombstones--;
            }
            m->entries[target].key = key;
            m->entries[target].value = value;
            m->entries[target].state = FERMIX_SLOT_OCCUPIED;
            m->len++;
            return true;
        }
        if (entry->state == FERMIX_SLOT_TOMBSTONE) {
            if (first_tombstone == SIZE_MAX) {
                first_tombstone = idx;
            }
        } else if (entry->key == key) {
            entry->value = value;
            return false;
        }
        idx = (idx + 1) & mask;
    }

    if (first_tombstone != SIZE_MAX) {
        m->tombstones--;
        m->entries[first_tombstone].key = key;
        m->entries[first_tombstone].value = value;
        m->entries[first_tombstone].state = FERMIX_SLOT_OCCUPIED;
        m->len++;
        return true;
    }
    fermix_trap("FermixHashMapI64 full during insert");
}

bool fermix_hashmap_i64_get(const FermixHashMapI64 *m, int64_t key, int64_t *out_value) {
    if (m == nullptr || m->cap == 0 || m->len == 0) {
        return false;
    }
    size_t mask = m->cap - 1;
    size_t idx = (size_t)(fermix_hash_i64(key) & mask);

    for (size_t probe = 0; probe < m->cap; ++probe) {
        const FermixHashMapI64Entry *entry = &m->entries[idx];
        if (entry->state == FERMIX_SLOT_EMPTY) {
            return false;
        }
        if (entry->state == FERMIX_SLOT_OCCUPIED && entry->key == key) {
            if (out_value != nullptr) {
                *out_value = entry->value;
            }
            return true;
        }
        idx = (idx + 1) & mask;
    }
    return false;
}

bool fermix_hashmap_i64_remove(FermixHashMapI64 *m, int64_t key) {
    if (m == nullptr || m->cap == 0 || m->len == 0) {
        return false;
    }
    size_t mask = m->cap - 1;
    size_t idx = (size_t)(fermix_hash_i64(key) & mask);

    for (size_t probe = 0; probe < m->cap; ++probe) {
        FermixHashMapI64Entry *entry = &m->entries[idx];
        if (entry->state == FERMIX_SLOT_EMPTY) {
            return false;
        }
        if (entry->state == FERMIX_SLOT_OCCUPIED && entry->key == key) {
            entry->state = FERMIX_SLOT_TOMBSTONE;
            m->len--;
            m->tombstones++;
            return true;
        }
        idx = (idx + 1) & mask;
    }
    return false;
}

size_t fermix_hashmap_i64_len(const FermixHashMapI64 *m) {
    return (m != nullptr) ? m->len : 0;
}

size_t fermix_hashmap_i64_cap(const FermixHashMapI64 *m) {
    return (m != nullptr) ? m->cap : 0;
}

void fermix_hashmap_i64_free(FermixHashMapI64 *m) {
    if (m == nullptr) {
        return;
    }
    free(m->entries);
    m->entries = nullptr;
    m->len = 0;
    m->tombstones = 0;
    m->cap = 0;
}

/* =========================================================================
 * FermixArena (Generational Arena with Compaction)
 * ========================================================================= */

FermixArena fermix_arena_new(void) {
    return (FermixArena){
        .slots = nullptr,
        .len = 0,
        .cap = 0,
        .live_count = 0,
        .free_head = FERMIX_FREE_NONE,
        .max_gen = 1U,
    };
}

FermixHandle fermix_arena_alloc(FermixArena *a, int64_t value) {
    if (a == nullptr) {
        fermix_trap("null FermixArena pointer");
    }
    if (a->free_head != FERMIX_FREE_NONE) {
        uint32_t idx = a->free_head;
        FermixArenaSlot *slot = &a->slots[idx];
        a->free_head = slot->next_free;
        slot->next_free = FERMIX_FREE_NONE;
        slot->value = value;
        slot->occupied = true;
        a->live_count++;
        return (FermixHandle){ .index = idx, .gen = slot->gen };
    }

    if (a->len == a->cap) {
        size_t next_cap = (a->cap == 0) ? 16 : fermix_checked_mul(a->cap, 2, "FermixArena growth overflow");
        if (next_cap >= (size_t)FERMIX_FREE_NONE) {
            fermix_trap("FermixArena index space exhausted");
        }
        size_t bytes = fermix_checked_mul(next_cap, sizeof(FermixArenaSlot), "FermixArena byte overflow");
        a->slots = (FermixArenaSlot *)fermix_xrealloc(a->slots, bytes);
        a->cap = next_cap;
    }

    uint32_t idx = (uint32_t)a->len;
    a->len++;
    uint32_t gen = a->max_gen;
    a->slots[idx] = (FermixArenaSlot){
        .value = value,
        .gen = gen,
        .next_free = FERMIX_FREE_NONE,
        .occupied = true,
    };
    a->live_count++;
    return (FermixHandle){ .index = idx, .gen = gen };
}

bool fermix_arena_get(const FermixArena *a, FermixHandle h, int64_t *out_value) {
    if (a == nullptr || (size_t)h.index >= a->len) {
        return false;
    }
    const FermixArenaSlot *slot = &a->slots[h.index];
    if (!slot->occupied || slot->gen != h.gen) {
        return false;
    }
    if (out_value != nullptr) {
        *out_value = slot->value;
    }
    return true;
}

bool fermix_arena_set(FermixArena *a, FermixHandle h, int64_t value) {
    if (a == nullptr || (size_t)h.index >= a->len) {
        return false;
    }
    FermixArenaSlot *slot = &a->slots[h.index];
    if (!slot->occupied || slot->gen != h.gen) {
        return false;
    }
    slot->value = value;
    return true;
}

bool fermix_arena_remove(FermixArena *a, FermixHandle h) {
    if (a == nullptr || (size_t)h.index >= a->len) {
        return false;
    }
    FermixArenaSlot *slot = &a->slots[h.index];
    if (!slot->occupied || slot->gen != h.gen) {
        return false;
    }
    slot->occupied = false;
    slot->gen = fermix_next_gen(slot->gen);
    if (slot->gen > a->max_gen) {
        a->max_gen = slot->gen;
    }
    slot->next_free = a->free_head;
    a->free_head = h.index;
    a->live_count--;
    return true;
}

size_t fermix_arena_live_count(const FermixArena *a) {
    return (a != nullptr) ? a->live_count : 0;
}

size_t fermix_arena_capacity(const FermixArena *a) {
    return (a != nullptr) ? a->cap : 0;
}

FermixArenaCompaction fermix_arena_compact(FermixArena *a) {
    if (a == nullptr) {
        fermix_trap("null FermixArena pointer");
    }

    size_t old_cap = a->cap;
    size_t live = a->live_count;

    /* Advance generation epoch past all previously issued generations so every
     * pre-compaction handle is guaranteed stale unless updated via remaps. */
    uint32_t compact_gen = fermix_next_gen(a->max_gen);
    a->max_gen = compact_gen;

    if (live == 0) {
        free(a->slots);
        a->slots = nullptr;
        a->len = 0;
        a->cap = 0;
        a->free_head = FERMIX_FREE_NONE;
        return (FermixArenaCompaction){
            .remaps = nullptr,
            .count = 0,
            .old_capacity = old_cap,
            .new_capacity = 0,
            .reclaimed_slots = old_cap,
        };
    }

    size_t slot_bytes = fermix_checked_mul(live, sizeof(FermixArenaSlot), "FermixArena compact overflow");
    size_t remap_bytes = fermix_checked_mul(live, sizeof(FermixHandleRemap), "FermixArena remap overflow");
    FermixArenaSlot *new_slots = (FermixArenaSlot *)fermix_xmalloc(slot_bytes);
    FermixHandleRemap *remaps = (FermixHandleRemap *)fermix_xmalloc(remap_bytes);

    size_t dst = 0;
    for (size_t i = 0; i < a->len; ++i) {
        if (!a->slots[i].occupied) {
            continue;
        }
        FermixHandle old_h = { .index = (uint32_t)i, .gen = a->slots[i].gen };
        FermixHandle new_h = { .index = (uint32_t)dst, .gen = compact_gen };
        new_slots[dst] = (FermixArenaSlot){
            .value = a->slots[i].value,
            .gen = compact_gen,
            .next_free = FERMIX_FREE_NONE,
            .occupied = true,
        };
        remaps[dst] = (FermixHandleRemap){
            .old_handle = old_h,
            .new_handle = new_h,
        };
        dst++;
    }

    free(a->slots);
    a->slots = new_slots;
    a->len = dst;
    a->cap = dst;
    a->live_count = dst;
    a->free_head = FERMIX_FREE_NONE;

    size_t reclaimed = (old_cap > dst) ? (old_cap - dst) : 0;
    return (FermixArenaCompaction){
        .remaps = remaps,
        .count = dst,
        .old_capacity = old_cap,
        .new_capacity = dst,
        .reclaimed_slots = reclaimed,
    };
}

void fermix_arena_compaction_free(FermixArenaCompaction *c) {
    if (c == nullptr) {
        return;
    }
    free(c->remaps);
    c->remaps = nullptr;
    c->count = 0;
    c->old_capacity = 0;
    c->new_capacity = 0;
    c->reclaimed_slots = 0;
}

void fermix_arena_free(FermixArena *a) {
    if (a == nullptr) {
        return;
    }
    free(a->slots);
    a->slots = nullptr;
    a->len = 0;
    a->cap = 0;
    a->live_count = 0;
    a->free_head = FERMIX_FREE_NONE;
    a->max_gen = 1U;
}

/* =========================================================================
 * FermixUninitBuf (Zero-Fill-Free Byte Buffer)
 * ========================================================================= */

FermixUninitBuf fermix_uninit_buf_alloc_uninit(size_t cap) {
    /* Intentionally uses raw malloc without zero-filling (no calloc / memset). */
    uint8_t *data = (cap > 0) ? (uint8_t *)fermix_xmalloc(cap) : nullptr;
    return (FermixUninitBuf){ .data = data, .len_init = 0, .cap = cap };
}

bool fermix_uninit_buf_write_slice(FermixUninitBuf *b, const uint8_t *src, size_t len) {
    if (b == nullptr) {
        fermix_trap("null FermixUninitBuf pointer");
    }
    if (len == 0) {
        return true;
    }
    if (src == nullptr || len > b->cap - b->len_init) {
        return false;
    }
    memcpy(b->data + b->len_init, src, len);
    b->len_init += len;
    return true;
}

size_t fermix_uninit_buf_len_init(const FermixUninitBuf *b) {
    return (b != nullptr) ? b->len_init : 0;
}

size_t fermix_uninit_buf_cap(const FermixUninitBuf *b) {
    return (b != nullptr) ? b->cap : 0;
}

uint8_t fermix_uninit_buf_read_byte(const FermixUninitBuf *b, size_t index) {
    if (b == nullptr || index >= b->len_init) {
        fermix_trap("FermixUninitBuf read out of initialized bounds");
    }
    return b->data[index];
}

void fermix_uninit_buf_reset(FermixUninitBuf *b) {
    if (b == nullptr) {
        return;
    }
    /* Intentionally avoids zero-filling; resets initialized watermark only. */
    b->len_init = 0;
}

void fermix_uninit_buf_free(FermixUninitBuf *b) {
    if (b == nullptr) {
        return;
    }
    free(b->data);
    b->data = nullptr;
    b->len_init = 0;
    b->cap = 0;
}

/* =========================================================================
 * Minimal IO & OS Primitives
 * ========================================================================= */

bool fermix_io_write_file(const char *path, const char *data, size_t len) {
    if (path == nullptr || (data == nullptr && len > 0)) {
        return false;
    }
    FILE *fp = fopen(path, "wb");
    if (fp == nullptr) {
        return false;
    }
    size_t written = (len > 0) ? fwrite(data, 1, len, fp) : 0;
    bool ok = (written == len);
    if (fclose(fp) != 0) {
        ok = false;
    }
    return ok;
}

FermixStr fermix_io_read_file(const char *path, bool *out_ok) {
    if (out_ok != nullptr) {
        *out_ok = false;
    }
    if (path == nullptr) {
        return fermix_str_new();
    }
    FILE *fp = fopen(path, "rb");
    if (fp == nullptr) {
        return fermix_str_new();
    }

    FermixStr out = fermix_str_new();
    char chunk[4096];
    for (;;) {
        size_t n = fread(chunk, 1, sizeof(chunk), fp);
        if (n > 0) {
            fermix_str_reserve(&out, n);
            memcpy(out.data + out.len, chunk, n);
            out.len += n;
            out.data[out.len] = '\0';
        }
        if (n < sizeof(chunk)) {
            if (ferror(fp) != 0) {
                fermix_str_free(&out);
                (void)fclose(fp);
                return fermix_str_new();
            }
            break;
        }
    }

    if (out.data == nullptr) {
        fermix_str_reserve(&out, 0);
        out.data[0] = '\0';
    }

    if (fclose(fp) != 0) {
        fermix_str_free(&out);
        return fermix_str_new();
    }

    if (out_ok != nullptr) {
        *out_ok = true;
    }
    return out;
}

void fermix_io_println_str(const FermixStr *s) {
    const char *cstr = fermix_str_as_cstr(s);
    (void)puts(cstr);
}

void fermix_io_println_i64(int64_t value) {
    (void)printf("%" PRId64 "\n", value);
}

void fermix_io_println_f64(double value) {
    (void)printf("%.17g\n", value);
}

uint64_t fermix_os_time_ns(void) {
    struct timespec ts = { 0, 0 };
#if !defined(_WIN32)
    if (clock_gettime(CLOCK_MONOTONIC, &ts) == 0) {
        return (uint64_t)ts.tv_sec * 1000000000ULL + (uint64_t)ts.tv_nsec;
    }
#endif
    if (timespec_get(&ts, TIME_UTC) != 0) {
        return (uint64_t)ts.tv_sec * 1000000000ULL + (uint64_t)ts.tv_nsec;
    }
    return 0ULL;
}

FermixStr fermix_os_env_get(const char *name, bool *out_found) {
    if (out_found != nullptr) {
        *out_found = false;
    }
    if (name == nullptr) {
        return fermix_str_new();
    }
    const char *val = getenv(name);
    if (val == nullptr) {
        return fermix_str_new();
    }
    if (out_found != nullptr) {
        *out_found = true;
    }
    return fermix_str_from_cstr(val);
}

/* =========================================================================
 * CLI Args & Subprocess Execution (Stage-1 Self-Hosting)
 * ========================================================================= */

#if !defined(_WIN32) && (defined(__unix__) || defined(__APPLE__))
#include <sys/wait.h>
#endif

static int g_fermix_argc = 0;
static char **g_fermix_argv = nullptr;

void fermix_os_init_args(int argc, char **argv) {
    if (argc <= 0 || argv == nullptr) {
        g_fermix_argc = 0;
        g_fermix_argv = nullptr;
        return;
    }
    g_fermix_argc = argc;
    g_fermix_argv = argv;
}

int64_t fermix_os_argc(void) {
    return (int64_t)g_fermix_argc;
}

const char *fermix_os_argv(int64_t idx) {
    if (idx < 0 || idx >= (int64_t)g_fermix_argc || g_fermix_argv == nullptr) {
        return "";
    }
    const char *arg = g_fermix_argv[(size_t)idx];
    return (arg != nullptr) ? arg : "";
}

int32_t fermix_os_exec(const char *cmd) {
    if (cmd == nullptr) {
        return -1;
    }
    int rc = system(cmd);
    if (rc == -1) {
        return -1;
    }
#if !defined(_WIN32) && (defined(__unix__) || defined(__APPLE__))
    if (WIFEXITED(rc)) {
        return (int32_t)WEXITSTATUS(rc);
    }
    if (WIFSIGNALED(rc)) {
        return (int32_t)(128 + WTERMSIG(rc));
    }
#endif
    return (int32_t)rc;
}

const char *fermix_os_getenv(const char *name) {
    if (name == nullptr) {
        return "";
    }
    const char *val = getenv(name);
    return (val != nullptr) ? val : "";
}

/* =========================================================================
 * Integer-Handle Byte-String Pool & Handle File I/O
 * ========================================================================= */

typedef struct FmxStrSlot {
    FermixStr str;
    bool alive;
    int64_t next_free;
} FmxStrSlot;

typedef struct FmxStrPool {
    FmxStrSlot *slots;
    size_t len;
    size_t cap;
    int64_t free_head;
} FmxStrPool;

static FmxStrPool g_fmx_str_pool = {
    .slots = nullptr,
    .len = 0,
    .cap = 0,
    .free_head = -1,
};

static int64_t fmx_str_pool_alloc(FermixStr initial) {
    if (g_fmx_str_pool.free_head >= 0) {
        size_t idx = (size_t)g_fmx_str_pool.free_head;
        g_fmx_str_pool.free_head = g_fmx_str_pool.slots[idx].next_free;
        g_fmx_str_pool.slots[idx].str = initial;
        g_fmx_str_pool.slots[idx].alive = true;
        g_fmx_str_pool.slots[idx].next_free = -1;
        return (int64_t)(idx + 1);
    }
    if (g_fmx_str_pool.len == g_fmx_str_pool.cap) {
        size_t next_cap = (g_fmx_str_pool.cap == 0)
            ? 32
            : fermix_checked_mul(g_fmx_str_pool.cap, 2, "FmxStrPool growth overflow");
        size_t bytes = fermix_checked_mul(next_cap, sizeof(FmxStrSlot), "FmxStrPool byte overflow");
        g_fmx_str_pool.slots = (FmxStrSlot *)fermix_xrealloc(g_fmx_str_pool.slots, bytes);
        g_fmx_str_pool.cap = next_cap;
    }
    size_t idx = g_fmx_str_pool.len++;
    g_fmx_str_pool.slots[idx] = (FmxStrSlot){
        .str = initial,
        .alive = true,
        .next_free = -1,
    };
    return (int64_t)(idx + 1);
}

static FermixStr *fmx_str_pool_get(int64_t h) {
    if (h <= 0) {
        return nullptr;
    }
    size_t idx = (size_t)(h - 1);
    if (idx >= g_fmx_str_pool.len || !g_fmx_str_pool.slots[idx].alive) {
        return nullptr;
    }
    return &g_fmx_str_pool.slots[idx].str;
}

int64_t fmx_str_new(void) {
    return fmx_str_pool_alloc(fermix_str_new());
}

int64_t fmx_str_from_cstr(const char *s) {
    return fmx_str_pool_alloc(fermix_str_from_cstr(s));
}

int64_t fmx_str_len(int64_t h) {
    const FermixStr *s = fmx_str_pool_get(h);
    return (s != nullptr) ? (int64_t)s->len : 0;
}

int64_t fmx_str_byte_at(int64_t h, int64_t idx) {
    const FermixStr *s = fmx_str_pool_get(h);
    if (s == nullptr || idx < 0 || (size_t)idx >= s->len) {
        return -1;
    }
    return (int64_t)(unsigned char)s->data[(size_t)idx];
}

void fmx_str_push_byte(int64_t h, int64_t byte_val) {
    FermixStr *s = fmx_str_pool_get(h);
    if (s == nullptr) {
        return;
    }
    fermix_str_reserve(s, 1);
    s->data[s->len++] = (char)(unsigned char)(byte_val & 0xFF);
    s->data[s->len] = '\0';
}

void fmx_str_push_cstr(int64_t h, const char *s) {
    FermixStr *dst = fmx_str_pool_get(h);
    if (dst == nullptr || s == nullptr) {
        return;
    }
    fermix_str_push_cstr(dst, s);
}

void fmx_str_push_i64(int64_t h, int64_t val) {
    FermixStr *dst = fmx_str_pool_get(h);
    if (dst == nullptr) {
        return;
    }
    char buf[32];
    int n = snprintf(buf, sizeof(buf), "%" PRId64, val);
    if (n <= 0) {
        return;
    }
    size_t count = (size_t)n;
    if (count >= sizeof(buf)) {
        count = sizeof(buf) - 1;
    }
    fermix_str_reserve(dst, count);
    memcpy(dst->data + dst->len, buf, count);
    dst->len += count;
    dst->data[dst->len] = '\0';
}

void fmx_str_push_handle(int64_t dst_h, int64_t src_h) {
    FermixStr *dst = fmx_str_pool_get(dst_h);
    const FermixStr *src = fmx_str_pool_get(src_h);
    if (dst == nullptr || src == nullptr || src->len == 0) {
        return;
    }
    size_t src_len = src->len;
    if (dst_h == src_h) {
        fermix_str_reserve(dst, src_len);
        memcpy(dst->data + dst->len, dst->data, src_len);
        dst->len += src_len;
        dst->data[dst->len] = '\0';
        return;
    }
    fermix_str_reserve(dst, src_len);
    memcpy(dst->data + dst->len, src->data, src_len);
    dst->len += src_len;
    dst->data[dst->len] = '\0';
}

int64_t fmx_str_eq_cstr(int64_t h, const char *s) {
    const FermixStr *a = fmx_str_pool_get(h);
    if (a == nullptr || s == nullptr) {
        return 0;
    }
    size_t slen = strlen(s);
    if (a->len != slen) {
        return 0;
    }
    if (slen == 0) {
        return 1;
    }
    return (memcmp(a->data, s, slen) == 0) ? 1 : 0;
}

int64_t fmx_str_eq(int64_t a, int64_t b) {
    const FermixStr *sa = fmx_str_pool_get(a);
    const FermixStr *sb = fmx_str_pool_get(b);
    if (sa == nullptr || sb == nullptr) {
        return 0;
    }
    return fermix_str_eq(sa, sb) ? 1 : 0;
}

int64_t fmx_str_slice(int64_t h, int64_t start, int64_t end) {
    const FermixStr *src = fmx_str_pool_get(h);
    FermixStr out = fermix_str_new();
    if (src != nullptr) {
        int64_t len = (int64_t)src->len;
        if (start < 0) {
            start = 0;
        }
        if (end > len) {
            end = len;
        }
        if (start < end) {
            size_t slice_len = (size_t)(end - start);
            fermix_str_reserve(&out, slice_len);
            memcpy(out.data, src->data + (size_t)start, slice_len);
            out.len = slice_len;
            out.data[out.len] = '\0';
        }
    }
    return fmx_str_pool_alloc(out);
}

const char *fmx_str_as_cstr(int64_t h) {
    const FermixStr *s = fmx_str_pool_get(h);
    return fermix_str_as_cstr(s);
}

void fmx_str_free(int64_t h) {
    if (h <= 0) {
        return;
    }
    size_t idx = (size_t)(h - 1);
    if (idx >= g_fmx_str_pool.len || !g_fmx_str_pool.slots[idx].alive) {
        return;
    }
    fermix_str_free(&g_fmx_str_pool.slots[idx].str);
    g_fmx_str_pool.slots[idx].alive = false;
    g_fmx_str_pool.slots[idx].next_free = g_fmx_str_pool.free_head;
    g_fmx_str_pool.free_head = (int64_t)idx;
}

int64_t fmx_file_read(const char *path) {
    bool ok = false;
    FermixStr content = fermix_io_read_file(path, &ok);
    if (!ok) {
        fermix_str_free(&content);
        return -1;
    }
    return fmx_str_pool_alloc(content);
}

int64_t fmx_file_write(const char *path, int64_t str_h) {
    const FermixStr *s = fmx_str_pool_get(str_h);
    if (path == nullptr || s == nullptr) {
        return -1;
    }
    const char *data = (s->data != nullptr) ? s->data : "";
    return fermix_io_write_file(path, data, s->len) ? 0 : -1;
}

/* =========================================================================
 * Recursive AST Node Arena (4-Word Integer-Handle Node Pool)
 * ========================================================================= */

typedef struct FmxAstNode {
    int64_t tag;
    int64_t a;
    int64_t b;
    int64_t c;
} FmxAstNode;

typedef struct FmxAstArena {
    FmxAstNode *nodes;
    size_t len;
    size_t cap;
    bool alive;
    int64_t next_free;
} FmxAstArena;

typedef struct FmxAstPool {
    FmxAstArena *arenas;
    size_t len;
    size_t cap;
    int64_t free_head;
} FmxAstPool;

static FmxAstPool g_fmx_ast_pool = {
    .arenas = nullptr,
    .len = 0,
    .cap = 0,
    .free_head = -1,
};

static FmxAstArena *fmx_ast_pool_get(int64_t arena_h) {
    if (arena_h <= 0) {
        return nullptr;
    }
    size_t idx = (size_t)(arena_h - 1);
    if (idx >= g_fmx_ast_pool.len || !g_fmx_ast_pool.arenas[idx].alive) {
        return nullptr;
    }
    return &g_fmx_ast_pool.arenas[idx];
}

static const FmxAstNode *fmx_ast_get_node(int64_t arena_h, int64_t node_id) {
    const FmxAstArena *arena = fmx_ast_pool_get(arena_h);
    if (arena == nullptr || node_id < 0 || (size_t)node_id >= arena->len) {
        return nullptr;
    }
    return &arena->nodes[(size_t)node_id];
}

int64_t fmx_ast_new(void) {
    if (g_fmx_ast_pool.free_head >= 0) {
        size_t idx = (size_t)g_fmx_ast_pool.free_head;
        g_fmx_ast_pool.free_head = g_fmx_ast_pool.arenas[idx].next_free;
        g_fmx_ast_pool.arenas[idx] = (FmxAstArena){
            .nodes = nullptr,
            .len = 0,
            .cap = 0,
            .alive = true,
            .next_free = -1,
        };
        return (int64_t)(idx + 1);
    }
    if (g_fmx_ast_pool.len == g_fmx_ast_pool.cap) {
        size_t next_cap = (g_fmx_ast_pool.cap == 0)
            ? 16
            : fermix_checked_mul(g_fmx_ast_pool.cap, 2, "FmxAstPool growth overflow");
        size_t bytes = fermix_checked_mul(next_cap, sizeof(FmxAstArena), "FmxAstPool byte overflow");
        g_fmx_ast_pool.arenas = (FmxAstArena *)fermix_xrealloc(g_fmx_ast_pool.arenas, bytes);
        g_fmx_ast_pool.cap = next_cap;
    }
    size_t idx = g_fmx_ast_pool.len++;
    g_fmx_ast_pool.arenas[idx] = (FmxAstArena){
        .nodes = nullptr,
        .len = 0,
        .cap = 0,
        .alive = true,
        .next_free = -1,
    };
    return (int64_t)(idx + 1);
}

int64_t fmx_ast_push(int64_t arena_h, int64_t tag, int64_t a, int64_t b, int64_t c) {
    FmxAstArena *arena = fmx_ast_pool_get(arena_h);
    if (arena == nullptr) {
        return -1;
    }
    if (arena->len == arena->cap) {
        size_t next_cap = (arena->cap == 0)
            ? 32
            : fermix_checked_mul(arena->cap, 2, "FmxAstArena growth overflow");
        size_t bytes = fermix_checked_mul(next_cap, sizeof(FmxAstNode), "FmxAstArena byte overflow");
        arena->nodes = (FmxAstNode *)fermix_xrealloc(arena->nodes, bytes);
        arena->cap = next_cap;
    }
    size_t node_idx = arena->len++;
    arena->nodes[node_idx] = (FmxAstNode){
        .tag = tag,
        .a = a,
        .b = b,
        .c = c,
    };
    return (int64_t)node_idx;
}

int64_t fmx_ast_tag(int64_t arena_h, int64_t node_id) {
    const FmxAstNode *node = fmx_ast_get_node(arena_h, node_id);
    return (node != nullptr) ? node->tag : -1;
}

int64_t fmx_ast_a(int64_t arena_h, int64_t node_id) {
    const FmxAstNode *node = fmx_ast_get_node(arena_h, node_id);
    return (node != nullptr) ? node->a : -1;
}

int64_t fmx_ast_b(int64_t arena_h, int64_t node_id) {
    const FmxAstNode *node = fmx_ast_get_node(arena_h, node_id);
    return (node != nullptr) ? node->b : -1;
}

int64_t fmx_ast_c(int64_t arena_h, int64_t node_id) {
    const FmxAstNode *node = fmx_ast_get_node(arena_h, node_id);
    return (node != nullptr) ? node->c : -1;
}

void fmx_ast_free(int64_t arena_h) {
    if (arena_h <= 0) {
        return;
    }
    size_t idx = (size_t)(arena_h - 1);
    if (idx >= g_fmx_ast_pool.len || !g_fmx_ast_pool.arenas[idx].alive) {
        return;
    }
    free(g_fmx_ast_pool.arenas[idx].nodes);
    g_fmx_ast_pool.arenas[idx].nodes = nullptr;
    g_fmx_ast_pool.arenas[idx].len = 0;
    g_fmx_ast_pool.arenas[idx].cap = 0;
    g_fmx_ast_pool.arenas[idx].alive = false;
    g_fmx_ast_pool.arenas[idx].next_free = g_fmx_ast_pool.free_head;
    g_fmx_ast_pool.free_head = (int64_t)idx;
}

/* =========================================================================
 * ADR-12 Concurrency Primitives: AtomicI64, MutexI64, ChannelI64, OS Threads
 * ========================================================================= */

#if defined(_WIN32)
#ifndef WIN32_LEAN_AND_MEAN
#define WIN32_LEAN_AND_MEAN
#endif
#include <windows.h>
#else
#include <pthread.h>
#endif

static_assert(
    sizeof(int64_t) >= sizeof(void *),
    "Fermix concurrency handles require sizeof(int64_t) >= sizeof(void *)"
);

/* --- AtomicI64 --- */

typedef struct FmxAtomicI64 {
    _Atomic int64_t value;
} FmxAtomicI64;

static FmxAtomicI64 *fmx_atomic_from_handle(int64_t h) {
    if (h == 0) {
        fermix_trap("null AtomicI64 handle");
    }
    return (FmxAtomicI64 *)(uintptr_t)h;
}

int64_t fmx_atomic_new(int64_t init) {
    FmxAtomicI64 *a = (FmxAtomicI64 *)fermix_xmalloc(sizeof(FmxAtomicI64));
    atomic_init(&a->value, init);
    return (int64_t)(uintptr_t)a;
}

int64_t fmx_atomic_load(int64_t h) {
    FmxAtomicI64 *a = fmx_atomic_from_handle(h);
    return atomic_load_explicit(&a->value, memory_order_seq_cst);
}

void fmx_atomic_store(int64_t h, int64_t val) {
    FmxAtomicI64 *a = fmx_atomic_from_handle(h);
    atomic_store_explicit(&a->value, val, memory_order_seq_cst);
}

int64_t fmx_atomic_fetch_add(int64_t h, int64_t delta) {
    FmxAtomicI64 *a = fmx_atomic_from_handle(h);
    return atomic_fetch_add_explicit(&a->value, delta, memory_order_seq_cst);
}

int64_t fmx_atomic_cas(int64_t h, int64_t expected, int64_t desired) {
    FmxAtomicI64 *a = fmx_atomic_from_handle(h);
    int64_t exp = expected;
    bool swapped = atomic_compare_exchange_strong_explicit(
        &a->value,
        &exp,
        desired,
        memory_order_seq_cst,
        memory_order_seq_cst
    );
    return swapped ? 1 : 0;
}

void fmx_atomic_free(int64_t h) {
    if (h <= 0) {
        return;
    }
    FmxAtomicI64 *a = (FmxAtomicI64 *)(uintptr_t)h;
    free(a);
}

/* --- MutexI64 --- */

typedef struct FmxMutexI64 {
#if defined(_WIN32)
    CRITICAL_SECTION lock;
#else
    pthread_mutex_t lock;
#endif
    int64_t value;
} FmxMutexI64;

static FmxMutexI64 *fmx_mutex_from_handle(int64_t h) {
    if (h == 0) {
        fermix_trap("null MutexI64 handle");
    }
    return (FmxMutexI64 *)(uintptr_t)h;
}

int64_t fmx_mutex_new(int64_t init) {
    FmxMutexI64 *m = (FmxMutexI64 *)fermix_xmalloc(sizeof(FmxMutexI64));
#if defined(_WIN32)
    InitializeCriticalSection(&m->lock);
#else
    if (pthread_mutex_init(&m->lock, nullptr) != 0) {
        free(m);
        fermix_trap("pthread_mutex_init failed");
    }
#endif
    m->value = init;
    return (int64_t)(uintptr_t)m;
}

int64_t fmx_mutex_lock_get(int64_t h) {
    FmxMutexI64 *m = fmx_mutex_from_handle(h);
#if defined(_WIN32)
    EnterCriticalSection(&m->lock);
#else
    if (pthread_mutex_lock(&m->lock) != 0) {
        fermix_trap("pthread_mutex_lock failed");
    }
#endif
    return m->value;
}

void fmx_mutex_set_unlock(int64_t h, int64_t val) {
    FmxMutexI64 *m = fmx_mutex_from_handle(h);
    m->value = val;
#if defined(_WIN32)
    LeaveCriticalSection(&m->lock);
#else
    if (pthread_mutex_unlock(&m->lock) != 0) {
        fermix_trap("pthread_mutex_unlock failed");
    }
#endif
}

int64_t fmx_mutex_with_add(int64_t h, int64_t delta) {
    FmxMutexI64 *m = fmx_mutex_from_handle(h);
#if defined(_WIN32)
    EnterCriticalSection(&m->lock);
#else
    if (pthread_mutex_lock(&m->lock) != 0) {
        fermix_trap("pthread_mutex_lock failed");
    }
#endif
    int64_t next = (int64_t)((uint64_t)m->value + (uint64_t)delta);
    m->value = next;
#if defined(_WIN32)
    LeaveCriticalSection(&m->lock);
#else
    if (pthread_mutex_unlock(&m->lock) != 0) {
        fermix_trap("pthread_mutex_unlock failed");
    }
#endif
    return next;
}

void fmx_mutex_free(int64_t h) {
    if (h <= 0) {
        return;
    }
    FmxMutexI64 *m = (FmxMutexI64 *)(uintptr_t)h;
#if defined(_WIN32)
    DeleteCriticalSection(&m->lock);
#else
    (void)pthread_mutex_destroy(&m->lock);
#endif
    free(m);
}

/* --- ChannelI64 --- */

typedef struct FmxChannelI64 {
#if defined(_WIN32)
    CRITICAL_SECTION lock;
    CONDITION_VARIABLE not_full;
    CONDITION_VARIABLE not_empty;
#else
    pthread_mutex_t lock;
    pthread_cond_t not_full;
    pthread_cond_t not_empty;
#endif
    int64_t *buf;
    size_t cap;
    size_t head;
    size_t tail;
    size_t count;
    bool closed;
} FmxChannelI64;

static FmxChannelI64 *fmx_chan_from_handle(int64_t h) {
    if (h == 0) {
        fermix_trap("null ChannelI64 handle");
    }
    return (FmxChannelI64 *)(uintptr_t)h;
}

int64_t fmx_chan_new(int64_t capacity) {
    size_t cap = (capacity < 1) ? 1 : (size_t)capacity;
    size_t bytes = fermix_checked_mul(cap, sizeof(int64_t), "ChannelI64 buffer overflow");

    FmxChannelI64 *ch = (FmxChannelI64 *)fermix_xmalloc(sizeof(FmxChannelI64));
    int64_t *buf = (int64_t *)fermix_xmalloc(bytes);

#if defined(_WIN32)
    InitializeCriticalSection(&ch->lock);
    InitializeConditionVariable(&ch->not_full);
    InitializeConditionVariable(&ch->not_empty);
#else
    if (pthread_mutex_init(&ch->lock, nullptr) != 0) {
        free(buf);
        free(ch);
        fermix_trap("ChannelI64 pthread_mutex_init failed");
    }
    if (pthread_cond_init(&ch->not_full, nullptr) != 0) {
        (void)pthread_mutex_destroy(&ch->lock);
        free(buf);
        free(ch);
        fermix_trap("ChannelI64 pthread_cond_init(not_full) failed");
    }
    if (pthread_cond_init(&ch->not_empty, nullptr) != 0) {
        (void)pthread_cond_destroy(&ch->not_full);
        (void)pthread_mutex_destroy(&ch->lock);
        free(buf);
        free(ch);
        fermix_trap("ChannelI64 pthread_cond_init(not_empty) failed");
    }
#endif

    ch->buf = buf;
    ch->cap = cap;
    ch->head = 0;
    ch->tail = 0;
    ch->count = 0;
    ch->closed = false;
    return (int64_t)(uintptr_t)ch;
}

int64_t fmx_chan_send(int64_t h, int64_t val) {
    FmxChannelI64 *ch = fmx_chan_from_handle(h);
#if defined(_WIN32)
    EnterCriticalSection(&ch->lock);
    while (ch->count == ch->cap && !ch->closed) {
        (void)SleepConditionVariableCS(&ch->not_full, &ch->lock, INFINITE);
    }
    if (ch->closed) {
        LeaveCriticalSection(&ch->lock);
        return 0;
    }
    ch->buf[ch->tail] = val;
    ch->tail = (ch->tail + 1) % ch->cap;
    ch->count++;
    WakeConditionVariable(&ch->not_empty);
    LeaveCriticalSection(&ch->lock);
    return 1;
#else
    if (pthread_mutex_lock(&ch->lock) != 0) {
        fermix_trap("ChannelI64 pthread_mutex_lock failed");
    }
    while (ch->count == ch->cap && !ch->closed) {
        if (pthread_cond_wait(&ch->not_full, &ch->lock) != 0) {
            (void)pthread_mutex_unlock(&ch->lock);
            fermix_trap("ChannelI64 pthread_cond_wait(not_full) failed");
        }
    }
    if (ch->closed) {
        (void)pthread_mutex_unlock(&ch->lock);
        return 0;
    }
    ch->buf[ch->tail] = val;
    ch->tail = (ch->tail + 1) % ch->cap;
    ch->count++;
    (void)pthread_cond_signal(&ch->not_empty);
    (void)pthread_mutex_unlock(&ch->lock);
    return 1;
#endif
}

int64_t fmx_chan_recv(int64_t h) {
    FmxChannelI64 *ch = fmx_chan_from_handle(h);
#if defined(_WIN32)
    EnterCriticalSection(&ch->lock);
    while (ch->count == 0 && !ch->closed) {
        (void)SleepConditionVariableCS(&ch->not_empty, &ch->lock, INFINITE);
    }
    if (ch->count == 0 && ch->closed) {
        LeaveCriticalSection(&ch->lock);
        return 0;
    }
    int64_t val = ch->buf[ch->head];
    ch->head = (ch->head + 1) % ch->cap;
    ch->count--;
    WakeConditionVariable(&ch->not_full);
    LeaveCriticalSection(&ch->lock);
    return val;
#else
    if (pthread_mutex_lock(&ch->lock) != 0) {
        fermix_trap("ChannelI64 pthread_mutex_lock failed");
    }
    while (ch->count == 0 && !ch->closed) {
        if (pthread_cond_wait(&ch->not_empty, &ch->lock) != 0) {
            (void)pthread_mutex_unlock(&ch->lock);
            fermix_trap("ChannelI64 pthread_cond_wait(not_empty) failed");
        }
    }
    if (ch->count == 0 && ch->closed) {
        (void)pthread_mutex_unlock(&ch->lock);
        return 0;
    }
    int64_t val = ch->buf[ch->head];
    ch->head = (ch->head + 1) % ch->cap;
    ch->count--;
    (void)pthread_cond_signal(&ch->not_full);
    (void)pthread_mutex_unlock(&ch->lock);
    return val;
#endif
}

void fmx_chan_close(int64_t h) {
    FmxChannelI64 *ch = fmx_chan_from_handle(h);
#if defined(_WIN32)
    EnterCriticalSection(&ch->lock);
    ch->closed = true;
    WakeAllConditionVariable(&ch->not_empty);
    WakeAllConditionVariable(&ch->not_full);
    LeaveCriticalSection(&ch->lock);
#else
    if (pthread_mutex_lock(&ch->lock) != 0) {
        fermix_trap("ChannelI64 pthread_mutex_lock failed");
    }
    ch->closed = true;
    (void)pthread_cond_broadcast(&ch->not_empty);
    (void)pthread_cond_broadcast(&ch->not_full);
    (void)pthread_mutex_unlock(&ch->lock);
#endif
}

void fmx_chan_free(int64_t h) {
    if (h <= 0) {
        return;
    }
    FmxChannelI64 *ch = (FmxChannelI64 *)(uintptr_t)h;
#if defined(_WIN32)
    DeleteCriticalSection(&ch->lock);
#else
    (void)pthread_cond_destroy(&ch->not_empty);
    (void)pthread_cond_destroy(&ch->not_full);
    (void)pthread_mutex_destroy(&ch->lock);
#endif
    free(ch->buf);
    free(ch);
}

/* --- OS Threads (Spawn) --- */

typedef struct FmxThreadTask {
    void (*fn)(int64_t);
    int64_t arg;
} FmxThreadTask;

typedef struct FmxThreadHandle {
#if defined(_WIN32)
    HANDLE handle;
#else
    pthread_t thread;
#endif
} FmxThreadHandle;

#if defined(_WIN32)
static DWORD WINAPI fmx_thread_trampoline(LPVOID raw) {
    FmxThreadTask *task = (FmxThreadTask *)raw;
    void (*fn)(int64_t) = task->fn;
    int64_t arg = task->arg;
    free(task);
    if (fn != nullptr) {
        fn(arg);
    }
    return 0;
}
#else
static void *fmx_thread_trampoline(void *raw) {
    FmxThreadTask *task = (FmxThreadTask *)raw;
    void (*fn)(int64_t) = task->fn;
    int64_t arg = task->arg;
    free(task);
    if (fn != nullptr) {
        fn(arg);
    }
    return nullptr;
}
#endif

int64_t fmx_thread_spawn_i64(void (*fn)(int64_t), int64_t arg) {
    if (fn == nullptr) {
        fermix_trap("null thread entry function");
    }
    FmxThreadTask *task = (FmxThreadTask *)fermix_xmalloc(sizeof(FmxThreadTask));
    task->fn = fn;
    task->arg = arg;

    FmxThreadHandle *th = (FmxThreadHandle *)fermix_xmalloc(sizeof(FmxThreadHandle));
#if defined(_WIN32)
    th->handle = CreateThread(nullptr, 0, fmx_thread_trampoline, task, 0, nullptr);
    if (th->handle == nullptr) {
        free(task);
        free(th);
        fermix_trap("CreateThread failed");
    }
#else
    if (pthread_create(&th->thread, nullptr, fmx_thread_trampoline, task) != 0) {
        free(task);
        free(th);
        fermix_trap("pthread_create failed");
    }
#endif
    return (int64_t)(uintptr_t)th;
}

int64_t fmx_thread_join(int64_t tid) {
    if (tid <= 0) {
        return -1;
    }
    FmxThreadHandle *th = (FmxThreadHandle *)(uintptr_t)tid;
#if defined(_WIN32)
    DWORD rc = WaitForSingleObject(th->handle, INFINITE);
    (void)CloseHandle(th->handle);
    free(th);
    return (rc == WAIT_OBJECT_0) ? 0 : -1;
#else
    int rc = pthread_join(th->thread, nullptr);
    free(th);
    return (rc == 0) ? 0 : -1;
#endif
}
