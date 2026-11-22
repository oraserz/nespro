//! The running game: cartridge, core, joypad bits, save states.
//!
//! Everything that outlives a screen lives here, and nothing here touches LVGL:
//! the frame pump (`lib.rs`) asks for a joypad word once per emulated frame and
//! the screens ask for a save or a load. That split is what keeps the 6502 off
//! the UI thread's object tree and makes the "destroy the task, keep the
//! module" rule of the lifecycle implementable in one place.
//!
//! # Ownership
//!
//! One `qnes_emu` at a time. `start` creates (or reuses) it, loads a cartridge
//! and leaves it ready for the pump; `stop` writes the automatic state, frees
//! the core and drops the 64 KiB serialisation buffer. The module-level
//! allocations — the presentation framebuffer, the palette LUT — are *not*
//! touched here, so a closed app never fragments the heap it will need when it
//! is opened again.
//!
//! # Input on a single-touch panel
//!
//! The panel reports one point, so a finger cannot hold "right" and tap "A" at
//! the same time: the jump press lifts the direction. `latch` keeps the last
//! direction alive after the finger leaves it, and a second tap on the same
//! arrow releases the latch — hold right to run, tap A to jump, tap right again
//! to stop. It is off by default because it *is* a behaviour change, and the
//! settings screen exposes it.

use core::sync::atomic::{AtomicPtr, AtomicU8, AtomicU32, Ordering};

use canopus_abi::ContextV1;

use crate::qnes_ffi;
use crate::store;

// NES joypad bits, as `qnes.h` defines them.
pub const KEY_A: u8 = 0x01;
pub const KEY_B: u8 = 0x02;
pub const KEY_SELECT: u8 = 0x04;
pub const KEY_START: u8 = 0x08;
pub const KEY_UP: u8 = 0x10;
pub const KEY_DOWN: u8 = 0x20;
pub const KEY_LEFT: u8 = 0x40;
pub const KEY_RIGHT: u8 = 0x80;
const KEYS_DIR: u8 = KEY_UP | KEY_DOWN | KEY_LEFT | KEY_RIGHT;

// ---------------------------------------------------------------------------
// State
// ---------------------------------------------------------------------------

static EMU: AtomicPtr<qnes_ffi::QnesEmu> = AtomicPtr::new(core::ptr::null_mut());
/// Set once a cartridge is in `EMU`. Without it the pump would treat a created
/// but empty core as a runnable game.
static LOADED: AtomicU8 = AtomicU8::new(0);
/// Set once the allocator hooks and the log sink are installed.
static CORE_READY: AtomicU8 = AtomicU8::new(0);

static RUNNING: AtomicU8 = AtomicU8::new(0);
static PAUSED: AtomicU8 = AtomicU8::new(0);
/// Bits physically held by the panel right now.
static KEYS: AtomicU8 = AtomicU8::new(0);
/// Direction kept pressed after its finger left (see the module comment).
static LATCH: AtomicU8 = AtomicU8::new(0);
static LATCH_ON: AtomicU8 = AtomicU8::new(0);

static ROM_INDEX: AtomicU8 = AtomicU8::new(0xFF);
static SIGNATURE: AtomicU32 = AtomicU32::new(0);
static NAME_LEN: AtomicU8 = AtomicU8::new(0);
static mut NAME: [u8; 64] = [0; 64];

// ---------------------------------------------------------------------------
// Queries used by the pump and the screens
// ---------------------------------------------------------------------------

pub fn running() -> bool {
    RUNNING.load(Ordering::Acquire) != 0
}

pub fn paused() -> bool {
    PAUSED.load(Ordering::Acquire) != 0
}

pub fn set_paused(paused: bool) {
    PAUSED.store(paused as u8, Ordering::Release);
    if paused {
        // Nothing is held while the pad is hidden behind the tools overlay, and
        // a latched direction would otherwise resume on its own when the game
        // comes back.
        release_all();
    }
}

pub fn emu() -> *mut qnes_ffi::QnesEmu {
    EMU.load(Ordering::Acquire)
}

