//! The presentation path: NES indices -> panel, in one of two modes.
//!
//! **Direct mode (default).** The frame stays in QuickNES's own 8-bit index
//! buffer. The `lv_image` object is made invisible (`IMAGE_OPA = 0`, source is
//! a 1x1 transparent pixel) and exists only to (a) own a 256x240 area in the
//! layout and (b) give LVGL something to invalidate. When LVGL draws that area
//! it sends `LV_EVENT_DRAW_MAIN`; this module then blits the index frame
//! straight into LVGL's own draw layer with `vg_lite_blit_rect`, an INDEX_8
//! source, a 256-entry CLUT and a scissor over the intersection. LVGL's image
//! decoder, its cache and the 245,760-byte ARGB8888 copy of the frame are all
//! gone; the CPU never touches a pixel.
//!
//! **Image mode (fallback).** If the direct path cannot be used — the layer
//! has no buffer, an unexpected colour format, or the GPU silently does not
//! land its output in the layer (the read-back check below) — the module
//! reverts to the LUT path: convert the frame through the palette LUT into a
//! heap ARGB8888 buffer and hand it to LVGL as an `XRGB8888` image source.
//! Slower, but a proven path, and the user still gets a picture.
//!
//! # Why an invalidation still needs `lv_image_set_src`
//!
//! The 043 target pack exports no `lv_obj_invalidate`. `lv_image_set_src` is
//! the only object-level invalidation a module can trigger, and LVGL 9.2
//! returns early when the source pointer is unchanged — so two 1x1 descriptors
//! alternate.
//!
//! # Why the band is redrawn whole
//!
//! A dirty-scan would know which scanlines changed and convert only those. In
//! direct mode that saving is not available: LVGL may draw the object into a
//! *band* buffer that is reused for a different part of the screen on the next
//! pass, so anything the module does not write is undefined content, not "the
//! previous frame". The whole intersection is therefore blitted. What the dirty
//! scan used to buy (~3.5 ms of CPU per frame) is now done by the GPU, in
//! parallel with the CPU's next emulation slice.

use core::ffi::c_void;
use core::ptr::null_mut;
use core::sync::atomic::{AtomicPtr, AtomicU32, AtomicU8, Ordering};

use canopus_target_private::{
    lvx_event_add, lvx_event_get_code, lvx_image_set_src, lvx_object_coords,
    lvx_object_set_local_style_u32,
};

use crate::nes_frame::{NES_HEIGHT, NES_PIXELS, NES_WIDTH, PALETTE_ENTRIES};
use crate::vglite::{self, VgBuffer};

/// `LV_EVENT_DRAW_MAIN` and `LV_EVENT_COVER_CHECK` (LVGL 9.2 on 043; twelve
/// and fifteen positions before `DELETE` = 36).
pub const EVENT_DRAW_MAIN: u32 = 24;
pub const EVENT_COVER_CHECK: u32 = 21;
/// `lv_cover_res_t`.
const COVER_RES_COVER: i32 = 0;
const COVER_RES_MASKED: i32 = 2;
/// `LV_STYLE_IMAGE_OPA`.
const STYLE_IMAGE_OPA: u32 = 68;

pub const MODE_IMAGE: u8 = 0;
pub const MODE_DIRECT: u8 = 1;

/// The mode a page opens in. Setting this to [`MODE_IMAGE`] and rebuilding is
/// the one-line revert to the LUT → XRGB8888 image → LVGL path. The runtime
/// fallback ([`direct_failed`]) switches at run time; this switch is for a
/// build that should not try the direct path at all.
pub const START_MODE: u8 = MODE_DIRECT;

/// `lv_event_t` (LVGL 9): current_target, original_target, code, user_data,
/// param. `param` of DRAW_MAIN is the `lv_layer_t*`; of COVER_CHECK it is the
/// `lv_cover_check_info_t*`.
const EVENT_PARAM: usize = 16;

/// Consecutive direct-draw failures tolerated before the module gives up and
/// switches to image mode. One or two in a row happen legitimately (a layer
/// LVGL has not allocated yet, an ancestor fading into a temporary layer); a
/// permanent breakage shows up as a run of them.
const MAX_DIRECT_FAILS: u32 = 3;
/// Read-backs of the first frames: enough to prove the GPU's pixels really
/// land in LVGL's layer, few enough to be invisible in the frame budget.
const SELF_CHECKS: u32 = 4;

