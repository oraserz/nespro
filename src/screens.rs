//! 各屏，用 043 的原生控件搭。
//!
//! 只有游戏页自绘：它在 `LV_EVENT_DRAW_MAIN` 里把 NES 的索引缓冲交给 GPU。
//! 其余各屏和工具/槽位子屏全部是 stock 页面：`lvx_page_title_create` +
//! `lvx_list_row_create`。这样按压高亮、分隔线、chevron、CJK 按列截断、滚动
//! 回弹和 msgbox 遮罩都由固件负责，模块只负责行与事件。
//!
//! # 页面骨架
//!
//! 标题和 content 是**兄弟**，都直接挂在固件给的 page root 上：
//!
//! ```text
//! page root (firmware)
//! ├── title   : lvx_page_title_create     0..56
//! └── content : lvx_content_create       336x424 @ y=56
//! ```
//!
//! **不要在 root 和标题/content 之间再套整页容器**，也不要清掉
//! `SCROLL_ELASTIC` / `SCROLL_CHAIN` / `GESTURE_BUBBLE`。那样列表不再回弹，
//! 系统右滑也上不到页根；页面内的自管手势还会被迫依赖一个会吞按下的子对象。
//!
//! # 开关
//!
//! stock 行的 switch 是行尾一个独立对象，状态在它自己身上：点它翻的是它，
//! `VALUE_CHANGED` 也只在它身上发。所以处理器必须挂在
//! `lvx_list_row_trailing(row)` 上，而不是挂在行上。
//!
//! # 节点预算
//!
//! 游戏页最重：content + 画面 + 两块透明手势层 + 手柄容器 + 8 个键 + 8 个标签
//! ≈ 21。ROM 库一页最多 `PAGE_ROWS` = 24 行，超出部分是一条“更多游戏”，
//! 列表本身交给 LVGL 滚。
//!
//! # 事件契约
//!
//! 事件回调里只写请求码（`post`），不碰 LVGL。重建在 `pump` → `ui.post` 的 job
//! 里做：那是唯一能安全删除正在派发事件的对象的上下文。

use core::ffi::c_void;
use core::ptr::{null, null_mut};
use core::sync::atomic::{AtomicI32, AtomicPtr, AtomicU8, AtomicU32, Ordering};

use canopus_abi::{CanopusContext, ContextV1};
use canopus_target_private as bp;

use crate::game;
use crate::present;
use crate::store;

// ---------------------------------------------------------------------------
// Geometry
// ---------------------------------------------------------------------------

pub const WIDTH: i32 = 336;

const W: i32 = WIDTH;

/// Panel height (336x480 on this target). The game page draws edge to edge, so
/// it needs the real number rather than the stock content box.
const PANEL_H: i32 = 480;

/// Game page: the picture sits 6 px below the top edge — enough that the panel
/// corners do not shave its first scanlines — and the controls own everything
/// under it. All distances here are deliberately tight; a 240 px picture and a
/// 240 px controller leave no room for air.
const PICTURE_Y: i32 = 6;
const PAD_Y: i32 = 248;
/// The d-pad's acceptance area, in content coordinates: the whole cross
/// including the gaps between the arms. A press has to start here to be a
/// d-pad gesture at all; which direction it means is decided per arrow.
const DPAD_X0: i32 = 4;
const DPAD_X1: i32 = 224;
const DPAD_Y0: i32 = 248;
const DPAD_Y1: i32 = 448;

/// Game page gesture, measured from the press point to the release point: far
/// enough sideways that a wobbling tap is not a swipe, flat enough that a
/// deliberate horizontal drag still qualifies.
const SWIPE_MIN_DX: i32 = 96;
const SWIPE_MAX_DY: i32 = 48;

/// Rows built per library page. A stock row is 64 px plus an 8 px gap, so this
/// is about four screenfuls of scrolling — enough to feel like a real list,
/// bounded enough that opening the page stays cheap. Anything past it is one
/// "load more" row at the end.
const PAGE_ROWS: u8 = 24;

/// Vertical gap between two rows, passed to `lv_obj_align_to`'s y offset.
const ROW_GAP: i32 = 8;

// Style property ids from the firmware's private table: `lv_style_prop_t` is
// reordered here, not the public LVGL numbering.
const PROP_PAD_TOP: u32 = 0x10;
const PROP_PAD_BOTTOM: u32 = 0x11;
const PROP_PAD_LEFT: u32 = 0x12;
const PROP_PAD_RIGHT: u32 = 0x13;
const PROP_BG_COLOR: u32 = 0x1C;
const PROP_BG_OPA: u32 = 0x1D;
const PROP_RADIUS: u32 = 0x2C;
const PROP_BORDER_WIDTH: u32 = 0x30;
const PROP_TEXT_COLOR: u32 = 0x58;

/// `lv_align_t`.
const ALIGN_TOP_LEFT: u32 = 1;
const ALIGN_CENTER: u32 = 9;

/// Object flags (LVGL v9 bits, verified against the stock constructors).
const FLAG_CLICKABLE: u32 = 0x02;
/// A clickable container must not also be scrollable: when both flags are on,
/// a drag is claimed by the scroll machinery and the press is lost, which is
/// exactly the touch the game page's own swipe and d-pad need to keep.
const FLAG_SCROLLABLE: u32 = 0x10;
/// scroll-elastic / one-page / press-lock / event-bubble / gesture-bubble.
/// Press lock is cleared on purpose: a finger sliding off a pad button must
/// hand the press to the next button, which is what makes the d-pad usable.

/// `LV_DIR_VER`.

// Event codes.
const EV_PRESSED: u32 = 1;
const EV_PRESSING: u32 = 2;
const EV_PRESS_LOST: u32 = 3;
/// Held past the stock 400 ms threshold; the row uses it for "delete".
const EV_LONG_PRESSED: u32 = 5;
const EV_CLICKED: u32 = 7;
const EV_RELEASED: u32 = 8;

// Surfaces. The stock page paints its own background; only the pad and the
// buttons need a colour of ours.
const C_BUTTON: u32 = 0x2A2A2E;
const C_ACCENT: u32 = 0x2D7CF6;
const C_TEXT: u32 = 0xFFFFFF;

// ---------------------------------------------------------------------------
// Screens
// ---------------------------------------------------------------------------

const S_HOME: u8 = 0;
const S_LIBRARY: u8 = 1;
const S_LAUNCH: u8 = 2;
const S_SLOTS: u8 = 3;
const S_SETTINGS: u8 = 4;
const S_GAME: u8 = 5;
const S_LOADING: u8 = 6;
const S_MESSAGE: u8 = 7;
const S_TOOLS: u8 = 8;
/// Save manager: every slot in one list. Tap asks "save or read", a long press
/// asks to delete. Reached from the tools page, so a game is always paused
/// underneath it.
const S_MANAGE: u8 = 9;

// ---------------------------------------------------------------------------
// Requests
// ---------------------------------------------------------------------------

const R_HOME: u32 = 1;
const R_LIBRARY: u32 = 2;
const R_SETTINGS: u32 = 3;
const R_BACK: u32 = 4;
/// Library pager: show the next page (wraps to the first).
const R_LIB_MORE: u32 = 5;
/// First periodic job: create the layout and read `roms/index.txt`.
const R_SCAN: u32 = 6;
/// Home screen: select the last played cartridge and continue it in one tap.
const R_RESUME: u32 = 7;
/// Empty library: drop the list entries whose file is not in `roms/`.
const R_FIX_INDEX: u32 = 8;

/// `R_ROM + index`.
const R_ROM: u32 = 10;
/// Launch screen: continue from the automatic state.
const R_CONTINUE: u32 = 60;
/// Launch screen: the numbered slots.
const R_SLOTS: u32 = 61;
/// Launch screen: start from the top.
const R_NEW: u32 = 62;

/// `R_LOAD + slot` — restore and play.
const R_LOAD: u32 = 64;
const R_QUICK_SAVE: u32 = 80;
const R_QUICK_LOAD: u32 = 81;
/// Tools screen: resume the paused game. `R_BACK` lands on the same screen,
/// so no separate left-swipe request exists.
const R_TOOLS_CLOSE: u32 = 83;
const R_LATCH: u32 = 84;
const R_AUTOSAVE: u32 = 85;
const R_MSG_OK: u32 = 96;

/// Tools screen: open settings, and come back here when they close.
const R_SETTINGS_TOOLS: u32 = 88;
/// Tools screen: the save manager.
const R_MANAGE: u32 = 89;

// ---- save manager ---------------------------------------------------------
// Every code is `base + slot`, where slot is 0 (automatic), 6 (quick) or 1-5.
/// A row was tapped: ask "save or read".
const R_MGR_ROW: u32 = 170;
/// A row was held: ask to delete.
const R_MGR_LONG: u32 = 180;
/// The dialog's "read" answer.
const R_MGR_LOAD: u32 = 190;
/// The dialog's "save" answer; may ask for an overwrite first.
const R_MGR_SAVE: u32 = 200;
/// Overwrite was confirmed.
const R_MGR_SAVE_DO: u32 = 210;
/// Delete was confirmed.
const R_MGR_DELETE_DO: u32 = 220;
/// The system back gesture while a dialog is up.
const R_MODAL_CLOSE: u32 = 232;

// ---------------------------------------------------------------------------
// Page state
// ---------------------------------------------------------------------------

static REQUEST: AtomicU32 = AtomicU32::new(0);
static SCREEN: AtomicU8 = AtomicU8::new(S_HOME);
/// The content object of the screen on show. Title and content are siblings
/// under the firmware page root, so both have to be deleted by name.
static PAGE: AtomicPtr<c_void> = AtomicPtr::new(core::ptr::null_mut());
/// The stock title bar of the screen on show.
static TITLE_OBJ: AtomicPtr<c_void> = AtomicPtr::new(core::ptr::null_mut());
/// The page root the firmware handed to `page_on_create`. Never deleted here.
static PAGE_ROOT: AtomicPtr<c_void> = AtomicPtr::new(core::ptr::null_mut());
/// Set while a rebuild job is queued, so one tap produces one job.
static JOB: AtomicU8 = AtomicU8::new(0);
/// ROM the launch/slot screens work on.
static SELECTED: AtomicU8 = AtomicU8::new(0xFF);
/// Work for the next tick: 0 none, 1 start fresh, 2 continue, 3 + slot.
static PENDING: AtomicU8 = AtomicU8::new(0);
/// Library page index.
static LIB_PAGE: AtomicU8 = AtomicU8::new(0);
/// Where the message screen's button goes.
static MSG_NEXT: AtomicU8 = AtomicU8::new(S_HOME);

/// Which screen the settings page goes back to: home (0) or the tools page (1).
/// Tools can be opened over a paused game, and a right swipe there has to land
/// back on the tools list instead of dropping the user on the home screen.
static SETTINGS_ORIGIN: AtomicU8 = AtomicU8::new(0);

/// The stock message box that is currently up, or null. It is parented to the
/// page root rather than the content: the prefab sizes its scrim from its
/// parent, so on the content it would stop at the title bar and scroll with the
/// list. `show` closes it explicitly, because a page rebuild leaves it behind.
static DIALOG_BOX: AtomicPtr<c_void> = AtomicPtr::new(core::ptr::null_mut());

/// Message box copy. The prefab keeps the pointers it is handed, so the strings
/// have to outlive the box: they live here, not on the stack of `open_dialog`.
static mut DIALOG_TEXT: [u8; 192] = [0; 192];
static mut DIALOG_YES: [u8; 16] = [0; 16];
static mut DIALOG_NO: [u8; 16] = [0; 16];
/// Requests posted by the two buttons. 0 = just close.
static MSG_LEFT_REQ: AtomicU32 = AtomicU32::new(0);
static MSG_RIGHT_REQ: AtomicU32 = AtomicU32::new(0);

/// One entry of the prefab's button array: `callback / text / user_data /
/// visual / reserved`, five words on Band 10 Pro. Band 11 widens it, which is
/// why the host keeps a per-target struct; the same five words are what 043
/// reads, and what the stock manager passes.
#[repr(C)]
struct MsgButton {
    callback: extern "C" fn(*mut c_void),
    text: *const u8,
    user_data: *mut c_void,
    visual: *const c_void,
    reserved: u32,
}

/// Set by a row's long press and consumed by the click that LVGL sends on
/// release, so one held finger does not both open the delete prompt and the
/// save/read prompt.
static LONG_FIRED: AtomicU8 = AtomicU8::new(0);

/// Direction currently held by the d-pad, 0 when none.
static STICK_KEY: AtomicU8 = AtomicU8::new(0);
/// 1 while a press that began inside the d-pad area is still down.
static STICK_ON: AtomicU8 = AtomicU8::new(0);