/// File name of the cartridge in the core, empty when nothing is loaded.
pub fn name() -> &'static [u8] {
    unsafe { &(&*core::ptr::addr_of!(NAME))[..NAME_LEN.load(Ordering::Acquire) as usize] }
}

pub fn rom_index() -> Option<u8> {
    let index = ROM_INDEX.load(Ordering::Acquire);
    if index == 0xFF {
        None
    } else {
        Some(index)
    }
}

pub fn signature() -> u32 {
    SIGNATURE.load(Ordering::Acquire)
}

pub fn game_dir() -> Option<store::GameDir> {
    if !running() || name().is_empty() {
        return None;
    }
    Some(store::game_dir(name()))
}

/// QuickNES's frame buffer and row stride, or a null pointer when no cartridge
/// is loaded. Allocated once inside `qnes_create` and never moved, which is
/// what lets the GPU read it directly.
pub fn frame_source() -> (*const u8, usize) {
    let emu = EMU.load(Ordering::Acquire);
    if emu.is_null() || LOADED.load(Ordering::Acquire) == 0 {
        return (core::ptr::null(), 0);
    }
    let pixels = unsafe { qnes_ffi::qnes_frame_pixels(emu) };
    let pitch = unsafe { qnes_ffi::qnes_frame_pitch(emu) } as usize;
    if pixels.is_null() || pitch < crate::nes_frame::NES_WIDTH {
        return (core::ptr::null(), 0);
    }
    (pixels, pitch)
}

// ---------------------------------------------------------------------------
// Core lifecycle
// ---------------------------------------------------------------------------

/// Installs the allocator hooks once, then creates the core if needed.
///
/// The hooks must be installed before the first `qnes_create`: QuickNES's C++
/// `new` lands in them, and without them it would call the firmware's `malloc`
/// through the C library, outside the module's accounting.
unsafe fn ensure_core(c: *const ContextV1) -> bool {
    if CORE_READY.load(Ordering::Acquire) == 0 {
        let ops = qnes_ffi::QnesAllocOps {
            alloc: Some(crate::qnes_alloc),
            realloc: Some(crate::qnes_realloc),
            free: Some(crate::qnes_free),
        };
        unsafe {
            qnes_ffi::qnes_set_alloc_ops(&ops);
            qnes_ffi::qnes_set_heap_check(Some(crate::qnes_heap_check));
            qnes_ffi::qnes_set_log(Some(crate::qnes_log));
        }
        CORE_READY.store(1, Ordering::Release);
    }
    if !EMU.load(Ordering::Acquire).is_null() {
        return true;
    }
    let emu = unsafe { qnes_ffi::qnes_create() };
    if emu.is_null() {
        unsafe { crate::log_info(c, b"nespro core create failed\0") };
        return false;
    }
    EMU.store(emu, Ordering::Release);
    true
}

/// Reads, validates and loads a cartridge, then leaves the core at reset.
///
/// The ROM is checked before the core sees it (`store::validate_ines`), which
/// is what turns "load rejected" into a message about the actual file: wrong
/// magic, truncated copy, or a mapper this core cannot run.
pub unsafe fn start(c: *const ContextV1, index: u8) -> Result<(), &'static str> {
    if running() {
        // Starting another cartridge replaces the current one; leaving the old
        // core loaded would double the heap it holds.
        unsafe { stop(c) };
    }
    // Outside the gate on purpose: `stop` takes it itself, and nesting would
    // let the inner call reopen the gate while the outer one still needs it.
    crate::core_exclusive(|| unsafe { start_locked(c, index) })
}

