/* qnes.cpp — the bridge between the public C ABI (qnes.h) and QuickNES.
 *
 * A note on the frame buffer, because it explains two constants below:
 * QuickNES renders a 256x240 image into a buffer that is 16 pixels wider
 * (Nes_Ppu::buffer_width == 272), with `image_left == 8` on each side used
 * as scratch. `Nes_Emu::frame()` reports `pixels` already offset by `left`
 * and a `pitch` equal to the row stride passed to `set_pixels`. So the
 * buffer is 272 wide and `qnes_frame_pixels` points inside it.
 *
 * Colours: pixel bytes are indices into `frame()->palette`, and each of those
 * is itself a NES colour code with the PPU's emphasis bits, i.e. an index
 * into the fixed 512-entry RGB table (`Nes_Emu::nes_colors`). Callers that
 * want RGB do `table[3 * palette[pixel]]`; the Rust side does exactly that,
 * so host and device share one decode path.
 */

#include <stddef.h>
#include <stdint.h>

#include "qnes.h"
#include "qnes_internal.h"

#include "Nes_Emu.h"
#include "Nes_Cart.h"
#include "Nes_Mapper.h"
#include "Nes_Ppu.h"
#include "Nes_State.h"
#include "abstract_file.h"

namespace {

/* Nes_Ppu::buffer_width, and the extra two rows `buffer_height()` reports.
 * The static assertions below tie these to the vendored headers. */
const long kPitch = 272;
const long kRows = 242;

} /* unnamed namespace */

static_assert(Nes_Ppu::buffer_width == 272, "frame stride must match Nes_Ppu::buffer_width");
static_assert(Nes_Emu::image_width == 256, "port assumes a 256-wide NES image");
static_assert(Nes_Emu::image_height == 240, "port assumes a 240-high NES image");
static_assert(Nes_Emu::frame_t::left == 8, "port assumes an 8-pixel left border");

namespace {

qnes_emu *as_emu(void *opaque) { return static_cast<qnes_emu *>(opaque); }

Nes_Emu *impl(qnes_emu *emu)
{
    return emu ? static_cast<Nes_Emu *>(emu->emu) : nullptr;
}

const Nes_Emu *impl(const qnes_emu *emu)
{
    return emu ? static_cast<const Nes_Emu *>(emu->emu) : nullptr;
}

} /* unnamed namespace */

