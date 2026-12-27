# AX-001 · GPUI feasibility decision

**Native Linux private preview adopted; full acceptance remains open.**
Owner prioritized desktop and approved GPUI 0.3.0/native build dependencies
on 2026-12-27. [PR #161](https://github.com/uranium89/axon/pull/161)
uses the official published 0.3.0 release, upstream tag
[531fd5df2f7fb9c6f8406f885c5254dfa5755ba9](https://github.com/zed-industries/gpui/tree/531fd5df2f7fb9c6f8406f885c5254dfa5755ba9),
in a separate desktop workspace with its own lock and initially 443 reviewed
Linux normal/build packages. [CI run 52104869978](https://github.com/uranium89/axon/actions/runs/52104869978)
passed actual native build and Xvfb/software Vulkan post-frame focused
synthetic keyboard edit/undo/split; exact binary SHA-256
c16503e1f07ea765966ee83e67fd83180e06fd70cba8335f8c510a6acc2b2d7e.
The configured software ICD was lvp_icd.json. This does NOT demonstrate
physical GPU, native IME, screen-reader, HiDPI, Windows/macOS window or
threaded GPUI browser acceptance. Axon Rust remains 1.101.0; root
CLI/WASM dependency graph remains independent. Keep #2 and #16 open.

The earlier research pin dae5f99965b8da7f845223060411f6ad9058de72 and
upstream gallery/driver investigation below are historical candidate
research, not the selected native published lock or a new approval.
Browser GPUI gallery is secondary to the desktop product focus.

## Historical proposed gallery/checkout scope (not the native release lock)

Review these inputs before any fetch or installation. Use separate disposable workspaces for native and gallery tests. Never change the global Rust default. Do not accept a moving branch or unlocked build.

- [GPUI workspace](https://github.com/zed-industries/gpui/blob/dae5f99965b8da7f845223060411f6ad9058de72/Cargo.toml) with gpui and gpui_platform 0.3.0, Apache-2.0. [Upstream Cargo.lock](https://github.com/zed-industries/gpui/blob/dae5f99965b8da7f845223060411f6ad9058de72/Cargo.lock) has 700 package records including workspace and non-target entries. Its raw SHA-256 is `2a749f4339da8908907e2d3e88ab28f15edab8b24cd5cda210289f7370607944`. Includes wgpu 31.0.1, wasm-bindgen 0.2.130 and web-sys 0.3.107. This lock identifies versions, not permission to install all packages. Audit each selected normal/build dependency and any gallery lock delta first. Keep GPL Zed editor sources outside the project.
- Native [rust-toolchain.toml](https://github.com/zed-industries/gpui/blob/dae5f99965b8da7f845223060411f6ad9058de72/rust-toolchain.toml) selects official Rust 1.100.0 minimal with rustfmt and Clippy. The [gallery toolchain](https://github.com/zed-industries/gpui/blob/dae5f99965b8da7f845223060411f6ad9058de72/crates/gpui_platform_web/examples/hello_web/rust-toolchain.toml) selects nightly-2026-11-30 with wasm32-unknown-unknown, rust-src, rustfmt and Clippy for shared-memory WASM. Use official Rust distribution manifests at static.rust-lang.org, MIT OR Apache-2.0 with component-specific notices. Verify manifests and host availability before approval.
- Proposed [Trunk 0.22.3](https://github.com/trunk-rs/trunk/tree/v0.22.3) for local gallery serving, MIT OR Apache-2.0. Upstream docs require Trunk but do not pin it. Match wasm-bindgen-cli 0.2.130 to the resolved crate, MIT OR Apache-2.0. Verify tool dependencies, build hooks and any requested helper downloads before execution. No implicit wasm-opt, browser, toolchain or other downloads.

All four git sources observed in the upstream lock, with declarations from the pinned manifests:

| Source and revision | Purpose | Declaration |
|---|---|---|
| [zed-xim 0.4.0-zed](https://github.com/zed-industries/xim-rs/tree/16f35a2c881b815a2b6cdfd6687988e84f8447d8) | X11 input method | MIT |
| [zed-font-kit 0.14.1-zed](https://github.com/zed-industries/font-kit/tree/94b0f28166665e8fd2f53ff6d268a14955c82269) | font loading | MIT OR Apache-2.0 |
| [async-task 4.8.0](https://github.com/Veykril/async-task/tree/e91a66cfe9fbdbebe189d86a30d7957cececdc71) | task scheduling | Apache-2.0 OR MIT |
| [wasm_thread 0.3.3](https://github.com/zed-industries/wasm_thread/tree/0cf96c7708dfb97ccf3da50347e25edcf75d6937) | browser workers | Apache-2.0 OR MIT |

The [upstream README](https://github.com/zed-industries/gpui/blob/dae5f99965b8da7f845223060411f6ad9058de72/README.md) separates example artwork from code. The dragon SVG is CC BY-SA 3.0 and the Lucide Grip fixture has ISC/MIT attribution. IBM Plex Sans and Lilex license files specify OFL-1.1 with Plex a reserved name. Review test fonts separately. Do not bundle these assets in Axon. Review gallery assets before sharing captures or builds.

## Historical native prerequisites and future physical-device experiment

[Linux setup](https://github.com/zed-industries/gpui/blob/dae5f99965b8da7f845223060411f6ad9058de72/docs/src/platforms/linux.md) needs X11 or Wayland and a compatible Vulkan or OpenGL driver. This Debian 13 amd64 Cloud host has build-essential 12.12, pkgconf 1.8.1-4 and libvulkan1 1.4.309.0-1, but no /dev/dri. The following pkg-config modules were unavailable. Candidate Debian versions from package metadata are for an approved GPU host matching this distribution. Package licensing below is indicative upstream family only. Verify Debian copyright files, binary hashes and exact dependency resolution on the selected host first.

| Debian development package | Purpose and dependencies | License family |
|---|---|---|
| [libfontconfig-dev 2.15.0-2.3](https://packages.debian.org/trixie/libfontconfig-dev) | font discovery, FreeType, Expat, UUID, pkgconf | Fontconfig permissive |
| [libwayland-dev 1.23.1-3](https://packages.debian.org/trixie/libwayland-dev) | Wayland client, cursor, EGL, server, scanner and libffi | MIT |
| [libxkbcommon-dev 1.7.0-2](https://packages.debian.org/trixie/libxkbcommon-dev) | keyboard translation, libxkbcommon0 | X11/MIT family |
| [libxcb1-dev 1.17.0-2+b1](https://packages.debian.org/trixie/amd64/libxcb1-dev/download) | X11 transport, Xau, Xdmcp and libxcb1 | MIT/X11 |
| [libxkbcommon-x11-dev 1.7.0-2](https://packages.debian.org/trixie/libxkbcommon-x11-dev) | X11 keyboard support, XCB XKB and xkbcommon | X11/MIT family |

Use an existing supported GPU and approved driver. No driver version can be selected without the device. [Windows](https://github.com/zed-industries/gpui/blob/dae5f99965b8da7f845223060411f6ad9058de72/docs/src/platforms/windows.md) needs MSVC C++ tools, a Windows 10/11 SDK with fxc.exe and D3D11. [macOS](https://github.com/zed-industries/gpui/blob/dae5f99965b8da7f845223060411f6ad9058de72/docs/src/platforms/macos.md) needs full Xcode, command-line tools and Metal. Neither proprietary SDK is requested here. No Mac CI or device access.

After approval, from the pinned repository run `cargo run --locked -p gpui --example hello_world`, then repeat for input and uniform_list. Build an original minimal viewport using local gpui and gpui_platform paths with the [quick-start features](https://github.com/zed-industries/gpui/blob/dae5f99965b8da7f845223060411f6ad9058de72/docs/src/quick-start.md). Exercise visible-line rendering, resizing, grapheme caret movement and scrolling. An upstream window alone cannot establish editor usability.

## Browser experiment

Follow [the web instructions](https://github.com/zed-industries/gpui/blob/dae5f99965b8da7f845223060411f6ad9058de72/docs/src/platforms/web.md) after reviewing the pinned script. The gallery is a separate workspace. Inspect the generated lock before serving.

```sh
script/sync-lockfile crates/gpui_platform_web/examples/hello_web
cd crates/gpui_platform_web/examples/hello_web
trunk serve
```

Use only the configured loopback endpoint 127.0.0.1:8080. Select Hello world, input, text layout and font fallback. Confirm a secure context, COOP same-origin, COEP require-corp, crossOriginIsolated true, SharedArrayBuffer and actual worker startup. Record WebGPU adapter or WebGL2 fallback and any software renderer. Independently test stable single-thread mode with gpui_platform defaults disabled and single_threaded_web(). A stable fallback cannot establish threaded-gallery success.

## Evidence required before adoption

For each native host and Chromium, Firefox and Safari, record revision, lock hash, compiler, flags, OS, browser, device, driver, actual renderer, errors and raw timings. All entries pending. Verify keyboard-only focus order, visible focus and restoration, accessible roles/names/selection in the platform tree and a real screen reader. Test Vietnamese and CJK IME preedit, candidate positioning, cancellation, commit exactly once and undo. Check combining marks, emoji, wide glyphs, zoom, resize, clipboard denial and focus loss without lost edits. Capture sanitized results and unresolved defects. Block release on critical accessibility or data loss failures. Follow the original DOM fallback gate in ARCHITECTURE.md if necessary. Existing WASM edit smoke is independent of GPUI.

The Rust syntax adapter reuses the root's previously reviewed exact
Tree-sitter 0.26.13, Tree-sitter Rust 0.24.2, tree-sitter-language 0.1.9 and
streaming-iterator 0.1.9. Desktop selected normal/build graph expands to 448
packages (four matching registry records and local axon-syntax only); all
other selected records remain byte-identical. The revised desktop lock
SHA-256 is `e695b3e6fbcf01cb8ae52b996c7cf3ab45871d6ba78835916e81605a8841a784`.
Native Rust spans are not a claim of all language grammars or device support.
