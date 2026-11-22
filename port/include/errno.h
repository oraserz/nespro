/* Minimal <errno.h> for the freestanding QuickNES device build.
 *
 * Data_Reader.cpp includes it but never reads errno; Data_Reader reports
 * errors through returned strings instead. Defining errno as a scalar keeps
 * any accidental use well-formed without pulling in a libc.
 */
#ifndef QNES_ERRNO_H
#define QNES_ERRNO_H

#ifdef __cplusplus
extern "C" {
#endif

extern int qnes_errno;

#ifdef __cplusplus
}
#endif

#define errno qnes_errno

/* Enough of the namespace for idiomatic code; values are unused here. */
#define EINVAL 22
#define ENOMEM 12
#define EIO 5

#endif /* QNES_ERRNO_H */