unsafe fn start_locked(c: *const ContextV1, index: u8) -> Result<(), &'static str> {
    let Some(bytes) = (unsafe { store::read_rom(c, index) }) else {
        return Err("游戏文件读不到");
    };
    let info = store::validate_ines(&bytes)?;
    if !unsafe { ensure_core(c) } {
        return Err("内存不足，无法启动");
    }
    let emu = EMU.load(Ordering::Acquire);
    if emu.is_null() {
        return Err("无法启动游戏");
    }
    let rc = unsafe { qnes_ffi::qnes_load_ines(emu, bytes.as_ptr(), bytes.len()) };
    // `bytes` is only borrowed: QuickNES copies PRG and CHR into its own
    // cartridge object, so the 4 MiB-bounded read does not have to stay alive.
    drop(bytes);
    if rc != 0 {
        unsafe { LOADED.store(0, Ordering::Release) };
        return Err(if info.mapper == 0 {
            "这个游戏文件损坏了"
        } else {
            "暂不支持这个游戏"
        });
    }
    unsafe { qnes_ffi::qnes_reset(emu) };

    let Some(rom) = store::rom(index) else {
        return Err("游戏库已变化，请重新打开");
    };
    let name_len = rom.name().len().min(63);
    unsafe {
        let target = &mut *core::ptr::addr_of_mut!(NAME);
        target.fill(0);
        target[..name_len].copy_from_slice(&rom.name()[..name_len]);
    }
    NAME_LEN.store(name_len as u8, Ordering::Release);
    ROM_INDEX.store(index, Ordering::Release);
    SIGNATURE.store(unsafe { store::rom_signature(c, index) }.unwrap_or(0), Ordering::Release);
    LOADED.store(1, Ordering::Release);
    RUNNING.store(1, Ordering::Release);
    PAUSED.store(0, Ordering::Release);
    KEYS.store(0, Ordering::Release);
    LATCH.store(0, Ordering::Release);
    LATCH_ON.store(unsafe { store::latch_enabled(c) } as u8, Ordering::Release);
    unsafe { store::set_last_rom(c, name()) };
    unsafe { crate::start_runtime(c) };
    unsafe { crate::log_text(c, b"nespro start ", name()) };
    Ok(())
}

/// Writes one state to `saves/<game>/<slot>.sav`.
///
/// Runs on the UI task, so the frame pump is held off the core for the
/// duration: serialising a machine while a tick is stepping it produces a
/// half-written state at best.
pub unsafe fn save_slot(c: *const ContextV1, slot: u8) -> Result<u32, &'static str> {
    crate::core_exclusive(|| unsafe { save_slot_locked(c, slot) })
}

unsafe fn save_slot_locked(c: *const ContextV1, slot: u8) -> Result<u32, &'static str> {
    if !running() {
        return Err("游戏没有在运行");
    }
    let emu = EMU.load(Ordering::Acquire);
    let buffer = unsafe { store::state_buffer() };
    if emu.is_null() || buffer.is_null() {
        return Err("内存不足，无法存档");
    }
    let len = unsafe { qnes_ffi::qnes_save_state(emu, buffer, store::STATE_MAX) };
    if len <= 0 {
        return Err("存档没能写出来");
    }
    let Some(game) = game_dir() else {
        return Err("存档位置不可用");
    };
    let payload = unsafe { core::slice::from_raw_parts(buffer, len as usize) };
    match unsafe { store::write_save(c, &game, slot, payload, signature()) } {
        Ok(bytes) => Ok(bytes),
        Err(_) => Err("写入存档失败"),
    }
}

/// Restores a state. The core refuses one that was not produced by this
/// cartridge, and the file header is checked before that (`store::read_save`).
pub unsafe fn load_slot(c: *const ContextV1, slot: u8) -> Result<u32, &'static str> {
    crate::core_exclusive(|| unsafe { load_slot_locked(c, slot) })
}

unsafe fn load_slot_locked(c: *const ContextV1, slot: u8) -> Result<u32, &'static str> {
    if !running() {
        return Err("游戏没有在运行");
    }
    let emu = EMU.load(Ordering::Acquire);
    let buffer = unsafe { store::state_buffer() };
    if emu.is_null() || buffer.is_null() {
        return Err("内存不足，无法读档");
    }
    let Some(game) = game_dir() else {
        return Err("存档位置不可用");
    };
    let out = unsafe { core::slice::from_raw_parts_mut(buffer, store::STATE_MAX) };
    let len = match unsafe { store::read_save(c, &game, slot, out, signature()) } {
        Ok(len) => len,
        Err(-22) => return Err("这个存档不属于当前游戏"),
        Err(_) => return Err("存档不存在或已损坏"),
    };
    if unsafe { qnes_ffi::qnes_load_state(emu, buffer, len) } != 0 {
        return Err("这个存档读不出来");
    }
    Ok(len as u32)
}