// ---------------------------------------------------------------------------
// Text
// ---------------------------------------------------------------------------

/// A NUL-terminated UTF-8 string built on the caller's stack.
struct Buf<const N: usize> {
    b: [u8; N],
    n: usize,
}

impl<const N: usize> Buf<N> {
    const fn new() -> Self {
        Buf { b: [0; N], n: 0 }
    }

    fn push(&mut self, text: &[u8]) -> &mut Self {
        let room = N - 1 - self.n;
        let take = text.len().min(room);
        self.b[self.n..self.n + take].copy_from_slice(&text[..take]);
        self.n += take;
        self.b[self.n] = 0;
        self
    }

    fn bytes(&self) -> &[u8] {
        &self.b[..self.n]
    }
}

/// Byte-copying helpers that do not borrow the static arrays.
unsafe fn put(dst: *mut u8, cap: usize, text: &[u8]) -> usize {
    let take = text.len().min(cap - 1);
    unsafe { core::ptr::copy_nonoverlapping(text.as_ptr(), dst, take) };
    unsafe { *dst.add(take) = 0 };
    take
}

/// Static ring of buffers for the row strings.
///
/// LVGL copies label text, but the page-title and list-row constructors are
/// stock firmware functions whose copying behaviour is only "observed", not
/// specified. A ring means a constructor that keeps the pointer still gets a
/// stable, per-row string instead of a buffer reused by the next row.
/// One text pair per row object on screen, plus a little slack.
const ROW_SLOTS: usize = 28;
static mut ROW_PRIMARY: [[u8; 128]; ROW_SLOTS] = [[0; 128]; ROW_SLOTS];
static mut ROW_SECONDARY: [[u8; 128]; ROW_SLOTS] = [[0; 128]; ROW_SLOTS];
static mut ROW_NEXT: usize = 0;

unsafe fn row_buffer(index: usize) -> (*mut u8, *mut u8) {
    let p = unsafe { core::ptr::addr_of_mut!(ROW_PRIMARY).cast::<[u8; 128]>().add(index) } as *mut u8;
    let s =
        unsafe { core::ptr::addr_of_mut!(ROW_SECONDARY).cast::<[u8; 128]>().add(index) } as *mut u8;
    (p, s)
}

/// Formats a byte count as `12 KB` / `1.4 MB`.
fn size_text(out: &mut [u8; 24], bytes: u32) -> usize {
    let mut n = 0usize;
    if bytes >= 1024 * 1024 {
        n += dec(&mut out[n..], bytes / (1024 * 1024));
        n += lit(&mut out[n..], b".");
        n += dec(&mut out[n..], (bytes % (1024 * 1024)) * 10 / (1024 * 1024));
        n += lit(&mut out[n..], b" MB");
    } else if bytes >= 1024 {
        n += dec(&mut out[n..], bytes / 1024);
        n += lit(&mut out[n..], b" KB");
    } else {
        n += dec(&mut out[n..], bytes);
        n += lit(&mut out[n..], b" B");
    }
    out[n] = 0;
    n
}

fn dec(out: &mut [u8], mut value: u32) -> usize {
    let mut digits = [0u8; 10];
    let mut n = 0;
    if value == 0 {
        out[0] = b'0';
        return 1;
    }
    while value > 0 {
        digits[n] = b'0' + (value % 10) as u8;
        value /= 10;
        n += 1;
    }
    for i in 0..n {
        out[i] = digits[n - 1 - i];
    }
    n
}

fn lit(out: &mut [u8], text: &[u8]) -> usize {
    out[..text.len()].copy_from_slice(text);
    text.len()
}

// Message and tool-status text, kept in statics because both outlive the
// screen that raised them.
static mut MSG_TITLE: [u8; 64] = [0; 64];
static MSG_TITLE_LEN: AtomicU8 = AtomicU8::new(0);
static mut MSG_BODY: [u8; 160] = [0; 160];
static MSG_BODY_LEN: AtomicU8 = AtomicU8::new(0);

fn write_text(slot: *mut u8, capacity: usize, len: &AtomicU8, text: &[u8]) {
    let take = text.len().min(capacity - 1);
    unsafe {
        core::ptr::copy_nonoverlapping(text.as_ptr(), slot, take);
        *slot.add(take) = 0;
    }
    len.store(take as u8, Ordering::Release);
}

fn read_text(slot: *const u8, len: &AtomicU8) -> &'static [u8] {
    let take = len.load(Ordering::Acquire) as usize;
    unsafe { core::slice::from_raw_parts(slot, take) }
}

fn set_message(title: &str, body: &str) {
    write_text(core::ptr::addr_of_mut!(MSG_TITLE) as *mut u8, 64, &MSG_TITLE_LEN, title.as_bytes());
    write_text(core::ptr::addr_of_mut!(MSG_BODY) as *mut u8, 160, &MSG_BODY_LEN, body.as_bytes());
}

fn message_title() -> &'static [u8] {
    read_text(core::ptr::addr_of!(MSG_TITLE) as *const u8, &MSG_TITLE_LEN)
}

fn message_body() -> &'static [u8] {
    read_text(core::ptr::addr_of!(MSG_BODY) as *const u8, &MSG_BODY_LEN)
}

/// Deletes a module-owned object tree; a null pointer is a no-op.
unsafe fn delete_page(ptr: *mut c_void) {
    if !ptr.is_null() {
        unsafe { bp::lvx_object_delete(ptr) };
    }
}

/// Deletes the content first (it owns every row of the screen), then the title
/// bar that sits beside it under the firmware root.
unsafe fn delete_screen() {
    unsafe { delete_page(PAGE.swap(core::ptr::null_mut(), Ordering::AcqRel)) };
    unsafe { delete_page(TITLE_OBJ.swap(core::ptr::null_mut(), Ordering::AcqRel)) };
}

// ---------------------------------------------------------------------------
// Native building blocks
// ---------------------------------------------------------------------------

/// A plain container of the stock page-content class with theme padding and
/// border cleared, so child coordinates mean what they say.
unsafe fn container(
    parent: *mut c_void,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    bg: Option<u32>,
    radius: u32,
) -> *mut c_void {
    let obj = unsafe { bp::lvx_content_create(parent) };
    if obj.is_null() {
        return obj;
    }
    unsafe {
        bp::lvx_object_set_local_style_u32(obj, PROP_PAD_TOP, 0, 0);
        bp::lvx_object_set_local_style_u32(obj, PROP_PAD_BOTTOM, 0, 0);
        bp::lvx_object_set_local_style_u32(obj, PROP_PAD_LEFT, 0, 0);
        bp::lvx_object_set_local_style_u32(obj, PROP_PAD_RIGHT, 0, 0);
        bp::lvx_object_set_local_style_u32(obj, PROP_BORDER_WIDTH, 0, 0);
        bp::lvx_object_set_size(obj, w, h);
        bp::lvx_object_align(obj, ALIGN_TOP_LEFT, x, y);
        let (color, opa) = match bg {
            Some(color) => (color, 255),
            None => (0, 0),
        };
        bp::lvx_object_set_local_style_u32(obj, PROP_BG_COLOR, color, 0);
        bp::lvx_object_set_local_style_u32(obj, PROP_BG_OPA, opa, 0);
        if radius != 0 {
            bp::lvx_object_set_local_style_u32(obj, PROP_RADIUS, radius, 0);
        }
        // Decoration only: no scroll of its own. The gesture flags (elastic,
        // chain, bubble) are deliberately left alone — clearing them is what
        // stopped the stock lists from bouncing and the system right-swipe from
        // reaching the page.
        bp::lvx_object_set_scroll_dir(obj, 0);
    }
    obj
}

/// The stock page skeleton: title bar on the root (0..56), content below it.
///
/// Returns the content object, which is what the screen fills and what
/// `show()` deletes. The title is a sibling of the content, exactly like a
/// stock page: it does **not** go inside the content (then it would scroll
/// away), and the content must not cover it (then the edge swipe would land on
/// a child of ours instead of the page).
unsafe fn page_of(root: *mut c_void, title: &[u8], back: bool) -> *mut c_void {
    static mut TITLE_BUF: [u8; 64] = [0; 64];
    let ptr = core::ptr::addr_of_mut!(TITLE_BUF) as *mut u8;
    unsafe { put(ptr, 64, title) };
    let title_obj = unsafe {
        bp::lvx_page_title_create(
            root,
            ptr as *const u8,
            if back { 1 } else { 0 },
            on_title_back as *const (),
            null_mut(),
        )
    };
    unsafe { TITLE_OBJ.store(title_obj, Ordering::Release) };

    let content = unsafe { bp::lvx_content_create(root) };
    if content.is_null() {
        return content;
    }
    unsafe {
        // Same geometry the stock page gives its own content object; the
        // remaining flags stay stock, which is what makes the list scroll and
        // bounce with the firmware's own feel.
        bp::lvx_object_set_size(content, bp::CONTENT_WIDTH, bp::CONTENT_HEIGHT);
        bp::lvx_object_align(content, bp::ALIGN_TOP_MID, 0, bp::CONTENT_TOP_OFFSET);
        // A little air under the last row so it is not flush with the edge
        // when the list is scrolled to the end.
        bp::lvx_object_set_content_pad_bottom(content, 16, 0);
    }
    content
}

/// One native list row, stacked under `prev` (or at the top of `parent`).
unsafe fn row(
    parent: *mut c_void,
    prev: *mut c_void,
    primary: &[u8],
    secondary: &[u8],
    trailing: u8,
    request: u32,
) -> *mut c_void {
    let index = unsafe { ROW_NEXT % ROW_SLOTS };
    unsafe { ROW_NEXT = index + 1 };
    let (p, s) = unsafe { row_buffer(index) };
    unsafe { put(p, 128, primary) };
    let secondary_ptr = if secondary.is_empty() {
        null::<u8>()
    } else {
        unsafe { put(s, 128, secondary) };
        s as *const u8
    };
    let obj = unsafe { bp::lvx_list_row_create(parent, p as *const u8, secondary_ptr, trailing) };
    if obj.is_null() {
        return obj;
    }
    unsafe {
        if prev.is_null() {
            bp::lvx_object_align(obj, bp::ALIGN_TOP_MID, 0, ROW_GAP);
        } else {
            bp::lvx_align_to(obj, prev, bp::ALIGN_OUT_BOTTOM_MID, 0, ROW_GAP);
        }
        if request != 0 {
            bp::lvx_event_add(obj, on_row_click, EV_CLICKED, request as usize as *mut c_void);
        }
    }
    obj
}

/// A stock row with both a tap and a hold: the manager needs one of each on the
/// same line, and the prefab only differs in which events are bound.
unsafe fn row_menu(
    parent: *mut c_void,
    prev: *mut c_void,
    primary: &[u8],
    secondary: &[u8],
    trailing: u8,
    tap: u32,
    hold: u32,
) -> *mut c_void {
    let obj = unsafe { row(parent, prev, primary, secondary, trailing, tap) };
    if obj.is_null() || hold == 0 {
        return obj;
    }
    unsafe { bp::lvx_event_add(obj, on_row_hold, EV_LONG_PRESSED, hold as usize as *mut c_void) };
    obj
}

/// Sets a switch row's shown state. The row's trailing widget is stock; the
/// checked flag is what the stock manager passes for a "selected" row.
unsafe fn row_switch_state(obj: *mut c_void, primary: &[u8], secondary: &[u8], on: bool) {
    if obj.is_null() {
        return;
    }
    let index = unsafe { ROW_NEXT % ROW_SLOTS };
    unsafe { ROW_NEXT = index + 1 };
    let (p, s) = unsafe { row_buffer(index) };
    unsafe { put(p, 128, primary) };
    unsafe { put(s, 128, secondary) };
    unsafe {
        bp::lvx_list_row_update(
            obj,
            null::<u8>(),
            p as *const u8,
            s as *const u8,
            0,
            if on { 1 } else { 0 },
        );
    }
}

/// A stock switch row.
///
/// The switch is its own object inside the row, and it is the switch that owns
/// the state: a tap on it flips it and reports `VALUE_CHANGED` there, while the
/// row itself may never see a click. Binding only the row makes the switch look
/// dead: the handler never runs, and the next rebuild restores the stored
/// value.
unsafe fn row_switch(
    parent: *mut c_void,
    prev: *mut c_void,
    primary: &[u8],
    secondary: &[u8],
    on: bool,
    request: u32,
) -> *mut c_void {
    // The row body is clickable too: tapping the label is what a user does
    // first, and a switch row that ignores a tap on its own text reads as
    // broken. Both paths post the same request, and `post` keeps one pending
    // code, so a tap that reaches both still toggles once.
    let obj = unsafe { row(parent, prev, primary, secondary, bp::TRAILING_SWITCH, request) };
    if obj.is_null() {
        return obj;
    }
    let trailing = unsafe { bp::lvx_list_row_trailing(obj) };
    if !trailing.is_null() {
        unsafe {
            bp::lvx_event_add(
                trailing,
                on_switch,
                bp::EVENT_ALL,
                request as usize as *mut c_void,
            );
        }
    }
    unsafe { row_switch_state(obj, primary, secondary, on) };
    obj
}