// ---------------------------------------------------------------------------
// State
// ---------------------------------------------------------------------------

static MODE: AtomicU8 = AtomicU8::new(MODE_DIRECT);
static IMAGE_PTR: AtomicPtr<c_void> = AtomicPtr::new(null_mut());
static DIRECT_FAILS: AtomicU32 = AtomicU32::new(0);
static CHECKS_LEFT: AtomicU32 = AtomicU32::new(SELF_CHECKS);
static CLUT_DIRTY: AtomicU8 = AtomicU8::new(1);
static TINY_FLIP: AtomicU8 = AtomicU8::new(0);
static PRESENTED: AtomicU32 = AtomicU32::new(0);
/// Set when a draw pass only submitted the blit (`vg_lite_flush`) instead of
/// waiting for it, i.e. when the GPU may still be reading the index buffer.
static GPU_PENDING: AtomicU8 = AtomicU8::new(0);

/// Direct-mode accounting for `perf.txt`.
pub static DRAW_N: AtomicU32 = AtomicU32::new(0);
pub static DRAW_BLIT: AtomicU32 = AtomicU32::new(0);
pub static DRAW_PX: AtomicU32 = AtomicU32::new(0);
pub static DRAW_MS_SUM: AtomicU32 = AtomicU32::new(0);
pub static DRAW_FAIL: AtomicU32 = AtomicU32::new(0);
pub static CLUT_CALLS: AtomicU32 = AtomicU32::new(0);
pub static CLEAN_CALLS: AtomicU32 = AtomicU32::new(0);
/// Where LVGL's draw layer lives, from the first pass that saw one:
/// 0 = SRAM (no CPU cache in front of it, so no clean/invalidate is done),
/// 1 = cached PSRAM at `0x3C..` (the whole cache is dropped every band),
/// 255 = no pass seen yet. `perf.txt` prints it as `tgt`; the number decides
/// whether the cache pair runs at all.
pub static TARGET_KIND: AtomicU8 = AtomicU8::new(255);
/// `cache_invalidate` calls issued on the layer, including the read-back.
pub static TARGET_INV: AtomicU32 = AtomicU32::new(0);

/// Persistent driver structs (176 bytes each): rewritten in place, never
/// allocated on the LVGL task's 65,448-byte stack.
static mut SOURCE_BUF: VgBuffer = VgBuffer::zeroed();
static mut TARGET_BUF: VgBuffer = VgBuffer::zeroed();
/// The 1x1 transparent pixels the two invalidation descriptors point at.
static TINY_PIXEL: [u32; 2] = [0, 0];
/// Fallback framebuffer: ARGB8888, 256x240, allocated only when direct mode is
/// given up on. 64-byte aligned inside one heap block whose raw base is kept
/// for the free.
static mut IMAGE_FB: *mut u8 = null_mut();
static mut IMAGE_FB_ALLOC: *mut u8 = null_mut();

/// A frame as the presentation path sees it.
pub struct Frame<'a> {
    /// QuickNES's index buffer, `pitch * NES_HEIGHT` bytes.
    pub pixels: &'a [u8],
    pub pitch: usize,
    /// NES index -> `0xFFRRGGBB`; also a valid VGLite CLUT (opaque, so
    /// premultiplied and straight are the same bytes).
    pub lut: &'a [u32; PALETTE_ENTRIES],
    pub palette_changed: bool,
}

/// `lv_image_dsc_t` (LVGL v9): 16-byte header, then size/data/reserved.
#[repr(C)]
pub struct LvImageDsc {
    magic_cf_flags: u32,
    width_height: u32,
    stride_reserved: u32,
    data_size: u32,
    data: *const u8,
    reserved: *const c_void,
}

const DSC_ZERO: LvImageDsc = LvImageDsc {
    magic_cf_flags: 0,
    width_height: 0,
    stride_reserved: 0,
    data_size: 0,
    data: null_mut(),
    reserved: null_mut(),
};

const TINY_DSC_0: LvImageDsc = LvImageDsc {
    // 0x19 = LV_IMAGE_HEADER_MAGIC, 0x10 = LV_COLOR_FORMAT_ARGB8888; the single
    // pixel is fully transparent, so LVGL draws nothing of the object itself.
    magic_cf_flags: 0x19 | (0x10 << 8),
    width_height: 1 | (1 << 16),
    stride_reserved: 4,
    data_size: 4,
    data: &TINY_PIXEL[0] as *const u32 as *const u8,
    reserved: null_mut(),
};

