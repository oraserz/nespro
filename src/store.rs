//! Everything nespro keeps on disk, and the one place that decides where.
//!
//! # Layout
//!
//! All paths are relative: the FS service resolves them inside the module's
//! private directory (`/data/canopus/m.nespro/`) and refuses a `..` that
//! would escape it, so the module never spells the absolute path out.
//!
//! ```text
//! m.nespro/
//! ├── roms/                 the user's ROM files, and the list that defines them
//! │   ├── index.txt         one file name per line; this *is* the library
//! │   └── <name>.nes
//! ├── saves/                one directory per game, so a state can never land
//! │   └── <game>/           next to another game's states
//! │       ├── auto.sav      written when the game is left
//! │       ├── quick.sav     "quick save" button
//! │       └── 1.sav .. 5.sav
//! └── perf.txt              fallback only: the report goes to /data/offlinelog
//! ```
//!
//! The ROM list is a file rather than a directory listing because 043's
//! `opendir` is a restricted symbol and always returns null. The external
//! syncer writes both the ROM files and `index.txt`; the module only reads
//! them. Save slots are per-game directories, and the module identifier never
//! appears in a path the module builds itself.
//!
//! # Save file
//!
//! ```text
//! 0x00  "QNSS"          magic
//! 0x04  version u32     format revision
//! 0x08  rom id u32      signature of the ROM the state was taken from
//! 0x0C  payload len u32
//! 0x10  payload         QuickNES's own Nes_State block file
//! ```
//!
//! The ROM signature is what makes a slot safe to offer: two different files
//! can sanitise to the same directory name, and a state restored into another
//! cartridge is corruption rather than a wrong picture.

use alloc::vec::Vec;
use core::ffi::{c_char, c_void};
use core::sync::atomic::{AtomicPtr, AtomicU8, Ordering};

use canopus_abi::{
    CanopusContext, CanopusFsDirent, CanopusFsObj, CanopusFsStat, ContextV1, FS_CREATE, FS_READ,
    FS_TRUNC, FS_WRITE,
};
use canopus_target_private::{get_errno, nuttx_close, nuttx_open, nuttx_read, O_RDONLY};

/// Open flags for a file this module writes from scratch.
///
/// These are Canopus flags, not POSIX ones: `FS_WRITE` on its own does not
/// create the file, so opening a path that did not exist yet fails with ENOENT.
/// Saves and the index template both use `WRITE_CREATE`.
pub const WRITE_CREATE: u32 = FS_WRITE | FS_CREATE | FS_TRUNC;

/// Absolute path of the private directory.
///
/// Relative names only work through `ctx->fs`: the service is the thing that
/// inserts `/data/canopus/m.<id>/` in front of them. A raw firmware call knows
/// nothing about the calling module, so `nuttx_open("roms/index.txt")` resolves
/// against the task's working directory — which the Supervisor never `chdir`s
/// to the module, so it is `/` — and returns ENOENT for a file that is sitting
/// right there. That is why the library said "roms/index.txt 不在" while the
/// file was on the device and readable over MTP.
///
/// The rule is: `ctx->fs` resolves relative names below the module directory;
/// raw firmware calls and LVGL need an absolute path. Everything that reads
/// through `nuttx_open` therefore prepends this root. The literal is the module
/// id from `Canopus.toml` / the descriptor in `lib.rs`; there is no way to ask
/// the firmware for it without reading a possibly absent FS tail field.
const ROOT: &[u8] = b"/data/canopus/m.nespro";

/// Absolute private directory, for the log line.
pub fn root_path() -> &'static [u8] {
    ROOT
}

/// Directory holding the ROM files.
pub const DIR_ROMS: &str = "roms";
/// Directory holding the per-game state directories.
pub const DIR_SAVES: &str = "saves";

/// Largest ROM this module will load.
///
/// The read buffer and the core's copy of PRG+CHR both live on the firmware
/// heap at the same time, so the peak is about twice the file. 1 MiB covers
/// every licensed cartridge (the largest are just under 1 MiB) and keeps that
/// peak inside what the watch heap can serve in one piece.
pub const MAX_ROM_BYTES: u32 = 1024 * 1024;

/// Bounded so the library screen never has to allocate a growing list, and so
/// one huge `roms/` directory cannot stall the UI.
pub const MAX_ROMS: usize = 48;

/// Slot identifiers. `0` is the implicit "continue" state; `1..=5` are the
/// numbered slots the tools page shows; `6` is the quick-save button's slot.
pub const SLOT_AUTO: u8 = 0;
pub const SLOT_QUICK: u8 = 6;
pub const SLOT_COUNT: u8 = 5;

// ---------------------------------------------------------------------------
// ROM table
// ---------------------------------------------------------------------------

pub struct Rom {
    name: [u8; 64],
    name_len: u8,
    size: u32,
}

impl Rom {
    const EMPTY: Rom = Rom { name: [0; 64], name_len: 0, size: 0 };

    pub fn name(&self) -> &[u8] {
        &self.name[..self.name_len as usize]
    }

    pub fn size_bytes(&self) -> u32 {
        self.size
    }

    /// File name without its `.nes` suffix, as the UI shows it.
    pub fn display(&self) -> &[u8] {
        let name = self.name();
        if name.len() > 4 {
            &name[..name.len() - 4]
        } else {
            name
        }
    }
}

static mut ROMS: [Rom; MAX_ROMS] = [Rom::EMPTY; MAX_ROMS];
static ROM_COUNT: AtomicU8 = AtomicU8::new(0);
/// Set when `roms/` could not be opened at all, so the library can explain
/// itself instead of showing an empty list that looks like "nothing synced".
static SCAN_FAILED: AtomicU8 = AtomicU8::new(0);

pub fn rom_count() -> u8 {
    ROM_COUNT.load(Ordering::Relaxed)
}

pub fn rom(index: u8) -> Option<&'static Rom> {
    if index >= rom_count() {
        return None;
    }
    unsafe { (&*core::ptr::addr_of!(ROMS)).get(index as usize) }
}

pub fn scan_failed() -> bool {
    SCAN_FAILED.load(Ordering::Relaxed) != 0
}

/// Index of a ROM by file name (the config stores names, not indexes).
pub fn index_of(name: &[u8]) -> Option<u8> {
    for i in 0..rom_count() {
        let Some(rom) = rom(i) else { continue };
        if rom.name() == name {
            return Some(i);
        }
    }
    None
}

// ---------------------------------------------------------------------------
// FS plumbing
// ---------------------------------------------------------------------------

/// A path buffer that keeps its bytes alive for the duration of a call.
///
/// Returning `(buffer, pointer)` from a helper would be a dangling pointer the
/// moment the tuple is moved, so the buffer owns the pointer instead.
#[derive(Clone, Copy)]
pub struct CPath<const N: usize> {
    buf: [u8; N],
    len: usize,
}

impl<const N: usize> CPath<N> {
    pub fn new() -> Self {
        CPath { buf: [0; N], len: 0 }
    }

