/* raylib-sys/build.rs - Cargo build script (sola-raylib fork v1.6)

Fork changes vs upstream: the Android arm below is rewritten for the
Usagi Engine Android export (NativeActivity):
- NDK discovery chain (ANDROID_NDK_HOME -> ANDROID_NDK_ROOT ->
  ANDROID_HOME/ndk newest -> Android Studio defaults) instead of a hard
  ANDROID_NDK_HOME requirement.
- API level from ANDROID_API_LEVEL (default 28: bionic APIs the engine's
  Rust std references, like getrandom, need 28) instead of parsing the
  bare `aarch64-linux-android` triple, which carries no number.
- ABI map covers arm64-v8a, armeabi-v7a and x86_64 (Rust triples
  aarch64-linux-android / armv7-linux-androideabi / x86_64-linux-android).
- Compiles the NDK glue under -DANativeActivity_onCreate=\
  __sola_anative_activity_on_create so the engine crate can re-export the
  framework entry through a #[no_mangle] forwarder: rustc's cdylib version
  script hides static-archive symbols from the framework's dlsym, and lld
  gives version-script patterns precedence over
  --export-dynamic-symbol, so linker-flag approaches silently produce a
  .so the framework cannot load.
- Appends the `sola-android-glue` accessor block to the vendored
  platforms/rcore_android.c (idempotent, marker-guarded) exposing
  sola_android_asset_manager() / sola_android_data_path() to Rust.
- v1.4: the same glue block gains sola_android_set_immersive() (JNI
  immersive mode, engine wave), and the APP_CMD_PAUSE / APP_CMD_RESUME
  lifecycle cases (no-ops upstream) gain audio-silence + immersive
  re-apply hooks.
- v1.5: the glue patcher strips and rewrites the whole block on version
  bumps (the old contains-marker guard let a v1.3 block from an earlier
  build silently skip the v1.4 append, leaving the engine's new extern
  unresolved - the load-time crash class), the vendored file is a
  rerun-if-changed trigger, and the block carries a weak-definition-safe
  engine fallback (see the engine's build.rs).
- Bindgen for Android runs against the NDK sysroot.

Copyright (c) 2018-2019 Paul Clement (@deltaphc)

This software is provided "as-is", without any express or implied warranty. In no event will the authors be held liable for any damages arising from the use of this software.

Permission is granted to anyone to use this software for any purpose, including commercial applications, and to alter it and redistribute it freely, subject to the following restrictions:

  1. The origin of this software must not be misrepresented; you must not claim that you wrote the original software. If you use this software in a product, an acknowledgment in the product documentation would be appreciated but is not required.

  2. Altered source versions must be plainly marked as such, and must not be misrepresented as being the original software.

  3. This notice may not be removed or altered from any source distribution.
*/
#![allow(dead_code)]

extern crate bindgen;

use std::collections::HashSet;
use std::env;
use std::path::{Path, PathBuf};

/// latest version on github's release page as of time or writing
const LATEST_RAYLIB_VERSION: &str = "5.0.0";
const LATEST_RAYLIB_API_VERSION: &str = "5";

#[derive(Debug)]
struct IgnoreMacros(HashSet<String>);

impl bindgen::callbacks::ParseCallbacks for IgnoreMacros {
    fn will_parse_macro(&self, name: &str) -> bindgen::callbacks::MacroParsingBehavior {
        if self.0.contains(name) {
            bindgen::callbacks::MacroParsingBehavior::Ignore
        } else {
            bindgen::callbacks::MacroParsingBehavior::Default
        }
    }
}
#[cfg(feature = "nobuild")]
fn build_with_cmake(_src_path: &str) {}