const TINY_DSC_1: LvImageDsc = LvImageDsc {
    magic_cf_flags: 0x19 | (0x10 << 8),
    width_height: 1 | (1 << 16),
    stride_reserved: 4,
    data_size: 4,
    data: &TINY_PIXEL[1] as *const u32 as *const u8,
    reserved: null_mut(),
};

/// The two 1x1 invalidation sources, alternated so every publish is a new
/// source for LVGL.
///
/// `LvImageDsc` holds raw pointers, so it is not `Sync`; the wrapper is what
/// lets the descriptors live in `static` (module `.data`) instead of on the
/// LVGL task's stack.
#[repr(transparent)]
struct DscCell(LvImageDsc);
unsafe impl Sync for DscCell {}

static TINY_DSC: [DscCell; 2] = [DscCell(TINY_DSC_0), DscCell(TINY_DSC_1)];

/// The 1x1 transparent descriptor the image object starts with; the direct
/// path replaces it on every publish to force an invalidation.
pub fn tiny_source() -> *const c_void {
    &TINY_DSC[0].0 as *const LvImageDsc as *const c_void
}

/// The fallback image sources: `LV_COLOR_FORMAT_XRGB8888` (0x11) over the heap
/// framebuffer, 1024-byte rows.
static mut FB_DSC: [LvImageDsc; 2] = [DSC_ZERO, DSC_ZERO];

// ---------------------------------------------------------------------------
// LVGL layer of a DRAW_MAIN event
// ---------------------------------------------------------------------------

pub struct Layer {
    pub data: *mut u8,
    pub width: u32,
    pub height: u32,
    pub stride: u32,
    /// `lv_color_format_t` of the layer's buffer.
    pub cf: u8,
    /// `buf_area` and the current clip area, absolute, `x2`/`y2` inclusive.
    pub area: [i32; 4],
    pub clip: [i32; 4],
}

/// Reads the layer LVGL is drawing into (`lv_event_get_layer` is not exported,
/// so `lv_event_t::param` is read directly with the layout observed on this
/// firmware).
///
/// `lv_layer_t`: draw_buf, buf_area (4 x i32 at +4), color_format (u8),
/// _clip_area (4 x i32 at +24). `lv_draw_buf_t`: header {magic 0x19, cf,
/// flags | w | h | stride}, data_size, data at +16.
unsafe fn draw_layer(e: *mut c_void) -> Option<Layer> {
    if e.is_null() {
        return None;
    }
    if unsafe { lvx_event_get_code(e) } != EVENT_DRAW_MAIN {
        return None;
    }
    let e = e as *const u8;
    let layer = unsafe { core::ptr::read_volatile(e.add(EVENT_PARAM) as *const *const u8) };
    if layer.is_null() {
        return None;
    }
    let buf = unsafe { core::ptr::read_volatile(layer as *const *const u8) };
    if buf.is_null() {
        return None;
    }
    let word =
        |base: *const u8, at: usize| unsafe { core::ptr::read_volatile(base.add(at) as *const u32) };
    let h0 = word(buf, 0);
    if h0 & 0xFF != 0x19 {
        return None;
    }
    let (w, h, stride) = (
        word(buf, 4) & 0xFFFF,
        word(buf, 4) >> 16,
        word(buf, 8) & 0xFFFF,
    );
    let data = word(buf, 16) as usize as *mut u8;
    let i = |at: usize| word(layer, at) as i32;
    let area = [i(4), i(8), i(12), i(16)];
    let clip = [i(24), i(28), i(32), i(36)];
    let cf = ((h0 >> 8) & 0xFF) as u8;
    let bpp = match cf {
        0x0F => 3,        // RGB888
        0x12 => 2,        // RGB565
        0x10 | 0x11 => 4, // ARGB8888 / XRGB8888
        _ => 0,
    };
    // A buffer that is not the area's size would be addressed wrongly by every
    // offset below; refuse rather than draw somewhere arbitrary.
    if data.is_null()
        || bpp == 0
        || w == 0
        || h == 0
        || stride < w * bpp
        || area[2] - area[0] + 1 != w as i32
        || area[3] - area[1] + 1 != h as i32
        || clip[2] < clip[0]
        || clip[3] < clip[1]
    {
        return None;
    }
    Some(Layer {
        data,
        width: w,
        height: h,
        stride,
        cf,
        area,
        clip,
    })
}

