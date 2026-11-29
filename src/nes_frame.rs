//! Frame conversion shared by the device module and the host test.
//!
//! QuickNES renders 8-bit *palette indices*; each index selects an entry in
//! the frame's palette table (`short[256]`, a NES colour code with the PPU
//! emphasis bits already folded in), and that code indexes the fixed
//! 512-entry RGB table. So the path from core bytes to a watch pixel is:
//!
//!     pixel -> frame.palette[pixel] -> color_table[3 * code .. +3] -> RGB
//!
//! This module is `no_std` and compiled into both the device and host builds,
//! so the host conversion exercises the same code as the watch.
//!
//! ## Why a LUT and why ARGB8888
//!
//! The palette -> colour-table -> pack chain is constant for a whole frame:
//! the palette only changes when the PPU writes to `$3F00..$3FFF`. Folding it
//! into a 256-entry table once per palette change turns the per-pixel work
//! into one indexed load and one store:
//!
//!     while i < 256 { dst[i] = lut[src[i]]; i += 1 }
//!
//! The destination is 32-bit, not RGB565. LVGL's draw buffers on 3.101.043
//! are ARGB8888 (the firmware's own `lv_draw_buf_create(w, h, 16, 0)` call
//! site allocates four bytes per pixel), so a 32-bit source reaches the
//! renderer's row-copy path. Handing LVGL RGB565 instead made it unpack
//! 5/6/5 -> 8/8/8 per pixel on every frame, which cost more than the
//! emulation-side conversion itself.
//!
//! The descriptor declares the image as `LV_COLOR_FORMAT_XRGB8888` so LVGL
//! takes that copy path instead of blending every pixel against the draw
//! buffer; the stored words are `0xFFRRGGBB` either way and XRGB ignores the
//! top byte. This module only produces the bytes — the format byte lives in
//! `lib.rs` next to the descriptor.
//!
//! The RGB table is QuickNES's baked NTSC decoder (`Nes_Emu::nes_colors`), not
//! a hand-written 2C02 table: whatever the watch shows is what the host test
//! writes out.

pub const NES_WIDTH: usize = 256;
pub const NES_HEIGHT: usize = 240;
pub const NES_PIXELS: usize = NES_WIDTH * NES_HEIGHT;

/// One `u32` per pixel: `0xFF_RR_GG_BB`.
#[allow(dead_code)] // host-test helper; the device path never builds a 32-bit framebuffer
pub const FB_BYTES: usize = NES_PIXELS * 4;
/// Bytes in one framebuffer row (also the LVGL descriptor stride).
#[allow(dead_code)]
pub const ROW_BYTES: usize = NES_WIDTH * 4;

/// 256 NES palette entries per frame.
pub const PALETTE_ENTRIES: usize = 256;

/// `qnes_color_table_size()`: 64 base colours x 8 emphasis combinations.
pub const COLOR_TABLE_ENTRIES: usize = 512;

/// Opaque 32-bit pixel, `0xFF_RR_GG_BB`. The top byte is 0xFF on purpose: the
/// draw buffer is ARGB8888 and its alpha must stay opaque, and a 0 there would
/// make the frame disappear if the format byte is ever reverted to `0x10`.
#[inline(always)]
pub const fn argb8888(r: u8, g: u8, b: u8) -> u32 {
    0xFF00_0000 | ((r as u32) << 16) | ((g as u32) << 8) | (b as u32)
}

/// Expands one colour-table entry to ARGB8888.
#[inline(always)]
pub fn argb8888_of_code(code: usize, color_table: &[u8]) -> u32 {
    let rgb = &color_table[code * 3..code * 3 + 3];
    argb8888(rgb[0], rgb[1], rgb[2])
}

/// Builds the 256-entry "NES palette index -> ARGB8888" table.
///
/// `palette` is `qnes_frame_palette()` (one NES colour code per index);
/// `color_table` is `qnes_color_table()` (512 x RGB). The mask keeps the old
/// behaviour for a palette entry that carries more than the 9 bits the table
/// has, and for the negative `short` the ABI allows.
pub fn build_palette_lut(
    palette: &[i16], color_table: &[u8], lut: &mut [u32; PALETTE_ENTRIES],
) {
    for (i, out) in lut.iter_mut().enumerate() {
        let code = (palette[i] as u16 as usize) & (COLOR_TABLE_ENTRIES - 1);
        *out = argb8888_of_code(code, color_table);
    }
}

