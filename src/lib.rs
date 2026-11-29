//! nespro — NES emulator module for Xiaomi Band 10 Pro (firmware 3.101.043).
//!
//! The module registers a firmware page, draws the emulated frame into an
//! `lvx_image`, and runs QuickNES on the Supervisor timer. The frame never
//! leaves the GPU:
//!
//!   * the image is transparent and its `LV_EVENT_DRAW_MAIN` blits QuickNES's
//!     8-bit index buffer into LVGL's layer with VGLite `INDEX_8`, a CLUT and a
//!     scissor;
//!   * emulation runs in wall-clock slices on the timer task; the finished
//!     frame is handed to the UI task through `ui.post`, so the 6502 never runs
//!     on the LVGL thread.
//!
//! `lv_display_invalidate_area` is not exported by the target pack, so the only
//! object-level invalidation a module has is `lv_image_set_src`; two 1x1
//! descriptors alternate in `present.rs`.
//!
//! # Why not let LVGL decode I8
//!
//! LVGL's `bin_decoder` expands a variable indexed image to ARGB8888 and caches
//! it per source pointer. A module that rewrites the same buffer in place is
//! decoded once and never again, which freezes the picture. VGLite's own
//! decoder only handles I1/I2/I4, so the index buffer has to go to the GPU
//! through a draw event instead.
//!
//! # The display budget
//!
//! Emulation and the display share one task, so the frame time is
//! `emu_slice + publish + LVGL render` and has to fit in the 16.64 ms NTSC
//! frame. The measured split on the watch before the direct blit path was:
//!
//! ```text
//! 17.23 ms = 8.0 (6502/PPU) + 5.38 (LVGL draw + panel flush)
//!          + 3.62 (publish: scan 1.83 + convert 1.66 + present 0.12)
//!          + 0.02 (ui gap)
//! ```
//!
//! The direct path removes the 3.62 ms publish. What remains is the core and
//! the panel flush, which this module cannot shorten.
//!
//! Evidence level: compiled and ELF-verified. The firmware-private LVGL and
//! VGLite entries are static-recovered on this exact firmware; the direct draw
//! path keeps a runtime fallback.

#![no_std]
// Firmware calls are marked `unsafe` at every call site, including inside
// `unsafe fn`s. Keeping the blocks explicit is deliberate: it documents what
// crosses the module boundary, and it is what a future edition bump (where
// `unsafe_op_in_unsafe_fn` becomes a hard error) will want anyway.
#![allow(unused_unsafe)]

extern crate alloc;

mod frame_flow;
mod game;
mod nes_frame;
mod present;
mod qnes_ffi;
mod screens;
mod store;
mod vglite;

use canopus_abi::*;
use canopus_runtime::{mem, status_put_u32, status_writer_publish};
use core::alloc::{GlobalAlloc, Layout};
use core::ffi::{c_char, c_int, c_void};
use core::ptr::{null, null_mut};
use core::sync::atomic::{AtomicI32, AtomicPtr, AtomicU32, AtomicU8, Ordering};
use frame_flow::{FrameFlow, PublishGate, FRAME_PERIOD_US};
use nes_frame::{build_palette_lut, NES_HEIGHT, PALETTE_ENTRIES};
use present::Frame;

const MAGIC: u32 = 0x4E455350; // "NESP"
pub(crate) const MODULE_VERSION: &[u8] = b"0.9.12";
const BUILD_ID: &[u8] = b"nespro-0.9.12";

/// `version` from Canopus.toml, injected by build.rs.
const MANIFEST_VERSION: &str = env!("NESPRO_MANIFEST_VERSION");

const fn bytes_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut i = 0;
    while i < a.len() {
        if a[i] != b[i] {
            return false;
        }
        i += 1;
    }
    true
}

/// Fails the build rather than shipping a module whose `perf.txt` and package
/// version disagree. Bumping the manifest means bumping `MODULE_VERSION`.
const _: () = assert!(bytes_eq(MODULE_VERSION, MANIFEST_VERSION.as_bytes()));

/// Supervisor time pump period.
///
/// The pump runs on the LVGL task, so every callback steals UI time. QuickNES
/// only exposes whole-frame stepping (a smaller unit would lose its PPU
/// timing), so a due tick runs a bounded batch and renders only its last frame.
///
/// Pacing is driven by the emulated clock, not by the timer: the pump is
/// requested at 1 ms but delivered at ~16.4 ms on this firmware (it is
/// dispatched from the firmware's own UI loop), and the period only decides
/// *how late* a due frame can start.
const TIMER_PERIOD_MS: u32 = 1;

/// Frame pacing lives in `frame_flow`: display rate and emulation rate are
/// independent, ordinary lag is caught up in bounded batches, and only the
/// newest frame in a batch is drawn. See that module for the timing contract.

/// Clamp for the measured pump period, so a single long gap does not skew the
/// reported figure.
const PERIOD_MAX_MS: u32 = 200;

/// Floor between two publish passes, in milliseconds.
///
/// This is *not* an emulation-rate cap: `FrameFlow` may advance several NES
/// frames between two publishes. A hard 16 ms cap used to drop a publish once
/// every few frames (a 16.639 ms frame offered to a tick 15 ms after the
/// previous publish), which showed 40 fps of a 60 fps game with a regular
/// stutter. 8 ms only stops a pathological timer from flooding the UI task.
const PUBLISH_MIN_MS: u32 = 8;

/// If the UI never consumes a queued frame, stop waiting after this long and
/// queue another instead of stalling the emulator. Wall clock, not ticks.
const PENDING_MAX_MS: u32 = 120;

// ---------------------------------------------------------------------------
// Allocator: firmware heap, guarded
// ---------------------------------------------------------------------------
//
// The Canopus `mem` service is not a capped arena: `svc_mem_alloc` forwards to
// the firmware heap and only `available()` uses `CANOPUS_MEM_BUDGET` for
// reporting. The real constraint is the firmware heap (several MB of PSRAM,
// fragmented), and a failed firmware malloc asserts instead of returning
// NULL, resetting the watch. So:
//
//   * every QuickNES allocation goes through `ctx->mem` (tracked per module,
//     reclaimed on unload);
//   * the core's large requests are pre-checked and refused if they cannot
//     fit;
//   * Rust's own `Vec`s use the same service through this GlobalAlloc.

static CTX: AtomicPtr<ContextV1> = AtomicPtr::new(null_mut());

fn set_ctx(ctx: *const ContextV1) {
    CTX.store(ctx as *mut ContextV1, Ordering::Release);
}

pub(crate) fn ctx() -> *const ContextV1 {
    CTX.load(Ordering::Acquire) as *const ContextV1
}

struct ModuleAlloc;

unsafe impl GlobalAlloc for ModuleAlloc {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let c = ctx();
        if c.is_null() {
            return null_mut();
        }
        let align = layout.align();
        if align <= 8 {
            return unsafe { mem::alloc(c as *const CanopusContext, layout.size()) };
        }
        // Over-allocate and park the original pointer just before the aligned
        // block; dealloc reads it back.
        let Some(total) = layout.size().checked_add(align + 4) else {
            return null_mut();
        };
        let base = unsafe { mem::alloc(c as *const CanopusContext, total) };
        if base.is_null() {
            return null_mut();
        }
        let aligned = ((base as usize + 4 + align - 1) & !(align - 1)) as *mut u8;
        unsafe { (aligned as *mut u32).write(base as usize as u32) };
        aligned
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        let c = ctx();
        if c.is_null() || ptr.is_null() {
            return;
        }
        let base = if layout.align() <= 8 {
            ptr
        } else {
            unsafe { (ptr as *const u32).read() as usize as *mut u8 }
        };
        unsafe { mem::free(c as *const CanopusContext, base) };
    }
}