fn vg_format(cf: u8) -> Option<u16> {
    match cf {
        0x10 => Some(vglite::FMT_BGRA8888), // LV_COLOR_FORMAT_ARGB8888
        0x11 => Some(vglite::FMT_BGRX8888), // LV_COLOR_FORMAT_XRGB8888
        0x12 => Some(vglite::FMT_BGR565),   // LV_COLOR_FORMAT_RGB565
        0x0F => Some(vglite::FMT_BGR888),   // LV_COLOR_FORMAT_RGB888
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Attach / teardown
// ---------------------------------------------------------------------------

/// Takes over an image object that already covers the game area.
pub unsafe fn attach(image: *mut c_void) {
    IMAGE_PTR.store(image, Ordering::Release);
    MODE.store(START_MODE, Ordering::Release);
    DIRECT_FAILS.store(0, Ordering::Release);
    CHECKS_LEFT.store(SELF_CHECKS, Ordering::Release);
    CLUT_DIRTY.store(1, Ordering::Release);
    unsafe {
        // The module draws the frame itself: LVGL must not draw the 1x1 source
        // over it. (Set back to 255 if the module falls back to image mode.)
        lvx_object_set_local_style_u32(image, STYLE_IMAGE_OPA, 0, 0);
        lvx_event_add(image, on_draw_main, EVENT_DRAW_MAIN, null_mut());
        lvx_event_add(image, on_cover_check, EVENT_COVER_CHECK, null_mut());
    }
}

/// Forgets the page's object (the framework deletes it right after
/// `on_ui_destroy`). The fallback framebuffer is kept: re-allocating 240 KiB on
/// every open/close cycle fragments the watch heap.
pub unsafe fn detach() {
    IMAGE_PTR.store(null_mut(), Ordering::Release);
    MODE.store(START_MODE, Ordering::Release);
    DIRECT_FAILS.store(0, Ordering::Release);
    CHECKS_LEFT.store(SELF_CHECKS, Ordering::Release);
    CLUT_DIRTY.store(1, Ordering::Release);
    GPU_PENDING.store(0, Ordering::Release);
}

/// Module unload: everything the module owns goes back to the firmware heap.
pub unsafe fn release() {
    unsafe { detach() };
    let raw = unsafe { IMAGE_FB_ALLOC };
    unsafe {
        IMAGE_FB = null_mut();
        IMAGE_FB_ALLOC = null_mut();
    }
    let c = crate::ctx();
    if !raw.is_null() && !c.is_null() {
        // Free the block the allocator handed out, not the 64-byte aligned
        // pointer inside it.
        unsafe { canopus_runtime::mem::free(c as *const canopus_abi::CanopusContext, raw) };
    }
}

pub fn mode() -> u8 {
    MODE.load(Ordering::Relaxed)
}

/// Frames that actually reached LVGL (a new source for the object), for
/// `disp_fps`.
pub fn presented() -> u32 {
    PRESENTED.load(Ordering::Relaxed)
}

pub fn reset_counters() {
    DRAW_N.store(0, Ordering::Relaxed);
    DRAW_BLIT.store(0, Ordering::Relaxed);
    DRAW_PX.store(0, Ordering::Relaxed);
    DRAW_MS_SUM.store(0, Ordering::Relaxed);
    DRAW_FAIL.store(0, Ordering::Relaxed);
    CLUT_CALLS.store(0, Ordering::Relaxed);
    CLEAN_CALLS.store(0, Ordering::Relaxed);
    TARGET_INV.store(0, Ordering::Relaxed);
    PRESENTED.store(0, Ordering::Relaxed);
}

// ---------------------------------------------------------------------------
// Per-frame preparation (timer task, right after emulation)
// ---------------------------------------------------------------------------

/// Called before the emulator overwrites the index buffer with the next frame.
///
/// A draw pass that did not end the object only submitted its blit; the GPU
/// may still be reading the buffer QuickNES is about to rewrite. The flag makes
/// this a no-op in the normal case (one pass per frame, waited for in
/// `draw_main`), so the extra `vg_lite_finish` is only paid after a split
/// refresh.
pub unsafe fn begin_frame() {
    if MODE.load(Ordering::Relaxed) != MODE_DIRECT {
        return;
    }
    if GPU_PENDING.swap(0, Ordering::AcqRel) != 0 {
        vglite::finish();
    }
}

/// Makes the frame visible to the GPU.
///
/// QuickNES writes its indices through the CPU cache, so every byte the GPU is
/// about to read has to be written back first. One `cache_clean` over the whole
/// buffer (65,280 bytes at pitch 272) rather than chunks: above `0x1FE0` the
/// firmware walks its own cache tags instead of the range, which is both fewer
/// passes and fewer line lookups. See [`vglite::cache_flush_invalidate`] for
/// the measurement.
pub unsafe fn prepare(pixels: *const u8, pitch: usize) {
    if MODE.load(Ordering::Relaxed) != MODE_DIRECT {
        return;
    }
    if pixels.is_null() || pitch < NES_WIDTH {
        return;
    }
    let len = pitch * NES_HEIGHT;
    unsafe { vglite::cache_clean(pixels, len) };
    CLEAN_CALLS.fetch_add(1, Ordering::Relaxed);
}

// ---------------------------------------------------------------------------
// Presentation (UI task, posted from the timer)
// ---------------------------------------------------------------------------

/// Invalidates the object; in image mode also converts the frame.
pub unsafe fn present(f: &Frame) {
    let image = IMAGE_PTR.load(Ordering::Acquire);
    if image.is_null() {
        return;
    }
    if f.palette_changed {
        CLUT_DIRTY.store(1, Ordering::Release);
    }
    if MODE.load(Ordering::Acquire) == MODE_DIRECT {
        let next = 1 - TINY_FLIP.load(Ordering::Relaxed);
        TINY_FLIP.store(next, Ordering::Relaxed);
        let dsc = &TINY_DSC[next as usize].0 as *const LvImageDsc as *const c_void;
        unsafe { lvx_image_set_src(image, dsc) };
        PRESENTED.fetch_add(1, Ordering::Relaxed);
        return;
    }
    if unsafe { image_mode_present(f) } {
        PRESENTED.fetch_add(1, Ordering::Relaxed);
    }
}

/// Fallback: LUT the whole frame into the heap framebuffer, clean it, and let
/// LVGL decode/copy it as an XRGB8888 image.
unsafe fn image_mode_present(f: &Frame) -> bool {
    let image = IMAGE_PTR.load(Ordering::Acquire);
    let fb = unsafe { ensure_image_fb() };
    if fb.is_null() || image.is_null() {
        return false;
    }
    let dst = unsafe { core::slice::from_raw_parts_mut(fb as *mut u32, NES_PIXELS) };
    crate::nes_frame::convert_frame(f.pixels, f.pitch, f.lut, dst);
    // LVGL blits this buffer through the same GPU, so the same write-back rule
    // applies: 8 rows (8192 bytes) per call.
    let mut at = 0usize;
    let len = NES_PIXELS * 4;
    while at < len {
        let n = (len - at).min(8192);
        unsafe { vglite::cache_clean(fb.add(at), n) };
        CLEAN_CALLS.fetch_add(1, Ordering::Relaxed);
        at += n;
    }
    let next = 1 - TINY_FLIP.load(Ordering::Relaxed);
    TINY_FLIP.store(next, Ordering::Relaxed);
    let dsc = &FB_DSC[next as usize] as *const LvImageDsc as *const c_void;
    unsafe { lvx_image_set_src(image, dsc) };
    true
}

unsafe fn ensure_image_fb() -> *mut u8 {
    let fb = unsafe { IMAGE_FB };
    if !fb.is_null() {
        return fb;
    }
    let c = crate::ctx();
    if c.is_null() {
        return null_mut();
    }
    // One over-sized block; the 64-byte aligned base is what the GPU gets, the
    // allocator's own pointer is kept for the free (240 KiB + 63 bytes of
    // slack).
    let raw = unsafe {
        canopus_runtime::mem::alloc(c as *const canopus_abi::CanopusContext, NES_PIXELS * 4 + 64)
    };
    if raw.is_null() {
        return null_mut();
    }
    let base = ((raw as usize + 63) & !63) as *mut u8;
    unsafe {
        IMAGE_FB = base;
        IMAGE_FB_ALLOC = raw;
        core::ptr::write_bytes(base, 0, NES_PIXELS * 4);
        let dsc = &mut *core::ptr::addr_of_mut!(FB_DSC);
        for d in dsc.iter_mut() {
            d.magic_cf_flags = 0x19 | (0x11u32 << 8); // XRGB8888: LVGL's row copy
            d.width_height = (NES_WIDTH as u32) | ((NES_HEIGHT as u32) << 16);
            d.stride_reserved = ((NES_WIDTH * 4) as u32) & 0xFFFF;
            d.data_size = (NES_PIXELS * 4) as u32;
            d.data = base;
            d.reserved = null_mut();
        }
    }
    base
}

// ---------------------------------------------------------------------------
// Direct draw
// ---------------------------------------------------------------------------

extern "C" fn on_draw_main(e: *mut c_void) {
    unsafe { draw_main(e) };
}

extern "C" fn on_cover_check(e: *mut c_void) {
    unsafe { cover_check(e) };
}

/// `LV_EVENT_DRAW_MAIN` for the game-area object: blit the index frame.
unsafe fn draw_main(e: *mut c_void) {
    if MODE.load(Ordering::Acquire) != MODE_DIRECT || !crate::page_active() {
        return;
    }
    let image = IMAGE_PTR.load(Ordering::Acquire);
    if image.is_null() {
        return;
    }
    DRAW_N.fetch_add(1, Ordering::Relaxed);

    let Some(layer) = (unsafe { draw_layer(e) }) else {
        unsafe { direct_failed(b"nespro display: no usable draw layer\0") };
        return;
    };
    let Some(format) = vg_format(layer.cf) else {
        unsafe { direct_failed(b"nespro display: layer format not blittable\0") };
        return;
    };
    let (pixels, pitch) = unsafe { crate::frame_source() };
    // The page exists but the core does not (yet): nothing to draw, and a null
    // source would hand the GPU address 0.
    if pixels.is_null() || pitch < NES_WIDTH {
        return;
    }

    let coords = unsafe { lvx_object_coords(image) };
    let (x, y) = (coords[0], coords[1]);
    let (obj_w, obj_h) = (coords[2] - coords[0] + 1, coords[3] - coords[1] + 1);
    if obj_w <= 0 || obj_h <= 0 {
        return;
    }
    let (ox, oy) = (x - layer.area[0], y - layer.area[1]);

    // Object ∩ layer clip ∩ layer buffer, in layer pixel coordinates.
    let x0 = (layer.clip[0].max(x) - layer.area[0]).max(0);
    let y0 = (layer.clip[1].max(y) - layer.area[1]).max(0);
    let x1 = ((layer.clip[2] + 1).min(x + obj_w) - layer.area[0]).min(layer.width as i32);
    let y1 = ((layer.clip[3] + 1).min(y + obj_h) - layer.area[1]).min(layer.height as i32);
    if x1 <= x0 || y1 <= y0 {
        // Nothing of the object is in this pass (a band above or below it).
        return;
    }
    // Source rectangle: layer pixel -> frame pixel is a pure translation.
    let sx = (x0 - ox).clamp(0, NES_WIDTH as i32 - 1);
    let sy = (y0 - oy).clamp(0, NES_HEIGHT as i32 - 1);
    let sw = (x1 - x0).min(NES_WIDTH as i32 - sx);
    let sh = (y1 - y0).min(NES_HEIGHT as i32 - sy);
    if sw <= 0 || sh <= 0 {
        return;
    }

    let started = crate::now_ms(core::ptr::null());

    // The CLUT is global GPU state: upload it once per presented frame, before
    // this frame's first blit.
    if CLUT_DIRTY.swap(0, Ordering::AcqRel) != 0 {
        let lut = unsafe { crate::palette_lut() };
        unsafe { vglite::set_clut(256, lut.as_ptr()) };
        CLUT_CALLS.fetch_add(1, Ordering::Relaxed);
    }

    let source = unsafe { &mut *core::ptr::addr_of_mut!(SOURCE_BUF) };
    source.bind(
        pixels as *mut u8,
        NES_WIDTH as u32,
        NES_HEIGHT as u32,
        pitch as u32,
        vglite::FMT_INDEX8,
    );
    let target = unsafe { &mut *core::ptr::addr_of_mut!(TARGET_BUF) };
    target.bind(layer.data, layer.width, layer.height, layer.stride, format);

    // The rows the GPU is about to write, in the layer.
    //
    // LVGL's draw buffer is `lv_malloc(size + 63)` from the `umm` heap, i.e.
    // cached PSRAM (`0x3C..`), which the GPU reaches through the non-cached
    // alias (see `VgBuffer::bind`). Everything LVGL drew into these rows before
    // us still sits in dirty CPU lines: written back and dropped first, so a
    // later eviction cannot land on the GPU's pixels. The address test is on
    // the buffer, so a layer in SRAM costs nothing.
    let cached = vglite::is_cached_psram(layer.data as *const c_void);
    TARGET_KIND.store(if cached { 1 } else { 0 }, Ordering::Relaxed);
    let rows = unsafe { layer.data.add(y0 as usize * layer.stride as usize) };
    let rows_len = (y1 - y0) as usize * layer.stride as usize;
    if cached {
        unsafe { vglite::cache_flush_invalidate(rows, rows_len) };
        TARGET_INV.fetch_add(2, Ordering::Relaxed);
    }

    // The scissor is LVGL's: it keeps the current clip enabled for the whole
    // pass. It is narrowed to our intersection and then put back exactly as
    // LVGL left it, because LVGL caches the last area it programmed and would
    // skip a redundant call of its own.
    let full = [
        layer.clip[0] - layer.area[0],
        layer.clip[1] - layer.area[1],
        layer.clip[2] + 1 - layer.area[0],
        layer.clip[3] + 1 - layer.area[1],
    ];
    vglite::set_scissor(x0, y0, x1, y1);
    vglite::enable_scissor();

    // Matrix: rectangle-relative texels -> layer pixels. The rectangle is the
    // image as far as the GPU is concerned, so its top-left lands on (x0, y0).
    let matrix = [
        1.0f32, 0.0, x0 as f32, // row 0: x' = u + x0
        0.0, 1.0, y0 as f32, // row 1: y' = v + y0
        0.0, 0.0, 1.0, // row 2: perspective
        1.0, 1.0, 0.0, // scaleX, scaleY, angle
    ];
    let rect = [sx, sy, sw, sh];
    let rc = unsafe {
        vglite::blit_rect(
            target.ptr(),
            source.ptr(),
            &rect,
            &matrix,
            vglite::BLEND_NONE,
            0,
            vglite::FILTER_POINT,
        )
    };
    DRAW_BLIT.fetch_add(1, Ordering::Relaxed);
    DRAW_PX.fetch_add((sw * sh) as u32, Ordering::Relaxed);
    vglite::set_scissor(full[0], full[1], full[2], full[3]);

    if rc != 0 {
        DRAW_FAIL.fetch_add(1, Ordering::Relaxed);
        unsafe { direct_failed(b"nespro display: vg_lite_blit_rect failed\0") };
        return;
    }

    // Hand the GPU the work now; wait for it when this pass ends the object
    // (bands run top to bottom, so the band holding the object's last row is
    // the last one it appears in). Waiting there guarantees the pixels are in
    // the layer before LVGL flushes it to the panel, and that the emulator
    // cannot overwrite the index buffer while the GPU still reads it.
    let obj_bottom = (oy + obj_h).min(layer.height as i32);
    let last = y1 >= obj_bottom;
    if last {
        vglite::finish();
        GPU_PENDING.store(0, Ordering::Release);
    } else {
        vglite::flush();
        GPU_PENDING.store(1, Ordering::Release);
    }

    // The other half of the same pair: the GPU wrote through the non-cached
    // alias, so the CPU's view of these lines is stale and must be dropped
    // before anything reads them (the read-back below, then LVGL's flush).
    if cached {
        unsafe { vglite::cache_invalidate(rows, rows_len) };
        TARGET_INV.fetch_add(1, Ordering::Relaxed);
    }
    if last {
        unsafe { self_check(&layer, x0, y0, sw, sh, ox, oy, pixels, pitch) };
    }

    DRAW_MS_SUM.fetch_add(crate::now_ms(core::ptr::null()).wrapping_sub(started), Ordering::Relaxed);
    DIRECT_FAILS.store(0, Ordering::Relaxed);
}

/// Reads back one pixel of the first few frames and compares it with the
/// colour the CLUT says it must have.
///
/// This is the only way to notice that the GPU accepted a blit and drew
/// nothing — the failure mode a wrong layer format, a driver without
/// `IM_INDEX_FORMAT`, or an ignored CLUT would produce. After [`SELF_CHECKS`]
/// successful checks it stops for good; a run of failures switches to image
/// mode.
#[allow(clippy::too_many_arguments)]
unsafe fn self_check(
    layer: &Layer,
    x0: i32,
    y0: i32,
    sw: i32,
    sh: i32,
    ox: i32,
    oy: i32,
    pixels: *const u8,
    pitch: usize,
) {
    if CHECKS_LEFT.load(Ordering::Relaxed) == 0 {
        return;
    }
    // Only the two 32-bit formats hold the CLUT value unchanged (XRGB may lose
    // the top byte, hence the mask).
    let mask = match layer.cf {
        0x10 | 0x11 => 0x00FF_FFFFu32,
        _ => return,
    };
    let (px, py) = (x0 + sw / 2, y0 + sh / 2);
    if px < 0 || py < 0 || px >= layer.width as i32 || py >= layer.height as i32 {
        return;
    }
    let (fx, fy) = (px - ox, py - oy);
    if fx < 0 || fy < 0 || fx >= NES_WIDTH as i32 || fy >= NES_HEIGHT as i32 {
        return;
    }
    let idx = unsafe { *pixels.add(fy as usize * pitch + fx as usize) } as usize;
    let lut = unsafe { crate::palette_lut() };
    let want = lut[idx] & mask;
    let at = unsafe { layer.data.add(py as usize * layer.stride as usize + px as usize * 4) };
    unsafe { vglite::cache_invalidate(at, 32) };
    let got = unsafe { core::ptr::read_volatile(at as *const u32) } & mask;
    if got == want {
        CHECKS_LEFT.fetch_sub(1, Ordering::Relaxed);
        return;
    }
    unsafe { direct_failed(b"nespro display: GPU output not in LVGL layer\0") };
}

/// Gives up on the direct path after a run of failures and falls back to the
/// XRGB8888 image the previous release used.
unsafe fn direct_failed(reason: &'static [u8]) {
    let fails = DIRECT_FAILS.fetch_add(1, Ordering::Relaxed) + 1;
    if fails < MAX_DIRECT_FAILS {
        return;
    }
    if MODE.swap(MODE_IMAGE, Ordering::AcqRel) == MODE_IMAGE {
        return;
    }
    let image = IMAGE_PTR.load(Ordering::Acquire);
    if !image.is_null() {
        unsafe {
            // The object must draw its (now real) image again.
            lvx_object_set_local_style_u32(image, STYLE_IMAGE_OPA, 255, 0);
        }
    }
    let c = crate::ctx();
    unsafe { crate::log_info(c, reason) };
    unsafe { crate::log_info(c, b"nespro display: image fallback\0") };
}

// ---------------------------------------------------------------------------
// COVER_CHECK
// ---------------------------------------------------------------------------

/// Claims the object's area as covered so LVGL skips drawing whatever is
/// underneath it (the page's background) before the module paints on top. Only
/// while the direct path is healthy: after a fallback LVGL must draw the image
/// itself.
unsafe fn cover_check(e: *mut c_void) {
    if MODE.load(Ordering::Relaxed) != MODE_DIRECT {
        return;
    }
    let image = IMAGE_PTR.load(Ordering::Acquire);
    if image.is_null() || e.is_null() {
        return;
    }
    let e = e as *const u8;
    let info = unsafe { core::ptr::read_volatile(e.add(EVENT_PARAM) as *const *mut u8) };
    if info.is_null() {
        return;
    }
    // `lv_cover_check_info_t { lv_cover_res_t res; const lv_area_t * area; }`
    let area = unsafe { core::ptr::read_volatile(info.add(4) as *const *const i32) };
    if area.is_null() {
        return;
    }
    let a = unsafe { [*area, *area.add(1), *area.add(2), *area.add(3)] };
    let coords = unsafe { lvx_object_coords(image) };
    if a[0] < coords[0] || a[1] < coords[1] || a[2] > coords[2] || a[3] > coords[3] {
        return;
    }
    let res = info as *mut i32;
    if unsafe { core::ptr::read_volatile(res) } == COVER_RES_MASKED {
        return;
    }
    unsafe { core::ptr::write_volatile(res, COVER_RES_COVER) };
}