#[cfg(not(feature = "nobuild"))]
fn build_with_cmake(src_path: &str) {
    // CMake uses different lib directories on different systems.
    // I do not know how CMake determines what directory to use,
    // so we will check a few possibilities and use whichever is present.
    fn join_cmake_lib_directory(path: PathBuf) -> PathBuf {
        let possible_cmake_lib_directories = ["lib", "lib64", "lib32"];
        for lib_directory in &possible_cmake_lib_directories {
            let lib_path = path.join(lib_directory);
            if lib_path.exists() {
                return lib_path;
            }
        }
        path
    }

    let target = env::var("TARGET").expect("Cargo build scripts always have TARGET");

    let (platform, platform_os) = platform_from_target(&target);
    configure_windows_cmake_generator();
    configure_windows_emscripten_wrappers(&target);

    let mut conf = cmake::Config::new(src_path);
    let mut builder;
    let profile;
    #[cfg(debug_assertions)]
    {
        builder = conf.profile("Debug");
        builder = builder.define("CMAKE_BUILD_TYPE", "Debug");
        profile = "Debug";
    }

    #[cfg(not(debug_assertions))]
    {
        builder = conf.profile("Release");
        builder = builder.define("CMAKE_BUILD_TYPE", "Release");
        profile = "Release";
    }

    builder
        .define("BUILD_EXAMPLES", "OFF")
        .define("CMAKE_BUILD_TYPE", profile);

    // Keep the C build's macOS deployment target aligned with Rust's link
    // target to avoid version-mismatch warnings and linkage issues on newer
    // SDKs (e.g. GitHub macOS runners).
    if platform_os == PlatformOS::OSX {
        if let Ok(ver) = env::var("MACOSX_DEPLOYMENT_TARGET") {
            builder.define("CMAKE_OSX_DEPLOYMENT_TARGET", ver);
        }
    }

    // Web flags — applied on every host, not just Windows.
    //
    // 1. PIC (v1.6 fix, all hosts): rustc links a cdylib on
    //    wasm32-unknown-emscripten with `-sSIDE_MODULE=2` (rustc's
    //    emscripten target spec, `late_link_args_dynamic`), and every object
    //    linked into a side module must be position-independent. CMake+emcc
    //    compiles raudio.c (miniaudio) without -fPIC by default, so the
    //    final wasm-ld died with `relocation R_WASM_MEMORY_ADDR_LEB cannot
    //    be used against symbol '.L__const.ma_get_bytes_per_sample.sizes';
    //    recompile with -fPIC`. Modern emsdk emits real wasm objects from
    //    `emcc -c` (the fastcomp-era LLVM-bitcode `libraylib.bc` path that
    //    implicitly made this safe is gone), so the flags must be explicit.
    // 2. wasm-eh/longjmp ABI (all hosts): rustc 1.93+ always passes
    //    `-fwasm-exceptions` when linking this target; the C side must use
    //    the same exception ABI or the link fails on
    //    `__cxa_find_matching_catch_*` (legacy JS-EH ABI). Without this
    //    define a host that doesn't export EMCC_CFLAGS got JS-exception C
    //    objects. (Historical Windows reason to define the flags here:
    //    cc-rs represents emsdk's batch-file compilers as `cmd /c
    //    emcc.bat`, and the cmake crate appends those wrapper args to
    //    CMAKE_C_FLAGS, making clang see `/c` and `emcc.bat` as input
    //    files — defining real flags here replaced the leak.)
    if platform == Platform::Web {
        let cflags = emscripten_cmake_flags();
        builder
            .define("CMAKE_C_FLAGS", &cflags)
            .define("CMAKE_CXX_FLAGS", &cflags)
            .define("CMAKE_ASM_FLAGS", &cflags);
    }

    // Enable raylib's `SUPPORT_CUSTOM_FRAME_CONTROL` so the user drives
    // `SwapScreenBuffer`, `PollInputEvents`, and frame timing manually.
    //
    // Same reasoning as `noscreenshot`: pre-define the macro on the C compile
    // line via `cflag` rather than going through CMake's `CUSTOMIZE_BUILD`
    // switch. `CUSTOMIZE_BUILD=ON` defines `EXTERNAL_CONFIG_FLAGS`, which
    // makes raylib's `config.h` skip every other `SUPPORT_*` default and
    // breaks rendering (issue #40). Pre-defining the single macro lets
    // `config.h`'s `#ifndef` guard short-circuit while everything else flows
    // through normally. Before this fix the feature compiled but had no
    // effect, since `builder.define` only reaches the compiler under
    // `CUSTOMIZE_BUILD`.
    #[cfg(feature = "custom_frame_control")]
    builder.cflag("-DSUPPORT_CUSTOM_FRAME_CONTROL=1");

    // Enable wayland cmake flag if feature is specified. raylib 6.0 renamed
    // the knob from USE_WAYLAND (gone) to GLFW_BUILD_WAYLAND.
    #[cfg(feature = "wayland")]
    {
        builder.define("GLFW_BUILD_WAYLAND", "ON");
        builder.define("USE_EXTERNAL_GLFW", "ON"); // Necessary for wayland support in my testing
    }

    // Scope implementing flags for forcing OpenGL version
    // See all possible flags at https://github.com/raysan5/raylib/wiki/CMake-Build-Options
    {
        #[cfg(feature = "opengl_33")]
        builder.define("OPENGL_VERSION", "3.3");

        #[cfg(feature = "opengl_21")]
        builder.define("OPENGL_VERSION", "2.1");

        // #[cfg(feature = "opengl_11")]
        // builder.define("OPENGL_VERSION", "1.1");

        #[cfg(feature = "opengl_es_20")]
        {
            builder.define("OPENGL_VERSION", "ES 2.0");
            println!("cargo:rustc-link-lib=GLESv2");
            println!("cargo:rustc-link-lib=GLdispatch");
        }

        #[cfg(feature = "opengl_es_30")]
        {
            builder.define("OPENGL_VERSION", "ES 3.0");
            println!("cargo:rustc-link-lib=GLESv2");
            println!("cargo:rustc-link-lib=GLdispatch");
        }

        // raylib 6.0 CPU rasterizer (rlsw). Also implicitly enabled by
        // PLATFORM=Memory; we don't need to set it here in that case
        // because raylib's CMake flips OPENGL_VERSION=Software itself.
        #[cfg(all(feature = "software_render", not(feature = "platform_memory")))]
        builder.define("OPENGL_VERSION", "Software");

        // OpenGL 4.3: the only rlgl configuration that compiles the compute
        // pipeline in (rlComputeShaderDispatch, rlLoadShaderBuffer & co are
        // all `#if defined(GRAPHICS_API_OPENGL_43)` in rlgl.h), because glad
        // loads the 4.3 entry points and rcore requests a 4.3 core context.
        // Opt-in: the default stays whatever CMake picks (3.3 on desktop, ES2
        // on Android/Web), so existing downstreams are untouched. Callers on
        // targets without a 4.3 driver story (macOS tops out at 4.1, Android
        // and Web build GLES2) must not enable this.
        #[cfg(feature = "opengl_43")]
        builder.define("OPENGL_VERSION", "4.3");

        // Once again felt this was necessary incase a default was changed :)
        #[cfg(not(any(
            feature = "opengl_33",
            feature = "opengl_21",
            // feature = "opengl_11",
            feature = "opengl_es_20",
            feature = "opengl_es_30",
            feature = "opengl_43",
            feature = "software_render",
            feature = "platform_memory"
        )))]
        {
            // Desktop Windows/Linux defaults to OpenGL 4.3: the only rlgl
            // configuration that compiles the compute pipeline in
            // (rlComputeShaderDispatch / rlLoadShaderBuffer & co are
            // GRAPHICS_API_OPENGL_43-only in rlgl.h) and the context version
            // that makes glad load the 4.3 entry points. Everything else
            // keeps CMake's per-platform default — 3.3 on desktop (also the
            // floor for macOS, whose GL tops out at 4.1), ES2 on Android and
            // Web — so those targets are untouched. The explicit GL features
            // above still override, and `opengl_43` forces 4.3 where the
            // default wouldn't.
            let target_os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
            if target_os == "windows" || target_os == "linux" {
                builder.define("OPENGL_VERSION", "4.3");
            } else {
                builder.define("OPENGL_VERSION", "OFF");
            }
        }
    }

    // Disable raylib's built-in F12-screenshot keybind.
    //
    // raylib's `config.h` guards `SUPPORT_SCREEN_CAPTURE` behind
    // `#ifndef SUPPORT_SCREEN_CAPTURE / #define ... 1`, and the F12 handler in
    // rcore.c gates on `#if SUPPORT_SCREEN_CAPTURE`. Predefining the macro to
    // 0 on the C command line short-circuits the `#ifndef`, leaves it at 0,
    // and skips the handler.
    //
    // Why not the `CUSTOMIZE_BUILD=ON` route raylib's CMake exposes? That
    // switch also defines `EXTERNAL_CONFIG_FLAGS`, which makes `config.h`
    // skip its entire defaults block; every `SUPPORT_*` becomes undefined.
    // Rendering, the rtextures module, and Wayland window mapping all break
    // (issue #40). Going through `cflag` keeps every other default intact.
    #[cfg(feature = "noscreenshot")]
    builder.cflag("-DSUPPORT_SCREEN_CAPTURE=0");

    match platform {
        Platform::Desktop => {
            // `platform_memory` wins over everything else on desktop —
            // it's a full backend swap (no window, framebuffer in RAM).
            #[cfg(feature = "platform_memory")]
            {
                conf.define("PLATFORM", "Memory")
            }
            #[cfg(all(feature = "sdl", not(feature = "platform_memory")))]
            {
                // We link SDL after the build by reading raylib's own
                // resolved choice from the generated config file. See
                // emit_sdl_link_lib().
                conf.define("PLATFORM", "SDL")
            }
            #[cfg(not(any(feature = "sdl", feature = "platform_memory")))]
            {
                conf.define("PLATFORM", "Desktop")
            }
        }
        Platform::Web => {
            #[cfg(feature = "platform_web_rgfw")]
            {
                conf.define("PLATFORM", "WebRGFW")
            }
            #[cfg(not(feature = "platform_web_rgfw"))]
            {
                conf.define("PLATFORM", "Web")
            }
        }
        Platform::RPI => conf.define("PLATFORM", "Raspberry Pi"),
        Platform::Android => {
            let ndk = android_ndk_root();
            let api = android_api_level();
            let android_platform = format!("android-{api}");
            let toolchain_file = format!("{}/build/cmake/android.toolchain.cmake", ndk.display());
            // Detect ANDROID_ABI using the target triple. Rust triple ->
            // NDK ABI; `x86` (i686) is included for completeness.
            let android_arch_abi = match target.as_str() {
                "aarch64-linux-android" => "arm64-v8a",
                "armv7-linux-androideabi" => "armeabi-v7a",
                "x86_64-linux-android" => "x86_64",
                "i686-linux-android" => "x86",
                _ => panic!(
                    "Unsupported target triple for Android: {}\n\
                 (expected aarch64-linux-android, armv7-linux-androideabi, \
                 x86_64-linux-android or i686-linux-android)",
                    target
                ),
            };
            // https://developer.android.com/ndk/guides/cmake#command-line_1
            // https://cmake.org/cmake/help/v3.31/manual/cmake-toolchains.7.html#cross-compiling-for-android-with-the-ndk
            // The engine's export sets the per-API clang wrapper as the
            // cargo linker (e.g. aarch64-linux-android28-clang); this arm
            // only drives the C side.
            // Silence the C warnings the NDK clang raises in raylib; the
            // engine builds with warnings-as-errors on its own crates, not
            // on raylib's C.
            let builder = builder.cflag("-w");
            // The NDK's android_native_app_glue defines
            // ANativeActivity_onCreate. Renaming it lets the engine crate
            // re-export the framework entry under its own #[no_mangle]
            // symbol, which survives the cdylib version script that would
            // otherwise hide symbols pulled in from this static archive.
            let builder =
                builder.cflag("-DANativeActivity_onCreate=__sola_anative_activity_on_create");
            builder
                .define("CMAKE_SYSTEM_NAME", "Android")
                .define("PLATFORM", "Android")
                .define("CMAKE_SYSTEM_VERSION", api.to_string())
                .define("ANDROID_ABI", android_arch_abi)
                .define("CMAKE_ANDROID_ARCH_ABI", android_arch_abi)
                .define("CMAKE_ANDROID_NDK", &ndk)
                .define("ANDROID_PLATFORM", &android_platform)
                .define("CMAKE_TOOLCHAIN_FILE", &toolchain_file)
        }
    };

    let dst = conf.build();
    let dst_lib = join_cmake_lib_directory(dst);
    #[cfg(all(feature = "sdl", not(feature = "platform_memory")))]
    if platform == Platform::Desktop {
        emit_sdl_link_lib(&dst_lib);
    }
    // on windows copy the static library to the proper file name
    if platform_os == PlatformOS::Windows {
        if Path::new(&dst_lib.join("raylib.lib")).exists() {
            // DO NOTHING
        } else if Path::new(&dst_lib.join("raylib_static.lib")).exists() {
            std::fs::copy(
                dst_lib.join("raylib_static.lib"),
                dst_lib.join("raylib.lib"),
            )
            .expect("failed to create windows library");
        } else if Path::new(&dst_lib.join("libraylib_static.a")).exists() {
            std::fs::copy(
                dst_lib.join("libraylib_static.a"),
                dst_lib.join("libraylib.a"),
            )
            .expect("failed to create windows library");
        } else if Path::new(&dst_lib.join("libraylib.a")).exists() {
            // DO NOTHING
        } else {
            panic!("failed to create windows library");
        }
    } // on web copy libraylib.bc to libraylib.a
    if platform == Platform::Web && !Path::new(&dst_lib.join("libraylib.a")).exists() {
        std::fs::copy(dst_lib.join("libraylib.bc"), dst_lib.join("libraylib.a"))
            .expect("failed to create wasm library");
    }
    // println!("cmake build {}", c.display());
    println!("cargo:rustc-link-search=native={}", dst_lib.display());
    if platform == Platform::Android {
        println!("cargo:rustc-link-lib=log");
        println!("cargo:rustc-link-lib=android");
        println!("cargo:rustc-link-lib=EGL");
        println!("cargo:rustc-link-lib=GLESv2");
        println!("cargo:rustc-link-lib=OpenSLES");
        println!("cargo:rustc-link-lib=c");
        println!("cargo:rustc-link-lib=m");
    }
}

