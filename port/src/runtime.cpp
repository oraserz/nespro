/* runtime.cpp — allocation and diagnostics for the QuickNES port.
 *
 * Two facts from the Canopus supervisor drive this file:
 *
 *  1. `ctx->mem` is NOT a capped 256 KiB arena. `svc_mem_alloc` only checks
 *     the slot and an overflow guard, then calls
 *     `platform->heap_alloc` (the firmware heap). `CANOPUS_MEM_BUDGET`
 *     (262144) is used solely by `available()` for reporting. A module's real
 *     limit is the firmware heap: several MB of PSRAM, fragmented over time.
 *
 *  2. The firmware `malloc` asserts rather than returning NULL when it cannot
 *     satisfy a request, and an assert resets the watch. So large requests
 *     must be refused *before* they reach it, not checked afterwards.
 *
 * The port therefore uses one allocation policy for the whole core:
 *
 *   - QuickNES's malloc/realloc/free/new/delete all go to one hook table;
 *   - the device installs `ctx->mem` for normal-sized requests, which the
 *     Supervisor tracks per module and reclaims on unload, so a leaked core
 *     allocation cannot outlive the module;
 *   - requests at or above `LARGE_REQUEST` are checked against the firmware
 *     heap's free space first and refused when they would not fit;
 *   - the host build installs libc, so the exact same objects and code paths
 *     run on a PC while the counters still record what would have been
 *     allocated.
 *
 * QuickNES is otherwise unmodified. The one upstream edit (see
 * vendor/quicknes/UPSTREAM.md) routes the unsupported-mapper diagnostic here
 * instead of stderr.
 */

#include <stddef.h>
#include <stdint.h>

#include "qnes_internal.h"
#include "string.h"

#if defined(__arm__) || defined(__thumb__)
#define QNES_DEVICE_BUILD 1
#endif

namespace {

/* Requests this large are checked against free heap before being attempted.
 * QuickNES's biggest allocations are the PPU tile cache (8 KiB CHR x 2
 * orientations = 16 KiB) and CHR RAM copies; 32 KiB keeps the check off the
 * per-frame path. */
const size_t LARGE_REQUEST = 32u * 1024u;

/* Headroom to leave for the rest of the system. A failed implementation of
 * this check costs one frame; a failed firmware malloc resets the watch. */
const size_t HEAP_RESERVE = 64u * 1024u;

#if defined(QNES_DEVICE_BUILD)
/* Default hooks fail closed: the module installs the real ones from
 * canopus_mod_prepare() before any emulator exists. */
void *device_default_alloc(size_t) { return nullptr; }
void *device_default_realloc(void *, size_t) { return nullptr; }
void device_default_free(void *) {}

qnes_rt::alloc_ops g_ops = {device_default_alloc, device_default_realloc, device_default_free};
#else
qnes_rt::alloc_ops host_ops();
qnes_rt::alloc_ops g_ops = host_ops();
#endif

size_t g_live = 0;
size_t g_peak = 0;
size_t g_blocks = 0;

/* Every block carries an 8-byte header just before the payload, holding the
 * pointer the hook returned and the payload size. Without it `free` and
 * `realloc` cannot tell how much they are releasing, and the live counter
 * becomes a monotonic over-estimate (which is what made the first device
 * report read 60 MB for an 8-block module). The header costs a few bytes per
 * allocation and keeps `qnes_live / qnes_peak` meaningful.
 *
 * The payload is aligned to 8 bytes: malloc/new must return storage suitable
 * for any type QuickNES uses (32-bit ARM, so 8 is the widest alignment it
 * asks for).
 */
struct BlockHeader {
    void *raw;      /* what the allocator hook returned */
    size_t size;    /* payload size in bytes */
};
const size_t kHeaderBytes = sizeof(BlockHeader);
const size_t kHeaderReserve = kHeaderBytes + 8; /* room for the 8-byte align fixup */

#if defined(QNES_DEVICE_BUILD)
/* 32-bit target: pointer + size_t are two words. The host build is 64-bit and
 * uses the same bookkeeping with a 16-byte header; the alignment below only
 * needs 8, which is enough for every type QuickNES allocates. */
static_assert(sizeof(BlockHeader) == 8, "BlockHeader must stay two words");
#endif

BlockHeader *header_of(void *payload)
{
    return reinterpret_cast<BlockHeader *>(static_cast<unsigned char *>(payload) - kHeaderBytes);
}

void *payload_of(void *raw, size_t size)
{
    unsigned char *base = static_cast<unsigned char *>(raw);
    uintptr_t payload = (reinterpret_cast<uintptr_t>(base) + kHeaderReserve) & ~(uintptr_t)7;
    BlockHeader *header = reinterpret_cast<BlockHeader *>(payload - kHeaderBytes);
    header->raw = raw;
    header->size = size;
    return reinterpret_cast<void *>(payload);
}

void (*g_log)(const char *) = nullptr;

} /* unnamed namespace */

