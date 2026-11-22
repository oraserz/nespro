//! Compiles the vendored QuickNES C++ core into a static archive.
//!
//! `canopus build` builds this crate for `thumbv8m.main-none-eabi`, gets one
//! staticlib, and then relocatably links it together with every `.a` found
//! under `<target-dir>/<triple>/release/build/*/out/`. That directory is
//! exactly `OUT_DIR` here, so this script writes `libquicknes_device.a`
//! there and the CLI picks it up with no change to Canopus.
//!
//! A Rust crate cannot compile C++, so the archive is built by invoking
//! `clang++` with the same freestanding flags the CLI uses for C modules. See
//! `scripts/quicknes_build.py` for the standalone equivalent (device or host
//! inspection build).

use std::env;
use std::path::{Path, PathBuf};
use std::process::Command;

const CORE_SOURCES: &[&str] = &[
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
];

const PORT_SOURCES: &[&str] = &["qnes.cpp", "runtime.cpp"];

/// Reads `version` out of Canopus.toml and publishes it to the crate as
/// `NESPRO_MANIFEST_VERSION`.
///
/// `src/lib.rs` hardcodes the same string for the module descriptor and for
/// `perf.txt`, and there is no runtime way to notice the two drifting apart —
/// a release that bumps Canopus.toml but not the literal reports the old
/// version on the watch. lib.rs asserts equality at compile time instead.
fn emit_manifest_version(manifest: &Path) {
    let toml = manifest.join("Canopus.toml");
    println!("cargo:rerun-if-changed=Canopus.toml");
    let text = std::fs::read_to_string(&toml).unwrap_or_else(|e| {
        panic!("reading {}: {e}", toml.display());
    });
    let mut version = None;
    for line in text.lines() {
        let line = line.trim();
        let Some(rest) = line.strip_prefix("version") else {
            continue;
        };
        // `version = "1.2.3"` and not `version_code = 113`, which has no quote.
        let Some(rest) = rest.trim_start().strip_prefix('=') else {
            continue;
        };
        let value = rest.trim();
        if let Some(v) = value.strip_prefix('"').and_then(|v| v.strip_suffix('"')) {
            version = Some(v.to_string());
            break;
        }
    }
    let version = version.unwrap_or_else(|| panic!("no `version = \"x.y.z\"` in {}", toml.display()));
    println!("cargo:rustc-env=NESPRO_MANIFEST_VERSION={version}");
}

fn main() {
    let manifest = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    emit_manifest_version(&manifest);
    let core_dir = manifest.join("vendor/quicknes");
    let port_inc = manifest.join("port/include");
    let port_src = manifest.join("port/src");
    let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap());

    let target = env::var("TARGET").unwrap_or_default();
    let device = target.contains("thumbv8m") || target.contains("arm-none-eabi");

    let clang = env::var("CXX").unwrap_or_else(|_| "clang++".to_string());
    let resource_inc = resource_include(&clang);

    let mut objects = Vec::new();
    for name in CORE_SOURCES.iter().chain(PORT_SOURCES.iter()) {
        let dir = if CORE_SOURCES.contains(name) {
            &core_dir
        } else {
            &port_src
        };
        let src = dir.join(name);
        let obj = out_dir.join(format!("{}.o", name.replace('.', "_")));
        compile(&clang, &src, &obj, &core_dir, &port_inc, resource_inc.as_deref(), device);
        objects.push(obj);
        // Rebuild when an upstream file changes (this is a vendored tree).
        println!("cargo:rerun-if-changed={}", src.display());
    }

    // Headers are inputs too; without these a changed port ABI can leave a
    // stale object/archive in OUT_DIR and the linker happily uses it.
    for dir in ["port/src", "port/include", "vendor/quicknes"] {
        println!("cargo:rerun-if-changed={}", manifest.join(dir).display());
    }

    let archive = out_dir.join("libquicknes_device.a");
    let _ = std::fs::remove_file(&archive);
    let ar = env::var("AR").unwrap_or_else(|_| "llvm-ar".to_string());
    let status = Command::new(&ar)
        .arg("rcs")
        .arg(&archive)
        .args(&objects)
        .status()
        .expect("running llvm-ar");
    assert!(status.success(), "llvm-ar failed");

    println!("cargo:rustc-link-search=native={}", out_dir.display());
    println!("cargo:rustc-link-lib=static=quicknes_device");
}

fn resource_include(clang: &str) -> Option<String> {
    let cc = env::var("CC").unwrap_or_else(|_| "clang".to_string());
    let out = Command::new(cc).arg("-print-resource-dir").output().ok()?;
    if !out.status.success() {
        return None;
    }
    let path = String::from_utf8(out.stdout).ok()?;
    let _ = clang;
    Some(
        Path::new(path.trim())
            .join("include")
            .to_string_lossy()
            .into_owned(),
    )
}

fn compile(
    clang: &str,
    src: &Path,
    obj: &Path,
    core_dir: &Path,
    port_inc: &Path,
    resource_inc: Option<&str>,
    device: bool,
) {
    let mut cmd = Command::new(clang);
    if device {
        cmd.args([
            "--target=arm-none-eabi",
            "-mcpu=cortex-m33",
            "-mthumb",
            "-mfloat-abi=soft",
            "-ffreestanding",
            "-fno-common",
            // The port supplies <string.h>/<stdlib.h>/...; the core is
            // float-free and never calls libm.
            "-fno-builtin",
            "-fno-stack-protector",
            "-fno-exceptions",
            "-fno-rtti",
            "-fno-threadsafe-statics",
            "-fno-unwind-tables",
            "-fno-asynchronous-unwind-tables",
            "-mno-unaligned-access",
            "-nostdinc",
        ]);
        if let Some(inc) = resource_inc {
            cmd.arg(format!("-isystem{inc}"));
        }
    } else {
        // Host: same code generation choices (no exceptions/RTTI) so the host
        // test exercises the device's code path, but libc and libstdc++ come
        // from the host toolchain.
        cmd.args(["-O3", "-fno-exceptions", "-fno-rtti"]);
    }
    cmd.args(["-O3", "-fdata-sections", "-ffunction-sections", "-DNDEBUG"]);
    cmd.arg(format!("-I{}", core_dir.display()));
    cmd.arg(format!("-I{}", port_inc.display()));
    cmd.arg("-c").arg(src).arg("-o").arg(obj);

    let status = cmd.status().unwrap_or_else(|e| panic!("running {clang}: {e}"));
    assert!(status.success(), "compiling {}", src.display());
}