/// Link the SDL version raylib actually built against.
///
/// raylib's CMake prefers SDL3 via find_package() and falls back to SDL2,
/// then records that choice in the generated `raylib-config.cmake` as a
/// `find_dependency(SDL3 ...)` or `find_dependency(SDL2 ...)` line. Reading
/// it back mirrors raylib's resolution on every platform without relying on
/// pkg-config (which Windows does not ship). We also try to emit the library
/// search path when CMake found SDL in a non-standard prefix (e.g.
/// Homebrew/Linuxbrew), so the final Rust link step can locate it.
#[cfg(all(feature = "sdl", not(feature = "platform_memory")))]
fn emit_sdl_link_lib(dst_lib: &Path) {
    let config = dst_lib.join("cmake/raylib/raylib-config.cmake");
    let contents = std::fs::read_to_string(&config).unwrap_or_else(|e| {
        panic!(
            "failed to read raylib's generated config at {} to determine the \
             SDL version it linked: {e}",
            config.display()
        )
    });
    let sdl_pkg = if contents.contains("find_dependency(SDL3") {
        println!("cargo:rustc-link-lib=SDL3");
        "SDL3"
    } else if contents.contains("find_dependency(SDL2") {
        println!("cargo:rustc-link-lib=SDL2");
        "SDL2"
    } else {
        panic!(
            "raylib was built with PLATFORM=SDL but its config at {} records \
             neither SDL3 nor SDL2",
            config.display()
        );
    };

    if let Some(lib_dir) = find_sdl_link_search_dir(dst_lib, sdl_pkg) {
        println!("cargo:rustc-link-search=native={}", lib_dir.display());
    }
}

#[cfg(all(feature = "sdl", not(feature = "platform_memory")))]
fn find_sdl_link_search_dir(dst_lib: &Path, sdl_pkg: &str) -> Option<PathBuf> {
    use std::process::Command;

    // Try to derive the lib dir from CMake's <PKG>_DIR cache entry, e.g.
    // /prefix/lib/cmake/SDL3 -> /prefix/lib. CMake may find SDL in a prefix
    // that isn't on the default linker search path (Homebrew/Linuxbrew).
    if let Some(build_root) = dst_lib.parent() {
        let cache = build_root.join("build/CMakeCache.txt");
        if let Ok(cache_contents) = std::fs::read_to_string(&cache) {
            let needle = format!("{sdl_pkg}_DIR:PATH=");
            if let Some(line) = cache_contents.lines().find(|l| l.starts_with(&needle)) {
                let dir = PathBuf::from(line.trim_start_matches(&needle));
                if let Some(lib_dir) = sdl_lib_dir_from_cmake_dir(&dir, sdl_pkg) {
                    return Some(lib_dir);
                }
            }
        }
    }

    // Fall back to pkg-config (helpful on Unix when it knows about SDL).
    let pkg = if sdl_pkg == "SDL3" { "sdl3" } else { "sdl2" };
    if let Ok(out) = Command::new("pkg-config")
        .args(["--libs-only-L", pkg])
        .output()
    {
        if out.status.success() {
            let stdout = String::from_utf8_lossy(&out.stdout);
            for token in stdout.split_whitespace() {
                if let Some(path) = token.strip_prefix("-L") {
                    let p = PathBuf::from(path);
                    if p.is_dir() {
                        return Some(p);
                    }
                }
            }
        }
    }

    None
}

#[cfg(all(feature = "sdl", not(feature = "platform_memory")))]
fn sdl_lib_dir_from_cmake_dir(cmake_dir: &Path, sdl_pkg: &str) -> Option<PathBuf> {
    // Typical layouts: <prefix>/lib/cmake/SDL3 or <prefix>/lib64/cmake/SDL3.
    let lib_names: &[&str] = if sdl_pkg == "SDL3" {
        &["libSDL3.so", "libSDL3.dylib", "SDL3.lib"]
    } else {
        &["libSDL2.so", "libSDL2.dylib", "SDL2.lib"]
    };

    let mut cur = cmake_dir.to_path_buf();
    for _ in 0..4 {
        if !cur.pop() {
            break;
        }
        for name in lib_names {
            if cur.join(name).exists() {
                return Some(cur.clone());
            }
        }
    }
    None
}