#[global_allocator]
static ALLOC: ModuleAlloc = ModuleAlloc;

// ---------------------------------------------------------------------------
// QuickNES allocator hooks
// ---------------------------------------------------------------------------

/// C `size_t` on this target.
type SizeT = usize;

pub(crate) unsafe extern "C" fn qnes_alloc(size: SizeT) -> *mut c_void {
    let c = ctx();
    if c.is_null() {
        return null_mut();
    }
    unsafe { mem::alloc(c as *const CanopusContext, size) as *mut c_void }
}

pub(crate) unsafe extern "C" fn qnes_realloc(ptr: *mut c_void, size: SizeT) -> *mut c_void {
    let c = ctx();
    if c.is_null() {
        return null_mut();
    }
    unsafe { mem::realloc(c as *const CanopusContext, ptr as *mut u8, size) as *mut c_void }
}

pub(crate) unsafe extern "C" fn qnes_free(ptr: *mut c_void) {
    let c = ctx();
    if c.is_null() || ptr.is_null() {
        return;
    }
    unsafe { mem::free(c as *const CanopusContext, ptr as *mut u8) };
}

/// Asked before any request of 32 KiB or more.
///
/// The firmware `malloc` asserts on failure and an assert resets the watch,
/// so a request the heap cannot serve must be refused *before* it gets there.
/// The 3.101.043 target pack carries no heap object (only `heap_malloc` and
/// friends), and this project does not invent firmware addresses, so the guard
/// is a deterministic policy instead: QuickNES's largest routine allocation is
/// the 16 KiB PPU tile cache, and a cartridge's PRG+CHR is copied in whole, so
/// `MAX_SINGLE_ALLOC` leaves room for a 1 MiB PRG plus CHR on top of the
/// core's ~64 KiB of working state, inside the multi-MB firmware heap.
const MAX_SINGLE_ALLOC: SizeT = 2 * 1024 * 1024;

pub(crate) unsafe extern "C" fn qnes_heap_check(size: SizeT) -> c_int {
    if size > MAX_SINGLE_ALLOC {
        return 0;
    }
    1
}

// ---------------------------------------------------------------------------
// Page descriptor (firmware-private, 32-bit target)
// ---------------------------------------------------------------------------

#[repr(C)]
pub struct PageDescriptor {
    parent_descriptor: *mut c_void,
    _pad_04: [u8; 0x0c],
    page_name: *mut c_void,
    page_id: u16,
    app_id: u16,
    flags: u16,
    _pad_1a: [u8; 2],
    scheduler_deadline: i32,
    scheduler_priority: i32,
    async_destroy_state: u32,
    lifecycle_state: u8,
    layer: u8,
    page_kind: u8,
    _pad_2b: [u8; 1],
    activity_context: *mut c_void,
    root_object: *mut c_void,
    on_signal: *mut c_void,
    runtime_default_56: *mut c_void,
    _pad_3c: [u8; 4],
    registry_prev: *mut c_void,
    registry_next: *mut c_void,
    runtime_parent: *mut c_void,
    on_create: *mut c_void,
    on_resume: *mut c_void,
    _on_foreground_data: *mut c_void,
    /// +0x58. The 043 descriptor has `on_start` between `on_foreground_data`
    /// and `on_pause`. The old (shorter) layout skipped it, which shifted
    /// every later callback by four bytes: `on_start` landed on
    /// `page_on_pause`, `on_pause` landed on the destroy path, and the real
    /// `on_stop`/`on_ui_destroy` slots stayed NULL. Pausing the page (screen
    /// off, another page pushed) then ran the full destroy path and freed the
    /// heap framebuffer while LVGL still held the image source: the picture
    /// froze on resume and the use-after-free reset the watch.
    on_start: *mut c_void,
    on_pause: *mut c_void,
    /// +0x60. The target metadata calls this `on_stop` ("dispatches word 24
    /// when leaving the foreground state"); it is the destroy/teardown slot
    /// for 043, not `on_pause`.
    on_stop: *mut c_void,
    /// +0x64. Dispatched before the root object is deleted; the last point at
    /// which the image object can still be detached from its source.
    on_ui_destroy: *mut c_void,
    _ext_104: *mut c_void,
    _ext_108: *mut c_void,
    _tail: [u8; 4],
}

// These are cross-checked against the generated 043 target type, not just
// hard-coded: a future firmware/target-pack change that adds another callback
// must fail the build instead of silently shifting the lifecycle again.
use canopus_target_generated::firmware_page_descriptor as FwPageDescriptor;

const _: () = assert!(
    core::mem::offset_of!(PageDescriptor, on_create)
        == core::mem::offset_of!(FwPageDescriptor, on_create)
);
const _: () = assert!(
    core::mem::offset_of!(PageDescriptor, on_resume)
        == core::mem::offset_of!(FwPageDescriptor, on_resume)
);
const _: () = assert!(
    core::mem::offset_of!(PageDescriptor, on_start)
        == core::mem::offset_of!(FwPageDescriptor, on_start)
);
const _: () = assert!(
    core::mem::offset_of!(PageDescriptor, on_pause)
        == core::mem::offset_of!(FwPageDescriptor, on_pause)
);
const _: () = assert!(
    core::mem::offset_of!(PageDescriptor, on_stop)
        == core::mem::offset_of!(FwPageDescriptor, on_stop)
);
const _: () = assert!(
    core::mem::offset_of!(PageDescriptor, on_ui_destroy)
        == core::mem::offset_of!(FwPageDescriptor, on_ui_destroy)
);
const _: () = assert!(core::mem::size_of::<PageDescriptor>() == 0x74);

const fn zero_page() -> PageDescriptor {
    PageDescriptor {
        parent_descriptor: null_mut(),
        _pad_04: [0; 0x0c],
        page_name: null_mut(),
        page_id: 0,
        app_id: 0,
        flags: 0,
        _pad_1a: [0; 2],
        scheduler_deadline: 0,
        scheduler_priority: 0,
        async_destroy_state: 0,
        lifecycle_state: 0,
        layer: 0,
        page_kind: 0,
        _pad_2b: [0; 1],
        activity_context: null_mut(),
        root_object: null_mut(),
        on_signal: null_mut(),
        runtime_default_56: null_mut(),
        _pad_3c: [0; 4],
        registry_prev: null_mut(),
        registry_next: null_mut(),
        runtime_parent: null_mut(),
        on_create: null_mut(),
        on_resume: null_mut(),
        _on_foreground_data: null_mut(),
        on_start: null_mut(),
        on_pause: null_mut(),
        on_stop: null_mut(),
        on_ui_destroy: null_mut(),
        _ext_104: null_mut(),
        _ext_108: null_mut(),
        _tail: [0; 4],
    }
}

static mut PAGE: PageDescriptor = zero_page();
static mut PAGE_NAME: [u8; 9] = *b"nes_main\0";
static APP_ID: AtomicU32 = AtomicU32::new(0);

// ---------------------------------------------------------------------------
// Frame state shared with the presentation path
// ---------------------------------------------------------------------------

static IMAGE: AtomicPtr<c_void> = AtomicPtr::new(null_mut());
static RUN_TIMER: AtomicI32 = AtomicI32::new(-1);
static PAGE_ACTIVE: AtomicU8 = AtomicU8::new(0);
static FRAME_PENDING: AtomicU8 = AtomicU8::new(0);

