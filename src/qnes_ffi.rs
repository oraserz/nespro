//! FFI bindings for the QuickNES port (see `port/include/qnes.h`).
//!
//! The C ABI is deliberately narrow: create/destroy, load, one frame, and
//! read-only accessors to the frame, and the state serialiser the tools page
//! uses. Audio is absent: this port does not implement it.

use core::ffi::{c_char, c_int, c_short, c_uchar, c_ulong};

/// Opaque emulator handle owned by the C side.
pub enum QnesEmu {}

#[repr(C)]
pub struct QnesAllocOps {
    pub alloc: Option<unsafe extern "C" fn(size: usize) -> *mut core::ffi::c_void>,
    pub realloc:
        Option<unsafe extern "C" fn(ptr: *mut core::ffi::c_void, size: usize) -> *mut core::ffi::c_void>,
    pub free: Option<unsafe extern "C" fn(ptr: *mut core::ffi::c_void)>,
}

extern "C" {
    pub fn qnes_set_alloc_ops(ops: *const QnesAllocOps);
    pub fn qnes_set_heap_check(check: Option<unsafe extern "C" fn(size: usize) -> c_int>);
    pub fn qnes_set_log(log: Option<unsafe extern "C" fn(message: *const c_char)>);

    pub fn qnes_create() -> *mut QnesEmu;
    pub fn qnes_destroy(emu: *mut QnesEmu);
    pub fn qnes_load_ines(emu: *mut QnesEmu, data: *const c_uchar, size: usize) -> c_int;
    pub fn qnes_reset(emu: *mut QnesEmu);
    pub fn qnes_run_frame(emu: *mut QnesEmu, joypad: c_int, render: c_int) -> c_int;

    /// Serialises the emulator into `buffer`; returns the byte count or < 0.
    pub fn qnes_save_state(emu: *mut QnesEmu, buffer: *mut u8, capacity: usize) -> c_int;
    /// Restores a state produced by `qnes_save_state`; 0 on success.
    pub fn qnes_load_state(emu: *mut QnesEmu, data: *const u8, size: usize) -> c_int;

    pub fn qnes_frame_pixels(emu: *const QnesEmu) -> *const c_uchar;
    pub fn qnes_frame_pitch(emu: *const QnesEmu) -> core::ffi::c_long;
    pub fn qnes_frame_palette(emu: *const QnesEmu) -> *const c_short;

    pub fn qnes_color_table() -> *const c_uchar;

    pub fn qnes_error_count(emu: *const QnesEmu) -> c_ulong;
    pub fn qnes_mem_stats(live: *mut c_ulong, peak: *mut c_ulong, blocks: *mut c_ulong);
}
