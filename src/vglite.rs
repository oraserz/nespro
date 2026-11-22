//! Direct VGLite draw on Xiaomi Band 10 Pro `3.101.043`.
//!
//! This is the module-owned half of the display path: it talks to the
//! firmware's VGLite 4.0.47 user driver itself instead of going through LVGL's
//! image decoder. The driver is copied to SRAM at boot and executed through
//! the RAMX alias; the firmware calls it through 8-byte flash veneers at
//! `0x0C18xxxx`. Those veneers are what this module binds (with the Thumb bit
//! set). The SRAM bodies themselves (`0x002Bxxxx`) are outside the target
//! pack's verified window and are not used.
//!
//! The veneer addresses are not exported by the 043 target pack, so every one
//! of them is listed in `Canopus.toml`'s `allowed_constants`. The display path
//! also keeps a runtime fallback; see AGENTS.md for the evidence boundary.
//!
//! # Why not `lv_image_dsc_t`
//!
//! Declaring the frame as `LV_COLOR_FORMAT_I8` freezes the picture: LVGL's
//! `bin_decoder` expands a variable indexed image to ARGB8888, caches the
//! result per source pointer, and a module that rewrites the same buffer in
//! place keeps getting the cached copy back. VGLite's own decoder only handles
//! I1/I2/I4. So the only way to keep the frame as 8-bit indices — which is what
//! QuickNES already produces — is to skip LVGL's decoder entirely and hand the
//! index buffer to the GPU with a CLUT, from an LVGL draw event.
//!
//! `vg_lite_finish` is not bound here: the target pack already carries the very
//! same veneer as `p67_blur_gpu_finish` (`0x0C187BB1`), so the module calls it
//! through `canopus_target_generated`.

use core::ffi::c_void;

/// `vg_lite_blit_rect(vg_lite_buffer_t *target, vg_lite_buffer_t *source,
/// const vg_lite_rectangle_t *rect, const vg_lite_matrix_t *matrix,
/// vg_lite_blend_t blend, vg_lite_color_t color, vg_lite_filter_t filter)`.
pub const BLIT_RECT: usize = 0x0C18_7A59;
/// `vg_lite_set_scissor(int32_t x, int32_t y, int32_t right, int32_t bottom)`;
/// `right`/`bottom` are exclusive.
pub const SET_SCISSOR: usize = 0x0C18_76F9;
/// `vg_lite_enable_scissor(void)`. There is no `disable` in this build.
pub const ENABLE_SCISSOR: usize = 0x0C18_7A49;
/// `vg_lite_set_CLUT(uint32_t count, const vg_lite_color_t *colors)`;
/// `count` must be 2, 4, 16 or 256.
pub const SET_CLUT: usize = 0x0C18_7D21;
/// `vg_lite_flush(void)`: submits without waiting.
pub const FLUSH: usize = 0x0C18_77E9;

// The verifier scans data words for values inside the firmware window
// [0x0C000000, 0x0E000000); keeping every bound address in it is deliberate,
// and the assertion makes a typo a build error instead of a bad call.
const _: () = {
    let addrs = [BLIT_RECT, SET_SCISSOR, ENABLE_SCISSOR, SET_CLUT, FLUSH];
    let mut i = 0;
    while i < addrs.len() {
        assert!(addrs[i] >= 0x0C00_0000 && addrs[i] < 0x0E00_0000);
        assert!(addrs[i] & 1 == 1, "Thumb bit must be set on a callable");
        i += 1;
    }
};

/// `vg_lite_buffer_format_t` values this firmware's LVGL maps its own formats
/// to: XRGB8888 -> 3, RGB565 -> 5, L8 -> 11, INDEX_8 -> 103.
pub const FMT_BGRA8888: u16 = 1;
pub const FMT_BGRX8888: u16 = 3;
pub const FMT_BGR565: u16 = 5;
pub const FMT_BGR888: u16 = 119;
pub const FMT_INDEX8: u16 = 103;

/// `vg_lite_blend_t`: overwrite the destination, do not read it. The NES frame
/// is opaque, so this is both the correct and the cheapest mode.
pub const BLEND_NONE: u32 = 0;
/// `vg_lite_filter_t`: 1:1 blit, no sampling.
pub const FILTER_POINT: u32 = 0;

