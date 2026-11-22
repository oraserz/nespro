#!/usr/bin/env python3
"""Build QuickNES for the Canopus module (device) or a host inspection build.

`canopus build` compiles the Rust crate for thumbv8m.main-none-eabi and links
one staticlib. QuickNES is C++, so it cannot live in that crate; the CLI does
however link every extra archive found under
`<target-dir>/<triple>/release/build/*/out/`, which is where a `build.rs`
puts its output. This script produces exactly that archive, so `cargo build`
(and therefore `canopus build`) picks it up with no changes to the Canopus CLI.

Two profiles:

  device  arm-none-eabi, no libc headers, no exceptions, no RTTI,
          core in a static archive the Rust module links against.
  host    the host compiler, same sources and ABI. There is no host test
          harness any more; this profile exists only to compile and inspect the
          core on a development machine.

Upstream sources are used unmodified except for the single port hook
described in vendor/quicknes/UPSTREAM.md; this script does not patch them.

Usage:
    python3 scripts/quicknes_build.py device [--out DIR]
    python3 scripts/quicknes_build.py host   [--out DIR]  # inspection only
"""

from __future__ import annotations

import argparse
import os
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent

CORE_DIR = ROOT / "vendor" / "quicknes"
PORT_INCLUDE = ROOT / "port" / "include"
PORT_SRC = ROOT / "port" / "src"

# Upstream translation units. Everything under nes_emu/ is C++ and self
# contained; Nes_File.cpp / abstract_file.cpp are only listed because
# Nes_Cart's iNES loader pulls Auto_File_Reader/Mem_File_Reader in.
CORE_SOURCES = [
    "abstract_file.cpp",
    "apu_state.cpp",
    "Blip_Buffer.cpp",
    "Data_Reader.cpp",
    "Effects_Buffer.cpp",
    "Multi_Buffer.cpp",
    "Nes_Apu.cpp",
    "Nes_Buffer.cpp",
    "Nes_Cart.cpp",
    "Nes_Core.cpp",
    "Nes_Cpu.cpp",
    "Nes_Effects_Buffer.cpp",
    "Nes_Emu.cpp",
    "Nes_File.cpp",
    "Nes_Fme7_Apu.cpp",
    "Nes_Mapper.cpp",
    "Nes_Namco_Apu.cpp",
    "Nes_Oscs.cpp",
    "Nes_Ppu.cpp",
    "Nes_Ppu_Impl.cpp",
    "Nes_Ppu_Rendering.cpp",
    "Nes_State.cpp",
    "Nes_Vrc6_Apu.cpp",
    "Nes_Vrc7.cpp",
    "emu2413.cpp",
    "emu2413_state.cpp",
    "nes_data.cpp",
    "nes_ntsc.cpp",
    "nes_util.cpp",
]

PORT_SOURCES = ["qnes.cpp", "runtime.cpp"]

# QuickNES is float-free in its default configuration and needs no libm.


def clang() -> str:
    return os.environ.get("CXX", "clang++")


def resource_include() -> str:
    """clang's own freestanding headers (<stdint.h>, <stddef.h>, <limits.h>).

    The Canopus SDK ships no libc headers at all, so the port supplies
    <string.h>/<stdlib.h>/<assert.h>/... and clang supplies the rest.
    """
    cc = os.environ.get("CC", "clang")
    out = subprocess.run(
        [cc, "-print-resource-dir"], capture_output=True, text=True, check=True
    ).stdout.strip()
    return str(Path(out) / "include")


def device_flags() -> list[str]:
    return [
        "--target=arm-none-eabi",
        "-mcpu=cortex-m33",
        "-mthumb",
        "-mfloat-abi=soft",
        "-ffreestanding",
        "-fno-common",
        "-fno-builtin",
        "-fno-stack-protector",
        "-fno-exceptions",
        "-fno-rtti",
        "-fno-threadsafe-statics",
        "-fno-unwind-tables",
        "-fno-asynchronous-unwind-tables",
        "-fdata-sections",
        "-ffunction-sections",
        "-O3",
        "-DNDEBUG",
        # QuickNES's PPU writes sprite pixels with 64-bit stores; on the
        # Cortex-M33 an odd destination makes STRD fault (UNALIGNED) while
        # x86 tolerates it. Never let clang form unaligned multi-byte
        # accesses in the device core.
        "-mno-unaligned-access",
    ]


def host_flags() -> list[str]:
    # Same optimisation and the same -fno-exceptions/-fno-rtti as the device
    # build. QuickNES never throws; keeping exceptions off means a host binary
    # does not have to pull in the C++ unwinder to link this archive.
    # No -fdata-sections/-ffunction-sections on the host: clang's GlobalSplit
    # pass splits the internal `qnes_rt::g_ops` aggregate into three 8-byte
    # globals, and the host linker then fails to keep them contiguous (the
    # `free` slot ends up on an unrelated symbol). The device is 32-bit and the
    # `ld.lld -r` link keeps the three 4-byte fields together, but the host test
    # does not need section GC, so simply avoid the split there.
    return [
        "-O3",
        "-fno-exceptions",
        "-fno-rtti",
        "-DNDEBUG",
    ]


def common_includes(host: bool) -> list[str]:
    flags = [f"-I{CORE_DIR}", f"-I{PORT_INCLUDE}"]
    if not host:
        flags.append(f"-I{resource_include()}")
    return flags


def compile_one(source: Path, obj: Path, host: bool) -> None:
    cmd = [clang()]
    cmd += host_flags() if host else device_flags()
    cmd += common_includes(host)
    if not host:
        # -nostdinc plus clang's resource dir: the device has no libc headers
        # and must not accidentally pick up the host's.
        cmd += ["-nostdinc", f"-isystem{resource_include()}"]
    cmd += ["-c", str(source), "-o", str(obj)]
    subprocess.run(cmd, check=True)


def build(profile: str, out_dir: Path) -> Path:
    host = profile == "host"
    archive = out_dir / ("libquicknes_host.a" if host else "libquicknes_device.a")
    out_dir.mkdir(parents=True, exist_ok=True)

    with tempfile.TemporaryDirectory(prefix="qnes-build-") as tmp:
        tmp_dir = Path(tmp)
        objects: list[Path] = []
        for name in CORE_SOURCES:
            obj = tmp_dir / f"core-{name[:-4]}.o"
            compile_one(CORE_DIR / name, obj, host)
            objects.append(obj)
        for name in PORT_SOURCES:
            obj = tmp_dir / f"port-{name[:-4]}.o"
            compile_one(PORT_SRC / name, obj, host)
            objects.append(obj)

        ar = os.environ.get("AR", "llvm-ar" if not host else "ar")
        if shutil.which(ar) is None:
            ar = "ar"
        if archive.exists():
            archive.unlink()
        subprocess.run([ar, "rcs", str(archive)] + [str(o) for o in objects], check=True)

    return archive


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("profile", choices=["device", "host"])
    parser.add_argument("--out", type=Path, help="directory to write the archive into")
    args = parser.parse_args()

    out = args.out or (ROOT / "build-support" / "out" / args.profile)
    archive = build(args.profile, out)
    print(archive)
    return 0


if __name__ == "__main__":
    sys.exit(main())