/// The core is touched from two tasks: `runtime_tick` runs on the Supervisor's
/// timer task and steps the 6502, while saves, loads and teardown run on the
/// UI task (they come from a click or from the page being destroyed).
/// QuickNES is not re-entrant, so a save must not land in the middle of
/// `qnes_run_frame` and a destroy must not free the core a frame is still
/// running on. `CORE_BUSY` is the tick's claim on the core, `CORE_GATE` is the
/// UI task's request that no new claim be taken:
///
/// * tick: `CORE_GATE == 0`, claim, re-check `CORE_GATE`, run, drop the claim;
/// * UI: raise `CORE_GATE`, wait for `CORE_BUSY == 0`, work, lower `CORE_GATE`.
///
/// Both sides use `SeqCst`, which is what makes the re-check worth anything: a
/// tick whose second read of the gate sees 0 has already claimed, so the UI
/// task's later read of `CORE_BUSY` cannot see 0. The wait is one frame at
/// worst (~17 ms).
static CORE_GATE: AtomicU8 = AtomicU8::new(0);
static CORE_BUSY: AtomicU8 = AtomicU8::new(0);

/// NES index -> ARGB8888 (`0xFFRRGGBB`), rebuilt whenever the frame palette
/// changes. It doubles as the VGLite CLUT: the GPU wants `0xAARRGGBB` entries
/// and every one of ours is opaque, so premultiplied and straight agree.
static mut LUT: [u32; PALETTE_ENTRIES] = [0; PALETTE_ENTRIES];
/// Palette at the last presented frame. The PPU can animate colour without
/// touching a single tile (blinking coins, fades, colour cycling); the CLUT
/// upload covers that without reconverting anything.
static mut PREV_PALETTE: [i16; PALETTE_ENTRIES] = [0; PALETTE_ENTRIES];
/// 0 until `PREV_PALETTE` holds the palette of a presented frame.
static PALETTE_VALID: AtomicU8 = AtomicU8::new(0);

static LAST_PUBLISH_MS: AtomicU32 = AtomicU32::new(0);
static SESSION_START_MS: AtomicU32 = AtomicU32::new(0);
static TICKS: AtomicU32 = AtomicU32::new(0);
static FRAMES: AtomicU32 = AtomicU32::new(0);
static PUBLISHED: AtomicU32 = AtomicU32::new(0);
static SLICE_SUM_MS: AtomicU32 = AtomicU32::new(0);
static SLICE_MAX_MS: AtomicU32 = AtomicU32::new(0);
/// Time spent inside `qnes_run_frame` alone. `SLICE_SUM_MS` also holds the
/// cache write-back and the tick's own bookkeeping; separating them tells a
/// slower core apart from a colder cache.
static EMU_SUM_MS: AtomicU32 = AtomicU32::new(0);
static LAST_TICK_MS: AtomicU32 = AtomicU32::new(0);
static LAST_PERIOD_MS: AtomicU32 = AtomicU32::new(0);
static FRAME_FLOW: FrameFlow = FrameFlow::new();
static PUBLISH_GATE: PublishGate = PublishGate::new();
static CATCHUP_BATCHES: AtomicU32 = AtomicU32::new(0);
static SKIPPED_RENDERS: AtomicU32 = AtomicU32::new(0);
static STALL_DROPPED_FRAMES: AtomicU32 = AtomicU32::new(0);
static STALL_RESETS: AtomicU32 = AtomicU32::new(0);
static PENDING_SINCE_MS: AtomicU32 = AtomicU32::new(0);
static PERF_WRITTEN: AtomicU8 = AtomicU8::new(0);

// Publish-path accounting. The clock is 1 ms `lv_tick_get`, far too coarse for
// one pass, but the totals over a session divide back to a usable average.
static PUB_COUNT: AtomicU32 = AtomicU32::new(0);
static PUB_MS_SUM: AtomicU32 = AtomicU32::new(0);
static PUB_WAIT_MS_SUM: AtomicU32 = AtomicU32::new(0); // post -> callback entry
static PUB_SCAN_MS_SUM: AtomicU32 = AtomicU32::new(0); // palette compare
static PUB_CONV_MS_SUM: AtomicU32 = AtomicU32::new(0); // frame prepare (cache write-back), timed in the tick
static PUB_PRES_MS_SUM: AtomicU32 = AtomicU32::new(0); // invalidation / conversion
static PUB_END_MS: AtomicU32 = AtomicU32::new(0);
static GAP_N: AtomicU32 = AtomicU32::new(0);
static GAP_MS_SUM: AtomicU32 = AtomicU32::new(0);

// ---------------------------------------------------------------------------
// Emulator state
// ---------------------------------------------------------------------------

static FIRST_FRAME_LOGGED: AtomicU8 = AtomicU8::new(0);

// ---------------------------------------------------------------------------
// Logging and display helpers
// ---------------------------------------------------------------------------

pub(crate) unsafe fn log_info(c: *const ContextV1, message: &'static [u8]) {
    let Some(ctx_ref) = (unsafe { (c as *const CanopusContext).as_ref() }) else {
        return;
    };
    let Some(log) = (unsafe { ctx_ref.log.as_ref() }) else {
        return;
    };
    unsafe { (log.info)(c, message.as_ptr() as *const c_char) };
}

/// Module log line built on the stack.
///
/// `log_info` takes a `&'static [u8]`, which is fine for fixed messages but not
/// for "which screen, which slot, which error". The bytes are copied into a
/// stack buffer that the call only borrows, so a diagnostic costs no
/// allocation — and the first device run of a new screen is exactly when these
/// lines are worth their 128 bytes.
pub(crate) unsafe fn log_text(c: *const ContextV1, prefix: &[u8], body: &[u8]) {
    let mut buf = [0u8; 128];
    let mut n = 0usize;
    for &byte in prefix.iter().chain(body.iter()) {
        if n == buf.len() - 1 {
            break;
        }
        buf[n] = byte;
        n += 1;
    }
    let Some(ctx_ref) = (unsafe { (c as *const CanopusContext).as_ref() }) else {
        return;
    };
    let Some(log) = (unsafe { ctx_ref.log.as_ref() }) else {
        return;
    };
    unsafe { (log.info)(c, buf.as_ptr() as *const c_char) };
}

/// QuickNES diagnostics (unsupported mapper) into the module log. The message
/// is a NUL-terminated buffer owned by the C port for the duration of the call.
pub(crate) unsafe extern "C" fn qnes_log(message: *const c_char) {
    if message.is_null() {
        return;
    }
    let c = ctx();
    let Some(ctx_ref) = (unsafe { (c as *const CanopusContext).as_ref() }) else {
        return;
    };
    let Some(log) = (unsafe { ctx_ref.log.as_ref() }) else {
        return;
    };
    unsafe { (log.info)(c, message) };
}

unsafe fn display_resolution(c: *const ContextV1) -> (u32, u32) {
    let Some(ctx_ref) = (unsafe { (c as *const CanopusContext).as_ref() }) else {
        return (0, 0);
    };
    let Some(display) = (unsafe { ctx_ref.display.as_ref() }) else {
        return (0, 0);
    };
    let mut width = 0u32;
    let mut height = 0u32;
    unsafe { (display.get_resolution)(c, &mut width, &mut height) };
    (width, height)
}

/// `lv_tick_get`, the counter the UI advances: a plain load, unlike
/// `ctx->time->monotonic_ms`, which measured at several ms per call on this
/// firmware and collapsed the instruction budget when called in the loop.
pub(crate) fn now_ms(_c: *const ContextV1) -> u32 {
    type F = extern "C" fn() -> u32;
    let f: F = unsafe {
        core::mem::transmute(canopus_target_generated::CANOPUS_FW_LV_TICK_GET_CALLABLE)
    };
    f()
}

/// Whether the page is in the foreground. The draw events and the publish
/// callback both drop their work when it is not: `ui.post` cannot be cancelled
/// and the framework keeps dispatching draw events for a page that is fading
/// out.
pub(crate) fn page_active() -> bool {
    PAGE_ACTIVE.load(Ordering::Acquire) != 0
}