fn gen_bindings() {
    let target = env::var("TARGET").expect("Cargo build scripts always have TARGET");
    let (platform, os) = platform_from_target(&target);

    let plat = match platform {
        Platform::Desktop => {
            #[cfg(feature = "platform_memory")]
            {
                "-DPLATFORM_MEMORY"
            }
            #[cfg(not(feature = "platform_memory"))]
            {
                "-DPLATFORM_DESKTOP"
            }
        }
        Platform::RPI => "-DPLATFORM_RPI",
        Platform::Android => "-DPLATFORM_ANDROID",
        Platform::Web => {
            #[cfg(feature = "platform_web_rgfw")]
            {
                "-DPLATFORM_WEB_RGFW"
            }
            #[cfg(not(feature = "platform_web_rgfw"))]
            {
                "-DPLATFORM_WEB"
            }
        }
    };

    let ignored_macros = IgnoreMacros(
        vec![
            "FP_INFINITE".into(),
            "FP_NAN".into(),
            "FP_NORMAL".into(),
            "FP_SUBNORMAL".into(),
            "FP_ZERO".into(),
            "IPPORT_RESERVED".into(),
        ]
        .into_iter()
        .collect(),
    );

    let mut builder = bindgen::Builder::default()
        .header("binding/binding.h")
        .rustified_enum(".+")
        .clang_arg("-std=c99")
        // Point clang at the submoduled raylib headers. Without this, clang
        // falls back to a system-installed raylib.h (e.g. /usr/include) when
        // raygui.h does `#include "raylib.h"`, which silently generates
        // bindings against the wrong version.
        .clang_arg("-I./raylib/src")
        .clang_arg(plat)
        .parse_callbacks(Box::new(ignored_macros));

    if platform == Platform::Desktop && os == PlatformOS::Windows {
        // odd workaround for booleans being broken
        builder = builder.clang_arg("-D__STDC__");
    }

    if platform == Platform::Web {
        builder = builder
            .clang_arg("-fvisibility=default")
            .clang_arg("--target=wasm32-emscripten");
        if let Some(sysroot) = emscripten_sysroot() {
            builder = builder
                .clang_arg(format!("--sysroot={}", sysroot.display()))
                .clang_arg(format!("-I{}", sysroot.join("include").display()));
        }
    }

    // Android: bindgen must see the NDK sysroot (bionic headers, GLES2
    // headers for PLATFORM_ANDROID's rlgl include path) or libclang fails
    // on the platform's includes. Host libclang + target/sysroot args are
    // enough — bindings are declarations only, nothing here is compiled.
    if platform == Platform::Android {
        let ndk = android_ndk_root();
        let api = android_api_level();
        let tag = android_host_tag();
        let sysroot = ndk
            .join("toolchains/llvm/prebuilt")
            .join(tag)
            .join("sysroot");
        let sysroot_triple = match target.as_str() {
            "aarch64-linux-android" => "aarch64-linux-android",
            "armv7-linux-androideabi" => "arm-linux-androideabi",
            "x86_64-linux-android" => "x86_64-linux-android",
            "i686-linux-android" => "i686-linux-android",
            _ => target.as_str(),
        };
        // clang's builtin headers (stdarg.h and friends) live under the
        // toolchain's lib/clang/<ver>/include — the sysroot does not carry
        // them, and libclang loaded from a shared library (no bundled
        // resource dir) looks for them there.
        let builtin_inc = std::fs::read_dir(
            ndk.join("toolchains/llvm/prebuilt")
                .join(tag)
                .join("lib/clang"),
        )
        .ok()
        .and_then(|entries| {
            let mut dirs: Vec<PathBuf> = entries
                .flatten()
                .map(|e| e.path().join("include"))
                .filter(|p| p.is_dir())
                .collect();
            dirs.sort();
            dirs.pop()
        });
        builder = builder
            .clang_arg(format!("--target={target}{api}"))
            .clang_arg(format!("--sysroot={}", sysroot.display()))
            .clang_arg(format!("-I{}/usr/include", sysroot.display()))
            .clang_arg(format!(
                "-I{}/usr/include/{sysroot_triple}",
                sysroot.display()
            ));
        if let Some(inc) = builtin_inc {
            builder = builder.clang_arg(format!("-I{}", inc.display()));
        }
    }

    // Build
    let bindings = builder.generate().expect("Unable to generate bindings");

    let out_path = PathBuf::from(env::var("OUT_DIR").unwrap());
    bindings
        .write_to_file(out_path.join("bindings.rs"))
        .expect("Couldn't write bindings!");
}

fn gen_rgui() {
    // Compile the code and link with cc crate. `raygui.h` does
    // `#include "raylib.h"`, so we need the submoduled raylib src on the
    // include path — otherwise cc falls back to a system install (and
    // fails outright on machines that don't have one, e.g. CI runners).
    #[cfg(target_os = "windows")]
    {
        cc::Build::new()
            .files(vec!["binding/rgui_wrapper.cpp", "binding/utils_log.cpp"])
            .include("binding")
            .include("raylib/src")
            .warnings(false)
            // .flag("-std=c99")
            .extra_warnings(false)
            .compile("rgui");
    }
    #[cfg(not(target_os = "windows"))]
    {
        cc::Build::new()
            .files(vec!["binding/rgui_wrapper.c", "binding/utils_log.c"])
            .include("binding")
            .include("raylib/src")
            .warnings(false)
            // .flag("-std=c99")
            .extra_warnings(false)
            .compile("rgui");
    }
}

fn configure_windows_emscripten_wrappers(target: &str) {
    if !target.contains("wasm32-unknown-emscripten") || !cfg!(windows) {
        return;
    }

    let Some(root) = emscripten_root() else {
        return;
    };

    set_env_if_missing("EMCMAKE", root.join("emcmake.bat"));
    set_env_if_missing("EMMAKE", root.join("emmake.bat"));
}

fn configure_windows_cmake_generator() {
    if !cfg!(windows) || env::var_os("CMAKE_GENERATOR").is_some() {
        return;
    }

    if command_exists("ninja") {
        env::set_var("CMAKE_GENERATOR", "Ninja");
    }
}

/// Inject the MSVC env vars into the build environment for Windows builds.
fn configure_windows_msvc_env(target: &str) {
    if !cfg!(windows) || target.contains("wasm") || !target.contains("msvc") {
        return;
    }

    if env::var_os("INCLUDE").is_some() {
        return;
    }

    let Some(tool) = cc::windows_registry::find_tool(target, "cl.exe") else {
        println!("cargo:warning=could not locate the MSVC toolchain; set up vcvars manually if the build fails");
        return;
    };

    for (key, value) in tool.get_envs() {
        if key.to_string_lossy().eq_ignore_ascii_case("path") {
            let mut combined = value.to_os_string();
            if let Some(existing) = env::var_os("PATH") {
                #[cfg(windows)]
                combined.push(";");
                #[cfg(not(windows))]
                combined.push(":");
                combined.push(existing);
            }
            env::set_var("PATH", combined);
        } else {
            env::set_var(key, value);
        }
    }
}

fn command_exists(name: &str) -> bool {
    env::var_os("PATH")
        .and_then(|paths| {
            env::split_paths(&paths)
                .map(|path| path.join(name))
                .find(|path| {
                    path.is_file()
                        || path.with_extension("exe").is_file()
                        || path.with_extension("bat").is_file()
                        || path.with_extension("cmd").is_file()
                })
        })
        .is_some()
}

fn set_env_if_missing(name: &str, value: PathBuf) {
    if env::var_os(name).is_some() || !value.exists() {
        return;
    }
    env::set_var(name, value);
}

