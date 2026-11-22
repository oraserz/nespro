/* Minimal <string.h> for the freestanding QuickNES device build.
 *
 * The Canopus SDK ships no libc headers (sdk/c/canopus_memory.h only has
 * inline loop helpers), and clang's resource-dir headers stop at
 * <stdint.h>/<stddef.h>/<limits.h>. QuickNES needs exactly the seven
 * functions below, so this header declares them and port/src/runtime.cpp
 * defines them. Linkage is C so the C++ translation units of QuickNES can
 * include it directly.
 */
#ifndef QNES_STRING_H
#define QNES_STRING_H

#include <stddef.h>

#ifdef __cplusplus
extern "C" {
#endif

void *memcpy(void *dst, const void *src, size_t n);
void *memmove(void *dst, const void *src, size_t n);
void *memset(void *dst, int c, size_t n);
int memcmp(const void *a, const void *b, size_t n);
size_t strlen(const char *s);
int strcmp(const char *a, const char *b);
char *strchr(const char *s, int c);

#ifdef __cplusplus
}
#endif

#endif /* QNES_STRING_H */
