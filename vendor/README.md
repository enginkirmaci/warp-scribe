# Vendored whisper-rs-sys fork

`whisper-rs-sys/` is a fork of the crates.io package `whisper-rs-sys` 0.15.0
(upstream: <https://codeberg.org/tazz4843/whisper-rs>, git
`7558e1b72f54f2f22a53589afb77e65681834c36`, `sys/` directory) used only by
Warp Scribe's local Whisper engine.

## Why it is vendored

Upstream runs `bindgen` in its build script, which loads `libclang.dll` on
Windows. Without LLVM installed, `whisper-rs-sys` fails in bindgen with
"Unable to find libclang ... set the `LIBCLANG_PATH` environment variable".
Its `WHISPER_DONT_GENERATE_BINDINGS` fallback copies a `bindings.rs` that was
generated on glibc Linux; that file contains Linux CRT types with layout
assertions (`_G_fpos_t`, `_G_fpos64_t`, `_IO_FILE`) and does not compile for
Windows.

## Local changes from upstream

- `src/bindings.rs` is a pre-generated subset of upstream's bindgen output:
  the whisper/ggml API and GGML/WHISPER constants are unchanged, while the
  unrelated libc/CRT declarations were dropped and `FILE` (used only behind a
  pointer by `ggml_fopen`) is an opaque type. The layout assertions for the
  whisper/ggml structs are kept and pass on both Linux x86_64 and Windows x64.
  Two C enum aliases, `ggml_log_level` and `whisper_gretype`, are `c_int` on
  MSVC Windows and `c_uint` elsewhere: MSVC's C enum is signed, and whisper-rs
  0.16 mirrors that with `repr(i32)` vs `repr(u32)` enum wrappers.
- `build.rs` always copies the checked-in `src/bindings.rs`; it no longer runs
  bindgen. The unused `bindgen` and `semver` build-dependencies and
  `wrapper.h` were removed. Builds therefore need CMake and a C++ toolchain,
  but no LLVM/libclang.
- `Cargo.toml` carries a short header comment and drops `wrapper.h` from the
  packaging include list; package name, version, features, `links` and the
  whisper.cpp build path are otherwise upstream's.

This fork is used for the app's local engine. The default build is CPU-only
(no Cargo features); the optional `vulkan` feature compiles whisper.cpp's
`GGML_VULKAN` backend and the app's `vulkan` feature selects it. To make
whisper-rs 0.16's `vulkan` module compile, `src/bindings.rs` appends four
`#[cfg(feature = "vulkan")]` declarations for the ggml-vulkan C API
(`ggml_backend_vk_get_device_count`, `_get_device_description`,
`_get_device_memory`, `_buffer_type`) that upstream's default generated
bindings omit. They are gated so CPU-only builds keep the same bindings
surface. Other GPU backends (CUDA, Metal, SYCL, HIP, OpenBLAS) remain
unsupported and would need matching bindings plus build/runtime dependencies.

To update it, take the desired upstream release's `sys/` directory, replace
`src/bindings.rs` with a pre-generated file (or the existing file if
the whisper/ggml ABI is unchanged), and repeat the `build.rs`/`Cargo.toml`
edits above. Keep the Unlicense for whisper-rs and the whisper.cpp/ggml MIT
notice in `NOTICE`; see `whisper-rs-sys/whisper.cpp/LICENSE`.
