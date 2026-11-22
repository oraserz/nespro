/* Minimal <ctype.h> for the freestanding QuickNES device build.
 *
 * Only nes_util.cpp (the Game Genie / cheat-value finder helper, which this
 * port does not compile) uses toupper. The declarations stay so the header
 * remains a drop-in if that translation unit is ever added back.
 */
#ifndef QNES_CTYPE_H
#define QNES_CTYPE_H

#ifdef __cplusplus
extern "C" {
#endif

int toupper(int c);

#ifdef __cplusplus
}
#endif

#endif /* QNES_CTYPE_H */
