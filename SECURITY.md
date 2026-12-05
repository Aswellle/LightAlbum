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

- `assetProtocol.scope` is currently broad (`**`) because LightAlbum can index
  any user-selected folder and Tauri v2 does not expose a runtime asset-scope
  mutator without the `persisted-scope` plugin. A production CSP is enforced to
  reduce script-injection paths; a per-library asset allowlist is planned.
- Dependency advisories in development-only tooling (ESLint/Vitest/jsdom) are
  tracked separately from shipped runtime dependencies.

## Out of Scope

- Issues in dependencies (report upstream)
- Denial of service on local machine