/// A rounded, clickable box with a centred label — pad keys only. Every other
/// control on the app is a stock row.
unsafe fn pad_button(
    parent: *mut c_void,
    key: u8,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    radius: u32,
    label: &[u8],
    title_style: bool,
    decoration: bool,
) -> *mut c_void {
    let obj = unsafe { container(parent, x, y, w, h, Some(C_BUTTON), radius) };
    if obj.is_null() {
        return obj;
    }
    unsafe {
        let index = PAD_USED;
        if index < PAD_MAX {
            PAD_KEYS[index] = key;
            PAD_OBJS[index] = obj;
            PAD_RADII[index] = radius;
            PAD_USED = index + 1;
        }
        // The d-pad arrows are painted, but on this firmware a child can still
        // win the hit test and swallow the press before it reaches the pad
        // container. That is exactly the "only the hollow centre works"
        // failure: give the arrows and their labels the same handlers as the
        // pad, so whichever object is picked, the coordinates drive the map.
        let cookie = index as *mut c_void;
        if !decoration {
            bp::lvx_object_add_flag(obj, FLAG_CLICKABLE);
            if index < PAD_MAX {
                bp::lvx_event_add(obj, pad_press, EV_PRESSED, cookie);
                bp::lvx_event_add(obj, pad_release, EV_RELEASED, cookie);
                // The finger sliding off the button: without it the key stays
                // down for the rest of the session.
                bp::lvx_event_add(obj, pad_release, EV_PRESS_LOST, cookie);
            }
        } else {
            bp::lvx_object_add_flag(obj, FLAG_CLICKABLE);
            bp::lvx_object_clear_flag(obj, FLAG_SCROLLABLE);
            bp::lvx_event_add(obj, stick_press, EV_PRESSED, null_mut());
            bp::lvx_event_add(obj, stick_move, EV_PRESSING, null_mut());
            bp::lvx_event_add(obj, stick_lift, EV_RELEASED, null_mut());
            bp::lvx_event_add(obj, stick_lift, EV_PRESS_LOST, null_mut());
        }
        let text = bp::lvx_label_create(obj);
        if !text.is_null() {
            // A label must not become a dead press target either. For an arrow
            // it resolves a direction; for A/B/select/start it is its button.
            bp::lvx_object_add_flag(text, FLAG_CLICKABLE);
            bp::lvx_object_clear_flag(text, FLAG_SCROLLABLE);
            if decoration {
                bp::lvx_event_add(text, stick_press, EV_PRESSED, null_mut());
                bp::lvx_event_add(text, stick_move, EV_PRESSING, null_mut());
                bp::lvx_event_add(text, stick_lift, EV_RELEASED, null_mut());
                bp::lvx_event_add(text, stick_lift, EV_PRESS_LOST, null_mut());
            } else if index < PAD_MAX {
                bp::lvx_event_add(text, pad_press, EV_PRESSED, cookie);
                bp::lvx_event_add(text, pad_release, EV_RELEASED, cookie);
                bp::lvx_event_add(text, pad_release, EV_PRESS_LOST, cookie);
            }
            let style = if title_style {
                bp::STYLE_MISANS_DEMIBOLD_32
            } else {
                bp::STYLE_MISANS_REGULAR_24
            };
            bp::lvx_style_apply(text, style as *const c_void, 255, 0);
            bp::lvx_object_set_local_style_u32(text, PROP_TEXT_COLOR, C_TEXT, 0);
            let mut buf: [u8; 16] = [0; 16];
            unsafe { put(buf.as_mut_ptr(), 16, label) };
            bp::lvx_label_set_text(text, buf.as_ptr());
            bp::lvx_object_align(text, ALIGN_CENTER, 0, 0);
        }
    }
    obj
}

unsafe fn rect_bg(obj: *mut c_void, color: u32, radius: u32) {
    if obj.is_null() {
        return;
    }
    unsafe {
        bp::lvx_object_set_local_style_u32(obj, PROP_BG_COLOR, color, 0);
        bp::lvx_object_set_local_style_u32(obj, PROP_BG_OPA, 255, 0);
        bp::lvx_object_set_local_style_u32(obj, PROP_RADIUS, radius, 0);
    }
}

// ---------------------------------------------------------------------------
// Events
// ---------------------------------------------------------------------------

extern "C" fn on_title_back(_event: *mut c_void) {
    post(R_BACK);
}

extern "C" fn on_row_click(event: *mut c_void) {
    // A row that was held sends CLICKED when the finger finally lifts. The hold
    // already opened the delete prompt, so the release is not a second decision.
    if LONG_FIRED.swap(0, Ordering::AcqRel) != 0 {
        return;
    }
    let request = unsafe { bp::lvx_event_get_user_data(event) } as u32;
    if request != 0 {
        post(request);
    }
}

/// Long press on a row: the release click is suppressed above.
extern "C" fn on_row_hold(event: *mut c_void) {
    let request = unsafe { bp::lvx_event_get_user_data(event) } as u32;
    if request == 0 {
        return;
    }
    LONG_FIRED.store(1, Ordering::Release);
    post(request);
}

/// Trailing switch of a stock row. Only `VALUE_CHANGED` is a decision; the
/// other events the switch emits are drawing/refresh noise.
extern "C" fn on_switch(event: *mut c_void) {
    let code = unsafe { bp::lvx_event_get_code(event) };
    if code != bp::EVENT_VALUE_CHANGED {
        return;
    }
    let request = unsafe { bp::lvx_event_get_user_data(event) } as u32;
    if request != 0 {
        post(request);
    }
}

const PAD_MAX: usize = 8;
static mut PAD_KEYS: [u8; PAD_MAX] = [0; PAD_MAX];
static mut PAD_OBJS: [*mut c_void; PAD_MAX] = [core::ptr::null_mut(); PAD_MAX];
static mut PAD_RADII: [u32; PAD_MAX] = [0; PAD_MAX];
static mut PAD_USED: usize = 0;

/// Last press point on the game page. The firmware's system-back callback
/// carries no coordinates, so it reads this Y to decide whether the swipe
/// started outside the controller. Time-bounded: a stale press must never be
/// able to navigate.
static LAST_PRESS_Y: AtomicI32 = AtomicI32::new(-1);
static LAST_PRESS_MS: AtomicU32 = AtomicU32::new(0);
/// Set when the page's own swipe already queued `R_BACK`; the firmware's
/// completion callback for the same physical swipe arrives afterwards and
/// must not close the tools page it just opened.
static BACK_SERVED: AtomicU8 = AtomicU8::new(0);
static BACK_SERVED_MS: AtomicU32 = AtomicU32::new(0);
const PRESS_FRESH_MS: u32 = 1000;

fn record_press(y: i32) {
    LAST_PRESS_Y.store(y, Ordering::Release);
    LAST_PRESS_MS.store(crate::now_ms(crate::ctx()), Ordering::Release);
}

fn press_is_fresh() -> bool {
    LAST_PRESS_Y.load(Ordering::Acquire) >= 0
        && crate::now_ms(crate::ctx())
            .wrapping_sub(LAST_PRESS_MS.load(Ordering::Acquire))
            <= PRESS_FRESH_MS
}

extern "C" fn pad_press(event: *mut c_void) {
    if let Some((_x, y)) = unsafe { point_of(event) } {
        record_press(y);
    }
    let index = unsafe { bp::lvx_event_get_user_data(event) };
    if index >= PAD_MAX {
        return;
    }
    let key = unsafe { PAD_KEYS[index] };
    if key == 0 {
        return;
    }
    log_touch(b"bp", key as i32, index as i32);
    game::press(key);
    unsafe { rect_bg(PAD_OBJS[index], C_ACCENT, PAD_RADII[index]) };
}

extern "C" fn pad_release(event: *mut c_void) {
    let index = unsafe { bp::lvx_event_get_user_data(event) };
    if index >= PAD_MAX {
        return;
    }
    let key = unsafe { PAD_KEYS[index] };
    if key == 0 {
        return;
    }
    game::release(key);
    unsafe { rect_bg(PAD_OBJS[index], C_BUTTON, PAD_RADII[index]) };
}

/// Index of `key` in the pad table, or `PAD_MAX` when it is not there.
fn pad_index_of(key: u8) -> usize {
    let mut i = 0;
    while i < unsafe { PAD_USED } {
        if unsafe { PAD_KEYS[i] } == key {
            return i;
        }
        i += 1;
    }
    PAD_MAX
}

fn paint_key(key: u8, on: bool) {
    let index = pad_index_of(key);
    if index < PAD_MAX {
        unsafe {
            rect_bg(
                PAD_OBJS[index],
                if on { C_ACCENT } else { C_BUTTON },
                PAD_RADII[index],
            )
        };
    }
}

/// One arrow of the d-pad: its rectangle relative to the pad container, and the
/// key it stands for. Layout and hit-testing read the same table, so they cannot
/// drift apart.
struct PadArrow {
    key: u8,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    label: &'static [u8; 3],
}

/// The cross: 220 x 200, arms 52 wide, sides 82 x 100, hollow centre 56 px.
const PAD_ARROWS: [PadArrow; 4] = [
    PadArrow { key: game::KEY_UP, x: 88, y: 0, w: 52, h: 48, label: b"\xE2\x86\x91" },
    PadArrow { key: game::KEY_LEFT, x: 4, y: 50, w: 82, h: 100, label: b"\xE2\x86\x90" },
    PadArrow { key: game::KEY_RIGHT, x: 142, y: 50, w: 82, h: 100, label: b"\xE2\x86\x92" },
    PadArrow { key: game::KEY_DOWN, x: 88, y: 152, w: 52, h: 48, label: b"\xE2\x86\x93" },
];

/// Corner radius of an arrow; the arms share one so the cross looks drawn, not
/// assembled.
const PAD_ARROW_RADIUS: u32 = 12;

fn stick_release() {
    let key = STICK_KEY.swap(0, Ordering::AcqRel);
    if key != 0 {
        game::release(key);
        paint_key(key, false);
    }
}

/// The arrow whose rectangle contains the point, 0 when it lands in a gap.
///
/// Rectangles, not quadrants: the corners of the d-pad box are empty and must
/// not press anything, and a tap has to mean the arrow it visually hit.
fn arrow_at(x: i32, y: i32) -> u8 {
    let y = y - PAD_Y;
    for arrow in PAD_ARROWS.iter() {
        if x >= arrow.x && x < arrow.x + arrow.w && y >= arrow.y && y < arrow.y + arrow.h {
            return arrow.key;
        }
    }
    0
}

/// Maps a touch point to the direction to hold.
///
/// The press has to start inside the d-pad area to get here at all, and from
/// then on the arrow under the finger wins: land on ← and ← goes down, slide
/// onto ↑ and ← lifts while ↑ goes down — no lifting, one key at a time.
/// Only a point that is actually inside an arrow means a direction: the hollow
/// centre, the seams between the arms and the space beside the cross press
/// nothing, and the highlight follows exactly what the game receives.
fn stick_update(x: i32, y: i32) {
    if x < DPAD_X0 || x > DPAD_X1 || y < DPAD_Y0 || y > DPAD_Y1 {
        stick_release();
        return;
    }
    let key = arrow_at(x, y);
    let held = STICK_KEY.load(Ordering::Acquire);
    if key == held {
        return;
    }
    log_touch(b"dk", key as i32, held as i32);
    stick_release();
    if key != 0 {
        STICK_KEY.store(key, Ordering::Release);
        game::press(key);
        paint_key(key, true);
    }
}

extern "C" fn stick_press(event: *mut c_void) {
    let Some((x, y)) = (unsafe { point_of(event) }) else {
        log_touch(b"p0", 0, 0);
        return;
    };
    record_press(y);
    // A press that starts outside the cross is not a d-pad gesture: the pad
    // container is full width, and the empty space beside the cross (and the
    // margins around A/B) must not arm it. Dropping any state left over from
    // an earlier press (screen-off never sends RELEASED) is part of that: the
    // next PRESSING must not be able to press a direction from here.
    if x < DPAD_X0 || x > DPAD_X1 || y < DPAD_Y0 || y > DPAD_Y1 {
        log_touch(b"px", x, y);
        STICK_ON.store(0, Ordering::Release);
        stick_release();
        return;
    }
    log_touch(b"pd", x, y);
    STICK_ON.store(1, Ordering::Release);
    // A fresh EV_PRESSED always begins a new gesture. Drop what an earlier one
    // left behind: a screen-off sends no RELEASED, and `page_on_pause` has
    // already released the game keys, so a stale STICK_KEY would otherwise
    // swallow a press on the same arrow.
    stick_release();
    stick_update(x, y);
}