/// QuickNES's frame buffer and row stride, or a null pointer before a ROM is
/// loaded. The buffer is allocated once, inside `qnes_create`, and never moves,
/// which is what lets the GPU read it directly.
pub(crate) fn frame_source() -> (*const u8, usize) {
    game::frame_source()
}

pub(crate) fn palette_lut() -> &'static [u32; PALETTE_ENTRIES] {
    unsafe { &*core::ptr::addr_of!(LUT) }
}

// ---------------------------------------------------------------------------
// QuickNES allocator hooks
// ---------------------------------------------------------------------------

// `game.rs` owns the core; these hooks are the module's allocator contract and
// stay here because they are what the GlobalAlloc above is allowed to assume.

// ---------------------------------------------------------------------------
// Perf report
// ---------------------------------------------------------------------------

unsafe fn write_perf(c: *const ContextV1) {
    let Some(ctx_ref) = (unsafe { (c as *const CanopusContext).as_ref() }) else {
        return;
    };
    let ticks = TICKS.load(Ordering::Relaxed);
    let frames = FRAMES.load(Ordering::Relaxed);
    let published = PUBLISHED.load(Ordering::Relaxed);
    // Per emulated *frame*, not per tick: dividing by ticks made the figure
    // depend on the timer period.
    let avg = if frames > 0 {
        SLICE_SUM_MS.load(Ordering::Relaxed) / frames
    } else {
        0
    };
    let max = SLICE_MAX_MS.load(Ordering::Relaxed);
    let session = now_ms(c).wrapping_sub(SESSION_START_MS.load(Ordering::Relaxed));
    let (live, peak, blocks) = core_mem_stats();
    let version = core::str::from_utf8(MODULE_VERSION).unwrap_or("?");
    let fps_x10 = if session > 0 {
        (frames as u64) * 10_000 / session as u64
    } else {
        0
    };
    let target_x10 = 10_000_000u64 / FRAME_PERIOD_US as u64;
    let pub_n = PUB_COUNT.load(Ordering::Relaxed);
    let pub_avg_x100 = if pub_n > 0 {
        PUB_MS_SUM.load(Ordering::Relaxed) * 100 / pub_n
    } else {
        0
    };
    let presented = present::presented();
    let disp_x10 = if session > 0 {
        (presented as u64) * 10_000 / session as u64
    } else {
        0
    };
    let x100 = |sum: u32, n: u32| if n > 0 { sum * 100 / n } else { 0 };
    let slice_x100 = x100(SLICE_SUM_MS.load(Ordering::Relaxed), frames);
    let emu_x100 = x100(EMU_SUM_MS.load(Ordering::Relaxed), frames);
    let wait_x100 = x100(PUB_WAIT_MS_SUM.load(Ordering::Relaxed), pub_n);
    let scan_x100 = x100(PUB_SCAN_MS_SUM.load(Ordering::Relaxed), pub_n);
    let conv_x100 = x100(PUB_CONV_MS_SUM.load(Ordering::Relaxed), pub_n);
    let pres_x100 = x100(PUB_PRES_MS_SUM.load(Ordering::Relaxed), pub_n);
    let gap_n = GAP_N.load(Ordering::Relaxed);
    let gap_x100 = x100(GAP_MS_SUM.load(Ordering::Relaxed), gap_n);
    let draw_n = present::DRAW_N.load(Ordering::Relaxed);
    let draw_x100 = if draw_n > 0 {
        present::DRAW_MS_SUM.load(Ordering::Relaxed) * 100 / draw_n
    } else {
        0
    };
    let blit_x100 = x100(present::BLIT_MS_SUM.load(Ordering::Relaxed), draw_n);
    let gpu_wait_x100 = x100(present::WAIT_MS_SUM.load(Ordering::Relaxed), draw_n);
    let errors = unsafe { qnes_ffi::qnes_error_count(game::emu()) };
    let mode = if present::mode() == present::MODE_DIRECT {
        "direct"
    } else {
        "image"
    };
    let text = alloc::format!(
        "ver={} core=quicknes mode={} errors={} ticks={} frames={} published={} avg_slice_ms={} max_slice_ms={} session_ms={} \
fps={}.{} target_fps={}.{} qnes_live={} qnes_peak={} qnes_blocks={} pump_period_ms={} \
catchup_n={} render_skip={} disp_every={} keep_speed={} stall_n={} stall_drop={} \
pub_n={} pub_avg_x100={} disp_fps={}.{} slice_x100={} emu_x100={} \
pub_wait_x100={} pub_scan_x100={} pub_conv_x100={} pub_pres_x100={} ui_gap_x100={} clean_calls={} \
draw_n={} draw_blit={} draw_px={} draw_x100={} blit_x100={} wait_x100={} draw_fail={} clut_calls={} tgt={} tgt_inv={}\n",
        version, mode, errors, ticks, frames, published, avg, max, session,
        fps_x10 / 10, fps_x10 % 10, target_x10 / 10, target_x10 % 10,
        live, peak, blocks,
        LAST_PERIOD_MS.load(Ordering::Relaxed),
        CATCHUP_BATCHES.load(Ordering::Relaxed),
        SKIPPED_RENDERS.load(Ordering::Relaxed),
        PUBLISH_GATE.every(),
        FRAME_FLOW.keeps_speed() as u8,
        STALL_RESETS.load(Ordering::Relaxed),
        STALL_DROPPED_FRAMES.load(Ordering::Relaxed),
        pub_n, pub_avg_x100,
        disp_x10 / 10, disp_x10 % 10, slice_x100, emu_x100,
        wait_x100, scan_x100, conv_x100, pres_x100, gap_x100,
        present::CLEAN_CALLS.load(Ordering::Relaxed),
        draw_n,
        present::DRAW_BLIT.load(Ordering::Relaxed),
        present::DRAW_PX.load(Ordering::Relaxed),
        draw_x100,
        blit_x100,
        gpu_wait_x100,
        present::DRAW_FAIL.load(Ordering::Relaxed),
        present::CLUT_CALLS.load(Ordering::Relaxed),
        present::TARGET_KIND.load(Ordering::Relaxed),
        present::TARGET_INV.load(Ordering::Relaxed)
    );
    // perf.txt lives in /data/offlinelog/ so it can be read without knowing
    // the module's private directory. If that absolute path is refused, fall
    // back to the module directory rather than losing the session.
    const PERF_PATH: &str = "/data/offlinelog/perf.txt";
    if canopus_runtime::fs::write_all(ctx_ref, PERF_PATH, text.as_bytes()).is_err() {
        unsafe { log_info(c, b"nespro perf absolute path failed; using module dir\0") };
        let _ = canopus_runtime::fs::write_all(ctx_ref, "perf.txt", text.as_bytes());
    }
    PERF_WRITTEN.store(1, Ordering::Release);
}

fn core_mem_stats() -> (u32, u32, u32) {
    let mut live: core::ffi::c_ulong = 0;
    let mut peak: core::ffi::c_ulong = 0;
    let mut blocks: core::ffi::c_ulong = 0;
    unsafe { qnes_ffi::qnes_mem_stats(&mut live, &mut peak, &mut blocks) };
    (live as u32, peak as u32, blocks as u32)
}

// ---------------------------------------------------------------------------
// Frame pump
// ---------------------------------------------------------------------------