#if !defined(QNES_DEVICE_BUILD)
#include <stdlib.h>

namespace {
void *host_default_alloc(size_t size) { return ::malloc(size); }
void *host_default_realloc(void *ptr, size_t size) { return ::realloc(ptr, size); }
void host_default_free(void *ptr) { ::free(ptr); }
} /* unnamed namespace */

namespace qnes_rt {
/* Defined after the hooks type is visible; the host build needs it before
 * g_ops can be initialised. */
alloc_ops host_ops_value() { return alloc_ops{host_default_alloc, host_default_realloc, host_default_free}; }
} /* namespace qnes_rt */

namespace {
qnes_rt::alloc_ops host_ops() { return qnes_rt::host_ops_value(); }
} /* unnamed namespace */
#endif

namespace qnes_rt {

void set_alloc_ops(const alloc_ops *ops)
{
    if (ops && ops->alloc && ops->free) {
        g_ops.alloc = ops->alloc;
        g_ops.realloc = ops->realloc;
        g_ops.free = ops->free;
        return;
    }
#if defined(QNES_DEVICE_BUILD)
    g_ops.alloc = device_default_alloc;
    g_ops.realloc = device_default_realloc;
    g_ops.free = device_default_free;
#else
    g_ops.alloc = host_default_alloc;
    g_ops.realloc = host_default_realloc;
    g_ops.free = host_default_free;
#endif
}

bool (*heap_check)(size_t size) = nullptr;

void set_heap_check(bool (*check)(size_t size)) { heap_check = check; }

bool heap_can_fit(size_t size)
{
    /* No hook means "there is no guard to consult", not "the heap is full":
     * host builds leave it NULL and must still get memory from libc. */
    if (!heap_check) {
        return true;
    }
    return heap_check(size);
}

void *rt_alloc(size_t size)
{
    if (size == 0) {
        size = 1;
    }
    size_t request = size + kHeaderReserve;
    if (size >= LARGE_REQUEST && !heap_can_fit(request + HEAP_RESERVE)) {
        if (g_log) {
            g_log("qnes: refusing allocation the heap cannot serve");
        }
        return nullptr;
    }
    void *raw = g_ops.alloc(request);
    if (!raw) {
        return nullptr;
    }
    void *ptr = payload_of(raw, size);
    g_live += request;
    g_blocks += 1;
    if (g_live > g_peak) {
        g_peak = g_live;
    }
    return ptr;
}

void *rt_realloc(void *ptr, size_t size)
{
    if (!ptr) {
        return rt_alloc(size);
    }
    if (size == 0) {
        rt_free(ptr);
        return nullptr;
    }
    BlockHeader *old = header_of(ptr);
    size_t old_request = old->size + kHeaderReserve;
    size_t request = size + kHeaderReserve;
    if (size >= LARGE_REQUEST && !heap_can_fit(request + HEAP_RESERVE)) {
        return nullptr;
    }
    void *raw = g_ops.realloc ? g_ops.realloc(old->raw, request) : nullptr;
    if (!raw) {
        return nullptr;
    }
    void *out = payload_of(raw, size);
    /* Now the old size is known, so the counter can be exact. */
    if (g_live >= old_request) {
        g_live -= old_request;
    } else {
        g_live = 0;
    }
    g_live += request;
    if (g_live > g_peak) {
        g_peak = g_live;
    }
    return out;
}

void rt_free(void *ptr)
{
    if (!ptr) {
        return;
    }
    BlockHeader *header = header_of(ptr);
    size_t request = header->size + kHeaderReserve;
    void *raw = header->raw;
    if (g_live >= request) {
        g_live -= request;
    } else {
        g_live = 0;
    }
    if (g_blocks) {
        g_blocks -= 1;
    }
    g_ops.free(raw);
}

size_t live_bytes() { return g_live; }
size_t peak_bytes() { return g_peak; }
size_t block_count() { return g_blocks; }
void reset_stats() { g_live = 0; g_peak = 0; g_blocks = 0; }

void log_message(const char *message)
{
    if (g_log) {
        g_log(message);
    }
}

} /* namespace qnes_rt */

/* ---------------------------------------------------------------------------
 * C allocator and string functions. The device build has no libc, so these
 * are defined here; the host build gets them from libc and must NOT define
 * them (that would interpose on the host C runtime).
 * ------------------------------------------------------------------------- */