extern "C" fn stick_move(event: *mut c_void) {
    if STICK_ON.load(Ordering::Acquire) == 0 {
        return;
    }
    if let Some((x, y)) = unsafe { point_of(event) } {
        stick_update(x, y);
    }
}

extern "C" fn stick_lift(_event: *mut c_void) {
    STICK_ON.store(0, Ordering::Release);
    stick_release();
}

/// Swipe over the picture area (everything above the pad) is the game page's
/// own navigation: a right swipe pauses into the tools screen, nothing else
/// counts as a gesture.
///
/// The firmware's system back is swallowed on this page (see `request_back`),
/// so the only coordinate-carrying evidence is what these three handlers record.
static SWIPE_X: AtomicI32 = AtomicI32::new(0);
static SWIPE_Y: AtomicI32 = AtomicI32::new(0);
static SWIPE_VALID: AtomicU8 = AtomicU8::new(0);
/// Set once the finger has travelled far enough to the right; the actual
/// navigation waits for the lift (or a press-lost) so the page is never torn
/// down while the panel still holds the press.
static SWIPE_ARMED: AtomicU8 = AtomicU8::new(0);
static SWIPE_DX: AtomicI32 = AtomicI32::new(0);
static SWIPE_DY: AtomicI32 = AtomicI32::new(0);
/// One line per gesture, not one per `EV_PRESSING`: enough to tell "the event
/// never reached us" from "it reached us but the threshold did not".
static SWIPE_MOVED: AtomicU8 = AtomicU8::new(0);

/// Touch diagnostics: builds `touch: <tag> <a>,<b>` without `core::fmt`.
fn log_touch(tag: &[u8], a: i32, b: i32) {
    fn push_int(buf: &mut [u8; 48], mut n: usize, value: i32) -> usize {
        if value < 0 {
            buf[n] = b'-';
            n += 1;
        }
        let mut v = value.unsigned_abs();
        let mut digits = [0u8; 10];
        let mut i = 0usize;
        loop {
            digits[i] = b'0' + (v % 10) as u8;
            v /= 10;
            i += 1;
            if v == 0 {
                break;
            }
        }
        while i > 0 {
            i -= 1;
            buf[n] = digits[i];
            n += 1;
        }
        n
    }

    let mut buf = [0u8; 48];
    let mut n = 0usize;
    for &byte in tag {
        buf[n] = byte;
        n += 1;
    }
    buf[n] = b' ';
    n += 1;
    n = push_int(&mut buf, n, a);
    buf[n] = b',';
    n += 1;
    n = push_int(&mut buf, n, b);
    unsafe { crate::log_text(crate::ctx(), b"touch: ", &buf[..n]) };
}

/// Touch point of an event, in panel pixels.
///
/// `lv_event_get_indev` + `lv_indev_get_point` are bound through their flash
/// veneers (both listed in `Canopus.toml`); this firmware raises no LVGL
/// gesture event for module objects, so a swipe has to be measured from the
/// points the press/release events carry.
unsafe fn point_of(event: *mut c_void) -> Option<(i32, i32)> {
    type GetIndev = unsafe extern "C" fn(*mut c_void) -> *const c_void;
    type GetPoint = unsafe extern "C" fn(*const c_void, *mut [i32; 2]);

    const GET_INDEV: usize = 0x0C58_8DA9;
    const GET_POINT: usize = 0x0C58_7B51;

    if event.is_null() {
        return None;
    }
    let get_indev: GetIndev = unsafe { core::mem::transmute(GET_INDEV) };
    let indev = unsafe { get_indev(event) };
    if indev.is_null() {
        return None;
    }
    let mut point = [0i32; 2];
    let get_point: GetPoint = unsafe { core::mem::transmute(GET_POINT) };
    unsafe { get_point(indev, &mut point) };
    Some((point[0], point[1]))
}

/// Records the start of a page gesture. A press that begins on the controller
/// is not one: the pad owns every touch from `PAD_Y` down, and a drag that
/// starts there must leave the page exactly where it is — no pause, no page
/// switch, no firmware page-out (the system back is consumed on this screen).
extern "C" fn gesture_down(event: *mut c_void) {
    let Some((x, y)) = (unsafe { point_of(event) }) else {
        log_touch(b"s0", 0, 0);
        SWIPE_VALID.store(0, Ordering::Release);
        return;
    };
    record_press(y);
    if y >= PAD_Y {
        log_touch(b"sx", x, y);
        SWIPE_VALID.store(0, Ordering::Release);
        return;
    }
    log_touch(b"sd", x, y);
    SWIPE_X.store(x, Ordering::Relaxed);
    SWIPE_Y.store(y, Ordering::Relaxed);
    SWIPE_ARMED.store(0, Ordering::Release);
    SWIPE_MOVED.store(0, Ordering::Release);
    SWIPE_VALID.store(1, Ordering::Release);
}

/// Checks one travelling point. A qualifying rightward, roughly horizontal
/// travel only **arms** the gesture: the page is switched on lift (or on a
/// press-lost), never while the panel still owns the press.
fn swipe_observe(x: i32, y: i32) {
    if SWIPE_VALID.load(Ordering::Acquire) == 0 {
        return;
    }
    let dx = x - SWIPE_X.load(Ordering::Relaxed);
    let dy = y - SWIPE_Y.load(Ordering::Relaxed);
    if dx >= SWIPE_MIN_DX && dy.abs() <= SWIPE_MAX_DY {
        SWIPE_DX.store(dx, Ordering::Relaxed);
        SWIPE_DY.store(dy, Ordering::Relaxed);
        SWIPE_ARMED.store(1, Ordering::Release);
    }
}

fn swipe_fire(dx: i32, dy: i32) {
    if SWIPE_VALID.swap(0, Ordering::AcqRel) == 0 {
        return;
    }
    SWIPE_ARMED.store(0, Ordering::Release);
    log_touch(b"SB", dx, dy.abs());
    BACK_SERVED_MS.store(crate::now_ms(crate::ctx()), Ordering::Release);
    BACK_SERVED.store(1, Ordering::Release);
    post(R_BACK);
}

/// Movement is the primary evidence: the point read on RELEASED can already
/// be reset on this panel, which made a release-only check see dx = 0. The
/// d-pad has always relied on `EV_PRESSING`, so the threshold is evaluated
/// here and only remembered until the gesture ends.
extern "C" fn gesture_move(event: *mut c_void) {
    if SWIPE_VALID.load(Ordering::Acquire) == 0 {
        return;
    }
    if let Some((x, y)) = unsafe { point_of(event) } {
        if SWIPE_MOVED.swap(1, Ordering::AcqRel) == 0 {
            log_touch(b"sm", x, y);
        }
        swipe_observe(x, y);
    }
}

extern "C" fn gesture_up(event: *mut c_void) {
    if SWIPE_VALID.load(Ordering::Acquire) == 0 {
        return;
    }
    let armed = SWIPE_ARMED.load(Ordering::Acquire) != 0;
    let point = unsafe { point_of(event) };
    if let Some((x, y)) = point {
        let dx = x - SWIPE_X.load(Ordering::Relaxed);
        let dy = y - SWIPE_Y.load(Ordering::Relaxed);
        log_touch(b"su", dx, dy.abs());
    } else {
        log_touch(b"s0", 0, 0);
    }
    if armed {
        swipe_fire(
            SWIPE_DX.load(Ordering::Relaxed),
            SWIPE_DY.load(Ordering::Relaxed),
        );
    } else if let Some((x, y)) = point {
        let dx = x - SWIPE_X.load(Ordering::Relaxed);
        let dy = y - SWIPE_Y.load(Ordering::Relaxed);
        if dx >= SWIPE_MIN_DX && dy.abs() <= SWIPE_MAX_DY {
            swipe_fire(dx, dy);
        }
    }
    SWIPE_VALID.store(0, Ordering::Release);
    SWIPE_ARMED.store(0, Ordering::Release);
}

/// The press turned into something else (a child took it, the panel cancelled
/// it). If the finger had already travelled far enough right, that travel is
/// still a completed page gesture; otherwise the incomplete press is dropped.
extern "C" fn gesture_lost(_event: *mut c_void) {
    if SWIPE_ARMED.swap(0, Ordering::AcqRel) != 0 {
        swipe_fire(
            SWIPE_DX.load(Ordering::Relaxed),
            SWIPE_DY.load(Ordering::Relaxed),
        );
    }
    SWIPE_VALID.store(0, Ordering::Release);
}

// ---------------------------------------------------------------------------
// Lifecycle
// ---------------------------------------------------------------------------

pub unsafe fn create(c: *const ContextV1, page_root: *mut c_void) {
    PAGE_ROOT.store(page_root, Ordering::Release);
    unsafe { show(c, S_HOME) };
    // The ROM list is read from the first UI job, not here: `page_on_create`
    // runs while the page's enter animation is still playing, and a blocking
    // directory read on that path is what made the app drop frames on open.
    post(R_SCAN);
}

pub unsafe fn destroy(_c: *const ContextV1) {
    // The image lives inside the tree that is about to go.
    unsafe { present::detach() };
    unsafe { delete_screen() };
    // The box is on the page root, so the framework is taking it with the page:
    // forget the pointer instead of deleting it twice.
    DIALOG_BOX.store(core::ptr::null_mut(), Ordering::Release);
    PAGE_ROOT.store(core::ptr::null_mut(), Ordering::Release);
    REQUEST.store(0, Ordering::Release);
    PENDING.store(0, Ordering::Release);
    SELECTED.store(0xFF, Ordering::Release);
    STICK_ON.store(0, Ordering::Release);
    STICK_KEY.store(0, Ordering::Release);
    LAST_PRESS_Y.store(-1, Ordering::Release);
    BACK_SERVED.store(0, Ordering::Release);
}

/// Drops every pointer without deleting anything: the only thing
/// `canopus_mod_stop` may call, because the framework has already deleted the
/// page tree by then.
pub fn forget() {
    PAGE.store(core::ptr::null_mut(), Ordering::Release);
    TITLE_OBJ.store(core::ptr::null_mut(), Ordering::Release);
    PAGE_ROOT.store(core::ptr::null_mut(), Ordering::Release);
    DIALOG_BOX.store(core::ptr::null_mut(), Ordering::Release);
    REQUEST.store(0, Ordering::Release);
    PENDING.store(0, Ordering::Release);
    JOB.store(0, Ordering::Release);
    SELECTED.store(0xFF, Ordering::Release);
}

pub fn post(request: u32) {
    REQUEST.store(request + 1, Ordering::Release);
}

pub fn resume() {
    JOB.store(0, Ordering::Release);
}

/// System back: `true` when a screen consumed it, `false` on the home screen so
/// the firmware closes the app with its own transition.
///
/// The game screen never lets the firmware finish the page. The callback has
/// no coordinates, so the decision uses the last press the page recorded:
/// outside the controller means the same right swipe the page handles itself,
/// inside means a control-area swipe and it must do nothing. The module's own
/// movement-based swipe is the primary path; this is the fallback for the case
/// where the firmware takes the travelling touch before `EV_PRESSING` arrives.
/// A short freshness window keeps a stale press from ever navigating.
pub fn request_back() -> bool {
    // A message box takes the gesture: it is modal, and "back" means "dismiss",
    // never "leave the page underneath".
    if !DIALOG_BOX.load(Ordering::Acquire).is_null() {
        post(R_MODAL_CLOSE);
        return true;
    }
    let screen = SCREEN.load(Ordering::Acquire);
    if screen == S_HOME {
        return false;
    }
    if screen == S_GAME {
        log_touch(
            b"RB",
            if press_is_fresh() { LAST_PRESS_Y.load(Ordering::Acquire) } else { -1 },
            0,
        );
        if press_is_fresh() && LAST_PRESS_Y.load(Ordering::Acquire) < PAD_Y {
            post(R_BACK);
        }
        BACK_SERVED.store(0, Ordering::Release);
        return true;
    }
    if screen == S_TOOLS && BACK_SERVED.swap(0, Ordering::AcqRel) != 0 {
        let since = crate::now_ms(crate::ctx())
            .wrapping_sub(BACK_SERVED_MS.load(Ordering::Acquire));
        if since <= PRESS_FRESH_MS {
            log_touch(b"rt", since as i32, 0);
            return true;
        }
    }
    post(R_BACK);
    true
}

