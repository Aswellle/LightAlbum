# 仓库覆盖状态（2026-12-17 全仓审计）

状态定义：

- **本轮深审**：逐段阅读代码并核对数据流 / 权限 / 错误处理（含相关测试）。
- **本轮抽审**：阅读关键路径或片段，未逐行通读。
- **仅测试覆盖**：本轮未逐行复审，仅由现有 Vitest / Playwright / Rust 测试覆盖。
- **未复审**：本轮未阅读。

基线：`git ls-files` 共 375 个跟踪文件（含图标 52、图片测试夹具、文档）。下列为按模块的覆盖汇总；完整文件清单以 `git ls-files` 为准。

| 模块 | 关键文件 | 状态 | 说明 / 本轮关注点 |
|---|---|---|---|
| 资源协议 | `src-tauri/src/photo_asset.rs` | **本轮深审** | 发现并修复 LA-SEC-01；新增 4 个单测 |
| 文件夹授权 | `src-tauri/src/folder_grant.rs`、`commands/scan.rs`（导入/移除） | **本轮深审** | 一次性凭证、canonicalize、路径匹配；TOCTOU 记 LA-FS-01 |
| 私密相册认证 | `auth/session.rs`、`auth/access.rs`、`auth/lockout.rs`、`commands/album.rs` | **本轮深审** | HMAC/过期/锁定串行；修复删除相册锁定行与能力作废；新增 `album_lock_session` |
| 照片命令层 | `commands/photo.rs`、`commands/thumbnail.rs`（路径/授权段）、`commands/reveal.rs`、`commands/export.rs` | **本轮深审** | 软删/恢复/永久删除 DB 守卫、导出写路径与重名策略、定位命令；LA-FS-02 |
| 数据库 | `db/schema.rs`、`db/photo.rs`（删除/回收站/分页）、`db/search.rs`（私密排除） | **本轮深审**（改动相关段） | v8 迁移、FTS、PRIVATE_EXCLUSION；其余查询函数由测试覆盖 |
| 数据库其他 | `db/album.rs`、`db/tag.rs`、`db/stats_cache.rs`、`db/repositories/*`、`query/*` | 仅测试覆盖 | 大部分在既有 `db_test` / `photo_repository_test` / `filter_builder_test` 中 |
| 扫描与监听 | `scanner/walker.rs`、`scanner/watcher.rs`、`state.rs`（`handle_watch_events`）、`scanner/differ.rs` | **本轮深审**（differ 抽审） | 隐藏文件/符号链接/重命名双向事件/批处理入队 |
| 缩略图 | `thumbnail/cache.rs`、`thumbnail/pipeline.rs`（原子写入/队列）、`thumbnail/sidecar.rs`（生命周期/超时） | **本轮深审**（关键段） | LRU、原子写、超时杀进程后重启；`encoder.rs` / `raw_preview.rs` 抽审 |
| Sidecar (Node) | `sidecar/index.js`、`lib/validate.js`、`lib/concurrency.js`、`handlers/decode.js`（部分） | **本轮深审**（协议/校验/并发） | JSON Lines、参数校验、信号量；`bundle.js` / 其余 handlers 未逐行复审 |
| OCR | `ocr/models.rs`、`ocr/queue.rs`、`ocr/scheduler.rs`、`ocr/search.rs`、`ocr/engine.rs`、`ocr/preprocess.rs`、`ocr/image_source.rs`、`commands/ocr.rs` | **本轮深审** | 修复 LA-OCR-02 / LA-DEP-03；模型 SHA 清单、队列状态机、FTS/instr、隐私排除 |
| OCR 测试 | `tests/ocr_search_test.rs`、`ocr_golden_test.rs`、`ocr_model_download.rs`、`ocr_search_bench.rs`、fixtures | **本轮深审** | 9 个集成测试 + 3 个 ignored；golden 5 图 |
| 状态与事件 | `src-tauri/src/state.rs`、`lib.rs`、`error.rs`、`folder_grant.rs`、`commands/mod.rs` | **本轮深审**（关键段） | 调度器启动、AppState 字段、IPC 注册 |
| 前端 · 私密相册 | `src/components/album/PrivateAlbum.tsx`、`src/stores/privateSessionStore.ts` | **本轮深审** | 上锁/离开/卸载时通知后端作废能力；`api.albums.lockSession` |
| 前端 · IPC 契约 | `src/types/commands.ts`、`src/services/tauriIpc.ts`、`src/types/ocr.ts`、`src/hooks/usePhotoQuery.ts`、`src/services/eventBus.ts`、`src/stores/uiStore.ts` | **本轮深审**（改动相关） | 新增 `album_lock_session` 同步三处；OCR 范围映射 |
| 前端 · 其他组件/hooks/features | `src/components/**`、`src/features/**`、`src/hooks/**`、`src/stores/**`、`src/data/**` | 仅测试覆盖 | 由 35 个 Vitest 文件（256 测试）与 Playwright specs 覆盖；本轮未逐行复审 |
| 前端 · 样式/本地化 | `src/styles/**`、`src/locales/**`、`src/components/ui/**` | 未复审 | 本轮无改动 |
| 前端 · 测试 | `src/__tests__/**`（约 20 文件）、`tests/e2e/**`（15 spec + stub） | 部分深审 / 运行 | 运行全量 Vitest；运行 `ocr-search`、`private-album`、`settings-panel`、`performance` 等 E2E |
| Rust 集成测试 | `src-tauri/tests/**`（12 文件 + fixtures） | 部分深审 / 运行 | 运行全套（`-j 2`）；4 个 ignored 中的模型下载已运行 |
| 脚本 | `scripts/version*.mjs`、`release*.mjs`、`updater-manifest*.mjs`、`ipc-contract.test.mjs` | 仅测试覆盖 | 相关脚本测试属于 Vitest 35 文件的一部分 |
| CI / 发布 | `.github/workflows/{ci,audit,release,release-rehearsal}.yml`、`.github/dependabot.yml` | **本轮抽审** | 本轮未修改；release 制度未变更 |
| 构建配置 | `src-tauri/Cargo.toml`、`Cargo.lock`、`tauri.conf.json`、`capabilities/default.json`、`package.json`、`sidecar/package.json` | **本轮深审**（依赖/capabilities） | 权限清单、依赖变更 |
| 文档 | `README.md`、`CHANGELOG.md`、`CLAUDE.md`、`SECURITY.md`、`CONTRIBUTING.md`、`docs/**` | **本轮深审**（相关） | 保持既有 OCR 专项文档不变，新增本目录 |
| 图标 / 图片夹具 | `src-tauri/icons/**`、`docs/images/**`、测试 PNG/JPEG | 未复审 | 非代码资产 |

## 说明

- 375 个跟踪文件中约一半为图标、图片夹具、锁文件与文档；代码文件均已列入上表模块。
- 「仅测试覆盖」不等于本轮逐行复审；这些模块的最近改动由既有回归测试验证。
- 未审计：非本地可执行的三平台构建产物、真实设备 WebView2/macOS WKWebView 性能、真实图库语料上的 OCR Recall/Precision。
