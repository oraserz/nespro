# QuickNES vendored copy

- Upstream: QuickNES Core (`libretro/QuickNES_Core`), core version string
  `Nes_Emu 0.7.0`.
- Source: the upstream `nes_emu/` tree, copied into `vendor/quicknes/`.
- Licence: GPL-2.0 (`LICENSE` in this directory is the upstream file).
- Modifications: the portability edits listed below. The rest is kept as close
  to upstream as possible; re-apply these when syncing a newer upstream tree.

## Port edits

### 1. Mapper diagnostics

`Nes_Mapper.cpp`, in `Nes_Mapper::create`:

```diff
-#include <cstdio>
+#include "qnes_port.h"
 ...
-	fprintf(stderr, "Could not find mapper for code: %u\n", mapperCode);
+	qnes_log_mapper_unsupported(mapperCode);
```

Rationale: a Canopus module is freestanding and has no `stderr`. The port
declares the hook in `port/include/qnes_port.h` and implements it in
`port/src/runtime.cpp` (module log on the device, stderr on the host test).
Note that the format string was the only reason `<cstdio>` was needed; no other
upstream file prints.

### 2. Cortex-M33 unaligned access

QuickNES writes two adjacent `unaligned_uint32_t` values; clang can merge them
into one 64-bit `strd`, which faults on Cortex-M33 when the address is odd.
Compiler barriers between the two 32-bit writes keep them separate. This is
applied in:

- `Nes_Ppu_Sprites.h`
- `Nes_Ppu_Bg.h`
- `Nes_Ppu_Impl.cpp`
- `Nes_Ppu_Rendering.cpp`

See `AGENTS.md` §4.2. Keep the barriers when touching these files.

## Not compiled

`nes_emu/tools/` (offline table generators) and the libretro front end are not
part of this port; they are outside `nes_emu/` or excluded by
`scripts/quicknes_build.py`'s source list.

## What this port relies on from upstream

- `Nes_Emu::set_pixels`, `load_ines`, `emulate_frame`, `frame()` — the public
  video API.
- `Nes_Ppu::buffer_width == 272`, `image_width == 256`, `image_height == 240`,
  `frame_t::left == 8` — asserted at compile time in `port/src/qnes.cpp`, so a
  future upstream change that moves the frame layout fails the build rather
  than silently shifting the picture.
- `Nes_Emu::nes_colors` (`color_table_size == 512`) — the baked NTSC decoder
  table, used directly as the only colour decode path on host and device.
- `Nes_Apu`'s timing behaviour with `output == NULL`: all four oscillators
  short-circuit to amplitude/phase bookkeeping, while the frame counter, length
  counters, DMC fetches and IRQ scheduling still run.

## Memory

`Nes_Emu` is ~4.4 KiB and `Nes_Core::impl_t` is allocated separately (~8 KiB
SRAM + APU state). The PPU allocates its nametable/CHR-RAM block (~12 KiB) and
the tile cache (~16 KiB) on first `open`. The cartridge holds PRG and CHR
copies. Sizes were measured with the same headers this port compiles.