/// Called from the frame pump (Supervisor timer task): queue the pending work
/// onto the UI task. No LVGL here.
pub unsafe fn pump(c: *const ContextV1) {
    if PENDING.load(Ordering::Acquire) == 0 && REQUEST.load(Ordering::Acquire) == 0 {
        return;
    }
    if JOB.swap(1, Ordering::AcqRel) != 0 {
        return;
    }
    let Some(ctx) = (unsafe { (c as *const CanopusContext).as_ref() }) else {
        JOB.store(0, Ordering::Release);
        return;
    };
    let Some(ui) = (unsafe { ctx.ui.as_ref() }) else {
        JOB.store(0, Ordering::Release);
        return;
    };
    if unsafe { (ui.post)(c, job, core::ptr::null_mut()) } < 0 {
        JOB.store(0, Ordering::Release);
    }
}

extern "C" fn job(c: *const ContextV1, _data: *mut c_void) {
    JOB.store(0, Ordering::Release);
    if !crate::page_active() {
        return;
    }
    for _ in 0..4 {
        let pending = PENDING.swap(0, Ordering::AcqRel);
        if pending != 0 {
            unsafe { do_pending(c, pending) };
        }
        let request = REQUEST.swap(0, Ordering::AcqRel);
        if request == 0 {
            break;
        }
        unsafe { apply(c, request - 1) };
    }
}

unsafe fn do_pending(c: *const ContextV1, code: u8) {
    let Some(index) = selected() else {
        unsafe { show(c, S_HOME) };
        return;
    };
    if let Err(reason) = unsafe { game::start(c, index) } {
        set_message("无法开始游戏", reason);
        MSG_NEXT.store(S_LAUNCH, Ordering::Release);
        unsafe { show(c, S_MESSAGE) };
        return;
    }
    if code >= 3 {
        let slot = code - 3;
        if let Err(reason) = unsafe { game::load_slot(c, slot) } {
            unsafe { game::discard(c) };
            set_message("读档失败", reason);
            MSG_NEXT.store(S_LAUNCH, Ordering::Release);
            unsafe { show(c, S_MESSAGE) };
            return;
        }
    } else if code == 2 {
        // "Continue" without an automatic state is a new game, not an error.
        let _ = unsafe { game::load_slot(c, store::SLOT_AUTO) };
    }
    unsafe { show(c, S_GAME) };
}

/// Whether the running game already has a save in `slot`.
unsafe fn slot_occupied(c: *const ContextV1, slot: u8) -> bool {
    let Some(index) = game::rom_index() else { return false };
    let Some(rom) = store::rom(index) else { return false };
    let dir = store::game_dir(rom.name());
    unsafe { store::slot_info(c, &dir, slot, game::signature()) }.is_some()
}

/// `11-22 14:33 · 3.2 KB`, or `空`. Returns whether the slot holds a save.
unsafe fn slot_desc(c: *const ContextV1, slot: u8, out: &mut Buf<128>) -> bool {
    let Some(index) = selected() else { return false };
    let Some(rom) = store::rom(index) else { return false };
    let dir = store::game_dir(rom.name());
    match unsafe { store::slot_info(c, &dir, slot, game::signature()) } {
        Some(info) => {
            let mut size = [0u8; 24];
            let n = size_text(&mut size, info.bytes);
            if info.mtime != 0 {
                let mut stamp = [0u8; 16];
                let m = store::stamp_text(&mut stamp, info.mtime);
                out.push(&stamp[..m]);
                out.push(b" \xC2\xB7 ");
            }
            out.push(&size[..n]);
            true
        }
        None => {
            out.push(b"\xE7\xA9\xBA");
            false
        }
    }
}

/// Tapped a row: "save or read". The quick and automatic files cannot be
/// written from here, so their left button is "cancel"; the right one still
/// reads.
unsafe fn open_slot_dialog(c: *const ContextV1, slot: u8) {
    let mut body = Buf::<128>::new();
    body.push(slot_title(slot).as_bytes());
    body.push(b"\n");
    unsafe { slot_desc(c, slot, &mut body) };
    let savable = (1..=5).contains(&slot);
    unsafe {
        if savable {
            open_dialog(
                body.bytes(),
                "保存".as_bytes(),
                "读取".as_bytes(),
                R_MGR_SAVE + slot as u32,
                R_MGR_LOAD + slot as u32,
            );
        } else {
            open_dialog(
                body.bytes(),
                "取消".as_bytes(),
                "读取".as_bytes(),
                0,
                R_MGR_LOAD + slot as u32,
            );
        }
    }
}

/// Held a row: "delete this?" — with the save's own timestamp in the body, so
/// the user knows which file is about to go.
unsafe fn open_delete_dialog(c: *const ContextV1, slot: u8) {
    let mut body = Buf::<128>::new();
    body.push("删除 ".as_bytes());
    body.push(slot_title(slot).as_bytes());
    body.push(b"\n");
    if !unsafe { slot_desc(c, slot, &mut body) } {
        return;
    }
    unsafe {
        open_dialog(
            body.bytes(),
            "取消".as_bytes(),
            "删除".as_bytes(),
            0,
            R_MGR_DELETE_DO + slot as u32,
        );
    }
}

/// Saving over an existing slot asks once more, again showing what is in it.
unsafe fn open_overwrite_dialog(c: *const ContextV1, slot: u8) {
    let mut body = Buf::<128>::new();
    body.push(slot_title(slot).as_bytes());
    body.push(" 已有存档\n".as_bytes());
    unsafe { slot_desc(c, slot, &mut body) };
    body.push("\n覆盖后原来那份就没了".as_bytes());
    unsafe {
        open_dialog(
            body.bytes(),
            "取消".as_bytes(),
            "覆盖".as_bytes(),
            0,
            R_MGR_SAVE_DO + slot as u32,
        );
    }
}

/// Writes the running game into `slot` and stays on the manage page: the row's
/// timestamp is the confirmation, and it changes on the rebuild.
unsafe fn save_and_report(c: *const ContextV1, slot: u8) {
    if let Err(reason) = unsafe { game::save_slot(c, slot) } {
        set_message("没有保存成功", reason);
        MSG_NEXT.store(S_MANAGE, Ordering::Release);
        unsafe { show(c, S_MESSAGE) };
        return;
    }
    unsafe { show(c, S_MANAGE) };
}

/// Removes one save of the selected game and refreshes the manage page.
unsafe fn delete_and_report(c: *const ContextV1, slot: u8) {
    let Some(index) = selected() else {
        unsafe { show(c, S_SLOTS) };
        return;
    };
    let Some(rom) = store::rom(index) else {
        unsafe { show(c, S_SLOTS) };
        return;
    };
    let dir = store::game_dir(rom.name());
    match unsafe { store::delete_slot(c, &dir, slot) } {
        Ok(()) => unsafe { show(c, S_MANAGE) },
        Err(reason) => {
            set_message("没删掉", reason);
            MSG_NEXT.store(S_MANAGE, Ordering::Release);
            unsafe { show(c, S_MESSAGE) };
        }
    }
}

unsafe fn apply(c: *const ContextV1, request: u32) {
    if request >= R_ROM && request < R_ROM + 48 {
        SELECTED.store((request - R_ROM) as u8, Ordering::Release);
        unsafe { show(c, S_LAUNCH) };
        return;
    }
    // ---- save manager ------------------------------------------------------
    // Every dialog below is the stock prefab; the request codes only say which
    // question was answered.
    if request >= R_MGR_ROW && request < R_MGR_ROW + 8 {
        unsafe { open_slot_dialog(c, (request - R_MGR_ROW) as u8) };
        return;
    }
    if request >= R_MGR_LONG && request < R_MGR_LONG + 8 {
        unsafe { open_delete_dialog(c, (request - R_MGR_LONG) as u8) };
        return;
    }
    if request >= R_MGR_LOAD && request < R_MGR_LOAD + 8 {
        unsafe { load_and_resume(c, (request - R_MGR_LOAD) as u8, S_MANAGE) };
        return;
    }
    if request >= R_MGR_SAVE && request < R_MGR_SAVE + 8 {
        let slot = (request - R_MGR_SAVE) as u8;
        // Only 1-5 are save targets; the quick and automatic files belong to
        // the emulator, and the dialog for those two does not offer "save".
        if unsafe { slot_occupied(c, slot) } {
            unsafe { open_overwrite_dialog(c, slot) };
        } else {
            unsafe { save_and_report(c, slot) };
        }
        return;
    }
    if request >= R_MGR_SAVE_DO && request < R_MGR_SAVE_DO + 8 {
        unsafe { save_and_report(c, (request - R_MGR_SAVE_DO) as u8) };
        return;
    }
    if request >= R_MGR_DELETE_DO && request < R_MGR_DELETE_DO + 8 {
        unsafe { delete_and_report(c, (request - R_MGR_DELETE_DO) as u8) };
        return;
    }
    if request >= R_LOAD && request < R_LOAD + 8 {
        let slot = (request - R_LOAD) as u8;
        if game::running() {
            unsafe { load_and_resume(c, slot, S_TOOLS) };
        } else {
            PENDING.store(3 + slot, Ordering::Release);
            unsafe { show(c, S_LOADING) };
        }
        return;
    }
    match request {
        R_RESUME => {
            let mut name = [0u8; 64];
            let len = unsafe { store::last_rom(c, &mut name) };
            match store::index_of(&name[..len]) {
                Some(index) => {
                    SELECTED.store(index, Ordering::Release);
                    let has_auto = unsafe { auto_len(c) }.is_some();
                    PENDING.store(if has_auto { 2 } else { 1 }, Ordering::Release);
                    unsafe { show(c, S_LOADING) };
                }
                None => unsafe { show(c, S_LIBRARY) },
            }
        }
        R_FIX_INDEX => {
            unsafe {
                store::prune_index(c);
                store::scan_roms(c);
            }
            log_scan(c);
            unsafe { show(c, S_LIBRARY) };
        }
        R_SCAN => {
            unsafe {
                store::ensure_layout(c);
                // 043 has no directory service, so `roms/index.txt` is the
                // only way the library learns a file name. Make sure the file
                // exists — with its format written inside it — before the
                // first scan, otherwise a fresh install can only say "the list
                // is missing" and has no way to fix itself.
                store::ensure_index_template(c);
                store::scan_roms(c);
            }
            log_scan(c);
            unsafe { show(c, SCREEN.load(Ordering::Acquire)) };
        }
        R_HOME => {
            if game::running() {
                unsafe { game::stop(c) };
            }
            unsafe { show(c, S_HOME) };
        }
        R_LIBRARY => {
            unsafe {
                store::ensure_index_template(c);
                store::scan_roms(c);
            }
            LIB_PAGE.store(0, Ordering::Release);
            unsafe { show(c, S_LIBRARY) };
        }
        R_LIB_MORE => {
            let roms = store::rom_count() as u32;
            let pages = roms.div_ceil(PAGE_ROWS as u32).max(1) as u8;
            let next = (LIB_PAGE.load(Ordering::Acquire) + 1).min(pages - 1);
            LIB_PAGE.store(next, Ordering::Release);
            unsafe { show(c, S_LIBRARY) };
        }
        R_SETTINGS => {
            SETTINGS_ORIGIN.store(0, Ordering::Release);
            unsafe { show(c, S_SETTINGS) }
        }
        R_SETTINGS_TOOLS => {
            SETTINGS_ORIGIN.store(1, Ordering::Release);
            unsafe { show(c, S_SETTINGS) }
        }
        R_MANAGE => {
            if selected().and_then(store::rom).is_some() {
                unsafe { show(c, S_MANAGE) };
            } else {
                unsafe { show(c, S_LIBRARY) };
            }
        }
        R_MODAL_CLOSE => unsafe { close_dialog() },
        R_BACK => unsafe { go_back(c) },
        R_CONTINUE => {
            let has_auto = unsafe { auto_len(c) }.is_some();
            PENDING.store(if has_auto { 2 } else { 1 }, Ordering::Release);
            unsafe { show(c, S_LOADING) };
        }
        R_NEW => {
            PENDING.store(1, Ordering::Release);
            unsafe { show(c, S_LOADING) };
        }
        R_SLOTS => {
            if selected().and_then(store::rom).is_some() {
                unsafe { show(c, S_SLOTS) };
            } else {
                unsafe { show(c, S_LIBRARY) };
            }
        }
        R_QUICK_SAVE => match unsafe { game::save_slot(c, store::SLOT_QUICK) } {
            Ok(_) => unsafe { show(c, S_TOOLS) },
            Err(reason) => {
                set_message("没有保存成功", reason);
                MSG_NEXT.store(S_TOOLS, Ordering::Release);
                unsafe { show(c, S_MESSAGE) };
            }
        },
        R_QUICK_LOAD => unsafe { load_and_resume(c, store::SLOT_QUICK, S_TOOLS) },
        R_TOOLS_CLOSE => unsafe { close_tools(c) },
        R_LATCH => {
            let on = !unsafe { store::latch_enabled(c) };
            unsafe { store::set_latch(c, on) };
            game::set_latch(on);
            unsafe { show(c, S_SETTINGS) };
        }
        R_AUTOSAVE => {
            let on = !unsafe { store::save_on_exit(c) };
            unsafe { store::set_save_on_exit(c, on) };
            unsafe { show(c, S_SETTINGS) };
        }
        R_MSG_OK => unsafe { leave_message(c) },
        _ => {}
    }
}