    pub fn push(&mut self, part: &[u8]) -> &mut Self {
        let take = part.len().min(N - 1 - self.len);
        self.buf[self.len..self.len + take].copy_from_slice(&part[..take]);
        self.len += take;
        self.buf[self.len] = 0;
        self
    }

    pub fn push_str(&mut self, part: &str) -> &mut Self {
        self.push(part.as_bytes())
    }

    pub fn ptr(&self) -> *const c_char {
        self.buf.as_ptr() as *const c_char
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.buf[..self.len]
    }

    pub fn as_str(&self) -> Option<&str> {
        core::str::from_utf8(self.as_bytes()).ok()
    }
}

unsafe fn fs(c: *const ContextV1) -> Option<&'static CanopusFsObj> {
    let ctx = unsafe { (c as *const CanopusContext).as_ref() }?;
    unsafe { ctx.fs.as_ref() }
}

/// Reads `roms/index.txt` and records which mechanism answered.
///
/// VFS first because it can tell "empty" from "missing" and "short" from
/// "complete"; the service second because it is the one that knows how to
/// resolve the relative name if the raw call is ever refused.
unsafe fn read_index(c: *const ContextV1, out: &mut [u8]) -> Option<usize> {
    INDEX_ERR.store(0, Ordering::Relaxed);
    if let Some(n) = read_vfs(DIR_INDEX.as_bytes(), out) {
        INDEX_SRC.store(SRC_VFS, Ordering::Relaxed);
        return Some(n);
    }
    if let Some(n) = unsafe { read_service(c, DIR_INDEX.as_bytes(), out) } {
        INDEX_SRC.store(SRC_SERVICE, Ordering::Relaxed);
        return Some(n);
    }
    INDEX_SRC.store(SRC_NONE, Ordering::Relaxed);
    None
}

/// Rewrites `roms/index.txt` without the entries whose file is not there.
///
/// Reachable only from the empty-library screen, where an entry that does not
/// resolve is the problem the user is already reading about. Comments and
/// blank lines are dropped along with it: the file this module writes is a list
/// of names, and keeping prose around after a clean-up makes the next hand
/// edit harder, not easier.
pub unsafe fn prune_index(c: *const ContextV1) -> bool {
    let Some(fs) = (unsafe { fs(c) }) else {
        return false;
    };
    let read = match unsafe { read_index(c, &mut *core::ptr::addr_of_mut!(INDEX_BUF)) } {
        Some(n) => n,
        None => return false,
    };
    if read == 0 {
        return false;
    }
    let input = unsafe { &*core::ptr::addr_of!(INDEX_BUF) };
    let out = unsafe { &mut *core::ptr::addr_of_mut!(INDEX_OUT) };
    let mut n = 0usize;
    for raw in input[..read].split(|b| *b == b'\n') {
        let line = trim(raw);
        if line.is_empty() || line[0] == b'#' || line.len() > 63 || !ends_with_nes(line) {
            continue;
        }
        let mut file = CPath::<96>::new();
        file.push_str(DIR_ROMS).push(b"/").push(line);
        let mut stat = CanopusFsStat { size: 0, is_dir: 0, _pad: [0; 3], mtime: 0 };
        if unsafe { (fs.stat)(c, file.ptr(), &mut stat) } != 0 || stat.size == 0 {
            continue;
        }
        if n + line.len() + 1 > INDEX_MAX {
            break;
        }
        out[n..n + line.len()].copy_from_slice(line);
        n += line.len();
        out[n] = b'\n';
        n += 1;
    }
    let mut path = CPath::<32>::new();
    path.push_str(DIR_INDEX);
    unsafe { write_file(c, &path, &out[..n]) }
}

/// Creates `roms/` and `saves/` if they are not there.
///
/// Two things make this more than a `mkdir`: the module's private directory is
/// created by the Supervisor on its *first write* rather than at install, and
/// `mkdir` only creates one level. So a failed `mkdir` is retried after a probe
/// write, which is what brings `/data/canopus/m.nespro/` into existence on a
/// fresh device. `mkdir` on an existing directory fails harmlessly.
pub unsafe fn ensure_layout(c: *const ContextV1) {
    let Some(fs) = (unsafe { fs(c) }) else {
        return;
    };
    for dir in [DIR_ROMS, DIR_SAVES] {
        let mut path = CPath::<32>::new();
        path.push_str(dir);
        if unsafe { (fs.mkdir)(c, path.ptr()) } == 0 {
            continue;
        }
        // The parent may not exist yet; one root-level write creates it. The
        // probe goes through `write_file` because that is the call which
        // actually creates a file — the service's `write_all` may not.
        let mut probe = CPath::<16>::new();
        probe.push_str(".layout");
        if unsafe { write_file(c, &probe, b"1") } {
            unsafe { (fs.remove)(c, probe.ptr()) };
            unsafe { (fs.mkdir)(c, path.ptr()) };
        }
    }
}

/// Name of the list the app reads when the firmware has no directory service.
///
/// 043's `opendir`/`readdir` are `restricted` symbols: `target_config.rs`
/// refuses to emit `CANOPUS_SUP_NUTTX_OPENDIR`, so `svc_fs_opendir` returns
/// null for every path and the module can never enumerate `roms/`. The library
/// therefore reads a plain text list instead. One file name per line, `#`
/// comments and blank lines ignored — see AGENTS.md §4.1.
pub const DIR_INDEX: &str = "roms/index.txt";

/// Bounded so the parse buffer is a static, not a stack array.
const INDEX_MAX: usize = 4096;

static mut INDEX_BUF: [u8; INDEX_MAX] = [0; INDEX_MAX];
static INDEX_MISSING: AtomicU8 = AtomicU8::new(0);
/// Lines in `roms/index.txt` that name a `.nes` file (comments excluded).
static INDEX_LINES: AtomicU8 = AtomicU8::new(0);
/// Of those, how many do not exist in `roms/` or are unusable.
///
/// A list whose files are all missing is the interesting case: the file was
/// written, the app still shows an empty library, and without this number the
/// two are indistinguishable from "the list was never read at all".
static INDEX_DEAD: AtomicU8 = AtomicU8::new(0);
/// Scratch for rewriting the list; separate from `INDEX_BUF` because the input
/// and the output are alive at the same time.
static mut INDEX_OUT: [u8; INDEX_MAX] = [0; INDEX_MAX];

/// True when neither `opendir` nor `roms/index.txt` produced anything.
pub fn index_missing() -> bool {
    INDEX_MISSING.load(Ordering::Relaxed) != 0
}

/// Entries the list named, and how many of them could not be used.
pub fn index_stats() -> (u8, u8) {
    (
        INDEX_LINES.load(Ordering::Relaxed),
        INDEX_DEAD.load(Ordering::Relaxed),
    )
}

fn ends_with_nes(name: &[u8]) -> bool {
    name.len() >= 5 && name[name.len() - 4..].eq_ignore_ascii_case(b".nes")
}

fn nul_len(name: &[u8; 64]) -> usize {
    name.iter().position(|&b| b == 0).unwrap_or(64)
}

