/* qnes_port.h — the single upstream-facing hook this vendored tree adds.
 *
 * QuickNES is otherwise unmodified (see vendor/quicknes/UPSTREAM.md). The one
 * place it printed to stderr is Nes_Mapper::create's unsupported-mapper
 * diagnostic; stderr does not exist in a freestanding module, so it calls
 * this instead. The port routes it to the Canopus module log (device) or a
 * plain fprintf to stderr (host test).
 */
#ifndef QNES_PORT_H
#define QNES_PORT_H

#ifdef __cplusplus
extern "C" {
#endif

void qnes_log_mapper_unsupported(unsigned mapper_code);

#ifdef __cplusplus
}
#endif

#endif /* QNES_PORT_H */