extern "C" fn runtime_tick(c: *const ContextV1, _timer_id: i32, _data: *mut c_void) {
    if PAGE_ACTIVE.load(Ordering::Acquire) == 0 {
        return;
    }
    unsafe {
        // Screen changes are queued from here (and applied on the UI task):
        // this is the only periodic hook the module has while a page is in the
        // foreground, and it does nothing unless a request is pending.
        screens::pump(c);
    }
    // The ROM is read and the core is created from the UI-task job, on the
    // normal page/UI context. Doing a blocking fs read (and ~157 KiB of
    // allocations) from inside the supervisor's timer dispatch was a
    // deadlock/hang candidate: the whole UI task stopped and the watchdog
    // reset the watch. This timer only steps frames, and only while a game is
    // running and not paused behind the tools overlay.
    if !game::running() || game::paused() {
        return;
    }
    // The UI task may be saving or freeing the core right now. Skipping the
    // tick costs nothing: `FRAME_FLOW` still holds the due time, so the
    // frames owed are emulated in a bounded batch after it lets go.
    if !core_claim() {
        return;
    }
    unsafe { tick_frames(c) };
    core_release();
}

/// Accounts one tick that emulated at least one frame. Ticks that only check
/// the schedule are excluded, as before; catch-up batches divide by `FRAMES`.
fn record_slice(start: u32) {
    let slice_ms = now_ms(null()).wrapping_sub(start);
    SLICE_SUM_MS.fetch_add(slice_ms, Ordering::Relaxed);
    if slice_ms > SLICE_MAX_MS.load(Ordering::Relaxed) {
        SLICE_MAX_MS.store(slice_ms, Ordering::Relaxed);
    }
}

/// Writes back the newest rendered frame when a GPU draw or an already queued
/// publish may read it. Frames with no consumer skip this work entirely.
unsafe fn prepare_latest_frame(c: *const ContextV1) {
    let prep_start = now_ms(c);
    let (pixels, pitch) = frame_source();
    if !pixels.is_null() {
        unsafe { present::prepare(pixels, pitch) };
    }
    let prep_ms = now_ms(c).wrapping_sub(prep_start);
    PUB_CONV_MS_SUM.fetch_add(prep_ms, Ordering::Relaxed);
}

/// One pump tick's worth of emulation, with the core already claimed.
unsafe fn tick_frames(c: *const ContextV1) {
    unsafe {
        // Emulation and publishing are decoupled on purpose. `ui.post` is
        // asynchronous, so a previously queued frame can still be pending when
        // the next tick fires; the old code returned early in that case, which
        // also skipped emulation and silently halved the frame rate.
        let start = now_ms(c);
        // Time the UI task spent between the end of the last publish callback
        // and this tick: LVGL drawing the image, the panel flush and any other
        // timer. Consume it on the first tick after a publish; sampling every
        // tick would count one interval several times.
        let prev_end = PUB_END_MS.swap(0, Ordering::AcqRel);
        if prev_end != 0 {
            let gap = start.wrapping_sub(prev_end);
            if gap <= PERIOD_MAX_MS {
                GAP_MS_SUM.fetch_add(gap, Ordering::Relaxed);
                GAP_N.fetch_add(1, Ordering::Relaxed);
            }
        }
        if SESSION_START_MS.load(Ordering::Acquire) == 0 {
            SESSION_START_MS.store(start.max(1), Ordering::Release);
        }
        let previous_tick = LAST_TICK_MS.swap(start.max(1), Ordering::Release);
        let period = if previous_tick == 0 {
            TIMER_PERIOD_MS
        } else {
            start.wrapping_sub(previous_tick).max(1).min(PERIOD_MAX_MS)
        };
        LAST_PERIOD_MS.store(period, Ordering::Relaxed);
        TICKS.fetch_add(1, Ordering::Relaxed);

        if game::emu().is_null() {
            return;
        }

        // ---- frame pacing -------------------------------------------------
        // The display may run at 45 fps (or less), but the NES clock must not.
        // Advance every due frame and draw only the last one in this batch.
        let now_us = start.wrapping_mul(1000);
        let plan = FRAME_FLOW.plan(now_us);
        if plan.steps == 0 {
            return;
        }
        STALL_DROPPED_FRAMES.fetch_add(plan.discarded(), Ordering::Relaxed);
        if plan.stalled {
            STALL_RESETS.fetch_add(1, Ordering::Relaxed);
        }

        let emu_start = now_ms(c);
        let joypad = game::joypad();
        // Decide before emulating whether this batch completes a picture: only
        // then does its last frame have to draw pixels. A batch that will not
        // be shown costs nothing but a few milliseconds of emulation.
        let picture_due = PUBLISH_GATE.peek(plan.steps);
        let mut ran = 0u32;
        while ran < plan.steps {
            // QuickNES still advances CPU/PPU/APU and input with render=0;
            // only host pixel drawing is skipped for invisible frames.
            let render = picture_due && ran + 1 == plan.steps;
            if render {
                // Delay this wait until the frame that actually writes pixels.
                // Invisible frames can run while an earlier GPU pass drains;
                // none of them touches the shared index buffer.
                present::begin_frame();
            }
            let rc = qnes_ffi::qnes_run_frame(
                game::emu(),
                joypad,
                render as core::ffi::c_int,
            );
            if rc != 0 {
                break;
            }
            ran += 1;
        }
        let emu_ms = now_ms(c).wrapping_sub(emu_start);
        FRAME_FLOW.commit(plan, ran);
        if ran == 0 {
            return;
        }
        FRAMES.fetch_add(ran, Ordering::Relaxed);
        EMU_SUM_MS.fetch_add(emu_ms, Ordering::Relaxed);
        if ran > 1 {
            CATCHUP_BATCHES.fetch_add(1, Ordering::Relaxed);
            if picture_due {
                SKIPPED_RENDERS.fetch_add(ran - 1, Ordering::Relaxed);
            }
        }
        // The picture cadence is counted in emulated frames, not ticks, so a
        // long batch does not stretch the interval and a short one does not
        // double-publish. `deferred` tells the gate the device is the limit.
        let publish_now = PUBLISH_GATE.commit(ran, plan.due_frames.saturating_sub(ran));
        if ran != plan.steps || !publish_now {
            // A core error leaves no complete picture; a batch that is not the
            // picture needs neither a post nor a cache clean.
            record_slice(start);
            return;
        }

        // ---- hand the new frame to the GPU --------------------------------
        if FRAME_PENDING.load(Ordering::Acquire) != 0 {
            let since = PENDING_SINCE_MS.load(Ordering::Acquire);
            if now_ms(c).wrapping_sub(since) < PENDING_MAX_MS {
                // The queued callback reads the same buffer, which this batch
                // just overwrote. Do not queue again, but do make those newest
                // pixels coherent before that callback reaches the GPU.
                prepare_latest_frame(c);
                record_slice(start);
                return;
            }
            // The UI never consumed it (lost post or stalled job queue).
            // Drop it rather than freezing the display pipeline forever.
            FRAME_PENDING.store(0, Ordering::Release);
        }

        let now = now_ms(c);
        let last = LAST_PUBLISH_MS.load(Ordering::Acquire);
        if last != 0 && now.wrapping_sub(last) < PUBLISH_MIN_MS {
            // No callback is pending and this picture will be superseded, so
            // neither a second post nor a cache clean is needed.
            record_slice(start);
            return;
        }

        prepare_latest_frame(c);
        record_slice(start);

        LAST_PUBLISH_MS.store(now.max(1), Ordering::Release);
        PENDING_SINCE_MS.store(now.max(1), Ordering::Release);
        FRAME_PENDING.store(1, Ordering::Release);
        let Some(ctx_ref) = (c as *const CanopusContext).as_ref() else {
            FRAME_PENDING.store(0, Ordering::Release);
            return;
        };
        let Some(ui) = ctx_ref.ui.as_ref() else {
            publish_frame(c, null_mut());
            return;
        };
        if (ui.post)(c, publish_frame, null_mut()) < 0 {
            publish_frame(c, null_mut());
        }
    }
}