/// `vg_lite_buffer_t`, 176 bytes (`lv_memzero(buf, 176)` in LVGL). Only the
/// fields the driver reads are written; the rest stays zero, which is what
/// `vg_lite_allocate` leaves in an unused buffer.
///
/// | off | type | field |
/// |-----|------|-------|
/// | 0   | i32  | width |
/// | 4   | i32  | height |
/// | 8   | i32  | stride (bytes) |
/// | 12  | u8   | tiled (0 = linear) |
/// | 14  | u16  | format |
/// | 16  | ptr  | handle (0: our memory, not the driver's pool) |
/// | 20  | ptr  | memory (CPU pointer) |
/// | 24  | u32  | address (GPU address; flat-mapped, so == memory) |
/// | 80  | u16  | image_mode (0x1F00 normal, 0x1F01 multiply) |
/// | 82  | u8   | transparency_mode (0 = opaque) |
#[repr(C, align(8))]
pub struct VgBuffer([u8; 176]);

impl VgBuffer {
    pub const fn zeroed() -> Self {
        VgBuffer([0; 176])
    }

    /// Points the buffer at CPU memory the module already owns (the QuickNES
    /// frame, or LVGL's draw layer). No `vg_lite_allocate`: the GPU reads the
    /// memory through the same flat mapping the CPU uses.
    ///
    /// `memory` (offset 20) is the CPU pointer, `address` (offset 24) the one
    /// the GPU gets: for cached PSRAM that is the non-cached alias, because a
    /// GPU write through the cached alias lands in the CPU's dirty lines and
    /// never reaches DRAM.
    pub fn bind(&mut self, data: *mut u8, width: u32, height: u32, stride: u32, format: u16) {
        let raw = &mut self.0;
        raw.fill(0);
        raw[0..4].copy_from_slice(&(width as i32).to_le_bytes());
        raw[4..8].copy_from_slice(&(height as i32).to_le_bytes());
        raw[8..12].copy_from_slice(&(stride as i32).to_le_bytes());
        raw[14..16].copy_from_slice(&format.to_le_bytes());
        let p = data as usize;
        raw[20..24].copy_from_slice(&(p as u32).to_le_bytes());
        raw[24..28].copy_from_slice(&gpu_addr(p).to_le_bytes());
        raw[80..82].copy_from_slice(&0x1F00u16.to_le_bytes());
    }

    pub fn ptr(&mut self) -> *mut u8 {
        self.0.as_mut_ptr()
    }
}

type BlitRectFn = extern "C" fn(
    *mut u8,        // target
    *mut u8,        // source
    *const i32,     // rectangle {x, y, w, h}
    *const f32,     // matrix (vg_lite_matrix_t, 12 floats)
    u32,            // blend
    u32,            // colour
    u32,            // filter
) -> i32;

/// `vg_lite_blit_rect`, `rect` in source pixels, `matrix` mapping
/// rectangle-relative texels to target pixels.
pub unsafe fn blit_rect(
    target: *mut u8,
    source: *mut u8,
    rect: &[i32; 4],
    matrix: &[f32; 12],
    blend: u32,
    color: u32,
    filter: u32,
) -> i32 {
    let f: BlitRectFn = unsafe { core::mem::transmute(BLIT_RECT) };
    unsafe { f(target, source, rect.as_ptr(), matrix.as_ptr(), blend, color, filter) }
}

pub fn set_scissor(x: i32, y: i32, right: i32, bottom: i32) -> i32 {
    type F = extern "C" fn(i32, i32, i32, i32) -> i32;
    let f: F = unsafe { core::mem::transmute(SET_SCISSOR) };
    f(x, y, right, bottom)
}

pub fn enable_scissor() -> i32 {
    type F = extern "C" fn() -> i32;
    let f: F = unsafe { core::mem::transmute(ENABLE_SCISSOR) };
    f()
}

pub fn set_clut(count: u32, colors: *const u32) -> i32 {
    type F = extern "C" fn(u32, *const u32) -> i32;
    let f: F = unsafe { core::mem::transmute(SET_CLUT) };
    f(count, colors)
}

pub fn flush() -> i32 {
    type F = extern "C" fn() -> i32;
    let f: F = unsafe { core::mem::transmute(FLUSH) };
    f()
}

/// `vg_lite_finish`, through the target pack's existing record of the same
/// veneer (`p67_blur_gpu_finish`, 0x0C187BB1) so it needs no allowlist entry.
pub fn finish() -> i32 {
    type F = extern "C" fn() -> i32;
    let f: F = unsafe {
        core::mem::transmute(
            canopus_target_generated::CANOPUS_FW_P67_BLUR_GPU_FINISH_CALLABLE,
        )
    };
    f()
}