/// Leaves the tools screen for the paused game. The picture object was deleted
/// with the tools page, so the game screen is rebuilt and reattached.
unsafe fn close_tools(c: *const ContextV1) {
    game::set_paused(false);
    crate::reset_active_counters();
    unsafe { show(c, S_GAME) };
}

/// Restores `slot` and drops straight back into the picture. `back` is where a
/// failure lands: the manager page, or the tools page for the quick slot.
unsafe fn load_and_resume(c: *const ContextV1, slot: u8, back: u8) {
    match unsafe { game::load_slot(c, slot) } {
        Ok(_) => {
            game::set_paused(false);
            crate::reset_active_counters();
            unsafe { show(c, S_GAME) };
        }
        Err(reason) => {
            set_message("没有读取成功", reason);
            MSG_NEXT.store(back, Ordering::Release);
            unsafe { show(c, S_MESSAGE) };
        }
    }
}

unsafe fn leave_message(c: *const ContextV1) {
    let next = MSG_NEXT.load(Ordering::Acquire);
    if next == S_GAME && game::running() {
        unsafe { show(c, S_GAME) };
    } else if next == S_LAUNCH && selected().and_then(store::rom).is_some() {
        unsafe { show(c, S_LAUNCH) };
    } else if next == S_MANAGE && selected().and_then(store::rom).is_some() {
        unsafe { show(c, S_MANAGE) };
    } else {
        unsafe { show(c, S_HOME) };
    }
}

unsafe fn go_back(c: *const ContextV1) {
    match SCREEN.load(Ordering::Acquire) {
        S_MESSAGE => unsafe { leave_message(c) },
        S_LIBRARY => unsafe { show(c, S_HOME) },
        S_SETTINGS => {
            // Settings can be opened from home or from the tools page over a
            // paused game; back has to land where the user came from.
            let origin = SETTINGS_ORIGIN.swap(0, Ordering::AcqRel);
            if origin == 1 && game::running() {
                unsafe { show(c, S_TOOLS) };
            } else {
                unsafe { show(c, S_HOME) };
            }
        }
        S_SLOTS => unsafe { show(c, S_LAUNCH) },
        S_MANAGE => unsafe { show(c, S_TOOLS) },
        S_LAUNCH => unsafe { show(c, S_LIBRARY) },
        S_LOADING => {
            PENDING.store(0, Ordering::Release);
            unsafe { show(c, S_LAUNCH) };
        }
        S_TOOLS => unsafe { close_tools(c) },
        S_GAME => {
            // The title bar's back used to end the game outright, which on a
            // single-point panel is one stray tap away from losing a run. It
            // now pauses into the tools page; exiting is an explicit row
            // there, and it still writes the automatic state.
            if game::running() {
                game::set_paused(true);
                unsafe { show(c, S_TOOLS) };
            } else {
                unsafe { show(c, S_HOME) };
            }
        }
        _ => {}
    }
}

// ---------------------------------------------------------------------------
// Screen plumbing
// ---------------------------------------------------------------------------

unsafe fn show(c: *const ContextV1, screen: u8) {
    // The box live on the page root, not in the content, so it survives
    // `delete_screen` and has to be closed first.
    unsafe { close_dialog() };
    LONG_FIRED.store(0, Ordering::Release);
    // The image belongs to the tree about to be deleted.
    unsafe { present::detach() };
    unsafe { delete_screen() };
    SCREEN.store(screen, Ordering::Release);

    let root = PAGE_ROOT.load(Ordering::Acquire);
    if root.is_null() {
        return;
    }
    unsafe { crate::log_text(c, b"ui: ", screen_name(screen)) };

    // The game screen owns its own skeleton: no stock title bar, so the
    // picture and the pad can use all 480 px. It is also the only screen
    // allowed to self-draw, and the only one that navigates by its own swipe:
    // the firmware's system back is swallowed there (see `request_back`).
    if screen == S_GAME {
        TITLE_OBJ.store(core::ptr::null_mut(), Ordering::Release);
        let content = unsafe { container(root, 0, 0, W, PANEL_H, Some(0x000000), 0) };
        if content.is_null() {
            return;
        }
        PAGE.store(content, Ordering::Release);
        unsafe { build_game(content) };
        return;
    }

    let (title, back): (&[u8], bool) = match screen {
        S_HOME => (b"nespro", false),
        S_LIBRARY => (b"\xE6\xB8\xB8\xE6\x88\x8F\xE5\xBA\x93", true),
        S_LAUNCH => (unsafe { selected().and_then(store::rom).map(|r| r.display()).unwrap_or(&b""[..]) }, true),
        S_SLOTS => (b"\xE5\xAD\x98\xE6\xA1\xA3", true),
        S_SETTINGS => (b"\xE8\xAE\xBE\xE7\xBD\xAE", true),
        S_LOADING => (b"", false),
        S_MESSAGE => (b"\xE6\x8F\x90\xE7\xA4\xBA", true),
        S_TOOLS => (b"\xE5\xB7\xA5\xE5\x85\xB7", true),
        S_MANAGE => (b"\xE7\xAE\xA1\xE7\x90\x86\xE5\xAD\x98\xE6\xA1\xA3", true),
        _ => (b"", true),
    };
    let content = unsafe { page_of(root, title, back) };
    if content.is_null() {
        return;
    }
    PAGE.store(content, Ordering::Release);
    match screen {
        S_HOME => unsafe { build_home(c, content) },
        S_LIBRARY => unsafe { build_library(content) },
        S_LAUNCH => unsafe { build_launch(c, content) },
        S_SLOTS => unsafe { build_slots(c, content) },
        S_SETTINGS => unsafe { build_settings(c, content) },
        S_LOADING => unsafe { build_loading(content) },
        S_MESSAGE => unsafe { build_message(content) },
        S_TOOLS => unsafe { build_tools(c, content) },
        S_MANAGE => unsafe { build_manage(c, content) },
        _ => {}
    }
}

fn screen_name(screen: u8) -> &'static [u8] {
    match screen {
        S_HOME => b"home\0",
        S_LIBRARY => b"library\0",
        S_LAUNCH => b"launch\0",
        S_SLOTS => b"slots\0",
        S_SETTINGS => b"settings\0",
        S_GAME => b"game\0",
        S_LOADING => b"loading\0",
        S_MESSAGE => b"message\0",
        S_TOOLS => b"tools\0",
        S_MANAGE => b"manage\0",
        _ => b"?\0",
    }
}

fn selected() -> Option<u8> {
    let index = SELECTED.load(Ordering::Acquire);
    if index == 0xFF {
        None
    } else {
        Some(index)
    }
}


fn slot_title(slot: u8) -> &'static str {
    match slot {
        store::SLOT_AUTO => "自动保存",
        store::SLOT_QUICK => "快速存档",
        1 => "槽位 1",
        2 => "槽位 2",
        3 => "槽位 3",
        4 => "槽位 4",
        _ => "槽位 5",
    }
}

// ---------------------------------------------------------------------------
// Home
// ---------------------------------------------------------------------------

unsafe fn build_home(c: *const ContextV1, content: *mut c_void) {
    unsafe {
        let mut prev = null_mut();

        // ---- continue ------------------------------------------------------
        let mut name = [0u8; 64];
        let len = store::last_rom(c, &mut name);
        let last = if len > 0 { store::index_of(&name[..len]) } else { None };
        match last.and_then(store::rom) {
            Some(rom) => {
                let mut head = [0u8; 24];
                let n = size_text(&mut head, rom.size_bytes());
                let mut text = [0u8; 40];
                let a = lit(&mut text, "继续 · ".as_bytes());
                let b = lit(&mut text[a..], &head[..n]);
                prev = unsafe {
                    row(
                        content,
                        prev,
                        rom.display(),
                        &text[..a + b],
                        bp::TRAILING_FORWARD,
                        R_RESUME,
                    )
                };
            }
            None => {
                prev = unsafe {
                    row(
                        content,
                        prev,
                        b"\xE8\xBF\x98\xE6\xB2\xA1\xE6\x9C\x89\xE7\x8E\xA9\xE8\xBF\x87\xE7\x9A\x84\xE6\xB8\xB8\xE6\x88\x8F",
                        b"\xE4\xBB\x8E\xE6\xB8\xB8\xE6\x88\x8F\xE5\xBA\x93\xE9\x80\x89\xE4\xB8\x80\xE4\xB8\xAA\xE5\xBC\x80\xE5\xA7\x8B",
                        bp::TRAILING_FORWARD,
                        R_LIBRARY,
                    )
                };
            }
        }

        // ---- library -------------------------------------------------------
        let roms = store::rom_count();
        let mut text = [0u8; 32];
        let n = if roms == 0 {
            lit(&mut text, b"\xE8\xBF\x98\xE6\xB2\xA1\xE6\x9C\x89\xE5\xAF\xBC\xE5\x85\xA5\xE6\xB8\xB8\xE6\x88\x8F")
        } else {
            let a = dec(&mut text, roms as u32);
            let b = lit(&mut text[a..], b" \xE4\xB8\xAA\xE6\xB8\xB8\xE6\x88\x8F");
            a + b
        };
        prev = unsafe {
            row(
                content,
                prev,
                b"\xE6\xB8\xB8\xE6\x88\x8F\xE5\xBA\x93",
                &text[..n],
                bp::TRAILING_FORWARD,
                R_LIBRARY,
            )
        };

        // ---- settings ------------------------------------------------------
        unsafe {
            row(
                content,
                prev,
                b"\xE8\xAE\xBE\xE7\xBD\xAE",
                b"\xE6\x8C\x89\xE9\x94\xAE\xE4\xB8\x8E\xE5\x85\xB3\xE4\xBA\x8E",
                bp::TRAILING_FORWARD,
                R_SETTINGS,
            )
        };
    }
}

// ---------------------------------------------------------------------------
// Library
// ---------------------------------------------------------------------------

/// Prints one line about the last scan.
///
/// The library screen can only speak to the wrist; this is what a log dump
/// shows. When "the file is there and the app does not see it", these numbers
/// already separate the two causes: `lines` counts names the list actually
/// contained, `missing` counts names whose file `stat` could not confirm.
unsafe fn log_scan(c: *const ContextV1) {
    let (lines, dead) = store::index_stats();
    let (src, err) = store::index_source();
    let mut text = [0u8; 128];
    let mut n = 0usize;
    n += lit(&mut text[n..], b"root ");
    n += lit(&mut text[n..], store::root_path());
    n += lit(
        &mut text[n..],
        match src {
            store::SRC_VFS => b" vfs e",
            store::SRC_SERVICE => b" svc e",
            _ => b" none e",
        },
    );
    n += dec(&mut text[n..], err as u32);
    n += lit(&mut text[n..], b" | ");
    n += dec(&mut text[n..], lines as u32);
    n += lit(&mut text[n..], b"L ");
    n += dec(&mut text[n..], dead as u32);
    n += lit(&mut text[n..], b"D roms ");
    n += dec(&mut text[n..], store::rom_count() as u32);
    if store::index_missing() {
        n += lit(&mut text[n..], b", no list");
    }
    if store::scan_failed() {
        n += lit(&mut text[n..], b", scan failed");
    }
    unsafe { crate::log_text(c, b"lib: ", &text[..n]) };
}