/// UI-task half of a frame: rebuild the CLUT if the palette moved and make
/// LVGL redraw the object.
///
/// In direct mode this is all that is left — the pixels were already handed to
/// the GPU by `present::prepare` on the timer side, and the actual draw happens
/// in the object's `DRAW_MAIN`. In image mode the frame is converted here.
extern "C" fn publish_frame(c: *const ContextV1, _data: *mut c_void) {
    unsafe {
        // A pass posted just before a screen-off / page push must not touch
        // LVGL while the panel is suspending. ui.post cannot be cancelled, so
        // drop it here.
        if PAGE_ACTIVE.load(Ordering::Acquire) == 0 {
            FRAME_PENDING.store(0, Ordering::Release);
            return;
        }
        let started = now_ms(c);
        let queued = PENDING_SINCE_MS.load(Ordering::Acquire);
        if queued != 0 {
            PUB_WAIT_MS_SUM.fetch_add(started.saturating_sub(queued), Ordering::Relaxed);
        }
        let emu = game::emu();
        let (pixels, pitch) = frame_source();
        let palette = if emu.is_null() {
            null()
        } else {
            unsafe { qnes_ffi::qnes_frame_palette(emu) }
        };
        let color_table = unsafe { qnes_ffi::qnes_color_table() };
        if pixels.is_null() || palette.is_null() || color_table.is_null() {
            FRAME_PENDING.store(0, Ordering::Release);
            return;
        }
        let palette_slice = core::slice::from_raw_parts(palette, PALETTE_ENTRIES);
        let color_slice =
            core::slice::from_raw_parts(color_table, nes_frame::COLOR_TABLE_ENTRIES * 3);
        let lut = unsafe { &mut *core::ptr::addr_of_mut!(LUT) };
        let prev_palette = unsafe { &mut *core::ptr::addr_of_mut!(PREV_PALETTE) };

        // ---- palette ------------------------------------------------------
        // 256 compares, and only when something actually changed. A palette
        // rewrite changes every pixel at once, but in direct mode the CLUT
        // re-upload covers all 61,440 of them without touching the frame.
        let mut palette_changed = PALETTE_VALID.load(Ordering::Acquire) == 0;
        if !palette_changed {
            for i in 0..PALETTE_ENTRIES {
                if palette_slice[i] != prev_palette[i] {
                    palette_changed = true;
                    break;
                }
            }
        }
        if palette_changed {
            build_palette_lut(palette_slice, color_slice, lut);
            prev_palette.copy_from_slice(palette_slice);
            PALETTE_VALID.store(1, Ordering::Release);
        }
        let scan_done = now_ms(c);

        // ---- present ------------------------------------------------------
        let src = core::slice::from_raw_parts(pixels, pitch * NES_HEIGHT);
        let frame = Frame {
            pixels: src,
            pitch,
            lut: &*core::ptr::addr_of!(LUT),
            palette_changed,
        };
        present::present(&frame);
        if FIRST_FRAME_LOGGED.swap(1, Ordering::Relaxed) == 0 {
            log_info(c, b"nespro first frame\0");
        }
        let done = now_ms(c);

        PUB_COUNT.fetch_add(1, Ordering::Relaxed);
        PUB_MS_SUM.fetch_add(done.wrapping_sub(started), Ordering::Relaxed);
        PUB_SCAN_MS_SUM.fetch_add(scan_done.wrapping_sub(started), Ordering::Relaxed);
        PUB_PRES_MS_SUM.fetch_add(done.wrapping_sub(scan_done), Ordering::Relaxed);
        PUB_END_MS.store(done.max(1), Ordering::Release);
        PUBLISHED.fetch_add(1, Ordering::Relaxed);
        FRAME_PENDING.store(0, Ordering::Release);
    }
}

// ---------------------------------------------------------------------------
// Timer plumbing
// ---------------------------------------------------------------------------

pub(crate) unsafe fn start_runtime(c: *const ContextV1) {
    if !unsafe { services_has(c, SVC_TIME, 1) } {
        unsafe { log_info(c, b"nespro time service unavailable\0") };
        return;
    }
    let Some(ctx_ref) = (unsafe { (c as *const CanopusContext).as_ref() }) else {
        return;
    };
    let Some(time) = (unsafe { ctx_ref.time.as_ref() }) else {
        return;
    };
    let mut id = RUN_TIMER.load(Ordering::Acquire);
    if id < 0 {
        id = unsafe { (time.timer_create)(c, TIMER_PERIOD_MS, 1, runtime_tick, null_mut()) };
        if id < 0 {
            unsafe { log_info(c, b"nespro timer create failed\0") };
            return;
        }
        RUN_TIMER.store(id, Ordering::Release);
    }
    let _ = unsafe { (time.timer_start)(c, id) };
}

pub(crate) unsafe fn stop_runtime(c: *const ContextV1, destroy: bool) {
    let id = RUN_TIMER.load(Ordering::Acquire);
    if id < 0 {
        return;
    }
    let Some(ctx_ref) = (unsafe { (c as *const CanopusContext).as_ref() }) else {
        return;
    };
    let Some(time) = (unsafe { ctx_ref.time.as_ref() }) else {
        return;
    };
    let _ = unsafe { (time.timer_stop)(c, id) };
    if destroy {
        let _ = unsafe { (time.timer_destroy)(c, id) };
        RUN_TIMER.store(-1, Ordering::Release);
    }
}

/// Claims the core for one tick. `false` means the UI task is using it.
fn core_claim() -> bool {
    if CORE_GATE.load(Ordering::SeqCst) != 0 {
        return false;
    }
    CORE_BUSY.store(1, Ordering::SeqCst);
    if CORE_GATE.load(Ordering::SeqCst) != 0 {
        CORE_BUSY.store(0, Ordering::SeqCst);
        return false;
    }
    true
}

fn core_release() {
    CORE_BUSY.store(0, Ordering::SeqCst);
}

/// Runs `f` with the frame pump held off the core.
///
/// Called from the UI task, where waiting one frame is acceptable; it never
/// runs on the timer task. `spins` is a safety valve, not the normal exit: a
/// tick that hangs must not take the UI task (and the watchdog) with it.
pub(crate) fn core_exclusive<R>(f: impl FnOnce() -> R) -> R {
    CORE_GATE.store(1, Ordering::SeqCst);
    let mut spins = 0u32;
    while CORE_BUSY.load(Ordering::SeqCst) != 0 {
        if spins >= 4_000_000 {
            break;
        }
        spins += 1;
        core::hint::spin_loop();
    }
    let out = f();
    CORE_GATE.store(0, Ordering::SeqCst);
    out
}

fn reset_frame_state() {
    // The next publish rebuilds the CLUT and the object is fully invalidated,
    // so a reopened page never shows a palette from a previous game.
    PALETTE_VALID.store(0, Ordering::Release);
}

/// Applies the "keep game speed" setting to both schedulers.
///
/// `on` drives the frame clock: catch up instead of running at the display
/// rate. The picture gate is only useful where a refresh costs about as much
/// as two emulated frames, i.e. in landscape; in portrait publishing every
/// frame already fits, so gating it would needlessly halve the picture rate
/// (58 fps -> 29 fps). `landscape` is passed in because the caller knows the
/// orientation it is building, while `present::landscape_mode()` still holds
/// the previous one during a rebuild.
pub(crate) fn set_keep_speed(on: bool, landscape: bool) {
    FRAME_FLOW.set_keep_speed(on);
    PUBLISH_GATE.set_enabled(on && landscape);
}