extern "C" {

void qnes_set_alloc_ops(const qnes_alloc_ops *ops)
{
    if (!ops) {
        qnes_rt::set_alloc_ops(nullptr);
        return;
    }
    qnes_rt::alloc_ops rt;
    rt.alloc = ops->alloc;
    rt.realloc = ops->realloc;
    rt.free = ops->free;
    qnes_rt::set_alloc_ops(&rt);
}

void qnes_set_log(void (*log)(const char *message))
{
    extern void qnes_stdio_set_log(void (*)(const char *));
    qnes_stdio_set_log(log);
}

void qnes_set_heap_check(int (*check)(size_t size))
{
    /* The runtime stores a bool-returning hook; the ABI uses int so a C
     * caller can return 0/1 without knowing C++ bool sizes. */
    qnes_rt::set_heap_check(reinterpret_cast<bool (*)(size_t)>(check));
}

qnes_emu *qnes_create(void)
{
    qnes_rt::reset_stats();

    void *memory = qnes_rt::rt_alloc(sizeof(qnes_emu));
    if (!memory) {
        return nullptr;
    }
    qnes_emu *out = static_cast<qnes_emu *>(memory);
    out->emu = nullptr;
    out->cart = nullptr;
    out->pixels = nullptr;
    out->pitch = 0;

    void *pixels = qnes_rt::rt_alloc((size_t)(kPitch * kRows));
    if (!pixels) {
        qnes_rt::rt_free(memory);
        return nullptr;
    }

    /* The core allocates its own state (int 12 KB) through the same hooks;
     * -fno-exceptions means operator new returns NULL instead of throwing. */
    Nes_Emu *core = new Nes_Emu;
    if (!core) {
        qnes_rt::rt_free(pixels);
        qnes_rt::rt_free(memory);
        return nullptr;
    }

    out->emu = core;
    out->pixels = static_cast<unsigned char *>(pixels);
    out->pitch = kPitch;
    core->set_pixels(pixels, kPitch);
    /* All 256 host palette entries; the frame reports the ones it used. */
    core->set_palette_range(0);
    return out;
}

void qnes_destroy(qnes_emu *emu)
{
    if (!emu) {
        return;
    }
    Nes_Emu *core = impl(emu);
    if (core) {
        core->close();
        delete core;
    }
    qnes_rt::rt_free(emu->pixels);
    qnes_rt::rt_free(emu);
}

int qnes_load_ines(qnes_emu *emu, const unsigned char *data, size_t size)
{
    Nes_Emu *core = impl(emu);
    if (!core || !data || size == 0) {
        return -1;
    }
    core->close();

    /* Mem_File_Reader borrows the caller's bytes; load_ines copies PRG/CHR
     * into the cartridge, so the buffer may be freed afterwards. */
    Mem_File_Reader reader(data, (long)size);
    Auto_File_Reader auto_reader(reader);
    const char *err = core->load_ines(auto_reader);
    if (err) {
        qnes_rt::log_message(err);
        return -2;
    }
    emu->cart = core->cart();
    return 0;
}

void qnes_reset(qnes_emu *emu)
{
    Nes_Emu *core = impl(emu);
    if (core && core->cart()) {
        core->reset(true, true);
    }
}

int qnes_run_frame(qnes_emu *emu, int joypad, int render)
{
    Nes_Emu *core = impl(emu);
    if (!core || !core->cart()) {
        return -1;
    }
    const char *err = render ? core->emulate_frame(joypad, 0)
                             : core->emulate_skip_frame(joypad, 0);
    if (err) {
        qnes_rt::log_message(err);
        return -2;
    }
    return 0;
}

unsigned qnes_image_width(void) { return (unsigned)Nes_Emu::image_width; }
unsigned qnes_image_height(void) { return (unsigned)Nes_Emu::image_height; }

const unsigned char *qnes_frame_pixels(const qnes_emu *emu)
{
    if (!impl(emu)) {
        return nullptr;
    }
    /* `Nes_Emu::frame().pixels` is `host_pixels + frame_t::left`, and
     * emulate_skip_frame clears host_pixels for the duration of the frame.
     * Reading the field right after a render-less frame therefore yields the
     * left border of a null buffer, not the picture. Report the module's own
     * render buffer instead: it stays valid across skipped frames, so callers
     * may look at it at any time.
     *
     * The origin is NOT the allocation base. `Nes_Emu::set_pixels` stores
     * `host_pixels = base + pitch` (the first stride is scratch), then
     * `emulate_frame` adds `frame_t::top * pitch` and finally `frame_t::left`.
     * With `top == 0` the picture starts at `base + pitch + left`, i.e. one
     * whole row below the base. Pointing at `base + left` shifts the picture
     * up by a row and shows the scratch line along the top edge — the bad
     * line the portrait page had from 0.9.6 on. */
    return emu->pixels + emu->pitch + Nes_Emu::frame_t::left;
}

long qnes_frame_pitch(const qnes_emu *emu)
{
    const Nes_Emu *core = impl(emu);
    return core ? core->frame().pitch : 0;
}

const short *qnes_frame_palette(const qnes_emu *emu)
{
    const Nes_Emu *core = impl(emu);
    return core ? core->frame().palette : nullptr;
}

int qnes_frame_palette_size(const qnes_emu *emu)
{
    const Nes_Emu *core = impl(emu);
    return core ? core->frame().palette_size : 0;
}

const unsigned char *qnes_color_table(void)
{
    return reinterpret_cast<const unsigned char *>(Nes_Emu::nes_colors);
}

int qnes_color_table_size(void)
{
    return (int)Nes_Emu::color_table_size;
}

unsigned long qnes_error_count(const qnes_emu *emu)
{
    const Nes_Emu *core = impl(emu);
    return core ? core->error_count() : 0;
}

/* Save states go through QuickNES's own block format (`Nes_State`), which the
 * core already implements in Nes_State.cpp: the emulator writes a tagged block
 * file, and reading it back restores every subsystem in the order the blocks
 * appear. Two details matter on the device:
 *
 *   - The writer must be fixed-size. `Mem_Writer(buf, cap, 0)` returns an error
 *     instead of growing, so a state that does not fit is reported rather than
 *     allocating (and the caller owns one buffer for the whole session).
 *   - The reader copies out of the caller's bytes; nothing is retained, so the
 *     buffer can be released as soon as the call returns.
 *
 * `Nes_Emu::save_state`/`load_state` use one file-static `Nes_State` scratch
 * each. That is safe here: the module only ever calls them from the UI task,
 * one call at a time. */
int qnes_save_state(qnes_emu *emu, unsigned char *buffer, size_t capacity)
{
    Nes_Emu *core = impl(emu);
    if (!core || !core->cart() || !buffer || capacity == 0) {
        return -1;
    }
    if (capacity > 0x7FFFFFFF) {
        return -1;
    }
    Mem_Writer writer(buffer, (long)capacity, 0);
    /* Auto_File_Writer is a destructive-copy handle over the Data_Writer; the
     * temporary below hands ownership to `save_state` for the call. */
    Auto_File_Writer auto_writer(writer);
    const char *err = core->save_state(auto_writer);
    if (err) {
        qnes_rt::log_message(err);
        return -2;
    }
    return (int)writer.size();
}

int qnes_load_state(qnes_emu *emu, const unsigned char *data, size_t size)
{
    Nes_Emu *core = impl(emu);
    if (!core || !core->cart() || !data || size == 0) {
        return -1;
    }
    if (size > 0x7FFFFFFF) {
        return -1;
    }
    Mem_File_Reader reader(data, (long)size);
    Auto_File_Reader auto_reader(reader);
    const char *err = core->load_state(auto_reader);
    if (err) {
        qnes_rt::log_message(err);
        return -2;
    }
    return 0;
}

void qnes_mem_stats(unsigned long *live, unsigned long *peak, unsigned long *blocks)
{
    if (live) {
        *live = (unsigned long)qnes_rt::live_bytes();
    }
    if (peak) {
        *peak = (unsigned long)qnes_rt::peak_bytes();
    }
    if (blocks) {
        *blocks = (unsigned long)qnes_rt::block_count();
    }
}

} /* extern "C" */