unsafe fn build_library(content: *mut c_void) {
    unsafe {
        let mut prev = null_mut();
        let roms = store::rom_count();
        if roms == 0 {
            prev = row(
                content,
                prev,
                b"\xE8\xBF\x98\xE6\xB2\xA1\xE6\x9C\x89\xE6\xB8\xB8\xE6\x88\x8F",
                b"\xE7\x94\xA8\xE6\x89\x8B\xE6\x9C\xBA\xE7\xAB\xAF nespro \xE5\x90\x8C\xE6\xAD\xA5\xE5\x99\xA8\xE6\xB7\xBB\xE5\x8A\xA0",
                bp::TRAILING_NONE,
                0,
            );
            row(
                content,
                prev,
                b"\xE9\x87\x8D\xE6\x96\xB0\xE6\x89\xAB\xE6\x8F\x8F",
                b"",
                bp::TRAILING_FORWARD,
                R_SCAN,
            );
            return;
        }

        // One scrolling list, like the stock library. `PAGE_ROWS` bounds how
        // many row objects one page creates; anything past it is one "load
        // more" row at the bottom of the list, which reads as the list
        // continuing rather than as a pager sitting on top of it.
        let start = LIB_PAGE.load(Ordering::Acquire) as usize * PAGE_ROWS as usize;
        let start = start.min(roms as usize);
        let end = (start + PAGE_ROWS as usize).min(roms as usize);
        for i in start..end {
            let Some(rom) = store::rom(i as u8) else { continue };
            let mut size = [0u8; 24];
            let n = size_text(&mut size, rom.size_bytes());
            prev = row(
                content,
                prev,
                rom.display(),
                &size[..n],
                bp::TRAILING_FORWARD,
                R_ROM + i as u32,
            );
        }
        if end < roms as usize {
            let mut text = [0u8; 32];
            let a = dec(&mut text, end as u32);
            let b = lit(&mut text[a..], b" / ");
            let c2 = dec(&mut text[a + b..], roms as u32);
            row(
                content,
                prev,
                b"\xE6\x9B\xB4\xE5\xA4\x9A\xE6\xB8\xB8\xE6\x88\x8F",
                &text[..a + b + c2],
                bp::TRAILING_FORWARD,
                R_LIB_MORE,
            );
        }
    }
}

// ---------------------------------------------------------------------------
// Launch flow
// ---------------------------------------------------------------------------

unsafe fn auto_len(c: *const ContextV1) -> Option<u32> {
    let index = selected()?;
    let rom = store::rom(index)?;
    let dir = store::game_dir(rom.name());
    let signature = unsafe { store::rom_signature(c, index) }.unwrap_or(0);
    unsafe { store::slot_info(c, &dir, store::SLOT_AUTO, signature) }.map(|info| info.bytes)
}

unsafe fn saved_count(c: *const ContextV1, dir: &store::GameDir, signature: u32) -> u32 {
    let mut n = 0;
    for slot in 1..=store::SLOT_COUNT {
        if unsafe { store::slot_info(c, dir, slot, signature) }.is_some() {
            n += 1;
        }
    }
    n
}

unsafe fn build_launch(c: *const ContextV1, content: *mut c_void) {
    let Some(index) = selected() else { return };
    let Some(rom) = store::rom(index) else { return };
    unsafe {
        let dir = store::game_dir(rom.name());
        let signature = store::rom_signature(c, index).unwrap_or(0);
        let latest = unsafe { store::slot_info(c, &dir, store::SLOT_AUTO, signature) }
            .map(|info| info.bytes);
        let mut prev = null_mut();

        let mut text = [0u8; 40];
        let n = match latest {
            Some(bytes) => {
                let mut size = [0u8; 24];
                let m = size_text(&mut size, bytes);
                let a = lit(&mut text, b"\xE5\xB7\xB2\xE4\xBF\x9D\xE5\xAD\x98 \xC2\xB7 ");
                let b = lit(&mut text[a..], &size[..m]);
                a + b
            }
            None => lit(&mut text, b"\xE8\xBF\x98\xE6\xB2\xA1\xE6\x9C\x89\xE5\xAD\x98\xE6\xA1\xA3 \xC2\xB7 \xE4\xBB\x8E\xE5\xA4\xB4\xE5\xBC\x80\xE5\xA7\x8B"),
        };
        prev = row(
            content,
            prev,
            b"\xE7\xBB\xA7\xE7\xBB\xAD\xE4\xB8\x8A\xE6\xAC\xA1",
            &text[..n],
            bp::TRAILING_FORWARD,
            R_CONTINUE,
        );

        let saved = saved_count(c, &dir, signature);
        let mut text = [0u8; 40];
        let a = dec(&mut text, saved);
        let b = lit(&mut text[a..], b" / ");
        let c2 = dec(&mut text[a + b..], store::SLOT_COUNT as u32);
        let d = lit(&mut text[a + b + c2..], b" \xE4\xB8\xAA\xE5\xB7\xB2\xE7\x94\xA8");
        prev = row(
            content,
            prev,
            b"\xE5\xAD\x98\xE6\xA1\xA3\xE6\xA7\xBD\xE4\xBD\x8D",
            &text[..a + b + c2 + d],
            bp::TRAILING_FORWARD,
            R_SLOTS,
        );

        prev = row(
            content,
            prev,
            b"\xE9\x87\x8D\xE6\x96\xB0\xE5\xBC\x80\xE5\xA7\x8B",
            b"\xE4\xB8\x8D\xE8\xAF\xBB\xE5\x8F\x96\xE5\xAD\x98\xE6\xA1\xA3",
            bp::TRAILING_FORWARD,
            R_NEW,
        );

        row(
            content,
            prev,
            b"\xE6\xAF\x8F\xE4\xB8\xAA\xE6\xB8\xB8\xE6\x88\x8F\xE5\x88\x86\xE5\xBC\x80\xE5\xAD\x98\xE6\xA1\xA3",
            b"\xE5\xB7\xA6\xE6\xBB\x91\xE6\x89\x93\xE5\xBC\x80\xE5\xB7\xA5\xE5\x85\xB7",
            bp::TRAILING_NONE,
            0,
        );
    }
}

unsafe fn build_slots(c: *const ContextV1, content: *mut c_void) {
    let Some(index) = selected() else { return };
    let Some(rom) = store::rom(index) else { return };
    unsafe {
        let dir = store::game_dir(rom.name());
        let signature = store::rom_signature(c, index).unwrap_or(0);
        let mut prev = null_mut();
        // Automatic and quick saves first: they are the two the user did not
        // file by hand, and the two that fill up on their own.
        let order: [u8; 7] = [
            store::SLOT_AUTO,
            store::SLOT_QUICK,
            1,
            2,
            3,
            4,
            5,
        ];
        for slot in order {
            let info = unsafe { store::slot_info(c, &dir, slot, signature) };
            let mut text = Buf::<96>::new();
            match info {
                Some(info) => {
                    if info.mtime != 0 {
                        let mut stamp = [0u8; 16];
                        let m = store::stamp_text(&mut stamp, info.mtime);
                        text.push(&stamp[..m]);
                        text.push(b" \xC2\xB7 ");
                    }
                    let mut size = [0u8; 24];
                    let n = size_text(&mut size, info.bytes);
                    text.push(&size[..n]);
                }
                // An empty slot starts a new game instead of restoring one.
                None => {
                    text.push(b"\xE7\xA9\xBA \xC2\xB7 \xE5\xBC\x80\xE5\xA7\x8B\xE6\x96\xB0\xE6\xB8\xB8\xE6\x88\x8F");
                }
            }
            let request = if info.is_some() { R_LOAD + slot as u32 } else { R_NEW };
            prev = row(
                content,
                prev,
                slot_title(slot).as_bytes(),
                text.bytes(),
                bp::TRAILING_FORWARD,
                request,
            );
        }
        row(
            content,
            prev,
            b"\xE7\xAE\xA1\xE7\x90\x86\xE5\xAD\x98\xE6\xA1\xA3",
            b"\xE5\x88\xA0\xE9\x99\xA4\xE4\xB8\x8D\xE8\xA6\x81\xE7\x9A\x84\xE5\xAD\x98\xE6\xA1\xA3",
            bp::TRAILING_FORWARD,
            R_MANAGE,
        );
    }
}

/// Every save of the running game: 1-5 with their timestamps, then the two the
/// emulator writes itself. Tapping asks "save or read", holding asks to delete.
unsafe fn build_manage(c: *const ContextV1, content: *mut c_void) {
    unsafe {
        let mut prev = null_mut();
        for slot in 1..=5u8 {
            prev = manage_row(c, content, prev, slot);
        }
        prev = manage_row(c, content, prev, store::SLOT_QUICK);
        manage_row(c, content, prev, store::SLOT_AUTO);
    }
}

unsafe fn manage_row(
    c: *const ContextV1,
    content: *mut c_void,
    prev: *mut c_void,
    slot: u8,
) -> *mut c_void {
    let mut sub = Buf::<128>::new();
    unsafe { slot_desc(c, slot, &mut sub) };
    unsafe {
        row_menu(
            content,
            prev,
            slot_title(slot).as_bytes(),
            sub.bytes(),
            bp::TRAILING_FORWARD,
            R_MGR_ROW + slot as u32,
            R_MGR_LONG + slot as u32,
        )
    }
}

// ---------------------------------------------------------------------------
// Message box (the stock prefab)
// ---------------------------------------------------------------------------

/// `lvx_msgbox_create(parent, page)`. The second argument is the firmware page:
/// 043 routes the page's back gesture to the box when it is given one, which is
/// what makes a swipe close the dialog instead of leaving the app.
unsafe fn msgbox_create(parent: *mut c_void, page: *mut c_void) -> *mut c_void {
    type F = extern "C" fn(*mut c_void, *mut c_void) -> *mut c_void;
    let f: F = unsafe {
        core::mem::transmute(canopus_target_generated::CANOPUS_FW_LVX_MSGBOX_CREATE_CALLABLE)
    };
    unsafe { f(parent, page) }
}

/// `lvx_msgbox_set_content(box, mode, title, body, aux, buttons, count)`.
/// Mode 2 is this panel's layout: two wide text buttons side by side. The title
/// and icon slots are left empty on purpose — the stock box has no title bar of
/// its own, and everything the user needs to decide fits in the body.
unsafe fn msgbox_set_content(
    box_: *mut c_void,
    mode: u32,
    title: *const u8,
    body: *const u8,
    aux: *const u8,
    buttons: *const MsgButton,
    count: u32,
) {
    type F = extern "C" fn(
        *mut c_void,
        u32,
        *const u8,
        *const u8,
        *const u8,
        *const MsgButton,
        u32,
    );
    let f: F = unsafe {
        core::mem::transmute(canopus_target_generated::CANOPUS_FW_LVX_MSGBOX_SET_CONTENT_CALLABLE)
    };
    unsafe { f(box_, mode, title, body, aux, buttons, count) };
}

unsafe fn close_dialog() {
    let box_ = DIALOG_BOX.swap(core::ptr::null_mut(), Ordering::AcqRel);
    if !box_.is_null() {
        unsafe { bp::lvx_object_delete(box_) };
    }
}

extern "C" fn dialog_left(_event: *mut c_void) {
    unsafe { close_dialog() };
    let request = MSG_LEFT_REQ.swap(0, Ordering::AcqRel);
    if request != 0 {
        post(request);
    }
}

extern "C" fn dialog_right(_event: *mut c_void) {
    unsafe { close_dialog() };
    let request = MSG_RIGHT_REQ.swap(0, Ordering::AcqRel);
    if request != 0 {
        post(request);
    }
}

static mut MSG_BUTTONS: [MsgButton; 2] = [
    MsgButton {
        callback: dialog_left,
        text: core::ptr::null(),
        user_data: core::ptr::null_mut(),
        visual: core::ptr::null(),
        reserved: 0,
    },
    MsgButton {
        callback: dialog_right,
        text: core::ptr::null(),
        user_data: core::ptr::null_mut(),
        visual: core::ptr::null(),
        reserved: 0,
    },
];

/// Puts up the stock two-button box. `left`/`right` are the captions,
/// `left_req`/`right_req` the requests posted when they are pressed (0 = close
/// only). Any box already up is replaced.
unsafe fn open_dialog(body: &[u8], left: &[u8], right: &[u8], left_req: u32, right_req: u32) {
    let root = PAGE_ROOT.load(Ordering::Acquire);
    if root.is_null() {
        return;
    }
    unsafe {
        close_dialog();
        put(core::ptr::addr_of_mut!(DIALOG_TEXT) as *mut u8, 192, body);
        put(core::ptr::addr_of_mut!(DIALOG_YES) as *mut u8, 16, left);
        put(core::ptr::addr_of_mut!(DIALOG_NO) as *mut u8, 16, right);
        let buttons = core::ptr::addr_of_mut!(MSG_BUTTONS) as *mut MsgButton;
        (*buttons).text = core::ptr::addr_of!(DIALOG_YES) as *const u8;
        (*buttons.add(1)).text = core::ptr::addr_of!(DIALOG_NO) as *const u8;

        // Deliberately *not* handing the firmware page to the prefab: 043 then
        // routes the page's back gesture into the box, and the box would free
        // itself behind our back — `close_dialog` would be holding a dangling
        // pointer the next time a screen rebuilds. Without it the gesture comes
        // to `request_back`, which closes the box through the same path as
        // every other dismissal.
        let b = msgbox_create(root, core::ptr::null_mut());
        if b.is_null() {
            return;
        }
        // Hidden while it is filled in, so an empty frame is never drawn.
        bp::lvx_object_add_flag(b, 1);
        msgbox_set_content(
            b,
            2,
            core::ptr::null(),
            core::ptr::addr_of!(DIALOG_TEXT) as *const u8,
            core::ptr::null(),
            buttons as *const MsgButton,
            2,
        );
        bp::lvx_object_clear_flag(b, 1);
        MSG_LEFT_REQ.store(left_req, Ordering::Release);
        MSG_RIGHT_REQ.store(right_req, Ordering::Release);
        DIALOG_BOX.store(b, Ordering::Release);
    }
}

