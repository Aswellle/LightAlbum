# Open Findings

> 更新：2026-12-17（首轮全仓审计结束）。修复记录见 `audit-2026-12-17.md`。

| ID | 等级 | 状态 | 模块 | 摘要 |
|---|---|---|---|---|
| LA-DEP-01 | P2 | Open | sidecar 依赖 | `sharp 0.32.x` 内置 libvips / libheif / librsvg 存在 npm audit high 公告；修复需升级 sharp 0.35.6（breaking） |
| LA-FS-01 | P2 | Open（Likely） | Folder Grant | `import_scan` 授权时使用未重新 canonicalize 的路径字符串；选中后目录被替换为符号链接/junction 的 TOCTOU 场景未在扫描时复核 |
| LA-FS-02 | P3 | Open | 永久删除 | `photos_purge` 先删 DB 行、后 best-effort 删原文件；文件删除失败时记录已消失、原文件成为无跟踪孤儿且无重试入口 |
| LA-CI-01 | P2 | Open | CI / 供应链 | 依赖审计 workflow 未覆盖 `sidecar/`（Sharp）依赖；注释引用的 `.github/audit-allowlist.md` 不存在；现实存在 LA-DEP-01 高危公告未被门禁发现 |
| LA-DEP-02 | P3 | Open | 前端 dev 依赖 | `semver`（`@vitejs/plugin-react > @babel/core > semver`）moderate 公告（GHSA-rfgr-cjwv-66j6），仅构建期 |
| LA-ASSET-02 | P3 | Open | `la-photo` 协议 | 协议处理器未限制 HTTP 方法（GET/HEAD）；任意方法均返回文件字节 |
| LA-DEP-04 | Info | Open（已记录） | Rust 依赖 | `chrono 0.4.45` unmaintained（RUSTSEC-2026-0543），来自 `rawler 0.8`；`SECURITY.md` 已登记为允许项 |

## 修复建议

### LA-DEP-01：sharp 升级

- `sidecar/package.json` 使用 `sharp 0.32.x`；`npm audit` 报告 libvips（CVE-2026-33327/33328/35590/35591）、libheif（GHSA-g89c-p67h-r497、GHSA-2jg2-4ch7-h545）、librsvg（CVE-2026-96889）。修复需要 `sharp@0.35.6`（major），会改变安装体积与原生库布局。
- 步骤：升级 → `node scripts/bundle.js` 重新打包 → `node test/smoke.js` 与 `node test/packaged.js --triple <triple>` → 三平台 release rehearsal。不得用 `|| true` 或拓宽允许列表掩盖。

### LA-FS-01：Folder Grant TOCTOU

- 现状：`import_pick_folder` 规范化并签发凭证；`import_scan` 直接对传入字符串做 `exists/is_dir` 与 `paths_match(grant.canonical, path)`，不重新 canonicalize。
- 建议：在 `import_scan` 中对路径重新 `canonicalize`，凭证匹配与后续 `watched_folders`/watcher/扫描使用解析后的同一路径；注意 Windows verbatim 前缀与既有已监听路径的兼容迁移，并补「目录在选中后被符号链接替换」的集成测试。

### LA-FS-02：永久删除失败语义

- 建议：删除原文件失败时不要静默丢记录——或改为先处理文件系统再删行，或在 `photos_purge` 失败时回滚/保留记录并返回可重试错误；至少把失败照片标记为可重试状态。

### LA-CI-01：补 sidecar 依赖审计

- 在 `.github/workflows/audit.yml` 增加 sidecar job（`working-directory: sidecar`，`npm ci` + `npm audit --audit-level=high`），先完成 LA-DEP-01 的 sharp 升级再启用门禁；同时创建 `.github/audit-allowlist.md` 或修正注释。

### LA-DEP-02：semver

- 通过升级 `@vitejs/plugin-react` / `@babel/core` 或 pnpm override 将 `semver` 提升到 `>=6.3.2`，并重跑 lint/typecheck/build/e2e。

### LA-ASSET-02：HTTP 方法

- 在 `photo_asset::handle_request` 开头对非 `GET`/`HEAD` 返回 405。