fn reset_session_counters() {
    LAST_PUBLISH_MS.store(0, Ordering::Release);
    SESSION_START_MS.store(0, Ordering::Release);
    TICKS.store(0, Ordering::Release);
    FRAMES.store(0, Ordering::Release);
    PUBLISHED.store(0, Ordering::Release);
    SLICE_SUM_MS.store(0, Ordering::Release);
    SLICE_MAX_MS.store(0, Ordering::Release);
    EMU_SUM_MS.store(0, Ordering::Release);
    LAST_TICK_MS.store(0, Ordering::Release);
    FRAME_FLOW.reset();
    PUBLISH_GATE.reset();
    CATCHUP_BATCHES.store(0, Ordering::Release);
    SKIPPED_RENDERS.store(0, Ordering::Release);
    STALL_DROPPED_FRAMES.store(0, Ordering::Release);
    STALL_RESETS.store(0, Ordering::Release);
    PENDING_SINCE_MS.store(0, Ordering::Release);
    PERF_WRITTEN.store(0, Ordering::Release);
    PUB_COUNT.store(0, Ordering::Release);
    PUB_MS_SUM.store(0, Ordering::Release);
    PUB_WAIT_MS_SUM.store(0, Ordering::Release);
    PUB_SCAN_MS_SUM.store(0, Ordering::Release);
    PUB_CONV_MS_SUM.store(0, Ordering::Release);
    PUB_PRES_MS_SUM.store(0, Ordering::Release);
    PUB_END_MS.store(0, Ordering::Release);
    GAP_N.store(0, Ordering::Release);
    GAP_MS_SUM.store(0, Ordering::Release);
    present::reset_counters();
    reset_frame_state();
    FIRST_FRAME_LOGGED.store(0, Ordering::Release);
}

/// Restart the measurement window for a foreground session without touching
/// the emulator or the last displayed frame. `session_ms` used to include the
/// whole paused interval, which made `fps` in `perf.txt` meaningless after the
/// screen had been off.
pub(crate) fn reset_active_counters() {
    reset_session_counters();
    FRAME_PENDING.store(0, Ordering::Release);
}

// ---------------------------------------------------------------------------
// Page callbacks
// ---------------------------------------------------------------------------

extern "C" fn page_on_signal(_page: *mut PageDescriptor, _event: u32, _payload: *mut c_void) -> i32 {
    0
}

extern "C" fn page_on_create(
    _page: *mut PageDescriptor,
    root: *mut c_void,
    _start_data: *mut c_void,
) -> i32 {
    if root.is_null() {
        return -1;
    }
    unsafe {
        let c = ctx();
        let (dw, dh) = display_resolution(c);
        if (dw, dh) == (336, 480) {
            log_info(c, b"display 336x480\0");
        } else {
            log_info(c, b"display resolution differs from 336x480\0");
        }
        // The screens build their own stock skeleton inside the page root:
        // a 56 px title bar and a 336x424 content area under it, with the
        // firmware's own padding and scrolling. The root is only borrowed —
        // `screens::{destroy, forget}` never delete it.
        reset_session_counters();
        PAGE_ACTIVE.store(1, Ordering::Release);
        // Second chance at the launcher icon: the job stage 1 posts can be
        // dropped if the UI owner is not pumping yet, and an install that never
        // rebooted would otherwise keep the placeholder tile until it did.
        // Cheap when the file is already there — one `stat`.
        store::ensure_launcher_icon(c, false);
        // The home screen and its ROM scan. No emulator is built here: a game
        // is only started when the user picks one.
        screens::create(c, root);
        // The pump is the module's only periodic hook: it drives frames while a
        // game runs and is what queues a screen change onto the UI task. It
        // returns immediately when neither is pending.
        start_runtime(c);
    }
    0
}

extern "C" fn page_on_start(_page: *mut PageDescriptor) -> i32 {
    // 043 dispatches on_start after on_create and before the foreground
    // resume. Restarting a timer that page_on_create already started is
    // harmless (timer_start just re-arms the next deadline).
    unsafe {
        PAGE_ACTIVE.store(1, Ordering::Release);
        if game::running() {
            start_runtime(ctx());
        }
    }
    0
}

extern "C" fn page_on_resume(_page: *mut PageDescriptor) -> i32 {
    unsafe {
        let c = ctx();
        // No filesystem work on the resume path either. The perf report is
        // written when the user closes the page or unloads the module.
        PAGE_ACTIVE.store(1, Ordering::Release);
        // A rebuild queued just before the panel went off may never have been
        // delivered; without this the module would stop posting jobs for good.
        screens::resume();
        // The game was paused, so the emulated clock must not replay the
        // pause as a backlog; the first tick after resume re-anchors.
        FRAME_FLOW.reset();
        PUBLISH_GATE.reset();
        // The panel was off and LVGL may have dropped its layer content, so
        // the first frame after resume re-uploads the CLUT and is drawn into a
        // freshly invalidated object. Atomics only, like the rest of this path.
        reset_frame_state();
        reset_active_counters();
        if game::running() {
            start_runtime(c);
        }
    }
    0
}

extern "C" fn page_on_pause(_page: *mut PageDescriptor) -> i32 {
    // Screen-off / page-push path. Two atomic stores only: no timer-service
    // call, no LVGL call, no filesystem write, no allocation. The timer keeps
    // ticking, but runtime_tick returns immediately on PAGE_ACTIVE == 0 (the
    // firmware's LVGL heartbeat is also paused while the screen is off). The
    // emulator and the presentation buffers stay alive; the image object still
    // points at its source and is owned by the framework.
    unsafe {
        PAGE_ACTIVE.store(0, Ordering::Release);
        FRAME_FLOW.reset();
        PUBLISH_GATE.reset();
        // A finger that was on the pad when the panel went off will never send
        // its RELEASED; without this the game resumes running into a wall.
        game::release_all();
    }
    0
}

extern "C" fn page_on_stop(_page: *mut PageDescriptor) -> i32 {
    // Leaving the foreground state (screen off, app switched away): same
    // two-atomics-only policy as page_on_pause. The root view is still alive
    // until on_ui_destroy.
    unsafe {
        PAGE_ACTIVE.store(0, Ordering::Release);
        FRAME_FLOW.reset();
        PUBLISH_GATE.reset();
    }
    0
}

extern "C" fn page_on_ui_destroy(_page: *mut PageDescriptor) -> i32 {
    // Called by the firmware just before it deletes root_object.
    //
    // The screen tree (and with it the image object and its event list) is
    // deleted by the framework right after this callback, so the module drops
    // its own objects *here*, on the UI task, before that happens: a leftover
    // pointer into freed objects is exactly how the previous version froze on
    // reopen.
    //
    // The game is stopped and the automatic state is written, but the module
    // itself stays loaded — nothing here touches the page descriptor, the
    // launcher entry or the presentation framebuffer (see `canopus_mod_stop`).
    unsafe {
        let c = ctx();
        PAGE_ACTIVE.store(0, Ordering::Release);
        stop_runtime(c, true);
        // Before the core is freed: the report carries its allocator peak and
        // the count of undefined opcodes it hit.
        if PERF_WRITTEN.load(Ordering::Acquire) == 0 && TICKS.load(Ordering::Relaxed) > 0 {
            write_perf(c);
        }
        screens::destroy(c);
        game::stop(c);
        present::detach();
        IMAGE.store(null_mut(), Ordering::Release);
        FRAME_PENDING.store(0, Ordering::Release);
        reset_frame_state();
    }
    0
}

