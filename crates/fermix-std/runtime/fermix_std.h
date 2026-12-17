#ifndef FERMIX_STD_H
#define FERMIX_STD_H

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

/* =========================================================================
 * Trap / Runtime Diagnostics
 * ========================================================================= */

[[noreturn]] void fermix_trap(const char *msg);

/* =========================================================================
 * Dynamic Vectors: FermixVecI64 & FermixVecF64
 * ========================================================================= */

typedef struct FermixVecI64 {
    int64_t *data;
    size_t len;
    size_t cap;
} FermixVecI64;

FermixVecI64 fermix_vec_i64_new(void);
FermixVecI64 fermix_vec_i64_with_capacity(size_t cap);
void fermix_vec_i64_push(FermixVecI64 *v, int64_t value);
int64_t fermix_vec_i64_pop(FermixVecI64 *v);
int64_t fermix_vec_i64_get(const FermixVecI64 *v, size_t index);
void fermix_vec_i64_set(FermixVecI64 *v, size_t index, int64_t value);
size_t fermix_vec_i64_len(const FermixVecI64 *v);
size_t fermix_vec_i64_cap(const FermixVecI64 *v);
void fermix_vec_i64_free(FermixVecI64 *v);

typedef struct FermixVecF64 {
    double *data;
    size_t len;
    size_t cap;
} FermixVecF64;

FermixVecF64 fermix_vec_f64_new(void);
FermixVecF64 fermix_vec_f64_with_capacity(size_t cap);
void fermix_vec_f64_push(FermixVecF64 *v, double value);
double fermix_vec_f64_pop(FermixVecF64 *v);
double fermix_vec_f64_get(const FermixVecF64 *v, size_t index);
void fermix_vec_f64_set(FermixVecF64 *v, size_t index, double value);
size_t fermix_vec_f64_len(const FermixVecF64 *v);
size_t fermix_vec_f64_cap(const FermixVecF64 *v);
void fermix_vec_f64_free(FermixVecF64 *v);

/* =========================================================================
 * UTF-8 Owned String: FermixStr
 * ========================================================================= */

typedef struct FermixStr {
    char *data;
    size_t len;
    size_t cap;
} FermixStr;

FermixStr fermix_str_new(void);
FermixStr fermix_str_from_cstr(const char *s);
size_t fermix_str_len(const FermixStr *s);
void fermix_str_push_cstr(FermixStr *s, const char *suffix);
void fermix_str_push_i64(FermixStr *s, int64_t val);
bool fermix_str_eq(const FermixStr *a, const FermixStr *b);
bool fermix_str_contains(const FermixStr *haystack, const char *needle);
const char *fermix_str_as_cstr(const FermixStr *s);
void fermix_str_free(FermixStr *s);

/* =========================================================================
 * Open-Addressing Hash Map: FermixHashMapI64 (i64 -> i64)
 * ========================================================================= */

typedef struct FermixHashMapI64Entry {
    int64_t key;
    int64_t value;
    uint8_t state;
} FermixHashMapI64Entry;

typedef struct FermixHashMapI64 {
    FermixHashMapI64Entry *entries;
    size_t len;
    size_t tombstones;
    size_t cap;
} FermixHashMapI64;

FermixHashMapI64 fermix_hashmap_i64_new(void);
bool fermix_hashmap_i64_insert(FermixHashMapI64 *m, int64_t key, int64_t value);
bool fermix_hashmap_i64_get(const FermixHashMapI64 *m, int64_t key, int64_t *out_value);
bool fermix_hashmap_i64_remove(FermixHashMapI64 *m, int64_t key);
size_t fermix_hashmap_i64_len(const FermixHashMapI64 *m);
size_t fermix_hashmap_i64_cap(const FermixHashMapI64 *m);
void fermix_hashmap_i64_free(FermixHashMapI64 *m);

/* =========================================================================
 * Generational Arena with Compaction: FermixArena & FermixHandle
 * ========================================================================= */

typedef struct FermixHandle {
    uint32_t index;
    uint32_t gen;
} FermixHandle;

typedef struct FermixArenaSlot {
    int64_t value;
    uint32_t gen;
    uint32_t next_free;
    bool occupied;
} FermixArenaSlot;

typedef struct FermixArena {
    FermixArenaSlot *slots;
    size_t len;
    size_t cap;
    size_t live_count;
    uint32_t free_head;
    uint32_t max_gen;
} FermixArena;

typedef struct FermixHandleRemap {
    FermixHandle old_handle;
    FermixHandle new_handle;
} FermixHandleRemap;

typedef struct FermixArenaCompaction {
    FermixHandleRemap *remaps;
    size_t count;
    size_t old_capacity;
    size_t new_capacity;
    size_t reclaimed_slots;
} FermixArenaCompaction;

