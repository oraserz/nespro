/* Minimal <assert.h> for the freestanding QuickNES device build.
 *
 * The only assert() in this tree is Nes_Mapper::register_state (bounds check
 * for the mapper snapshot payload). Device builds compile with NDEBUG, so the
 * macro expands to nothing; a non-NDEBUG build routes to the port's log and
 * then traps, which never happens in the video-only build.
 */
#ifndef QNES_ASSERT_H
#define QNES_ASSERT_H

#ifdef __cplusplus
extern "C" {
#endif

void qnes_assert_failed(const char *file, int line, const char *expr);

#ifdef __cplusplus
}
#endif

#ifdef NDEBUG
#define assert(expr) ((void)0)
#else
#define assert(expr) \
    ((expr) ? (void)0 : qnes_assert_failed(__FILE__, __LINE__, #expr))
#endif

#endif /* QNES_ASSERT_H */
