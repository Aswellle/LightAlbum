# Security Policy

## Reporting a Vulnerability

**Do not report security vulnerabilities through public GitHub issues.**

Please disclose vulnerabilities privately by emailing the maintainers. We will:
- Acknowledge receipt within 48 hours
- Provide an estimated fix timeline within 7 days
- Credit you in the release notes (unless you prefer anonymity)

## Scope

- SQL injection via IPC commands
- Path traversal in file scanner
- Arbitrary code execution via sidecar process
- Private album password bypass
- Update signature verification bypass or manifest spoofing

## Update Security

In-app updates (Settings → About) read a static `latest.json` manifest from
GitHub Releases over HTTPS, then verify the downloaded installer against the
signature published in that manifest using a Minisign public key embedded in
the application (`src-tauri/tauri.conf.json` → `plugins.updater.pubkey`).
The updater refuses to install when signature verification fails; there is no
opt-out.

- The signing private key is never stored in this repository or shipped with
  the application.
- Only HTTPS update sources are allowed; there is no HTTP fallback.
- The public key is intentionally public. Rotating it requires shipping a new
  version that embeds the new key; clients that have not been updated cannot
  trust the new key, so manually downloading from Releases must remain
  available.
- Update checks and downloads are user-initiated; photos and library data are
  never sent anywhere.

## Known Limitations

- `assetProtocol.scope` starts empty and is rebuilt from the local library at
  each startup: the thumbnail cache, watched library roots (recursive), and
  each photo's parent folder. Files outside those roots return HTTP 403 from
  the asset protocol. On Linux, `<audio>`/`<video>` playback through GStreamer
  is not covered by this scope (LightAlbum only displays images).
- `cargo audit` reports one allowed warning: `chrono 0.4.45` is marked
  unmaintained (RUSTSEC-2026-0543). It is pulled by `rawler 0.8` (the latest
  release) for camera RAW metadata, so it cannot be removed without replacing
  RAW preview support. LightAlbum only uses it for UTC timestamps; no untrusted
  date arithmetic is exposed. The remaining audit warnings were removed by
  updating `bitstream-io`, `pin-project-lite`, `rand`, and `chacha20`, and by
  disabling the unused native AVIF encoder (`ravif`/`rav1e`).
- Dependency advisories in development-only tooling (ESLint/Vitest/jsdom) are
  tracked separately from shipped runtime dependencies.

## Out of Scope

- Issues in dependencies (report upstream)
- Denial of service on local machine