/// Where the last `roms/index.txt` read came from, and what the VFS said.
///
/// Both are printed by `log_scan`: "the file is there and the app does not see
/// it" has two very different causes (wrong path, or a read that was refused)
/// and one screen cannot tell them apart, but these two numbers can.
static INDEX_SRC: AtomicU8 = AtomicU8::new(SRC_NONE);
static INDEX_ERR: AtomicU8 = AtomicU8::new(0);

pub const SRC_NONE: u8 = 0;
pub const SRC_VFS: u8 = 1;
pub const SRC_SERVICE: u8 = 2;

/// `(source, errno)` of the last index read.
pub fn index_source() -> (u8, u8) {
    (
        INDEX_SRC.load(Ordering::Relaxed),
        INDEX_ERR.load(Ordering::Relaxed),
    )
}

/// Maps a failed return value to the errno the log prints.
///
/// These firmware wrappers return the negated errno rather than `-1`, so the
/// value is normally already the answer; `get_errno` is only the fallback for a
/// call that reports a bare `-1`.
fn errno_of(rc: i32) -> u8 {
    let mut e = -rc;
    if e <= 0 {
        e = unsafe { get_errno() };
    }
    let e = if e < 0 { -e } else { e };
    if e > 255 {
        255
    } else {
        e as u8
    }
}

/// Reads a whole file through the VFS, not the FS service's `read_all`.
///
/// `read_all` takes a `max_size` and reports only a byte count, so a file that
/// is short, empty or absent all look the same from the outside. The VFS loop
/// distinguishes them (`nuttx_open` + `nuttx_read`), which is why it is the
/// one trusted here for a file the user edits by hand.
///
/// `rel` is relative to the private directory; the absolute prefix is added
/// here because this call does not go through the service (see `ROOT`).
fn read_vfs(rel: &[u8], out: &mut [u8]) -> Option<usize> {
    let mut full = CPath::<160>::new();
    full.push(ROOT).push(b"/").push(rel);
    let fd = unsafe { nuttx_open(full.ptr() as *const u8, O_RDONLY) };
    if fd < 0 {
        INDEX_ERR.store(errno_of(fd), Ordering::Relaxed);
        return None;
    }
    let mut n = 0usize;
    loop {
        if n == out.len() {
            break;
        }
        let rc = unsafe {
            nuttx_read(
                fd,
                out[n..].as_mut_ptr() as *mut c_void,
                (out.len() - n) as u32,
            )
        };
        if rc < 0 {
            INDEX_ERR.store(errno_of(rc), Ordering::Relaxed);
            let _ = unsafe { nuttx_close(fd) };
            return None;
        }
        if rc == 0 {
            break;
        }
        n += rc as usize;
    }
    let _ = unsafe { nuttx_close(fd) };
    Some(n)
}

/// Second opinion for the same file through `ctx->fs`, which *does* resolve a
/// relative name.
///
/// Only a fallback: `read_all` cannot tell an empty file from a missing one and
/// a short read looks like a complete one, so it is not what the list is read
/// with. It is here so that a firmware where the raw call is refused still gets
/// a library instead of an empty screen.
unsafe fn read_service(c: *const ContextV1, rel: &[u8], out: &mut [u8]) -> Option<usize> {
    let fs = unsafe { fs(c) }?;
    let mut path = CPath::<96>::new();
    path.push(rel);
    let mut stat = CanopusFsStat { size: 0, is_dir: 0, _pad: [0; 3], mtime: 0 };
    if unsafe { (fs.stat)(c, path.ptr(), &mut stat) } != 0 || stat.is_dir != 0 || stat.size == 0 {
        return None;
    }
    let want = (stat.size as usize).min(out.len());
    let rc = unsafe {
        (fs.read_all)(c, path.ptr(), out.as_mut_ptr() as *mut c_void, want as u32)
    };
    if rc <= 0 {
        return None;
    }
    Some(rc as usize)
}

/// Reads `roms/index.txt` into the table, skipping lines whose file is gone.
///
/// A line is accepted only if `stat` succeeds and the size is sane: the user
/// edits this file by hand, so a stale or misspelled entry must not break the
/// whole library. Sorting is the same case-insensitive order the readdir path
/// uses, so the list does not jump around between the two sources.
///
/// `INDEX_LINES` / `INDEX_DEAD` are what the library screen turns into a
/// sentence. "List has 3 names, none of them found in roms/" and "no list at
/// all" need different advice, and one screen cannot tell them apart by count
/// alone.
unsafe fn scan_index(c: *const ContextV1, fs: &CanopusFsObj) -> u8 {
    INDEX_MISSING.store(0, Ordering::Relaxed);
    INDEX_LINES.store(0, Ordering::Relaxed);
    INDEX_DEAD.store(0, Ordering::Relaxed);
    let buf = unsafe { &mut *core::ptr::addr_of_mut!(INDEX_BUF) };
    let read = match unsafe { read_index(c, buf) } {
        Some(n) => n,
        None => {
            INDEX_MISSING.store(1, Ordering::Relaxed);
            return 0;
        }
    };
    if read == 0 {
        // An empty file is as good as none: it cannot name a single ROM.
        INDEX_MISSING.store(1, Ordering::Relaxed);
        return 0;
    }
    let text = &buf[..read];
    let table = unsafe { &mut *core::ptr::addr_of_mut!(ROMS) };
    let mut count = 0usize;
    for raw in text.split(|b| *b == b'\n') {
        let line = trim(raw);
        if line.is_empty() || line[0] == b'#' || line.len() > 63 || !ends_with_nes(line) {
            continue;
        }
        if count == MAX_ROMS {
            break;
        }
        INDEX_LINES.fetch_add(1, Ordering::Relaxed);
        let mut file = CPath::<96>::new();
        file.push_str(DIR_ROMS).push(b"/").push(line);
        let mut stat = CanopusFsStat { size: 0, is_dir: 0, _pad: [0; 3], mtime: 0 };
        if unsafe { (fs.stat)(c, file.ptr(), &mut stat) } != 0 {
            INDEX_DEAD.fetch_add(1, Ordering::Relaxed);
            continue;
        }
        if stat.is_dir != 0 || stat.size == 0 || stat.size > MAX_ROM_BYTES {
            INDEX_DEAD.fetch_add(1, Ordering::Relaxed);
            continue;
        }
        let mut name = [0u8; 64];
        name[..line.len()].copy_from_slice(line);
        table[count] = Rom { name, name_len: line.len() as u8, size: stat.size };
        count += 1;
    }
    finish_scan(count)
}