// ---------------------------------------------------------------------------
// Settings
// ---------------------------------------------------------------------------

const T_LATCH: &str = "方向键连点";
const T_LATCH_ON: &str = "轻点方向就能一直走";
const T_LATCH_OFF: &str = "按住方向才移动";
const T_AUTOSAVE: &str = "退出时自动保存";
const T_AUTOSAVE_ON: &str = "离开游戏时存一份";
const T_AUTOSAVE_OFF: &str = "退出时不保存";

unsafe fn build_settings(c: *const ContextV1, content: *mut c_void) {
    unsafe {
        let latch = store::latch_enabled(c);
        let autosave = store::save_on_exit(c);

        // Switch rows: the switch shows the state, the subtitle says what the
        // state means.
        let row1 = row_switch(
            content,
            null_mut(),
            T_LATCH.as_bytes(),
            if latch { T_LATCH_ON.as_bytes() } else { T_LATCH_OFF.as_bytes() },
            latch,
            R_LATCH,
        );

        let row2 = row_switch(
            content,
            row1,
            T_AUTOSAVE.as_bytes(),
            if autosave { T_AUTOSAVE_ON.as_bytes() } else { T_AUTOSAVE_OFF.as_bytes() },
            autosave,
            R_AUTOSAVE,
        );

        row(
            content,
            row2,
            "关于".as_bytes(),
            b"nespro 0.8.1 \xC2\xB7 0nd9ama \xC2\xB7 GPL2",
            bp::TRAILING_NONE,
            0,
        );
    }
}

// ---------------------------------------------------------------------------
// Tools
// ---------------------------------------------------------------------------

unsafe fn build_tools(c: *const ContextV1, content: *mut c_void) {
    unsafe {
        let mut prev = null_mut();
        prev = row(
            content,
            prev,
            "继续游戏".as_bytes(),
            "回到刚才的画面".as_bytes(),
            bp::TRAILING_FORWARD,
            R_TOOLS_CLOSE,
        );

        // The two files the emulator writes on its own: the subtitle is the
        // same one-line summary the manager shows, so "do I have one?" is
        // answerable without opening anything.
        let mut quick = Buf::<128>::new();
        let has_quick = unsafe { slot_desc(c, store::SLOT_QUICK, &mut quick) };
        let mut quick_save = Buf::<128>::new();
        if has_quick {
            quick_save.push("覆盖 ".as_bytes());
            quick_save.push(quick.bytes());
        } else {
            quick_save.push("存到快速存档".as_bytes());
        }
        prev = row(
            content,
            prev,
            "快速读档".as_bytes(),
            if has_quick { quick.bytes() } else { "还没有快速存档".as_bytes() },
            bp::TRAILING_FORWARD,
            R_QUICK_LOAD,
        );
        prev = row(
            content,
            prev,
            "快速存档".as_bytes(),
            quick_save.bytes(),
            bp::TRAILING_FORWARD,
            R_QUICK_SAVE,
        );
        prev = row(
            content,
            prev,
            "存档管理".as_bytes(),
            "5 个槽位与自动、快速存档".as_bytes(),
            bp::TRAILING_FORWARD,
            R_MANAGE,
        );
        prev = row(
            content,
            prev,
            "设置".as_bytes(),
            "按键与关于".as_bytes(),
            bp::TRAILING_FORWARD,
            R_SETTINGS_TOOLS,
        );
        row(
            content,
            prev,
            "退出游戏".as_bytes(),
            "存档并回到首页".as_bytes(),
            bp::TRAILING_FORWARD,
            R_HOME,
        );
    }
}

// ---------------------------------------------------------------------------
// Game
// ---------------------------------------------------------------------------

unsafe fn build_game(content: *mut c_void) {
    unsafe {
        bp::lvx_object_set_local_style_u32(content, PROP_BG_COLOR, 0x000000, 0);
        bp::lvx_object_set_local_style_u32(content, PROP_BG_OPA, 255, 0);
        // The game page never overflows, and a scrollable content would let a
        // drag on the d-pad scroll the picture off the panel.
        bp::lvx_object_set_scroll_dir(content, 0);
        bp::lvx_object_clear_flag(content, FLAG_SCROLLABLE);
        PAD_USED = 0;
        for slot in 0..PAD_MAX {
            PAD_OBJS[slot] = core::ptr::null_mut();
        }
        STICK_KEY.store(0, Ordering::Release);
        STICK_ON.store(0, Ordering::Release);
        SWIPE_VALID.store(0, Ordering::Release);
        SWIPE_ARMED.store(0, Ordering::Release);
        LAST_PRESS_Y.store(-1, Ordering::Release);
        LAST_PRESS_MS.store(0, Ordering::Release);
        BACK_SERVED.store(0, Ordering::Release);
        BACK_SERVED_MS.store(0, Ordering::Release);

        // The page runs its own swipe instead of the firmware's: the whole
        // strip above the pad is the region — picture plus the 40 px margins
        // beside it.
        unsafe {
            bp::lvx_object_add_flag(content, FLAG_CLICKABLE);
            bp::lvx_event_add(content, gesture_down, EV_PRESSED, null_mut());
            bp::lvx_event_add(content, gesture_move, EV_PRESSING, null_mut());
            bp::lvx_event_add(content, gesture_up, EV_RELEASED, null_mut());
            bp::lvx_event_add(content, gesture_lost, EV_PRESS_LOST, null_mut());
        }

        // ---- picture -------------------------------------------------------
        // Six pixels below the top edge: flush looked like the panel cropped
        // the first scanline, and the corners are rounded.
        let image = bp::lvx_image_create(content);
        if image.is_null() {
            return;
        }
        unsafe {
            bp::lvx_object_set_size(
                image,
                crate::nes_frame::NES_WIDTH as i32,
                crate::nes_frame::NES_HEIGHT as i32,
            );
            bp::lvx_image_set_src(image, present::tiny_source());
            bp::lvx_image_set_scale(image, 256, 256);
            bp::lvx_object_align(image, bp::ALIGN_TOP_MID, 0, PICTURE_Y);
            // The picture itself is the most likely press target on the
            // device, and a non-clickable child does not reliably fall
            // through to the content here. Give it the swipe handlers too:
            // the layer below covers the margins, the image covers the area
            // a thumb naturally swipes on.
            bp::lvx_object_add_flag(image, FLAG_CLICKABLE);
            bp::lvx_object_clear_flag(image, FLAG_SCROLLABLE);
            bp::lvx_event_add(image, gesture_down, EV_PRESSED, null_mut());
            bp::lvx_event_add(image, gesture_move, EV_PRESSING, null_mut());
            bp::lvx_event_add(image, gesture_up, EV_RELEASED, null_mut());
            bp::lvx_event_add(image, gesture_lost, EV_PRESS_LOST, null_mut());
            present::attach(image);
        }

        // ---- swipe surface -------------------------------------------------
        // A transparent layer on top of the picture owns every press above the
        // pad. Relying on the image/children to let the press fall through to
        // the content was the bug: only touches that hit no child (the side
        // margins) ever armed the gesture. This layer is the topmost object in
        // the strip, so the start point is always seen.
        let swipe = unsafe { container(content, 0, 0, W, PAD_Y, None, 0) };
        if !swipe.is_null() {
            unsafe {
                bp::lvx_object_add_flag(swipe, FLAG_CLICKABLE);
                bp::lvx_object_clear_flag(swipe, FLAG_SCROLLABLE);
                bp::lvx_event_add(swipe, gesture_down, EV_PRESSED, null_mut());
                bp::lvx_event_add(swipe, gesture_move, EV_PRESSING, null_mut());
                bp::lvx_event_add(swipe, gesture_up, EV_RELEASED, null_mut());
                bp::lvx_event_add(swipe, gesture_lost, EV_PRESS_LOST, null_mut());
            }
        }

        // ---- controller ----------------------------------------------------
        // Black, edge to edge, straight under the picture. It owns every touch
        // below PAD_Y and resolves the d-pad itself; A/B/select/start are
        // clickable children and keep their presses.
        let pad = unsafe { container(content, 0, PAD_Y, W, PANEL_H - PAD_Y, Some(0x000000), 0) };
        if pad.is_null() {
            return;
        }
        unsafe {
            bp::lvx_object_add_flag(pad, FLAG_CLICKABLE);
            // Same reason as the content: the pad resolves drags itself and
            // must not hand the press to a scroll container halfway through.
            bp::lvx_object_clear_flag(pad, FLAG_SCROLLABLE);
            bp::lvx_event_add(pad, stick_press, EV_PRESSED, null_mut());
            bp::lvx_event_add(pad, stick_move, EV_PRESSING, null_mut());
            bp::lvx_event_add(pad, stick_lift, EV_RELEASED, null_mut());
            bp::lvx_event_add(pad, stick_lift, EV_PRESS_LOST, null_mut());
        }

        // Arrows are laid out from the same table the hit test reads.
        unsafe {
            for arrow in PAD_ARROWS.iter() {
                pad_button(
                    pad,
                    arrow.key,
                    arrow.x,
                    arrow.y,
                    arrow.w,
                    arrow.h,
                    PAD_ARROW_RADIUS,
                    arrow.label,
                    false,
                    true,
                );
            }
            // A over B, both rounded rectangles, filling the right half.
            pad_button(pad, game::KEY_A, 230, 0, 96, 98, 26, b"A", true, false);
            pad_button(pad, game::KEY_B, 230, 102, 96, 98, 26, b"B", true, false);
            // Flattest row, lowercase so the 24 px face still fits 26 px.
            pad_button(pad, game::KEY_SELECT, 20, 204, 144, 26, 13, b"select", false, false);
            pad_button(pad, game::KEY_START, 172, 204, 144, 26, 13, b"start", false, false);
        }

        // ---- d-pad surface -------------------------------------------------
        // Same lesson as the picture: the four painted arrows were taking the
        // press themselves (they are children of the pad), so only the hollow
        // centre — where the pad itself is the target — could start a
        // direction. This transparent layer sits on top of the whole cross
        // box and owns the press; the arrows stay pure paint underneath.
        let dpad = unsafe {
            container(
                pad,
                DPAD_X0,
                0,
                DPAD_X1 - DPAD_X0,
                DPAD_Y1 - DPAD_Y0,
                None,
                0,
            )
        };
        if !dpad.is_null() {
            unsafe {
                bp::lvx_object_add_flag(dpad, FLAG_CLICKABLE);
                bp::lvx_object_clear_flag(dpad, FLAG_SCROLLABLE);
                bp::lvx_event_add(dpad, stick_press, EV_PRESSED, null_mut());
                bp::lvx_event_add(dpad, stick_move, EV_PRESSING, null_mut());
                bp::lvx_event_add(dpad, stick_lift, EV_RELEASED, null_mut());
                bp::lvx_event_add(dpad, stick_lift, EV_PRESS_LOST, null_mut());
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Loading and messages
// ---------------------------------------------------------------------------

unsafe fn build_loading(content: *mut c_void) {
    unsafe {
        row(
            content,
            null_mut(),
            b"\xE6\xAD\xA3\xE5\x9C\xA8\xE8\xBD\xBD\xE5\x85\xA5\xE6\xB8\xB8\xE6\x88\x8F",
            b"\xE7\xAC\xAC\xE4\xB8\x80\xE6\xAC\xA1\xE4\xBC\x9A\xE6\x85\xA2\xE5\x87\xA0\xE7\xA7\x92",
            bp::TRAILING_NONE,
            0,
        );
    }
}

unsafe fn build_message(content: *mut c_void) {
    unsafe {
        let title = message_title();
        let body = message_body();
        let first = if title.is_empty() { body } else { title };
        let second = if title.is_empty() { b"" } else { body };
        let prev = row(content, null_mut(), first, second, bp::TRAILING_NONE, 0);
        row(content, prev, b"\xE5\xA5\xBD", b"", bp::TRAILING_FORWARD, R_MSG_OK);
    }
}
