/* Minimal <stdlib.h> for the freestanding QuickNES device build.
 *
 * QuickNES uses the C allocator from Blip_Buffer (realloc/free),
 * Nes_Cart (realloc/free), Nes_Core (`new impl_t`) and Mem_Writer/effects
 * buffers. On the device those calls are served by port/src/runtime.cpp
 * from the module heap (ctx->mem), never by a firmware `malloc`. See
 * port/README.md for the memory model and why the arena refuses rather
 * than asserts.
 */
#ifndef QNES_STDLIB_H
#define QNES_STDLIB_H

#include <stddef.h>

#ifdef __cplusplus
extern "C" {
#endif

void *malloc(size_t size);
void *calloc(size_t count, size_t size);
void *realloc(void *ptr, size_t size);
void free(void *ptr);

int abs(int value);

#ifdef __cplusplus
}
#endif

#endif /* QNES_STDLIB_H */