/// Leaves the game: automatic state first, then the core.
///
/// The automatic state is what makes the home screen's "continue" card honest,
/// so it is written before anything is freed and the user can turn it off in
/// settings. A failure here is logged, never surfaced: the user is leaving.
pub unsafe fn stop(c: *const ContextV1) {
    unsafe { teardown(c, true) };
}

/// Drops the core without writing the automatic state.
///
/// Used when a cartridge was just started but the state the user asked for
/// could not be restored: writing "the game at frame 0" over the automatic
/// state would silently throw away the position they were trying to continue.
pub unsafe fn discard(c: *const ContextV1) {
    unsafe { teardown(c, false) };
}

/// Frees the core without touching the filesystem or the context.
///
/// This is the only teardown `canopus_mod_stop` may use. Writing a save on the
/// unload path means a blocking FS call while the module is being torn down,
/// which is exactly the "lifecycle" failure that made closing the app hang.
pub unsafe fn discard_without_state() {
    unsafe {
        crate::core_exclusive(|| unsafe { teardown_locked(core::ptr::null(), false) })
    };
}

unsafe fn teardown(c: *const ContextV1, autosave: bool) {
    // One gate around both the (optional) save and the destroy: the pump must
    // neither serialise nor run a frame while the core is being freed.
    crate::core_exclusive(|| unsafe { teardown_locked(c, autosave) });
}

unsafe fn teardown_locked(c: *const ContextV1, autosave: bool) {
    if autosave && running() && unsafe { store::save_on_exit(c) } {
        if (unsafe { save_slot_locked(c, store::SLOT_AUTO) }).is_err() {
            unsafe { crate::log_info(c, b"nespro autosave failed\0") };
        }
    }
    let emu = EMU.swap(core::ptr::null_mut(), Ordering::AcqRel);
    LOADED.store(0, Ordering::Release);
    RUNNING.store(0, Ordering::Release);
    PAUSED.store(0, Ordering::Release);
    KEYS.store(0, Ordering::Release);
    LATCH.store(0, Ordering::Release);
    ROM_INDEX.store(0xFF, Ordering::Release);
    SIGNATURE.store(0, Ordering::Release);
    NAME_LEN.store(0, Ordering::Release);
    if !emu.is_null() {
        unsafe { qnes_ffi::qnes_destroy(emu) };
    }
    unsafe { store::release_state_buffer() };
}

// ---------------------------------------------------------------------------
// Joypad
// ---------------------------------------------------------------------------

pub fn set_latch(on: bool) {
    LATCH_ON.store(on as u8, Ordering::Release);
    if !on {
        LATCH.store(0, Ordering::Release);
    }
}

pub fn press(key: u8) {
    let mut real = KEYS.load(Ordering::Acquire);
    if key & KEYS_DIR != 0 {
        if LATCH_ON.load(Ordering::Acquire) != 0 {
            // Tapping the latched arrow again is how a single finger stops.
            if LATCH.load(Ordering::Acquire) == key && real & KEYS_DIR == 0 {
                LATCH.store(0, Ordering::Release);
            } else {
                LATCH.store(key, Ordering::Release);
            }
        }
        // A press replaces any other direction: the panel could not hold both.
        real = (real & !KEYS_DIR) | key;
    } else {
        real |= key;
    }
    KEYS.store(real, Ordering::Release);
}

pub fn release(key: u8) {
    let real = KEYS.load(Ordering::Acquire) & !key;
    KEYS.store(real, Ordering::Release);
}

pub fn release_all() {
    KEYS.store(0, Ordering::Release);
    LATCH.store(0, Ordering::Release);
}

/// The word handed to `qnes_run_frame` (NES bit order).
pub fn joypad() -> i32 {
    (KEYS.load(Ordering::Relaxed) | LATCH.load(Ordering::Relaxed)) as i32
}
