//! Build step: compile the libavcodec shim against the installed FFmpeg headers.
//!
//! The shim is deliberately C: libavcodec's context structs are private to the
//! installed version, so mirroring them in Rust would break on every FFmpeg
//! upgrade. The bridge exposes a dozen stable functions instead.

use std::env;
use std::path::PathBuf;
use std::process::Command;

fn run(cmd: &mut Command) -> String {
    let out = cmd.output().unwrap_or_else(|e| panic!("cannot run {cmd:?}: {e}"));
    if !out.status.success() {
        panic!(
            "{cmd:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn main() {
    println!("cargo:rerun-if-changed=src/dec_shim.c");
    println!("cargo:rerun-if-changed=build.rs");
    for var in [
        "FFMPEG_INCLUDE_DIR",
        "FFMPEG_LIB_DIR",
        "LGX_FFMPEG_DIR",
        "CC",
        "AR",
    ] {
        println!("cargo:rerun-if-env-changed={var}");
    }

    let target = env::var("TARGET").unwrap_or_default();
    let host = env::var("HOST").unwrap_or_default();
    let target_env = target.replace('-', "_");
    println!("cargo:rerun-if-env-changed=CC_{target_env}");
    println!("cargo:rerun-if-env-changed=AR_{target_env}");
    println!("cargo:rerun-if-env-changed=PKG_CONFIG_ALLOW_CROSS");

    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR"));
    let obj = out_dir.join("dec_shim.o");
    let lib = out_dir.join("liblgx_dec_shim.a");

    let mut cflags = vec![
        "-O2".to_string(),
        "-fPIC".to_string(),
        "-std=c11".to_string(),
        "-Wall".to_string(),
        "-Wextra".to_string(),
    ];

    // FFmpeg include/library directories. The `LGX_FFMPEG_DIR` shorthand is
    // convenient for Homebrew, MSYS2 and vcpkg layouts; the explicit
    // FFMPEG_INCLUDE_DIR / FFMPEG_LIB_DIR pair wins when both are needed.
    let mut include_dirs: Vec<PathBuf> = Vec::new();
    let mut lib_dirs: Vec<PathBuf> = Vec::new();
    if let Some(dir) = env::var_os("LGX_FFMPEG_DIR") {
        let dir = PathBuf::from(dir);
        include_dirs.push(dir.join("include"));
        lib_dirs.push(dir.join("lib"));
        lib_dirs.push(dir.join("lib64"));
    }
    if let Some(dir) = env::var_os("FFMPEG_INCLUDE_DIR") {
        include_dirs.push(PathBuf::from(dir));
    }
    if let Some(dir) = env::var_os("FFMPEG_LIB_DIR") {
        lib_dirs.push(PathBuf::from(dir));
    }
    for dir in &include_dirs {
        cflags.push(format!("-I{}", dir.display()));
    }
    for dir in &lib_dirs {
        println!("cargo:rustc-link-search=native={}", dir.display());
    }

    // pkg-config describes the host installation. A cross build has to pass
    // the include/library directories explicitly (or set
    // PKG_CONFIG_ALLOW_CROSS with a matching sysroot).
    if target == host || env::var_os("PKG_CONFIG_ALLOW_CROSS").is_some() {
        if let Ok(pc) = Command::new("pkg-config")
            .args(["--cflags", "libavcodec", "libavutil"])
            .output()
        {
            if pc.status.success() {
                cflags.extend(
                    String::from_utf8_lossy(&pc.stdout)
                        .split_whitespace()
                        .map(str::to_string),
                );
            }
        }
        // Do not assume the FFmpeg libraries live in a default linker search
        // directory (Homebrew and custom MSYS2 prefixes do not). The -l names
        // themselves come from the #[link] attributes in dec.rs.
        if let Ok(pc) = Command::new("pkg-config")
            .args(["--libs-only-L", "libavcodec", "libavutil"])
            .output()
        {
            if pc.status.success() {
                for flag in String::from_utf8_lossy(&pc.stdout).split_whitespace() {
                    if let Some(dir) = flag.strip_prefix("-L") {
                        println!("cargo:rustc-link-search=native={dir}");
                    }
                }
            }
        }
    }

    // Prefer the target-specific compiler variables that cargo/cc ecosystems
    // use. Without one (for example during a `cargo check --target` on a host
    // whose FFmpeg headers are the only ones available), fall back to the host
    // compiler; linking such a cross build would fail, which is expected.
    let cc = env::var(format!("CC_{target_env}"))
        .or_else(|_| env::var("TARGET_CC"))
        .or_else(|_| env::var("CC"))
        .unwrap_or_else(|_| "cc".to_string());
    if target != host && env::var(format!("CC_{target_env}")).is_err() {
        println!(
            "cargo:warning=compiling dec_shim.c with the host compiler for a cross target; set CC_{target_env} or CC for a real cross build"
        );
    }
    run(Command::new(cc)
        .args(&cflags)
        .arg("-c")
        .arg("src/dec_shim.c")
        .arg("-o")
        .arg(&obj));

    let ar = env::var(format!("AR_{target_env}"))
        .or_else(|_| env::var("TARGET_AR"))
        .or_else(|_| env::var("AR"))
        .unwrap_or_else(|_| "ar".to_string());
    run(Command::new(ar).arg("rcs").arg(&lib).arg(&obj));

    println!("cargo:rustc-link-search=native={}", out_dir.display());
    println!("cargo:rustc-link-lib=static=lgx_dec_shim");
    println!("cargo:rustc-link-lib=avcodec");
    println!("cargo:rustc-link-lib=avutil");
}