/// Converts one 256-pixel scanline through the palette LUT.
///
/// Four pixels per iteration over fixed-size arrays: `as_chunks` hands the
/// loop `&[u8; 4]` / `&mut [u32; 4]`, so every index is statically in range
/// and no bounds check or panic path survives. Combined with the `u8` index
/// (always < 256, and `lut` has exactly 256 entries) the inner loop is the
/// three instructions per pixel this needs to be: `ldrb`, `ldr lut+idx*4`,
/// `str`. The module is built with `opt-level = z`, so the unrolling has to
/// be explicit — the optimiser will not add it.
#[inline(always)]
#[allow(dead_code)] // host tests pin the palette conversion; the device path rotates instead
pub fn convert_row(src: &[u8], lut: &[u32; PALETTE_ENTRIES], dst: &mut [u32]) {
    let (dst4, _) = dst.as_chunks_mut::<4>();
    let (src4, _) = src.as_chunks::<4>();
    for (d, s) in dst4.iter_mut().zip(src4.iter()) {
        d[0] = lut[s[0] as usize];
        d[1] = lut[s[1] as usize];
        d[2] = lut[s[2] as usize];
        d[3] = lut[s[3] as usize];
    }
}

/// Converts scanlines `y0..=y1` (inclusive) of the frame.
///
/// `src` is QuickNES's render buffer with `src_pitch` bytes between rows (it
/// renders into a wider buffer, 272 bytes), `dst` is the ARGB framebuffer.
#[allow(dead_code)] // host tests pin the palette conversion
pub fn convert_rows(
    src: &[u8],
    src_pitch: usize,
    lut: &[u32; PALETTE_ENTRIES],
    dst: &mut [u32],
    y0: usize,
    y1: usize,
) {
    for y in y0..=y1 {
        let s = &src[y * src_pitch..y * src_pitch + NES_WIDTH];
        let d = &mut dst[y * NES_WIDTH..y * NES_WIDTH + NES_WIDTH];
        convert_row(s, lut, d);
    }
}

/// Whole-frame conversion. The device's direct path blits the index buffer
/// itself and the fallback converts the rotated picture, so today only the
/// host tests use this.
#[allow(dead_code)]
pub fn convert_frame(
    src: &[u8],
    src_pitch: usize,
    lut: &[u32; PALETTE_ENTRIES],
    dst: &mut [u32],
) {
    convert_rows(src, src_pitch, lut, dst, 0, NES_HEIGHT - 1);
}

/// Compares one 256-byte scanline with the copy kept from the last converted
/// frame.
///
/// 16 bytes at a time with an early exit. A scrolling background differs in
/// the first bytes of most rows, so the scan still exits immediately; a static
/// row is 16 iterations instead of 64. `u128::from_le_bytes` is lowered by
/// clang to eight 32-bit `LDR`s at `opt-level = z` (checked in the linked ELF),
/// not to `LDRD`, so this does not reintroduce the Cortex-M33 unaligned
/// 64-bit fault described in AGENTS.md.
#[inline(always)]
#[allow(dead_code)] // used by the host tests that pin the palette conversion
pub fn row_differs(src_row: &[u8], prev_row: &[u8]) -> bool {
    let (a, ra) = src_row.as_chunks::<16>();
    let (b, rb) = prev_row.as_chunks::<16>();
    for (x, y) in a.iter().zip(b.iter()) {
        if u128::from_le_bytes(*x) != u128::from_le_bytes(*y) {
            return true;
        }
    }
    // Rows are 256 bytes on device; keep the tail correct for any other size.
    ra.len() != rb.len() || ra.iter().zip(rb.iter()).any(|(x, y)| x != y)
}