/// Writes a whole file, creating it if needed and truncating what was there.
///
/// Deliberately not the service's `write_all`: the open flags are what make a
/// missing file appear at all (`FS_WRITE` alone does not create), and a short
/// write has to be retried instead of dropping the tail.
unsafe fn write_file<const N: usize>(c: *const ContextV1, path: &CPath<N>, data: &[u8]) -> bool {
    let Some(fs) = (unsafe { fs(c) }) else {
        return false;
    };
    let fd = unsafe { (fs.open)(c, path.ptr(), WRITE_CREATE) };
    if fd < 0 {
        return false;
    }
    let mut done = 0usize;
    let mut ok = true;
    while done < data.len() {
        let n = unsafe {
            (fs.write)(
                c,
                fd,
                data[done..].as_ptr() as *const c_void,
                (data.len() - done) as u32,
            )
        };
        if n <= 0 {
            ok = false;
            break;
        }
        done += n as usize;
    }
    let _ = unsafe { (fs.sync)(c, fd) };
    let _ = unsafe { (fs.close)(c, fd) };
    ok
}

/// Writes a commented `roms/index.txt` when there is none.
///
/// 043 has no directory service, so this list is the only way the library can
/// learn a file name. A fresh install gets the file itself, with the format
/// inside it, rather than a page that says "missing list" and nothing else.
///
/// ASCII on purpose: the file is meant to be opened and edited by hand, and a
/// UTF-8 note in a file the user edits with an unknown editor is one encoding
/// mistake away from making the parser skip every line.
pub unsafe fn ensure_index_template(c: *const ContextV1) -> bool {
    let Some(fs) = (unsafe { fs(c) }) else {
        return false;
    };
    let mut path = CPath::<32>::new();
    path.push_str(DIR_INDEX);
    let mut stat = CanopusFsStat { size: 0, is_dir: 0, _pad: [0; 3], mtime: 0 };
    // A zero-byte file is as unhelpful as no file: rewrite it so the format is
    // on the device where the user has to edit it anyway.
    if unsafe { (fs.stat)(c, path.ptr(), &mut stat) } == 0 && stat.size > 0 {
        return true;
    }
    const TEMPLATE: &[u8] = b"# nespro ROM list\n\
# One file name per line, relative to this roms/ directory.\n\
# Lines starting with # and blank lines are ignored.\n\
# Example:\n\
# game.nes\n";
    unsafe { write_file(c, &path, TEMPLATE) }
}

// ---------------------------------------------------------------------------
// Launcher icon
// ---------------------------------------------------------------------------

/// Name of the icon file inside the private directory.
pub const ICON_NAME: &str = "icon.bin";

/// Absolute path the launcher entry points at.
///
/// The firmware's own `/resource/app/launcher/*.bin` set is read-only and has
/// no gamepad, so the entry has to carry its own image. The stock launcher does
/// load an absolute path outside the resource pack — the Manager's own entry is
/// `/data/canopus/manager_icon.bin` — which is why this one lives next to the
/// saves instead of inside the package.
pub const ICON_PATH: &[u8] = b"/data/canopus/m.nespro/icon.bin\0";

/// The icon itself: 96x96 ARGB8888 behind a v9 image header, encoded by
/// `scripts/launcher_icon.py` from `assets/icon-96.png`. 96 is the launcher
/// slot's hard size on this firmware (unpacked from the stock resource pack),
/// so the bitmap is drawn 1:1; anything larger is clipped, not scaled.
///
/// A full-size copy is resident in the module image (~36 KiB of `.rodata`)
/// because there is no other way to get a file onto the watch: a `.canopus`
/// package carries the ELF and a receipt, not loose assets, and the module's
/// private directory does not exist until the module writes to it.
const ICON_BYTES: usize = include_bytes!("../assets/launcher_icon.bin").len();

/// The icon, four-byte aligned: LVGL reads ARGB8888 pixels as `u32`, and a
/// plain `&[u8]` static is only guaranteed 1-byte alignment.
#[repr(align(4))]
struct AlignedIcon([u8; ICON_BYTES]);

static ICON_STORE: AlignedIcon = AlignedIcon(*include_bytes!("../assets/launcher_icon.bin"));
static ICON: &[u8] = &ICON_STORE.0;

/// Size of the icon file, for the "is it already there" check.
pub const ICON_LEN: u32 = ICON.len() as u32;

/// Whether the file at `ICON_NAME` is byte for byte the image this build
/// carries.
///
/// A size test is not enough: every 96x96 ARGB8888 icon is 36 876 B, so a
/// rebuilt picture would never replace the one already on the watch. This
/// compares content instead, in 256-byte reads so nothing large lands on the
/// stack.
unsafe fn icon_matches(c: *const ContextV1, fs: &CanopusFsObj) -> bool {
    let mut path = CPath::<16>::new();
    path.push_str(ICON_NAME);
    let fd = unsafe { (fs.open)(c, path.ptr(), FS_READ) };
    if fd < 0 {
        return false;
    }
    let mut buf = [0u8; 256];
    let mut at = 0usize;
    let mut same = true;
    while at < ICON.len() {
        let want = buf.len().min(ICON.len() - at);
        let rc = unsafe { (fs.read)(c, fd, buf.as_mut_ptr().cast(), want as u32) };
        if rc <= 0 {
            same = false;
            break;
        }
        let n = rc as usize;
        if buf[..n] != ICON[at..at + n] {
            same = false;
            break;
        }
        at += n;
    }
    // Nothing may follow the image either: a file with the right prefix and
    // junk after it is not this icon.
    if same {
        let rc = unsafe { (fs.read)(c, fd, buf.as_mut_ptr().cast(), 1) };
        same = rc == 0;
    }
    let _ = unsafe { (fs.close)(c, fd) };
    same
}

/// Writes `icon.bin` into the private directory unless it is already there.
///
/// Called from the job stage 1 posts (see `lib.rs`) and again from the first
/// page creation, so a watch that never received the job still gets an icon the
/// first time the app is opened.
///
/// `verify` picks how hard "already there" is checked. Stage 1 passes `true`
/// and compares every byte, which is what lets a rebuilt icon replace an old
/// one of the same size. Page creation passes `false` and only stats: it runs
/// on every open, and a 40 KiB read there would be paid by the user for an
/// image stage 1 has already settled.
pub unsafe fn ensure_launcher_icon(c: *const ContextV1, verify: bool) -> bool {
    let Some(fs) = (unsafe { fs(c) }) else {
        return false;
    };
    let mut path = CPath::<16>::new();
    path.push_str(ICON_NAME);
    let mut stat = CanopusFsStat { size: 0, is_dir: 0, _pad: [0; 3], mtime: 0 };
    if unsafe { (fs.stat)(c, path.ptr(), &mut stat) } == 0
        && stat.size == ICON_LEN
        && (!verify || unsafe { icon_matches(c, fs) })
    {
        return true;
    }
    unsafe { write_file(c, &path, ICON) }
}

/// Trims spaces, tabs and a trailing CR from one index line.
fn trim(line: &[u8]) -> &[u8] {
    let mut start = 0;
    let mut end = line.len();
    while start < end && (line[start] == b' ' || line[start] == b'\t') {
        start += 1;
    }
    while end > start && matches!(line[end - 1], b' ' | b'\t' | b'\r') {
        end -= 1;
    }
    &line[start..end]
}

