/* qnes_internal.h — glue between the port runtime and QuickNES headers.
 *
 * Not part of the public ABI (see qnes.h). C++ only: included by port
 * sources that need the real Nes_Emu type.
 */
#ifndef QNES_INTERNAL_H
#define QNES_INTERNAL_H

#include <stddef.h>
#include <stdint.h>

struct qnes_emu;

/* One emulator plus the render buffer it owns. QuickNES renders into a
 * 272-wide buffer (256 visible pixels plus 8 pixels of scratch on each side) and
 * `Nes_Emu::frame().pixels` already points at the visible left edge. */
struct qnes_emu {
    void *emu;            /* Nes_Emu*, opaque to the C ABI */
    const void *cart;     /* Nes_Cart*, owned by the Nes_Emu */
    unsigned char *pixels;/* QuickNES render buffer */
    long pitch;           /* bytes per render row */
};

namespace qnes_rt {

struct alloc_ops {
    void *(*alloc)(size_t);
    void *(*realloc)(void *, size_t);
    void (*free)(void *);
};

void set_alloc_ops(const alloc_ops *ops);

/* Asks the device whether a large request can be met before the firmware
 * malloc is called: a failed firmware malloc asserts and resets the watch.
 * NULL on the host build, where libc returns NULL honestly. */
extern bool (*heap_check)(size_t size);
void set_heap_check(bool (*check)(size_t size));
bool heap_can_fit(size_t size);

void *rt_alloc(size_t size);
void *rt_realloc(void *ptr, size_t size);
void rt_free(void *ptr);

size_t live_bytes();
size_t peak_bytes();
size_t block_count();
void reset_stats();

void log_message(const char *message);

} /* namespace qnes_rt */

#endif /* QNES_INTERNAL_H */