fn emscripten_cmake_flags() -> String {
    // -fPIC: the engine links this static library into a SIDE_MODULE cdylib
    //   (dynamically relocated at module load); without it wasm-ld rejects
    //   the objects ("relocation ... cannot be used against symbol ...
    //   recompile with -fPIC"). Upstream's fastcomp-era `libraylib.bc`
    //   bitcode got PIC codegen at final link time; real wasm objects don't.
    // -fwasm-exceptions / -sSUPPORT_LONGJMP=wasm: match the link-time ABI
    //   rustc uses on wasm32-unknown-emscripten (wasm EH + wasm longjmp).
    let mut flags = "-fPIC -fwasm-exceptions -sSUPPORT_LONGJMP=wasm".to_string();
    // -pthread (compile side of `-sUSE_PTHREADS`): the engine's web build
    //   links with `-sUSE_PTHREADS=1` (decode workers + SharedArrayBuffer)
    //   and emcc requires the pthread ABI on every object, compile and link
    //   alike — TLS model and atomics differ between the two modes, and
    //   mixed objects link into subtle breakage instead of an error. The
    //   engine's `.cargo/config.toml` sets `SOLA_WEB_PTHREADS=1` in its
    //   `[env]` block; every other consumer (this repo's own examples)
    //   leaves it unset and compiles non-pthread as before.
    if env::var_os("SOLA_WEB_PTHREADS")
        .map(|v| v == "1")
        .unwrap_or(false)
    {
        flags.push_str(" -pthread");
    }
    flags
}

fn emscripten_sysroot() -> Option<PathBuf> {
    emscripten_root()
        .map(|root| root.join("cache").join("sysroot"))
        .filter(|path| path.join("include").exists())
}

fn emscripten_root() -> Option<PathBuf> {
    if let Some(path) = env::var_os("EMSCRIPTEN") {
        let path = PathBuf::from(path);
        if path.exists() {
            return Some(path);
        }
    }

    if let Some(path) = env::var_os("EMSDK") {
        let path = PathBuf::from(path).join("upstream").join("emscripten");
        if path.exists() {
            return Some(path);
        }
    }

    #[cfg(windows)]
    {
        if let Some(profile) = env::var_os("USERPROFILE") {
            let path = PathBuf::from(profile)
                .join(".local")
                .join("share")
                .join("emsdk")
                .join("upstream")
                .join("emscripten");
            if path.exists() {
                return Some(path);
            }
        }
    }

    #[cfg(not(windows))]
    {
        if let Some(home) = env::var_os("HOME") {
            let path = PathBuf::from(home)
                .join(".local")
                .join("share")
                .join("emsdk")
                .join("upstream")
                .join("emscripten");
            if path.exists() {
                return Some(path);
            }
        }
    }

    None
}

#[cfg(feature = "nobuild")]
fn link(_platform: Platform, _platform_os: PlatformOS) {}

#[cfg(not(feature = "nobuild"))]
fn link(platform: Platform, platform_os: PlatformOS) {
    match platform_os {
        PlatformOS::Windows => {
            println!("cargo:rustc-link-lib=dylib=winmm");
            println!("cargo:rustc-link-lib=dylib=gdi32");
            println!("cargo:rustc-link-lib=dylib=user32");
            println!("cargo:rustc-link-lib=dylib=shell32");
        }
        PlatformOS::Linux => {
            // X11 linking
            #[cfg(not(feature = "wayland"))]
            {
                println!("cargo:rustc-link-search=/usr/local/lib");
                println!("cargo:rustc-link-lib=X11");
            }

            // Wayland linking
            #[cfg(feature = "wayland")]
            {
                println!("cargo:rustc-link-search=/usr/local/lib");
                println!("cargo:rustc-link-lib=wayland-client");
                println!("cargo:rustc-link-lib=glfw"); // Link against locally installed glfw
            }
        }
        PlatformOS::OSX => {
            println!("cargo:rustc-link-search=native=/usr/local/lib");
            println!("cargo:rustc-link-lib=framework=OpenGL");
            println!("cargo:rustc-link-lib=framework=Cocoa");
            println!("cargo:rustc-link-lib=framework=IOKit");
            println!("cargo:rustc-link-lib=framework=CoreFoundation");
            println!("cargo:rustc-link-lib=framework=CoreVideo");
            println!("cargo:rustc-link-lib=framework=QuartzCore");
        }
        _ => (),
    }
    if platform == Platform::Web {
        // Nothing to do here. The link flags raylib needs (USE_GLFW,
        // ASYNCIFY, SUPPORT_LONGJMP, FORCE_FILESYSTEM,
        // EXPORTED_RUNTIME_METHODS, ALLOW_MEMORY_GROWTH) have to live in
        // the consumer's `.cargo/config.toml`: cargo silently drops
        // `cargo:rustc-link-arg` from rlib build scripts. See
        // `book/src/web.md` and `examples/.cargo/config.toml`.
    } else if platform == Platform::RPI {
        println!("cargo:rustc-link-search=/opt/vc/lib");
        println!("cargo:rustc-link-lib=bcm_host");
        println!("cargo:rustc-link-lib=brcmEGL");
        println!("cargo:rustc-link-lib=brcmGLESv2");
        println!("cargo:rustc-link-lib=vcos");
    }

    println!("cargo:rustc-link-lib=static=raylib");
}

#[cfg(not(feature = "nobuild"))]
fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=./binding/binding.h");
    emit_env_change_triggers();
    let target = env::var("TARGET").expect("Cargo build scripts always have TARGET");

    configure_windows_msvc_env(&target);

    let (platform, platform_os) = platform_from_target(&target);

    let raylib_src = "./raylib";
    if is_directory_empty(raylib_src) {
        panic!("raylib source does not exist in: `raylib-sys/raylib`. Please copy it in");
    }
    if platform == Platform::Android {
        // The engine's Android bridge (Usagi core/platform/android.rs)
        // reads the AAssetManager and the app's private data path through
        // these two C accessors, which live inside raylib's own android
        // platform file next to the `platform` static they read. Appended
        // before the cmake configure so this build compiles them.
        // v1.5: the vendored file is a rerun trigger too — a manual vendored
        // refresh (or a forgotten patch step on a new checkout) must re-run
        // this glue writer, not silently compile an unpatched copy.
        println!(
            "cargo:rerun-if-changed={}/src/platforms/rcore_android.c",
            raylib_src
        );
        append_android_glue_accessors(raylib_src);
    }
    build_with_cmake(raylib_src);

    gen_bindings();

    link(platform, platform_os);

    gen_rgui();
}

#[cfg(feature = "nobuild")]
fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=./binding/binding.h");
    emit_env_change_triggers();
    let target = env::var("TARGET").expect("Cargo build scripts always have TARGET");

    configure_windows_msvc_env(&target);

    if target.contains("wasm32-unknown-emscripten") {
        if let Err(e) = env::var("EMCC_CFLAGS") {
            if e == std::env::VarError::NotPresent {
                panic!("\nYou must have to set EMCC_CFLAGS yourself to compile for WASM.\n{}{}\"\n",{
                    #[cfg(target_family = "windows")]
                    {"set EMCC_CFLAGS="}
                    #[cfg(not(target_family = "windows"))]
                    {"export EMCC_CFLAGS="}
                },"\"-O3 -sUSE_GLFW=3 -sASSERTIONS=1 -sWASM=1 -sASYNCIFY -sGL_ENABLE_GET_PROC_ADDRESS=1\"");
            } else {
                panic!("\nError regarding EMCC_CFLAGS: {:?}\n", e);
            }
        }
    }

    #[cfg(feature = "bindgen")]
    gen_bindings();

    gen_rgui();
}