/// Sorts the first `count` entries and publishes the count.
fn finish_scan(count: usize) -> u8 {
    let table = unsafe { &mut *core::ptr::addr_of_mut!(ROMS) };
    for i in 1..count {
        let mut j = i;
        while j > 0 && greater(table[j - 1].name(), table[j].name()) {
            table.swap(j - 1, j);
            j -= 1;
        }
    }
    ROM_COUNT.store(count as u8, Ordering::Relaxed);
    count as u8
}

/// Reads the library into the static table, sorted by name.
///
/// **The list is consulted first, the directory second.** The firmware's
/// `opendir` can return a handle even where the directory service is not built
/// (the symbol is present, it just yields nothing), so a "try the directory
/// first" order can hide a perfectly good list and answer "end of directory"
/// for a folder that is not empty. Trying the list first makes the working
/// source the first one tried instead of the fallback.
///
/// Blocking FS work runs on the UI owner thread, which is where the page's
/// rebuild timer runs. Nothing here runs from the frame pump: blocking FS in a
/// timer callback can hold the FS lock long enough for the watchdog to reset
/// the watch.
pub unsafe fn scan_roms(c: *const ContextV1) -> u8 {
    ROM_COUNT.store(0, Ordering::Relaxed);
    SCAN_FAILED.store(0, Ordering::Relaxed);
    INDEX_MISSING.store(0, Ordering::Relaxed);
    let Some(fs) = (unsafe { fs(c) }) else {
        SCAN_FAILED.store(1, Ordering::Relaxed);
        return 0;
    };

    let listed = unsafe { scan_index(c, fs) };
    if listed > 0 {
        return listed;
    }

    // Nothing usable in the list: ask the directory service, if this firmware
    // really has one, in case the list is simply out of date.
    let mut dir_path = CPath::<32>::new();
    dir_path.push_str(DIR_ROMS);
    let dir = unsafe { (fs.opendir)(c, dir_path.ptr()) };
    if dir.is_null() {
        return 0;
    }
    let table = unsafe { &mut *core::ptr::addr_of_mut!(ROMS) };
    let mut count = 0usize;
    loop {
        let mut entry = CanopusFsDirent { name: [0; 64], is_dir: 0, _pad: [0; 3] };
        if unsafe { (fs.readdir)(c, dir, &mut entry) } != 0 {
            break; // 1 = end of directory, negative = error
        }
        if entry.is_dir != 0 || !ends_with_nes(&entry.name) {
            continue;
        }
        if count == MAX_ROMS {
            break;
        }
        let len = nul_len(&entry.name);
        let mut path = CPath::<96>::new();
        path.push_str(DIR_ROMS).push(b"/").push(&entry.name[..len]);
        let mut stat = CanopusFsStat { size: 0, is_dir: 0, _pad: [0; 3], mtime: 0 };
        let mut size = 0u32;
        if unsafe { (fs.stat)(c, path.ptr(), &mut stat) } == 0 {
            size = stat.size;
        }
        let mut name = [0u8; 64];
        name.copy_from_slice(&entry.name);
        table[count] = Rom { name, name_len: len as u8, size };
        count += 1;
    }
    unsafe { (fs.closedir)(c, dir) };

    if count > 0 {
        // The directory answered: the list was merely stale, so do not tell
        // the user it is missing.
        INDEX_MISSING.store(0, Ordering::Relaxed);
        INDEX_LINES.store(0, Ordering::Relaxed);
        INDEX_DEAD.store(0, Ordering::Relaxed);
        return finish_scan(count);
    }
    // `INDEX_MISSING` is left exactly as `scan_index` set it: it describes the
    // list, and a stub directory handle says nothing about the list.
    0
}

fn lower(b: u8) -> u8 {
    if b.is_ascii_uppercase() {
        b + 32
    } else {
        b
    }
}

fn greater(a: &[u8], b: &[u8]) -> bool {
    let n = a.len().min(b.len());
    for i in 0..n {
        let (x, y) = (lower(a[i]), lower(b[i]));
        if x != y {
            return x > y;
        }
    }
    a.len() > b.len()
}

/// Reads one ROM file whole.
pub unsafe fn read_rom(c: *const ContextV1, index: u8) -> Option<Vec<u8>> {
    let rom = rom(index)?;
    if rom.size == 0 || rom.size > MAX_ROM_BYTES {
        return None;
    }
    let mut rel = CPath::<96>::new();
    rel.push_str(DIR_ROMS).push(b"/").push(rom.name());
    let mut buf: Vec<u8> = alloc::vec![0u8; rom.size as usize];
    // Same split as the index read: the raw call needs the absolute path, the
    // service call takes the relative one. A ROM the list found but this read
    // cannot open is a path problem, not a cartridge problem.
    if let Some(n) = read_vfs(rel.as_bytes(), &mut buf) {
        if n > 0 {
            buf.truncate(n);
            return Some(buf);
        }
    }
    if let Some(n) = unsafe { read_service(c, rel.as_bytes(), &mut buf) } {
        if n > 0 {
            buf.truncate(n);
            return Some(buf);
        }
    }
    None
}

// ---------------------------------------------------------------------------
// iNES validation
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
pub struct RomInfo {
    pub mapper: u8,
}

/// Checks a ROM before the core is allowed to see it.
///
/// The core validates what it loads, but a bad file there surfaces as a
/// generic "load rejected": the header is cheap to check and yields a reason
/// the user can act on (wrong file, truncated copy, oversized file). Anything
/// this accepts still has to survive `qnes_load_ines`.
pub fn validate_ines(data: &[u8]) -> Result<RomInfo, &'static str> {
    if data.len() < 16 {
        return Err("文件太小，不是 NES ROM");
    }
    if &data[0..4] != b"NES\x1a" {
        return Err("缺少 iNES 文件头");
    }
    if data.len() as u32 > MAX_ROM_BYTES {
        return Err("ROM 超过 1 MB");
    }
    let prg_units = data[4] as u32;
    let chr_units = data[5] as u32;
    if prg_units == 0 {
        return Err("ROM 没有 PRG 数据");
    }
    let trainer = if data[6] & 0x04 != 0 { 512 } else { 0 };
    let need = 16 + trainer + prg_units * 16 * 1024;
    if (data.len() as u32) < need {
        return Err("ROM 被截断（PRG 不完整）");
    }
    // CHR units of zero mean CHR RAM on the cartridge, which is legal.
    let need_all = need + chr_units * 8 * 1024;
    if chr_units != 0 && (data.len() as u32) < need_all {
        return Err("ROM 被截断（CHR 不完整）");
    }
    let mapper = (data[6] >> 4) | (data[7] & 0xF0);
    Ok(RomInfo { mapper })
}

fn fnv1a(bytes: &[u8], seed: u32) -> u32 {
    let mut hash = seed;
    for &byte in bytes {
        hash ^= byte as u32;
        hash = hash.wrapping_mul(0x0100_0193);
    }
    hash
}