/// DMA/DSB dance shared by the cache helpers: VGLite's driver and the M33's
/// data cache are only coherent around an explicit barrier pair.
#[inline]
pub fn barrier_before() {
    unsafe { core::arch::asm!("dsb sy") };
}

#[inline]
pub fn barrier_after() {
    unsafe { core::arch::asm!("dsb sy", "isb sy") };
}

/// `p67_blur_cache_clean(id = 1, addr, len)`: writes the CPU's dirty lines
/// back so the GPU (and the panel flush) can see them.
///
/// The firmware switches to a whole-D-cache clean above `0x1FE0` bytes. Pass
/// the whole range rather than chunks: the whole-cache pass walks the cache's
/// own tags, while the per-line pass walks the *range*, which for a 120-row
/// band is 3,840 lines of which only a few hundred are present. See
/// [`cache_flush_invalidate`] for the measurement.
pub unsafe fn cache_clean(addr: *const u8, len: usize) {
    type F = extern "C" fn(u32, *const u8, u32) -> i32;
    let f: F = unsafe {
        core::mem::transmute(
            canopus_target_generated::CANOPUS_FW_P67_BLUR_CACHE_CLEAN_CALLABLE,
        )
    };
    barrier_before();
    unsafe { f(1, addr, len as u32) };
    barrier_after();
}

/// `p67_blur_cache_invalidate(id = 1, addr, len)`: drops lines so a CPU read
/// sees the GPU's pixels rather than a stale cached copy. Above `0x1FE0` the
/// firmware drops the whole cache; pass the range whole (see
/// [`cache_flush_invalidate`]).
///
/// Callers must make sure the lines are not dirty (a clean first) when the
/// range can hold CPU writes that were not written back yet: an invalidate
/// drops them.
pub unsafe fn cache_invalidate(addr: *const u8, len: usize) {
    type F = extern "C" fn(u32, *const u8, u32) -> i32;
    let f: F = unsafe {
        core::mem::transmute(
            canopus_target_generated::CANOPUS_FW_P67_BLUR_CACHE_INVALIDATE_CALLABLE,
        )
    };
    barrier_before();
    unsafe { f(1, addr, len as u32) };
    barrier_after();
}

/// Write back, then drop, `[addr, addr + len)` on the layer the module is about
/// to draw into: the CPU's dirty lines are pushed to DRAM (so a later eviction
/// cannot land on the GPU's output, which goes through the non-cached alias and
/// bypasses the cache) and then dropped (so the next CPU read does not return
/// the pre-GPU content).
///
/// **One call for the whole range, not `0x1FE0`-byte chunks.** Both firmware
/// entries send anything above `0x1FE0` to a whole-D-cache pass, which walks
/// the cache's own tags (a few hundred lines); the per-line path walks the
/// *range* instead, and a band is 122,880 bytes = 3,840 lines, most of them
/// absent from a cache this size. Chunking turned two hardware passes into 32
/// software scans per band — 64 per frame — and every one of them dropped the
/// emulator's working set out of the cache: `avg_slice_ms` rose from 8 to 10
/// while the module's own draw cost stayed flat. A whole-cache clean also
/// writes back unrelated dirty lines, which costs nothing but a little earlier
/// traffic.
pub unsafe fn cache_flush_invalidate(addr: *const u8, len: usize) {
    unsafe {
        cache_clean(addr, len);
        cache_invalidate(addr, len);
    }
}

/// Whether an address is in the cached PSRAM window (`0x3C..`), where the CPU
/// cache sits between the CPU and the GPU. LVGL's own draw buffer comes from
/// the `umm` heap there (`lv_malloc(size + 63)`, 64-byte aligned), and so does
/// a layer LVGL allocates for a fading ancestor.
pub fn is_cached_psram(addr: *const c_void) -> bool {
    cached_psram(addr as usize)
}

fn cached_psram(a: usize) -> bool {
    (0x3C00_0000..0x3E00_0000).contains(&a)
}

/// The address the GPU is given for CPU memory at `addr`: PSRAM through its
/// non-cached alias (`0x3C.. - 0x0400_0000 = 0x38..`), everything else as is.
/// Every GPU buffer goes through [`VgBuffer::bind`] instead of being filled in
/// by hand, so this rule cannot be forgotten.
pub fn gpu_addr(addr: usize) -> u32 {
    if cached_psram(addr) {
        (addr - 0x0400_0000) as u32
    } else {
        addr as u32
    }
}