fn emit_env_change_triggers() {
    for name in [
        "ANDROID_API_LEVEL",
        "ANDROID_NDK_HOME",
        "ANDROID_NDK_ROOT",
        "CMAKE_GENERATOR",
        "EMCC_CFLAGS",
        "EMCMAKE",
        "EMMAKE",
        "EMSDK",
        "EMSCRIPTEN",
        "HOME",
        "OS",
        "PATH",
        "USERPROFILE",
    ] {
        println!("cargo:rerun-if-env-changed={name}");
    }
}

// ---- sola-raylib fork: Android support (build.rs v1.5) -------------------

/// minSdk / the NDK API level the Android C side compiles against.
///
/// Floor is 28 (Android 9.0): the engine's Rust std references bionic
/// symbols that only exist from API 28 (notably `getrandom`, which Rust's
/// hashmap seeding calls), and a cdylib referencing a newer bionic symbol
/// than the device's API level dies at dlopen with UnsatisfiedLinkError —
/// the exact "installs fine, crashes on launch" failure. Overridable with
/// ANDROID_API_LEVEL for experiments; 28 matches the engine export's
/// manifest floor.
/// Host tag under `<ndk>/toolchains/llvm/prebuilt/` (same table the
/// engine export uses).
fn android_host_tag() -> &'static str {
    if cfg!(target_os = "windows") {
        "windows-x86_64"
    } else if cfg!(target_os = "macos") {
        "darwin-x86_64"
    } else {
        "linux-x86_64"
    }
}

fn android_api_level() -> u32 {
    env::var("ANDROID_API_LEVEL")
        .ok()
        .and_then(|v| v.trim().parse().ok())
        .unwrap_or(28)
}

/// NDK discovery chain, mirroring the engine export's
/// `find_android_ndk` so both sides of one build agree on one NDK:
/// ANDROID_NDK_HOME, then ANDROID_NDK_ROOT, then the newest
/// `ndk/<version>` under ANDROID_HOME / ANDROID_SDK_ROOT (plus the legacy
/// `ndk-bundle`), else the Android Studio default locations.
fn android_ndk_root() -> PathBuf {
    let probe = |p: &Path| {
        p.join("toolchains/llvm/prebuilt").is_dir()
            || p.join("build/cmake/android.toolchain.cmake").is_file()
    };
    for key in ["ANDROID_NDK_HOME", "ANDROID_NDK_ROOT"] {
        if let Ok(v) = env::var(key) {
            let p = PathBuf::from(&v);
            if probe(&p) {
                return p;
            }
            println!(
                "cargo:warning={key}={v} does not look like an NDK root; probing other locations"
            );
        }
    }
    let mut roots: Vec<PathBuf> = ["ANDROID_HOME", "ANDROID_SDK_ROOT"]
        .iter()
        .filter_map(|k| env::var(k).ok())
        .map(PathBuf::from)
        .collect();
    if let Some(home) = env::var_os("HOME").map(PathBuf::from) {
        roots.push(home.join("Android/Sdk"));
        roots.push(home.join("Library/Android/sdk"));
    }
    for root in roots {
        for dir_key in ["ndk", "ndk-bundle"] {
            let base = root.join(dir_key);
            if dir_key == "ndk-bundle" && base.is_dir() && probe(&base) {
                return base;
            }
            let mut versions: Vec<(u32, PathBuf)> = Vec::new();
            if let Ok(rd) = std::fs::read_dir(&base) {
                for entry in rd.flatten() {
                    let name = entry.file_name().to_string_lossy().into_owned();
                    let major = name
                        .split(['.', '-'])
                        .next()
                        .and_then(|s| s.parse::<u32>().ok());
                    if probe(&entry.path()) {
                        if let Some(v) = major {
                            versions.push((v, entry.path()));
                        }
                    }
                }
            }
            if let Some((_, p)) = versions.into_iter().max_by_key(|(v, _)| *v) {
                return p;
            }
        }
    }
    panic!(
        "could not locate the Android NDK. Set ANDROID_NDK_HOME (or \
         ANDROID_NDK_ROOT) to your NDK install, or install it via \
         Android Studio / `sdkmanager \"ndk;27.0.12077973\"`."
    );
}