/// Copies one scanline of NES indices into the shadow buffer.
///
/// 32-bit moves instead of `copy_from_slice`, whose `memcpy` in the
/// freestanding runtime is byte-at-a-time. A 256-byte row is 64 `LDR`/`STR`
/// pairs here versus 256 byte loads and stores; the tail (< 4 bytes) still
/// uses the byte loop.
#[inline(always)]
#[allow(dead_code)]
pub fn copy_row(dst_row: &mut [u8], src_row: &[u8]) {
    let n = dst_row.len().min(src_row.len());
    let (d, dtail) = dst_row[..n].as_chunks_mut::<4>();
    let (s, stail) = src_row[..n].as_chunks::<4>();
    for (d4, s4) in d.iter_mut().zip(s.iter()) {
        *d4 = *s4;
    }
    dtail.copy_from_slice(stail);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Deterministic stand-in for QuickNES's colour table: every code maps to
    /// a distinct RGB triple, so a wrong index cannot pass by coincidence.
    fn test_tables() -> ([i16; 256], [u8; COLOR_TABLE_ENTRIES * 3]) {
        let mut palette = [0i16; 256];
        for (i, p) in palette.iter_mut().enumerate() {
            // Exercise all 9 bits plus a wrapped entry, as the PPU can emit.
            *p = (i as i16) | (((i & 1) as i16) << 8);
        }
        let mut table = [0u8; COLOR_TABLE_ENTRIES * 3];
        for code in 0..COLOR_TABLE_ENTRIES {
            table[code * 3] = (code * 7) as u8;
            table[code * 3 + 1] = (code * 13) as u8;
            table[code * 3 + 2] = (code * 29) as u8;
        }
        (palette, table)
    }

    /// The LUT must reproduce the old per-pixel chain exactly.
    #[test]
    fn lut_matches_per_pixel_reference() {
        let (palette, table) = test_tables();
        let mut lut = [0u32; PALETTE_ENTRIES];
        build_palette_lut(&palette, &table, &mut lut);
        for index in 0..256usize {
            let code = (palette[index] as u16 as usize) & (COLOR_TABLE_ENTRIES - 1);
            let rgb = &table[code * 3..code * 3 + 3];
            let expect = 0xFF00_0000
                | ((rgb[0] as u32) << 16)
                | ((rgb[1] as u32) << 8)
                | (rgb[2] as u32);
            assert_eq!(lut[index], expect, "index {index}");
        }
    }

    /// Alpha must be opaque; a zero alpha would render an invisible frame.
    #[test]
    fn alpha_is_opaque() {
        let (palette, table) = test_tables();
        let mut lut = [0u32; PALETTE_ENTRIES];
        build_palette_lut(&palette, &table, &mut lut);
        assert!(lut.iter().all(|p| p >> 24 == 0xFF));
    }

    /// Converting row by row must give the same bytes as converting the whole
    /// frame, whatever the source pitch is.
    #[test]
    fn rows_match_frame_conversion() {
        let (palette, table) = test_tables();
        let mut lut = [0u32; PALETTE_ENTRIES];
        build_palette_lut(&palette, &table, &mut lut);

        let pitch = 272;
        let mut src = vec![0u8; pitch * (NES_HEIGHT + 2)];
        let mut seed = 12345u32;
        for byte in src.iter_mut() {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            *byte = (seed >> 24) as u8;
        }
        let mut whole = vec![0u32; NES_PIXELS];
        convert_frame(&src, pitch, &lut, &mut whole);

        let mut split = vec![0u32; NES_PIXELS];
        convert_rows(&src, pitch, &lut, &mut split, 0, 119);
        convert_rows(&src, pitch, &lut, &mut split, 120, NES_HEIGHT - 1);
        assert_eq!(whole, split);

        // ... and one row at a time, in reverse order.
        let mut single = vec![0u32; NES_PIXELS];
        for y in (0..NES_HEIGHT).rev() {
            convert_rows(&src, pitch, &lut, &mut single, y, y);
        }
        assert_eq!(whole, single);

        // Adjacent rows must not leak into each other: the pitch is wider than
        // the visible width.
        for y in 0..NES_HEIGHT {
            for x in 0..NES_WIDTH {
                assert_eq!(whole[y * NES_WIDTH + x], lut[src[y * pitch + x] as usize]);
            }
        }
    }

    /// A clean row reports clean; any single changed pixel reports dirty.
    #[test]
    fn row_diff_detects_every_byte() {
        let mut a = [0u8; NES_WIDTH];
        let mut b = [0u8; NES_WIDTH];
        for i in 0..NES_WIDTH {
            a[i] = (i * 3) as u8;
            b[i] = (i * 3) as u8;
        }
        assert!(!row_differs(&a, &b));
        for i in 0..NES_WIDTH {
            b[i] ^= 0x80;
            assert!(row_differs(&a, &b), "missed byte {i}");
            b[i] ^= 0x80;
        }
        assert!(!row_differs(&a, &b));
    }

    /// The shadow copy is the comparison basis; a stale shadow must show up as
    /// a difference, and a refreshed one must not.
    #[test]
    fn shadow_refresh_clears_dirty() {
        let src = [7u8; NES_WIDTH];
        let mut shadow = [0u8; NES_WIDTH];
        assert!(row_differs(&src, &shadow));
        copy_row(&mut shadow, &src);
        assert!(!row_differs(&src, &shadow));
        shadow[128] = 8;
        assert!(row_differs(&src, &shadow));
    }
}