/// Identity of a cartridge, cheap enough to compute whenever a slot list is
/// drawn: the first 4 KiB plus the file size. The full-file hash would be
/// better cryptography and worse engineering — it would read the whole ROM
/// again just to label a row.
pub unsafe fn rom_signature(c: *const ContextV1, index: u8) -> Option<u32> {
    let rom = rom(index)?;
    if rom.size < 16 {
        return None;
    }
    let fs = unsafe { fs(c) }?;
    let mut path = CPath::<96>::new();
    path.push_str(DIR_ROMS).push(b"/").push(rom.name());
    let mut head = [0u8; 4096];
    let want = (rom.size as usize).min(head.len());
    let read = unsafe { (fs.read_all)(c, path.ptr(), head.as_mut_ptr() as *mut c_void, want as u32) };
    if read <= 0 {
        return None;
    }
    let mut hash = fnv1a(&head[..read as usize], 0x811C_9DC5);
    hash ^= rom.size;
    Some(fnv1a(&hash.to_le_bytes(), hash))
}

// ---------------------------------------------------------------------------
// Per-game directory names
// ---------------------------------------------------------------------------

/// A sanitised game directory name, with the length the caller must use.
#[derive(Clone, Copy)]
pub struct GameDir {
    buf: [u8; 48],
    len: u8,
}

impl GameDir {
    pub fn as_bytes(&self) -> &[u8] {
        &self.buf[..self.len as usize]
    }
}

/// Turns a ROM file name into a directory name.
///
/// Letters, digits and `._-` survive; everything else (spaces, `/`, control
/// bytes, multi-byte punctuation) becomes `_`. Two names can collide after
/// this, which is exactly why the save header carries the ROM signature.
pub fn game_dir(name: &[u8]) -> GameDir {
    let mut buf = [0u8; 48];
    let mut n = 0usize;
    for &byte in name {
        if n == 44 {
            break;
        }
        let keep = byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-');
        buf[n] = if keep { byte } else { b'_' };
        n += 1;
    }
    // A stem that starts with a dot would hide the directory.
    if n == 0 || buf[0] == b'.' {
        buf[0] = b'g';
        if n == 0 {
            n = 1;
        }
    }
    GameDir { buf, len: n as u8 }
}

fn slot_name(slot: u8) -> &'static [u8] {
    match slot {
        SLOT_AUTO => b"auto",
        SLOT_QUICK => b"quick",
        1 => b"1",
        2 => b"2",
        3 => b"3",
        4 => b"4",
        _ => b"5",
    }
}

/// `saves/<game>/<slot>.sav`, kept alive by the returned `CPath`.
pub fn slot_path(game: &GameDir, slot: u8) -> CPath<96> {
    let mut path = CPath::<96>::new();
    path.push_str(DIR_SAVES).push(b"/").push(game.as_bytes()).push(b"/").push(slot_name(slot));
    path.push(b".sav");
    path
}

fn game_slot_dir(game: &GameDir) -> CPath<64> {
    let mut path = CPath::<64>::new();
    path.push_str(DIR_SAVES).push(b"/").push(game.as_bytes());
    path
}

// ---------------------------------------------------------------------------
// Save files
// ---------------------------------------------------------------------------

const SAVE_MAGIC: [u8; 4] = *b"QNSS";
/// magic / version / ROM signature / payload length. The write time is not
/// stored: the filesystem already keeps it, and `stat` is one call instead of
/// a format the whole file has to agree on.
const SAVE_VERSION: u32 = 1;
const SAVE_HEADER: usize = 16;

/// What the save manager shows next to a slot name.
#[derive(Copy, Clone, Default)]
pub struct SlotInfo {
    /// Payload bytes.
    pub bytes: u32,
    /// Wall-clock seconds the file was last written, 0 when the filesystem does
    /// not keep times (the UI then shows the size alone).
    pub mtime: u32,
}

/// The serialised-state buffer, allocated once and reused for every save and
/// load. A state that does not fit is reported by the core rather than being
/// truncated silently.
static STATE_BUF: AtomicPtr<u8> = AtomicPtr::new(core::ptr::null_mut());
pub const STATE_MAX: usize = 65536;

pub unsafe fn state_buffer() -> *mut u8 {
    let existing = STATE_BUF.load(Ordering::Acquire);
    if !existing.is_null() {
        return existing;
    }
    let c = crate::ctx();
    if c.is_null() {
        return core::ptr::null_mut();
    }
    let raw = unsafe {
        canopus_runtime::mem::alloc(c as *const CanopusContext, STATE_MAX) as *mut u8
    };
    if raw.is_null() {
        return core::ptr::null_mut();
    }
    STATE_BUF.store(raw, Ordering::Release);
    raw
}

pub unsafe fn release_state_buffer() {
    let raw = STATE_BUF.swap(core::ptr::null_mut(), Ordering::AcqRel);
    let c = crate::ctx();
    if !raw.is_null() && !c.is_null() {
        unsafe { canopus_runtime::mem::free(c as *const CanopusContext, raw) };
    }
}

fn read_u32(buf: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([buf[at], buf[at + 1], buf[at + 2], buf[at + 3]])
}

/// Writes one state to `saves/<game>/<slot>.sav`.
pub unsafe fn write_save(
    c: *const ContextV1,
    game: &GameDir,
    slot: u8,
    payload: &[u8],
    signature: u32,
) -> Result<u32, i32> {
    let Some(fs) = (unsafe { fs(c) }) else {
        return Err(-38);
    };
    let dir = game_slot_dir(game);
    unsafe { (fs.mkdir)(c, dir.ptr()) };
    let path = slot_path(game, slot);
    let fd = unsafe { (fs.open)(c, path.ptr(), WRITE_CREATE) };
    if fd < 0 {
        return Err(fd);
    }
    let mut header = [0u8; SAVE_HEADER];
    header[0..4].copy_from_slice(&SAVE_MAGIC);
    header[4..8].copy_from_slice(&SAVE_VERSION.to_le_bytes());
    header[8..12].copy_from_slice(&signature.to_le_bytes());
    header[12..16].copy_from_slice(&(payload.len() as u32).to_le_bytes());
    let mut ok = unsafe { (fs.write)(c, fd, header.as_ptr() as *const c_void, SAVE_HEADER as u32) }
        == SAVE_HEADER as i32;
    if ok {
        ok = unsafe { (fs.write)(c, fd, payload.as_ptr() as *const c_void, payload.len() as u32) }
            == payload.len() as i32;
    }
    let _ = unsafe { (fs.sync)(c, fd) };
    let _ = unsafe { (fs.close)(c, fd) };
    if ok {
        Ok(payload.len() as u32)
    } else {
        Err(-5)
    }
}