#if defined(QNES_DEVICE_BUILD)
extern "C" {

void *malloc(size_t size) { return qnes_rt::rt_alloc(size); }
void *realloc(void *ptr, size_t size) { return qnes_rt::rt_realloc(ptr, size); }
void free(void *ptr) { qnes_rt::rt_free(ptr); }

void *calloc(size_t count, size_t size)
{
    if (count != 0 && size > (size_t)-1 / count) {
        return nullptr;
    }
    size_t total = count * size;
    void *ptr = qnes_rt::rt_alloc(total);
    if (ptr) {
        memset(ptr, 0, total);
    }
    return ptr;
}

int abs(int value) { return value < 0 ? -value : value; }
int toupper(int c) { return (c >= 'a' && c <= 'z') ? c - ('a' - 'A') : c; }

void *memcpy(void *dst, const void *src, size_t n)
{
    unsigned char *d = (unsigned char *)dst;
    const unsigned char *s = (const unsigned char *)src;
    while (n--) {
        *d++ = *s++;
    }
    return dst;
}

void *memmove(void *dst, const void *src, size_t n)
{
    unsigned char *d = (unsigned char *)dst;
    const unsigned char *s = (const unsigned char *)src;
    if (d == s || n == 0) {
        return dst;
    }
    if (d < s) {
        while (n--) {
            *d++ = *s++;
        }
    } else {
        d += n;
        s += n;
        while (n--) {
            *--d = *--s;
        }
    }
    return dst;
}

void *memset(void *dst, int c, size_t n)
{
    unsigned char *d = (unsigned char *)dst;
    while (n--) {
        *d++ = (unsigned char)c;
    }
    return dst;
}

int memcmp(const void *a, const void *b, size_t n)
{
    const unsigned char *pa = (const unsigned char *)a;
    const unsigned char *pb = (const unsigned char *)b;
    while (n--) {
        if (*pa != *pb) {
            return (int)*pa - (int)*pb;
        }
        pa++;
        pb++;
    }
    return 0;
}

size_t strlen(const char *s)
{
    size_t n = 0;
    while (s[n]) {
        n++;
    }
    return n;
}

int strcmp(const char *a, const char *b)
{
    while (*a && *a == *b) {
        a++;
        b++;
    }
    return (int)(unsigned char)*a - (int)(unsigned char)*b;
}

char *strchr(const char *s, int c)
{
    while (*s) {
        if (*s == c) {
            return const_cast<char *>(s);
        }
        s++;
    }
    return (c == 0) ? const_cast<char *>(s) : nullptr;
}

void qnes_assert_failed(const char *, int, const char *) {}

} /* extern "C" */

/* C++ allocation: -fno-exceptions means operator new cannot throw, so NULL is
 * the only failure signal, which QuickNES checks with CHECK_ALLOC. These have
 * C++ linkage (they are the reserved global operators), so they sit outside
 * the extern "C" block above. */
void *operator new(size_t size) { return qnes_rt::rt_alloc(size); }
void *operator new[](size_t size) { return qnes_rt::rt_alloc(size); }
void operator delete(void *ptr) noexcept { qnes_rt::rt_free(ptr); }
void operator delete[](void *ptr) noexcept { qnes_rt::rt_free(ptr); }
void operator delete(void *ptr, size_t) noexcept { qnes_rt::rt_free(ptr); }
void operator delete[](void *ptr, size_t) noexcept { qnes_rt::rt_free(ptr); }
#endif

/* ---------------------------------------------------------------------------
 * Diagnostics
 * ------------------------------------------------------------------------- */

extern "C" void qnes_stdio_set_log(void (*log)(const char *))
{
    g_log = log;
}

/* Nes_Mapper.cpp's unsupported-mapper diagnostic lands here instead of
 * stderr. Number formatting is done by hand: the device build has no printf. */
extern "C" void qnes_log_mapper_unsupported(unsigned mapper_code)
{
    if (!g_log) {
        return;
    }
    char text[48];
    const char prefix[] = "unsupported mapper: ";
    unsigned i = 0;
    for (; prefix[i] && i < sizeof(text) - 8; ++i) {
        text[i] = prefix[i];
    }
    unsigned value = mapper_code % 1000u;
    char digits[3];
    unsigned n = 0;
    do {
        digits[n++] = (char)('0' + value % 10u);
        value /= 10u;
    } while (value != 0u && n < 3u);
    while (n > 0 && i < sizeof(text) - 2) {
        text[i++] = digits[--n];
    }
    text[i] = '\0';
    g_log(text);
}