/// Rewrites the `sola-android-glue` accessor block on the vendored
/// `platforms/rcore_android.c` to the current version (v1.5:
/// strip-then-reappend, so version bumps always land).
///
/// The block exposes the pointers Usagi's Android bridge needs — the
/// AAssetManager (for reading `assets/game.usagi` out of the APK) and the
/// NativeActivity `internalDataPath` (the app-private save root) — to
/// Rust as plain C functions. Doing it in C keeps the `android_app` /
/// `ANativeActivity` struct layouts (which shift between NDK releases)
/// out of Rust: the accessors read `platform.app`, the file-static the
/// same file defines when `android_main` runs.
///
/// v1.4 extended the block with the lifecycle bridges and hooked the
/// activity-lifecycle switch:
/// - `sola_android_set_immersive(on)` hides/restores the status and
///   navigation bars through a JNI call on the
///   activity's decor view; every failure is swallowed so a missing
///   framework method degrades to "bars stay visible".
/// - `sola_android_on_pause()` / `sola_android_on_resume()` are wired into
///   `AndroidCommandCallback`'s `APP_CMD_PAUSE` / `APP_CMD_RESUME` cases
///   (both no-ops upstream): pause silences the master audio volume and
///   resume restores it and re-applies immersive mode. The
///   engine never touches the master volume, so 0/1 is lossless.
///
/// v1.5 fixes the regression that marker-guarding alone caused: a checkout
/// whose vendored file still carried the **v1.3** block (appended by the
/// Checkpoint-A build) satisfied the old `contains("sola-android-glue")`
/// guard, so the v1.4 append silently skipped — the engine crate linked a
/// new extern (`sola_android_set_immersive`) that nothing defined, and the
/// resulting cdylib failed to `dlopen` on device (Android resolves all
/// imports at load time) with zero logs. The patcher now strips any
/// previous glue block / prototype lines / case patches first and then
/// writes the current block, so every build script upgrade lands even on a
/// tree the last build already patched. The write is skipped when the
/// result is byte-identical, keeping reruns free (and the mtime stable for
/// cargo fingerprints).
fn append_android_glue_accessors(raylib_src: &str) {
    let path = PathBuf::from(raylib_src).join("src/platforms/rcore_android.c");
    let source = std::fs::read_to_string(&path).unwrap_or_else(|e| {
        panic!(
            "failed to read {} for the Android glue block: {e}",
            path.display()
        )
    });
    let patched = strip_previous_glue(&source);
    let glue = r#"

// sola-android-glue: begin (written by raylib-sys build.rs v1.5; the patcher
// strips and rewrites the whole block on version bumps, so edits here land)
void *sola_android_asset_manager(void) {
    if (platform.app == NULL || platform.app->activity == NULL) return NULL;
    return (void *)platform.app->activity->assetManager;
}

const char *sola_android_data_path(void) {
    if (platform.app == NULL || platform.app->activity == NULL) return NULL;
    return platform.app->activity->internalDataPath;
}

/* Hide/show the status + navigation bars. Runs on the glue
 * thread, so the JNI env must be attached explicitly (NativeActivity's
 * cached env belongs to the UI thread). Uses View.setSystemUiVisibility
 * with the IMMERSIVE_STICKY flag set: deprecated from API 30 but honored
 * through API 35, which covers every API level the engine supports.
 * Any failure clears the pending exception and no-ops — the worst case
 * is system bars staying visible. */
void sola_android_set_immersive(int on) {
    struct android_app *app = platform.app;
    if (app == NULL || app->activity == NULL) return;
    ANativeActivity *activity = app->activity;
    JavaVM *vm = activity->vm;
    JNIEnv *env = NULL;
    jint attached = 0;
    jint state = (*vm)->GetEnv(vm, (void **)&env, JNI_VERSION_1_6);
    if (state == JNI_EDETACHED) {
        if ((*vm)->AttachCurrentThread(vm, &env, NULL) != JNI_OK) return;
        attached = 1;
    } else if (state != JNI_OK || env == NULL) {
        return;
    }

    jint flags = 0;
    if (on) {
        /* SYSTEM_UI_FLAG_FULLSCREEN | HIDE_NAVIGATION | IMMERSIVE_STICKY
         * | LAYOUT_STABLE | LAYOUT_HIDE_NAVIGATION | LAYOUT_FULLSCREEN */
        flags = 0x4 | 0x2 | 0x1000 | 0x400 | 0x200 | 0x800;
    }

    jclass actClass = (*env)->GetObjectClass(env, activity->clazz);
    jmethodID getWindow = (*env)->GetMethodID(env, actClass, "getWindow", "()Landroid/view/Window;");
    jobject window = getWindow ? (*env)->CallObjectMethod(env, activity->clazz, getWindow) : NULL;
    if ((*env)->ExceptionCheck(env)) { (*env)->ExceptionClear(env); goto detach; }
    if (window == NULL) goto detach;

    {
        jclass winClass = (*env)->GetObjectClass(env, window);
        jmethodID getDecor = (*env)->GetMethodID(env, winClass, "getDecorView", "()Landroid/view/View;");
        jobject decor = getDecor ? (*env)->CallObjectMethod(env, window, getDecor) : NULL;
        if ((*env)->ExceptionCheck(env)) { (*env)->ExceptionClear(env); goto detach; }
        if (decor != NULL) {
            jclass viewClass = (*env)->GetObjectClass(env, decor);
            jmethodID setUi = (*env)->GetMethodID(env, viewClass, "setSystemUiVisibility", "(I)V");
            if (setUi != NULL) {
                (*env)->CallVoidMethod(env, decor, setUi, flags);
            }
            if ((*env)->ExceptionCheck(env)) (*env)->ExceptionClear(env);
        }
    }

detach:
    if (attached) (*vm)->DetachCurrentThread(vm);
}

/* The activity lifecycle handshakes. APP_CMD_PAUSE leaves the
 * main loop parked inside ALooper_pollOnce with appEnabled=false and the
 * miniaudio thread still running — so the Rust-side focus gate never gets
 * a chance to pause music. Silencing the master volume here (and
 * restoring on resume) is the only layer that runs during the pause.
 * The engine mixes per-stream and never sets the master volume, so 0/1
 * is lossless. Resume also re-applies immersive mode because some OEM
 * launchers restore the bars on task switches. */
void sola_android_on_pause(void) {
    SetMasterVolume(0.0f);
}

void sola_android_on_resume(void) {
    SetMasterVolume(1.0f);
    sola_android_set_immersive(1);
}
// sola-android-glue: end
"#;
    let mut patched = patched;
    if !patched.ends_with('\n') {
        patched.push('\n');
    }
    patched.push_str(glue);

    // Forward declarations before `AndroidCommandCallback`, so the patched
    // `case` bodies compile against prototypes (C99 forbids implicit decls).
    const ANCHOR: &str = "static void AndroidCommandCallback(struct android_app *app, int32_t cmd)";
    const PROTO_MARKER: &str = "// sola-android-glue: prototypes (v1.5)";
    // No `&& let` chains here: this crate is edition 2021, where let-chains
    // are a hard error (the v1.4 draft tripped over exactly that).
    if !patched.contains(PROTO_MARKER) {
        if let Some(at) = patched.find(ANCHOR) {
            let protos = format!(
                "{PROTO_MARKER}\nvoid sola_android_on_pause(void);\nvoid sola_android_on_resume(void);\n"
            );
            patched.insert_str(at, &protos);
        }
    }

    // Hook the two lifecycle cases. Both are literal no-ops in raylib 5.0,
    // so a marker-guarded literal replacement is safe and idempotent.
    const PAUSE_OLD: &str = "        case APP_CMD_PAUSE: break;";
    const PAUSE_NEW: &str = "        case APP_CMD_PAUSE: { sola_android_on_pause(); } break; // sola-android-glue: pause (v1.5)";
    if patched.contains(PAUSE_OLD) && !patched.contains(PAUSE_NEW) {
        patched = patched.replacen(PAUSE_OLD, PAUSE_NEW, 1);
    }
    const RESUME_OLD: &str = "        case APP_CMD_RESUME: break;";
    const RESUME_NEW: &str = "        case APP_CMD_RESUME: { sola_android_on_resume(); } break; // sola-android-glue: resume (v1.5)";
    if patched.contains(RESUME_OLD) && !patched.contains(RESUME_NEW) {
        patched = patched.replacen(RESUME_OLD, RESUME_NEW, 1);
    }

    // Skip the write when the file already matches: a no-op rerun keeps the
    // mtime (and cargo's fingerprint) stable.
    if patched == source {
        return;
    }
    std::fs::write(&path, patched).unwrap_or_else(|e| {
        panic!(
            "failed to append the Android glue block to {}: {e}",
            path.display()
        )
    });
}

/// Removes every trace of a previous glue patch (v1.5): the appended block
/// between the `sola-android-glue: begin` / `end` markers, the injected
/// prototype lines, and the patched `APP_CMD_PAUSE` / `APP_CMD_RESUME`
/// case lines. Restores those cases to the upstream no-op text so the
/// re-patch below applies cleanly to any previous version, not just
/// v1.4 — the failure that shipped this fix was a v1.3 block surviving a
/// v1.4 build script because the plain marker guard short-circuited.
fn strip_previous_glue(source: &str) -> String {
    let mut out = String::with_capacity(source.len());
    // 1) Drop the block between begin/end markers (inclusive). A begin with
    //    no end (truncated file) strips to EOF rather than keeping half a
    //    block that would not compile.
    let Some(begin) = source.find("// sola-android-glue: begin") else {
        return source.to_string();
    };
    let head = &source[..begin];
    let tail_start = match source[begin..].find("// sola-android-glue: end") {
        Some(rel) => {
            let end_abs = begin + rel;
            // Skip past the end-of-line too.
            match source[end_abs..].find('\n') {
                Some(nl) => end_abs + nl + 1,
                None => source.len(),
            }
        }
        None => source.len(),
    };
    let tail = &source[tail_start..];

    // 2) Line-filter the remainder: prototype injections and patched case
    //    lines carry marker comments; the prototypes are always the marker
    //    line plus the two `void sola_android_on_*` declarations that
    //    follow it. Patched case lines are restored to the exact upstream
    //    no-op text.
    let mut skip_proto_decls = 0usize;
    for line in (head.to_string() + tail).lines() {
        if skip_proto_decls > 0 {
            skip_proto_decls -= 1;
            continue;
        }
        if line.contains("// sola-android-glue: prototypes") {
            skip_proto_decls = 2;
            continue;
        }
        if line.contains("// sola-android-glue: pause") {
            out.push_str("        case APP_CMD_PAUSE: break;");
            out.push('\n');
            continue;
        }
        if line.contains("// sola-android-glue: resume") {
            out.push_str("        case APP_CMD_RESUME: break;");
            out.push('\n');
            continue;
        }
        out.push_str(line);
        out.push('\n');
    }
    // Rebuild without the final synthetic newline the line pass adds, so
    // the byte-shape matches the original file (the append path re-adds
    // one if missing).
    if !source.ends_with('\n') && out.ends_with('\n') {
        out.truncate(out.len() - 1);
    }
    out
}