/// Reads back a state, verifying magic, version, length and ROM identity.
/// `out` receives the payload; the return value is its length.
pub unsafe fn read_save(
    c: *const ContextV1,
    game: &GameDir,
    slot: u8,
    out: &mut [u8],
    signature: u32,
) -> Result<usize, i32> {
    let Some(fs) = (unsafe { fs(c) }) else {
        return Err(-38);
    };
    let path = slot_path(game, slot);
    let mut stat = CanopusFsStat { size: 0, is_dir: 0, _pad: [0; 3], mtime: 0 };
    if unsafe { (fs.stat)(c, path.ptr(), &mut stat) } != 0 || stat.size < SAVE_HEADER as u32 {
        return Err(-2);
    }
    let mut header = [0u8; SAVE_HEADER];
    if unsafe {
        (fs.read_all)(c, path.ptr(), header.as_mut_ptr() as *mut c_void, SAVE_HEADER as u32)
    } != SAVE_HEADER as i32
    {
        return Err(-5);
    }
    if header[0..4] != SAVE_MAGIC || read_u32(&header, 4) != SAVE_VERSION {
        return Err(-2);
    }
    if read_u32(&header, 8) != signature {
        return Err(-22);
    }
    let len = read_u32(&header, 12) as usize;
    if len == 0 || len > out.len() || len + SAVE_HEADER > stat.size as usize {
        return Err(-22);
    }
    let Some(text) = path.as_str() else {
        return Err(-22);
    };
    let mut file = canopus_runtime::fs::File::open(c as *const CanopusContext, text, 0x01)
        .map_err(|e| e)?;
    if file.seek(SAVE_HEADER as i64, 0).is_err() {
        return Err(-5);
    }
    let mut done = 0usize;
    while done < len {
        match file.read(&mut out[done..len]) {
            Ok(0) => return Err(-5),
            Ok(n) => done += n,
            Err(e) => return Err(e),
        }
    }
    Ok(len)
}

/// Size and write time of an existing, structurally valid save; `None` means
/// "empty slot" as far as the UI is concerned.
pub unsafe fn slot_info(
    c: *const ContextV1,
    game: &GameDir,
    slot: u8,
    signature: u32,
) -> Option<SlotInfo> {
    let fs = unsafe { fs(c) }?;
    let path = slot_path(game, slot);
    let mut stat = CanopusFsStat { size: 0, is_dir: 0, _pad: [0; 3], mtime: 0 };
    if unsafe { (fs.stat)(c, path.ptr(), &mut stat) } != 0 || stat.size < SAVE_HEADER as u32 {
        return None;
    }
    let mut header = [0u8; SAVE_HEADER];
    if unsafe {
        (fs.read_all)(c, path.ptr(), header.as_mut_ptr() as *mut c_void, SAVE_HEADER as u32)
    } != SAVE_HEADER as i32
    {
        return None;
    }
    if header[0..4] != SAVE_MAGIC
        || read_u32(&header, 4) != SAVE_VERSION
        || read_u32(&header, 8) != signature
    {
        return None;
    }
    let len = read_u32(&header, 12);
    if len == 0 || len + SAVE_HEADER as u32 > stat.size {
        return None;
    }
    Some(SlotInfo { bytes: len, mtime: stat.mtime })
}

/// `MM-DD HH:MM`, the save manager's one-line timestamp.
///
/// The filesystem reports `st_mtim.tv_sec`, and NuttX on this band has no
/// timezone service: the clock it keeps is the wall clock the phone set, so the
/// epoch is split straight into calendar fields. Years are dropped on purpose —
/// a save list is about "which of these is recent", and six more characters of
/// year would eat the row's secondary line for nothing.
pub fn stamp_text(out: &mut [u8; 16], mtime: u32) -> usize {
    let secs = mtime as i64;
    let days = secs.div_euclid(86_400);
    let sod = secs.rem_euclid(86_400) as u32;
    let (_, month, day) = civil_from_days(days);
    let mut n = 0usize;
    n += two(&mut out[n..], month as u32);
    out[n] = b'-';
    n += 1;
    n += two(&mut out[n..], day);
    out[n] = b' ';
    n += 1;
    n += two(&mut out[n..], sod / 3600);
    out[n] = b':';
    n += 1;
    n += two(&mut out[n..], (sod / 60) % 60);
    out[n] = 0;
    n
}

fn two(out: &mut [u8], value: u32) -> usize {
    out[0] = b'0' + (value / 10) as u8;
    out[1] = b'0' + (value % 10) as u8;
    2
}

/// Days since 1970-01-01 → (year, month, day), Howard Hinnant's civil_from_days.
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as i64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// Removes one save file. A file that is already gone counts as success: the
/// caller asked for "no save here", and that is the state it ends in anyway.
pub unsafe fn delete_slot(
    c: *const ContextV1,
    game: &GameDir,
    slot: u8,
) -> Result<(), &'static str> {
    let fs = unsafe { fs(c) }.ok_or("存储不可用")?;
    let path = slot_path(game, slot);
    if unsafe { (fs.exists)(c, path.ptr()) } == 0 {
        return Ok(());
    }
    if unsafe { (fs.remove)(c, path.ptr()) } == 0 {
        Ok(())
    } else {
        Err("删除失败")
    }
}

/// Removes one ROM from `roms/` and from the list the library reads.
///
/// The file is the authority, so the list is rewritten from what still
/// resolves (`prune_index`) and the table is rebuilt (`scan_roms`). Without the
/// rewrite the deleted name would linger in `roms/index.txt` and only vanish
/// from the table until the next scan; with it the next launch, the sync tool
/// and the library all agree on the same set.
///
/// `saves/<game>/` is deliberately kept. Deleting a ROM is "this file is
/// taking up space", not "forget this game": copying the same file back should
/// find its saves, and QuickNES's per-game signature still guards against a
/// save that belongs to a different dump.
///
/// The caller must not hold a `Rom` borrow across this call — `scan_roms`
/// overwrites the table.
pub unsafe fn delete_rom(c: *const ContextV1, name: &[u8]) -> Result<(), &'static str> {
    let fs = unsafe { fs(c) }.ok_or("存储不可用")?;
    if name.is_empty() || name.len() > 63 {
        return Err("文件名不对");
    }
    let mut file = CPath::<96>::new();
    file.push_str(DIR_ROMS).push(b"/").push(name);
    if unsafe { (fs.remove)(c, file.ptr()) } != 0 {
        return Err("删除失败");
    }
    // `last_rom` must not keep naming a file that is no longer there, or the
    // home screen's "continue" would read as broken instead of empty.
    let mut last = [0u8; 64];
    let last_len = unsafe { last_rom(c, &mut last) };
    if last[..last_len] == name[..] {
        unsafe { set_last_rom(c, b"") };
    }
    unsafe { prune_index(c) };
    unsafe { scan_roms(c) };
    Ok(())
}

// ---------------------------------------------------------------------------
// Config (KV service, not a file of our own)
// ---------------------------------------------------------------------------

const KEY_LAST_ROM: &str = "last_rom";
const KEY_LATCH: &str = "latch";
const KEY_SAVE_ON_EXIT: &str = "save_on_exit";
const KEY_LANDSCAPE: &str = "landscape";
const KEY_KEEP_SPEED: &str = "keep_speed";
const KEY_HIDE_GUI: &str = "hide_gui";

