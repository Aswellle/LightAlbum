# ADR-003: Sharp sidecar for HEIC/RAW decoding

**Status**: Accepted, amended 2026-12-04  
**Date**: 2026-04-26

> **2026-12-04 修订**：sharp 预编译 libvips 只带 AV1 解码，不能解 HEVC 的
> HEIC/HEIF，也没有相机 RAW loader。当前实现改为：
> - HEIC/HEIF/AVIF 仍走 sidecar，HEIC/HEIF 使用 `heic-decode`（libheif-js WASM）
>   做 HEVC 解码，再交给 sharp 缩放/编码；
> - RAW 改由 Rust 的 `rawler` 提取内嵌预览（失败时扫描容器内嵌 JPEG），不再走
>   sidecar；
> - 预览层对 HEIC/RAW/TIFF 跳过原图，直接使用 L 缩略图。

## Context

Rust's image decoding ecosystem (as of 2025) lacks production-quality support for HEIC (Apple's default photo format since iOS 11) and most RAW camera formats. `image-rs` can handle JPEG/PNG/WebP but not HEIC or CR2/NEF/ARW.

libheif and dcraw-based Rust bindings exist but have large C dependency chains, complex build requirements on Windows, and limited crate maintenance.

## Decision

Decode HEIC and RAW formats using a **Sharp sidecar** — a Node.js binary compiled with `@yao-pkg/pkg` that exposes a stdio JSON-RPC interface. Sharp uses libvips which has battle-tested, actively maintained HEIC and RAW support.

The sidecar binary is:
- Pre-built per-platform and committed to `src-tauri/binaries/`
- Spawned lazily by `SidecarHandle` on first HEIC/RAW request
- Kept alive as a long-running process; stdin/stdout protocol with newline-delimited JSON

**Build the sidecar** (required before `pnpm tauri build`):
```bash
cd sidecar && node scripts/bundle.js
```

## Consequences

- **Good**: Full HEIC and RAW support without complex native Rust FFI.
- **Good**: Sharp is widely maintained; libvips gets HEIC/codec updates regularly.
- **Bad**: Binary must be manually rebuilt when sidecar source changes — CI now verifies this.
- **Bad**: Adds roughly 20MB to the compressed installer per platform (the sidecar binary plus the Sharp native runtime).
- **Watch out**: The sidecar binary is platform-specific. The `src-tauri/tauri.conf.json` `externalBin` field controls which binary Tauri bundles, and `bundle.resources` must include `binaries/sharp` — pkg embeds JavaScript but not the `.node`/`.dll` runtime. On macOS/Linux the resource directory is not next to the sidecar, so `SidecarHandle` stages both into the app data directory before spawning. Don't commit cross-platform binaries to the wrong path.
