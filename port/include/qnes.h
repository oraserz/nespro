/* qnes.h — the C ABI the Rust device module and the host test both use.
 *
 * The header is plain C (no C++), so a Rust crate can bind it with
 * `extern "C"` and a host build can include it directly. Everything the
 * video path needs is here; audio, save states and input beyond joypad 1
 * are deliberately absent.
 *
 * Ownership: `qnes_create` allocates one emulator through the allocator
 * hooks set with `qnes_set_alloc_ops` (host builds default to libc when no
 * hooks are installed), and `qnes_destroy` releases it. The frame, palette
 * and colour-table pointers are owned by the emulator and stay valid until
 * the next call that reloads a ROM or destroys it.
 */
#ifndef QNES_H
#define QNES_H

#ifdef __cplusplus
extern "C" {
#endif

typedef struct qnes_emu qnes_emu;

/* Allocation hooks. The device module points these at the Canopus `ctx->mem`
 * service; a host build leaves them unset and the runtime uses libc. Either
 * way QuickNES's own new/delete/malloc/realloc/free land here, so the core
 * never reaches a firmware allocator on its own. */
#include <stddef.h>

typedef struct qnes_alloc_ops {
    void *(*alloc)(size_t size);
    void *(*realloc)(void *ptr, size_t size);
    void (*free)(void *ptr);
} qnes_alloc_ops;

void qnes_set_alloc_ops(const qnes_alloc_ops *ops);

/* Optional guard: called before any request of 32 KiB or more. Return
 * nonzero when the heap can serve `size`. The device module points this at
 * the firmware heap query, because a failed firmware malloc asserts and
 * resets the watch. Without it, large requests are attempted directly (fine
 * for the host, where libc returns NULL). */
void qnes_set_heap_check(int (*check)(size_t size));

/* Optional: where diagnostics go (unsupported mapper, assertion failures).
 * A NULL sink discards them. `message` is NUL-terminated and only valid for
 * the duration of the call. The device module points this at its module log. */
void qnes_set_log(void (*log)(const char *message));

/* Lifecycle. `qnes_create` returns NULL when the allocator refuses. */
qnes_emu *qnes_create(void);
void qnes_destroy(qnes_emu *emu);

/* Loads an iNES image. Returns 0 on success, a nonzero status otherwise; the
 * reason is also passed to the log sink. The bytes are copied into the
 * cartridge (QuickNES owns its PRG/CHR copies), so the caller's buffer may be
 * released afterwards. */
int qnes_load_ines(qnes_emu *emu, const unsigned char *data, size_t size);

/* Power-on reset. Safe to call between loads. */
void qnes_reset(qnes_emu *emu);

/* Runs exactly one video frame. `joypad` uses the NES bit order (A=1,
 * B=2, Select=4, Start=8, Up=16, Down=32, Left=64, Right=128); pass 0 for
 * "nothing pressed". A zero `render` advances CPU/PPU/APU and input but skips
 * host pixel drawing, for catch-up frames that will never be displayed.
 * Returns 0 on success. */
int qnes_run_frame(qnes_emu *emu, int joypad, int render);

/* Frame geometry, fixed by QuickNES: 256x240 NES pixels inside a 272-wide
 * render buffer that carries an 8-pixel border on each side. */
unsigned qnes_image_width(void);
unsigned qnes_image_height(void);

/* Top-left of the current frame: `qnes_image_width()` bytes per row,
 * `qnes_frame_pitch()` bytes between rows. Pixels are 8-bit indices into
 * `qnes_frame_palette()`. */
const unsigned char *qnes_frame_pixels(const qnes_emu *emu);
long qnes_frame_pitch(const qnes_emu *emu);

/* The current frame's palette: 256 entries, each a NES colour code
 * (0..63) with the emphasis bits (0x40/0x80/0x100) already applied. Only the
 * first `qnes_frame_palette_size()` entries are meaningful. */
const short *qnes_frame_palette(const qnes_emu *emu);
int qnes_frame_palette_size(const qnes_emu *emu);

/* The fixed decode table: 512 entries of 3 bytes (r, g, b). Index with a
 * palette entry to get the RGB the NES PPU would emit. The table is baked RGB
 * from QuickNES's NTSC decoder, not the raw 2C02 codes. */
const unsigned char *qnes_color_table(void);

/* Number of entries in qnes_color_table(): 64 base colours x 8 emphasis
 * variants, i.e. 512 palettes of 3 bytes each. */
int qnes_color_table_size(void);

/* Save states.
 *
 * `qnes_save_state` serialises the whole emulator (CPU registers, PPU, APU,
 * mapper, 2 KiB work RAM, SRAM, nametables and CHR RAM) into `buffer` using
 * QuickNES's own block format and returns the number of bytes written, or a
 * negative value when it does not fit (the writer is fixed-size, up to
 * `capacity`) or the core refuses. `QNES_STATE_MAX` is an upper bound for the
 * largest state this core produces, so a caller can size one buffer once.
 *
 * `qnes_load_state` accepts exactly what `qnes_save_state` produced. Both are
 * only meaningful with a cartridge loaded, and neither reloads the ROM: a
 * state belongs to the cartridge that produced it. */
#define QNES_STATE_MAX 65536

int qnes_save_state(qnes_emu *emu, unsigned char *buffer, size_t capacity);
int qnes_load_state(qnes_emu *emu, const unsigned char *data, size_t size);

/* Number of undefined 6502 opcodes hit since reset; a nonzero value usually
 * means the ROM is incompatible. */
unsigned long qnes_error_count(const qnes_emu *emu);

/* Bytes the runtime has asked the allocator for (live and peak), plus the
 * number of live blocks. All reset on `qnes_create`. Realloc growth is
 * counted without the old size, so live/peak are upper bounds. */
void qnes_mem_stats(unsigned long *live, unsigned long *peak, unsigned long *blocks);

#ifdef __cplusplus
}
#endif

#endif /* QNES_H */