fn kv_key(text: &str) -> [u8; 16] {
    let mut key = [0u8; 16];
    key[..text.len()].copy_from_slice(text.as_bytes());
    key
}

/// File name of the game played last, empty when there is none.
pub unsafe fn last_rom(c: *const ContextV1, out: &mut [u8; 64]) -> usize {
    let Some(ctx) = (unsafe { (c as *const CanopusContext).as_ref() }) else {
        return 0;
    };
    let Some(kv) = (unsafe { ctx.kv.as_ref() }) else {
        return 0;
    };
    let key = kv_key(KEY_LAST_ROM);
    let rc =
        unsafe { (kv.get_string)(c, key.as_ptr() as *const c_char, out.as_mut_ptr() as *mut c_char, 64) };
    if rc <= 0 {
        0
    } else {
        rc as usize
    }
}

pub unsafe fn set_last_rom(c: *const ContextV1, name: &[u8]) {
    let Some(ctx) = (unsafe { (c as *const CanopusContext).as_ref() }) else {
        return;
    };
    let Some(kv) = (unsafe { ctx.kv.as_ref() }) else {
        return;
    };
    let key = kv_key(KEY_LAST_ROM);
    let mut value = [0u8; 64];
    let take = name.len().min(63);
    value[..take].copy_from_slice(&name[..take]);
    unsafe { (kv.set_string)(c, key.as_ptr() as *const c_char, value.as_ptr() as *const c_char) };
}

/// Direction latch: on a single-touch panel a held direction has to survive the
/// release that precedes a second tap, or running-and-jumping is impossible.
pub unsafe fn latch_enabled(c: *const ContextV1) -> bool {
    let Some(ctx) = (unsafe { (c as *const CanopusContext).as_ref() }) else {
        return false;
    };
    let Some(kv) = (unsafe { ctx.kv.as_ref() }) else {
        return false;
    };
    let key = kv_key(KEY_LATCH);
    unsafe { (kv.get_bool)(c, key.as_ptr() as *const c_char, 0) != 0 }
}

pub unsafe fn set_latch(c: *const ContextV1, on: bool) {
    let Some(ctx) = (unsafe { (c as *const CanopusContext).as_ref() }) else {
        return;
    };
    let Some(kv) = (unsafe { ctx.kv.as_ref() }) else {
        return;
    };
    let key = kv_key(KEY_LATCH);
    unsafe { (kv.set_bool)(c, key.as_ptr() as *const c_char, on as i32) };
}

/// Whether leaving the game writes the automatic state. On by default: the
/// home screen's "continue" card is only honest if it does.
pub unsafe fn save_on_exit(c: *const ContextV1) -> bool {
    let Some(ctx) = (unsafe { (c as *const CanopusContext).as_ref() }) else {
        return true;
    };
    let Some(kv) = (unsafe { ctx.kv.as_ref() }) else {
        return true;
    };
    let key = kv_key(KEY_SAVE_ON_EXIT);
    unsafe { (kv.get_bool)(c, key.as_ptr() as *const c_char, 1) != 0 }
}

pub unsafe fn set_save_on_exit(c: *const ContextV1, on: bool) {
    let Some(ctx) = (unsafe { (c as *const CanopusContext).as_ref() }) else {
        return;
    };
    let Some(kv) = (unsafe { ctx.kv.as_ref() }) else {
        return;
    };
    let key = kv_key(KEY_SAVE_ON_EXIT);
    unsafe { (kv.set_bool)(c, key.as_ptr() as *const c_char, on as i32) };
}

/// Landscape picture: the frame turned a quarter turn and scaled up, controls
/// overlaid. Experimental (and slower), so it starts off.
pub unsafe fn landscape(c: *const ContextV1) -> bool {
    let Some(ctx) = (unsafe { (c as *const CanopusContext).as_ref() }) else {
        return false;
    };
    let Some(kv) = (unsafe { ctx.kv.as_ref() }) else {
        return false;
    };
    let key = kv_key(KEY_LANDSCAPE);
    unsafe { (kv.get_bool)(c, key.as_ptr() as *const c_char, 0) != 0 }
}

pub unsafe fn set_landscape(c: *const ContextV1, on: bool) {
    let Some(ctx) = (unsafe { (c as *const CanopusContext).as_ref() }) else {
        return;
    };
    let Some(kv) = (unsafe { ctx.kv.as_ref() }) else {
        return;
    };
    let key = kv_key(KEY_LANDSCAPE);
    unsafe { (kv.set_bool)(c, key.as_ptr() as *const c_char, on as i32) };
}

/// Keep the NES at its own 60.10 fps when the display cannot show every frame.
///
/// Experimental, like the rest of that section: it changes how the game feels
/// (the picture repeats frames instead of the game slowing down), so it starts
/// **off** and is opt-in. Off is exactly 0.9.5: the display rate is the game
/// rate. The scheduler defaults in `frame_flow` stay "on" because they are the
/// neutral baseline the unit tests exercise; the product default lives here and
/// `build_game` applies it before the pump starts.
pub unsafe fn keep_speed(c: *const ContextV1) -> bool {
    let Some(ctx) = (unsafe { (c as *const CanopusContext).as_ref() }) else {
        return false;
    };
    let Some(kv) = (unsafe { ctx.kv.as_ref() }) else {
        return false;
    };
    let key = kv_key(KEY_KEEP_SPEED);
    unsafe { (kv.get_bool)(c, key.as_ptr() as *const c_char, 0) != 0 }
}

pub unsafe fn set_keep_speed(c: *const ContextV1, on: bool) {
    let Some(ctx) = (unsafe { (c as *const CanopusContext).as_ref() }) else {
        return;
    };
    let Some(kv) = (unsafe { ctx.kv.as_ref() }) else {
        return;
    };
    let key = kv_key(KEY_KEEP_SPEED);
    unsafe { (kv.set_bool)(c, key.as_ptr() as *const c_char, on as i32) };
}

/// Hide the on-screen controller so only the picture is left.
///
/// Off by default: the keys are the only way to play. A player who turns them
/// off still navigates with the page's own right swipe, which reaches the
/// tools screen and from there the library.
pub unsafe fn hide_gui(c: *const ContextV1) -> bool {
    let Some(ctx) = (unsafe { (c as *const CanopusContext).as_ref() }) else {
        return false;
    };
    let Some(kv) = (unsafe { ctx.kv.as_ref() }) else {
        return false;
    };
    let key = kv_key(KEY_HIDE_GUI);
    unsafe { (kv.get_bool)(c, key.as_ptr() as *const c_char, 0) != 0 }
}

pub unsafe fn set_hide_gui(c: *const ContextV1, on: bool) {
    let Some(ctx) = (unsafe { (c as *const CanopusContext).as_ref() }) else {
        return;
    };
    let Some(kv) = (unsafe { ctx.kv.as_ref() }) else {
        return;
    };
    let key = kv_key(KEY_HIDE_GUI);
    unsafe { (kv.set_bool)(c, key.as_ptr() as *const c_char, on as i32) };
}