#[cfg(test)]
mod glue_tests {
    use super::{append_android_glue_accessors, strip_previous_glue};

    /// Minimal stand-in for the vendored rcore_android.c: carries both
    /// patched lifecycle cases and the AndroidCommandCallback anchor.
    const UPSTREAM: &str = "static void AndroidCommandCallback(struct android_app *app, int32_t cmd)\n{\n    switch (cmd) {\n        case APP_CMD_PAUSE: break;\n        case APP_CMD_RESUME: break;\n    }\n}\n";

    #[test]
    fn strip_removes_a_v1_3_style_block_and_repairs_the_cases() {
        // Simulate a tree patched by an older build script: the old block,
        // old prototypes, and patched cases are all present.
        let old = UPSTREAM
            .replacen(
                "        case APP_CMD_PAUSE: break;",
                "        case APP_CMD_PAUSE: { sola_android_on_pause(); } break; // sola-android-glue: pause (v1.3)",
                1,
            )
            .replacen(
                "        case APP_CMD_RESUME: break;",
                "        case APP_CMD_RESUME: { sola_android_on_resume(); } break; // sola-android-glue: resume (v1.3)",
                1,
            );
        let old = format!(
            "{old}// sola-android-glue: begin (appended by raylib-sys build.rs v1.3)\nvoid sola_android_asset_manager(void) {{ return NULL; }}\n// sola-android-glue: end\n"
        );
        let old = old.replacen(
            "static void AndroidCommandCallback",
            "// sola-android-glue: prototypes (v1.3)\nvoid sola_android_on_pause(void);\nvoid sola_android_on_resume(void);\nstatic void AndroidCommandCallback",
            1,
        );
        let stripped = strip_previous_glue(&old);
        assert!(!stripped.contains("sola-android-glue"), "{stripped}");
        assert!(!stripped.contains("sola_android_asset_manager"));
        assert!(stripped.contains("        case APP_CMD_PAUSE: break;"));
        assert!(stripped.contains("        case APP_CMD_RESUME: break;"));
    }

    #[test]
    fn strip_is_a_noop_on_clean_upstream_text() {
        assert_eq!(strip_previous_glue(UPSTREAM), UPSTREAM);
    }

    #[test]
    fn append_is_idempotent_and_self_upgrading() {
        let dir = std::env::temp_dir().join(format!("sola-glue-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("rcore_android.c");
        // Source tree shape the function expects: <root>/src/platforms/.
        std::fs::create_dir_all(dir.join("src/platforms")).unwrap();
        std::fs::write(&path, UPSTREAM).unwrap();
        let root = dir.to_string_lossy().into_owned();
        append_android_glue_accessors(&root);
        let once = std::fs::read_to_string(&path).unwrap();
        assert!(once.contains("sola_android_set_immersive"));
        assert!(once.contains("sola-android-glue: pause (v1.5)"));
        // Second run: byte-identical, no double patch.
        append_android_glue_accessors(&root);
        let twice = std::fs::read_to_string(&path).unwrap();
        assert_eq!(once, twice);
        assert_eq!(twice.matches("sola-android-glue: begin").count(), 1);
        // Self-upgrade: fake a stale v1.3-era patch, then re-append. The
        // new block must replace it wholesale.
        let stale = twice
            .lines()
            .map(|l| {
                if l.contains("// sola-android-glue: pause") {
                    "        case APP_CMD_PAUSE: break;"
                } else if l.contains("// sola-android-glue: resume") {
                    "        case APP_CMD_RESUME: break;"
                } else {
                    l
                }
            })
            .collect::<Vec<_>>()
            .join("\n");
        std::fs::write(&path, stale).unwrap();
        // (The stale file above still carries the v1.5 block; the real
        // regression had a v1.3 block, covered by the strip test above.)
        append_android_glue_accessors(&root);
        let again = std::fs::read_to_string(&path).unwrap();
        assert_eq!(again.matches("sola-android-glue: begin").count(), 1);
        std::fs::remove_dir_all(&dir).ok();
    }
}

#[must_use]
/// returns false if the directory does not exist
fn is_directory_empty(path: &str) -> bool {
    match std::fs::read_dir(path) {
        Ok(mut dir) => dir.next().is_none(),
        Err(_) => true,
    }
}

// run_command runs a command to completion or panics. Used for running curl and powershell.
fn run_command(cmd: &str, args: &[&str]) {
    use std::process::Command;
    match Command::new(cmd).args(args).output() {
        Ok(output) => {
            if !output.status.success() {
                let error = std::str::from_utf8(&output.stderr).unwrap();
                panic!("Command '{}' failed: {}", cmd, error);
            }
        }
        Err(error) => {
            panic!("Error running command '{}': {:#}", cmd, error);
        }
    }
}

fn platform_from_target(target: &str) -> (Platform, PlatformOS) {
    let platform = if target.contains("wasm") {
        Platform::Web
    } else if target.contains("armv7-unknown-linux") {
        Platform::RPI
    } else if target.contains("android") {
        Platform::Android
    } else {
        Platform::Desktop
    };

    let platform_os = if platform == Platform::Desktop {
        // Determine PLATFORM_OS in case PLATFORM_DESKTOP selected
        if env::var("OS")
            .unwrap_or("".to_owned())
            .contains("Windows_NT")
            || env::var("TARGET")
                .unwrap_or("".to_owned())
                .contains("windows")
        {
            // No uname.exe on MinGW!, but OS=Windows_NT on Windows!
            // ifeq ($(UNAME),Msys) -> Windows
            PlatformOS::Windows
        } else {
            let un: &str = &uname();
            match un {
                "Linux" => PlatformOS::Linux,
                "FreeBSD" => PlatformOS::BSD,
                "OpenBSD" => PlatformOS::BSD,
                "NetBSD" => PlatformOS::BSD,
                "DragonFly" => PlatformOS::BSD,
                "Darwin" => PlatformOS::OSX,
                _ => panic!("Unknown platform {}", uname()),
            }
        }
    } else if platform == Platform::RPI {
        let un: &str = &uname();
        if un == "Linux" {
            PlatformOS::Linux
        } else {
            PlatformOS::Unknown
        }
    } else {
        PlatformOS::Unknown
    };

    (platform, platform_os)
}

fn uname() -> String {
    use std::process::Command;
    String::from_utf8_lossy(
        &Command::new("uname")
            .output()
            .expect("failed to run uname")
            .stdout,
    )
    .trim()
    .to_owned()
}

#[derive(Clone, Copy, Debug, PartialEq)]
#[allow(clippy::upper_case_acronyms)]
enum Platform {
    Web,
    Desktop,
    Android,
    RPI, // raspberry pi
}

#[derive(Clone, Copy, Debug, PartialEq)]
#[allow(clippy::upper_case_acronyms)]
enum PlatformOS {
    Windows,
    Linux,
    BSD,
    OSX,
    Unknown,
}

#[derive(Debug, PartialEq)]
enum LibType {
    Static,
    _Shared,
}

#[derive(Debug, PartialEq)]
enum BuildMode {
    Release,
    Debug,
}

struct BuildSettings {
    pub platform: Platform,
    pub platform_os: PlatformOS,
    pub bundled_glfw: bool,
}