FermixArena fermix_arena_new(void);
FermixHandle fermix_arena_alloc(FermixArena *a, int64_t value);
bool fermix_arena_get(const FermixArena *a, FermixHandle h, int64_t *out_value);
bool fermix_arena_set(FermixArena *a, FermixHandle h, int64_t value);
bool fermix_arena_remove(FermixArena *a, FermixHandle h);
size_t fermix_arena_live_count(const FermixArena *a);
size_t fermix_arena_capacity(const FermixArena *a);
FermixArenaCompaction fermix_arena_compact(FermixArena *a);
void fermix_arena_compaction_free(FermixArenaCompaction *c);
void fermix_arena_free(FermixArena *a);

/* =========================================================================
 * Zero-Fill-Free Byte Buffer: FermixUninitBuf
 * ========================================================================= */

typedef struct FermixUninitBuf {
    uint8_t *data;
    size_t len_init;
    size_t cap;
} FermixUninitBuf;

FermixUninitBuf fermix_uninit_buf_alloc_uninit(size_t cap);
bool fermix_uninit_buf_write_slice(FermixUninitBuf *b, const uint8_t *src, size_t len);
size_t fermix_uninit_buf_len_init(const FermixUninitBuf *b);
size_t fermix_uninit_buf_cap(const FermixUninitBuf *b);
uint8_t fermix_uninit_buf_read_byte(const FermixUninitBuf *b, size_t index);
void fermix_uninit_buf_reset(FermixUninitBuf *b);
void fermix_uninit_buf_free(FermixUninitBuf *b);

/* =========================================================================
 * Minimal IO & OS Primitives (using (IO))
 * ========================================================================= */

bool fermix_io_write_file(const char *path, const char *data, size_t len);
FermixStr fermix_io_read_file(const char *path, bool *out_ok);
void fermix_io_println_str(const FermixStr *s);
void fermix_io_println_i64(int64_t value);
void fermix_io_println_f64(double value);
uint64_t fermix_os_time_ns(void);
FermixStr fermix_os_env_get(const char *name, bool *out_found);

/* =========================================================================
 * CLI Args & Subprocess Execution (Stage-1 Self-Hosting)
 * ========================================================================= */

void fermix_os_init_args(int argc, char **argv);
int64_t fermix_os_argc(void);
const char *fermix_os_argv(int64_t idx);
int32_t fermix_os_exec(const char *cmd);
const char *fermix_os_getenv(const char *name);

/* =========================================================================
 * Integer-Handle Byte-String Pool & Handle File I/O
 * ========================================================================= */

int64_t fmx_str_new(void);
int64_t fmx_str_from_cstr(const char *s);
int64_t fmx_str_len(int64_t h);
int64_t fmx_str_byte_at(int64_t h, int64_t idx);
void fmx_str_push_byte(int64_t h, int64_t byte_val);
void fmx_str_push_cstr(int64_t h, const char *s);
void fmx_str_push_i64(int64_t h, int64_t val);
void fmx_str_push_handle(int64_t dst_h, int64_t src_h);
int64_t fmx_str_eq_cstr(int64_t h, const char *s);
int64_t fmx_str_eq(int64_t a, int64_t b);
int64_t fmx_str_slice(int64_t h, int64_t start, int64_t end);
const char *fmx_str_as_cstr(int64_t h);
void fmx_str_free(int64_t h);

int64_t fmx_file_read(const char *path);
int64_t fmx_file_write(const char *path, int64_t str_h);

/* =========================================================================
 * Recursive AST Node Arena (4-Word Integer-Handle Node Pool)
 * ========================================================================= */

int64_t fmx_ast_new(void);
int64_t fmx_ast_push(int64_t arena_h, int64_t tag, int64_t a, int64_t b, int64_t c);
int64_t fmx_ast_tag(int64_t arena_h, int64_t node_id);
int64_t fmx_ast_a(int64_t arena_h, int64_t node_id);
int64_t fmx_ast_b(int64_t arena_h, int64_t node_id);
int64_t fmx_ast_c(int64_t arena_h, int64_t node_id);
void fmx_ast_free(int64_t arena_h);

/* =========================================================================
 * ADR-12 Concurrency Primitives: AtomicI64, MutexI64, ChannelI64, OS Threads
 * ========================================================================= */

int64_t fmx_atomic_new(int64_t init);
int64_t fmx_atomic_load(int64_t h);
void fmx_atomic_store(int64_t h, int64_t val);
int64_t fmx_atomic_fetch_add(int64_t h, int64_t delta);
int64_t fmx_atomic_cas(int64_t h, int64_t expected, int64_t desired);
void fmx_atomic_free(int64_t h);

int64_t fmx_mutex_new(int64_t init);
int64_t fmx_mutex_lock_get(int64_t h);
void fmx_mutex_set_unlock(int64_t h, int64_t val);
int64_t fmx_mutex_with_add(int64_t h, int64_t delta);
void fmx_mutex_free(int64_t h);

int64_t fmx_chan_new(int64_t capacity);
int64_t fmx_chan_send(int64_t h, int64_t val);
int64_t fmx_chan_recv(int64_t h);
void fmx_chan_close(int64_t h);
void fmx_chan_free(int64_t h);

int64_t fmx_thread_spawn_i64(void (*fn)(int64_t), int64_t arg);
int64_t fmx_thread_join(int64_t tid);

#ifdef __cplusplus
}
#endif

#endif /* FERMIX_STD_H */
