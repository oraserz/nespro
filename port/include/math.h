/* Minimal <math.h> for the freestanding QuickNES device build.
 *
 * QuickNES's audio path is already float-free: Blip_Buffer.cpp includes this
 * header historically but performs every kernel computation in integer
 * arithmetic (see its comments and the upstream table generator). emu2413.cpp
 * likewise bakes its float tables offline. Nothing here calls a libm
 * function, so there is no declaration to provide and no libm to link.
 */
#ifndef QNES_MATH_H
#define QNES_MATH_H

#endif /* QNES_MATH_H */