/// System back (descriptor +104). Returns 1 to consume the gesture without the
/// firmware's page-out animation, 0 to let the firmware finish the page.
///
/// The phase check is what tells a *completed* back gesture from the earlier
/// phases the same callback receives; the screens decide whether one of their
/// own screens is on top and consume it, and the home screen declines so the
/// framework can close the app with its normal transition. The actual pop is
/// posted to the page timer: this callback runs inside the firmware's event
/// dispatch, where deleting objects is not safe.
extern "C" fn page_system_back(
    _page: *mut PageDescriptor,
    payload: *const u8,
) -> i32 {
    const BACK_COMPLETED_PHASE: u16 = 0x4A;
    if payload.is_null() {
        return 0;
    }
    let phase = unsafe { core::ptr::read_unaligned(payload.add(8) as *const u16) };
    if phase != BACK_COMPLETED_PHASE {
        return 0;
    }
    if screens::request_back() {
        1
    } else {
        0
    }
}

// ---------------------------------------------------------------------------
// Module lifecycle
// ---------------------------------------------------------------------------

#[no_mangle]
pub extern "C" fn canopus_mod_prepare(c: *const ContextV1) -> i32 {
    set_ctx(c);
    0
}

#[no_mangle]
pub extern "C" fn canopus_mod_stop(c: *const ContextV1) -> i32 {
    // Module unload: everything this module allocated goes back to the
    // firmware heap, in the reverse order of acquisition. The page has already
    // been destroyed by the framework, so the screens only drop the leftovers
    // of a page that was torn down while the module stayed loaded.
    unsafe {
        PAGE_ACTIVE.store(0, Ordering::Release);
        // Nothing here may write a file or delete an LVGL object: the module is
        // being unloaded, the page tree is already gone, and a blocking save on
        // this path is what made "close the app" look like a hang. The state
        // was written by `page_on_ui_destroy`; if that never ran, the state is
        // stale rather than worth a last-second write.
        screens::forget();
        stop_runtime(c, true);
        game::discard_without_state();
        FRAME_PENDING.store(0, Ordering::Release);
        reset_frame_state();
        IMAGE.store(null_mut(), Ordering::Release);
        present::release();
    }
    CTX.store(null_mut(), Ordering::Release);
    0
}

extern "C" fn activate(c: *const ContextV1) -> i32 {
    set_ctx(c);
    unsafe { log_info(c, b"nespro active (quicknes core)\0") };
    0
}

extern "C" fn deactivate(_c: *const ContextV1) -> i32 {
    0
}

extern "C" fn query(w: *mut StatusWriterV1) -> i32 {
    let Some(w) = (unsafe { w.as_mut() }) else {
        return -1;
    };
    if !unsafe { status_put_u32(w, MAGIC) } {
        return -1;
    }
    status_writer_publish(w);
    0
}

/// UI job posted by stage 1: puts the launcher icon into the private directory.
///
/// The launcher entry registered in stage 1 names
/// `/data/canopus/m.nespro/icon.bin`; that file has to exist before the list is
/// drawn or the tile comes up with the placeholder icon. The write runs here,
/// on the UI owner's turn, because stage 1 is inside the Supervisor's heartbeat
/// and a 40 KiB write there would hold the FS lock across a timer dispatch
/// (AGENTS §2 rule ②). Here the file is compared byte for byte, so a rebuilt
/// icon of the same size does replace the old one; page creation only stats.
extern "C" fn write_launcher_icon(c: *const ContextV1, _data: *mut c_void) {
    if unsafe { store::ensure_launcher_icon(c, true) } {
        return;
    }
    unsafe { log_info(c, b"launcher icon write failed\0") };
}

extern "C" fn publish_native_app_stage(c: *const ContextV1, stage: u32) -> i32 {
    if stage == 1 {
        if !unsafe { services_has(c, SVC_LAUNCHER, 1) } {
            return -1;
        }
        let Some(ctx_ref) = (unsafe { (c as *const CanopusContext).as_ref() }) else {
            return -1;
        };
        let Some(launcher) = (unsafe { ctx_ref.launcher.as_ref() }) else {
            return -1;
        };
        if APP_ID.load(Ordering::Acquire) != 0 {
            return 0;
        }
        unsafe {
            let page = core::ptr::addr_of_mut!(PAGE);
            (*page).page_name = core::ptr::addr_of_mut!(PAGE_NAME) as *mut c_void;
            (*page).page_id = 0;
            (*page).on_signal = page_on_signal as *mut c_void;
            (*page).on_create = page_on_create as *mut c_void;
            (*page).on_resume = page_on_resume as *mut c_void;
            (*page).on_start = page_on_start as *mut c_void;
            (*page).on_pause = page_on_pause as *mut c_void;
            (*page).on_stop = page_on_stop as *mut c_void;
            (*page).on_ui_destroy = page_on_ui_destroy as *mut c_void;
            // +0x68 on this firmware: the system back gesture. The payload's
            // phase is checked in `page_system_back`; returning nonzero
            // consumes the gesture without the firmware's page-out.
            (*page)._ext_104 = page_system_back as *mut c_void;

            let pages: [*mut c_void; 1] = [page as *mut c_void];
            let entry = AppEntryV1 {
                struct_size: core::mem::size_of::<AppEntryV1>() as u32,
                // The name in the app list. "nespro" rather than "NES": the
                // label is what the user reads in the launcher grid, and it is
                // the only place the product name is set for that grid.
                label: b"nespro\0".as_ptr() as *const c_char,
                icon: store::ICON_PATH.as_ptr() as *const c_char,
                pages: pages.as_ptr(),
                page_count: 1,
            };
            let app_id = (launcher.register_app)(c, &entry);
            if app_id < 0 {
                return app_id;
            }
            APP_ID.store(app_id as u32, Ordering::Release);
            // The entry points at a file in the private directory that does
            // not exist yet on a fresh install. Stage 1 runs inside the
            // Supervisor's heartbeat, where a 40 KiB flash write is not allowed
            // (AGENTS §2 rule ②), so the write is posted to the UI owner
            // instead. A failure here costs nothing: the launcher falls back to
            // its placeholder and page_on_create retries the write.
            if let Some(ui) = unsafe { ctx_ref.ui.as_ref() } {
                let _ = (ui.post)(c, write_launcher_icon, null_mut());
            }
        }
        0
    } else if stage == 2 {
        // Stage 2 used to jump straight into the app, so installing a module
        // yanked the watch out of whatever page the user was on. Opening is
        // the launcher's job: stage 1 already registered the entry, and the
        // icon is written by a UI job, so there is nothing left to do here.
        0
    } else {
        -1
    }
}

const fn pack<const N: usize>(s: &[u8]) -> [u8; N] {
    let mut out = [0u8; N];
    let mut i = 0;
    while i < s.len() && i < N {
        out[i] = s[i];
        i += 1;
    }
    out
}

#[no_mangle]
pub static canopus_module_descriptor: ModuleDescriptorV1 = ModuleDescriptorV1 {
    struct_size: core::mem::size_of::<ModuleDescriptorV1>() as u32,
    abi_major: ABI_MAJOR,
    abi_minor: ABI_MINOR,
    flags: FLAG_HAS_NATIVE_APP | FLAG_REGISTERS_LAUNCHER_ENTRY | FLAG_APP_UNREGISTER_REBOOT_REQUIRED,
    module_id: pack(b"nespro"),
    module_version: pack(MODULE_VERSION),
    build_id: pack(BUILD_ID),
    target_id: pack(env!("CANOPUS_TARGET_ID").as_bytes()),
    prepare: Some(canopus_mod_prepare),
    activate: Some(activate),
    deactivate: Some(deactivate),
    stop: Some(canopus_mod_stop),
    query: Some(query),
    publish_native_app: None,
    publish_native_app_stage: Some(publish_native_app_stage),
};

#[panic_handler]
fn panic(_info: &core::panic::PanicInfo) -> ! {
    // Never return into the firmware: record the fault, then park so the
    // watchdog resets the device instead of hanging the UI task.
    unsafe { log_info(ctx(), b"nespro panic\0") };
    loop {
        core::hint::spin_loop();
    }
}
