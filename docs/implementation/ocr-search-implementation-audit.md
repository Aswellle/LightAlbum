# OCR 图片文字搜索：实施前仓库审计与 ONNX Spike 计划

> 阶段：Phase 1（仓库审计）+ Phase 2 计划
> 执行日期：2026-12-15
> 仓库：`D:/Chrome_Downloads/Programs/lightablum/LightAlbum`

## 0. 执行时的真实仓库状态

| 项目 | 值 |
|---|---|
| branch / HEAD | `main` / `d06cbf2`（`docs: refresh the readme for the current release`） |
| 工作树 | 干净（`git status --short` 无输出） |
| `package.json` / `tauri.conf.json` / `Cargo.toml` | 均为 `0.7.3` |
| 数据库 schema | `LATEST_VERSION = 7`（`src-tauri/src/db/schema.rs:43`） |
| Rust 工具链 | cargo / rustc 1.94.0；`rust-version = "1.90"` |
| Node / pnpm | Node 24.19.0；pnpm 10.33.0 |

**与任务简报的差异（记录事实，不擅自补齐）**

1. 简报要求共同使用的 `00-model-research-and-decision.md`、`01-product-and-technical-design.md`、`02-agent-implementation-playbook.md`、`03-test-and-benchmark-plan.md` **在仓库、仓库父目录与 `提示词资产/` 中均不存在**。本次实施以简报正文中的既定决策为准：PP-OCRv6 small det/rec ONNX、Rust + ONNX Runtime CPU EP、SQLite v8 + FTS5 trigram、DB 驱动后台 scheduler、OCR 默认关闭。
2. 简报称「当前文档按 0.7.3 / DB v7 编写」，与执行时仓库一致；下文全部以真实代码为准。

---

## 1. 扫描与文件监听的写入入口

### 1.1 首次/手动扫描

- 入口命令：`src-tauri/src/commands/scan.rs`
  - `import_pick_folder`（`:93`）：在 Rust 侧弹原生目录对话框，返回规范化路径 + 一次性凭证（`folder_grant.rs`，`GRANT_TTL_SECS = 120`）。
  - `import_scan`（`:136`）：新路径必须携带匹配凭证；`watched_folders` 中已有路径可免凭证增量重扫；`ScanGuard` 同一时刻只允许一个扫描。
  - 扫描在 `tokio::task::spawn_blocking` 中执行 `run_scan`（`:259`），结束后调用 `thumbnail::pipeline::enqueue_pending_all`（`:247-249`）。
- `run_scan` 的批处理链路（walker 流式 `ignore` 遍历）：
  1. `differ::diff_batch`：路径 + mtime + size 三元组初筛 → `to_add` / `to_update`。
  2. 新增：rayon 并行提取 EXIF 与尺寸、计算 xxHash64 → `photo_db::insert_batch`（单事务）。
  3. 更新：读取旧 hash（`load_file_hashes`）；**只有 hash 不同才重写元数据**（`hash-on-uncertainty`）；hash 相同只 `refresh_file_stats`。
  4. 每批 emit `scan:progress`（≥300ms 节流，首批强制）；结束 emit `scan:completed` 与 `library:changed`（`added` / `modified` 路径数组 + `revision`）。
- 扫描不触发缩略图生成；扫描完成后由 `enqueue_pending_all` 把缺失缩略图排入 Low 优先级。

### 1.2 文件监听

- `notify` + `notify-debouncer-full`，500ms 合并窗口（`state.rs` `start_watcher`，`:354`）。
- 后台线程 `handle_watch_events`（`state.rs:565`）：
  - `Created` → EXIF + hash → `insert_batch` → 入队 Low 缩略图；
  - `Modified` → `update_metadata`（不重建缩略图；真实缩略图失效由扫描/内容变化路径负责）；
  - `Removed` → `mark_missing`（软删，`deleted_at` 为空，不出现在回收站）；
  - 每批 emit 一次 `library:changed`（数组 + revision）。
- watcher 可被设置页启停（`file_watcher_enabled`），重新开启立即生效。

### 1.3 与 OCR 的关系

新增/修改照片都应进入 OCR 待处理队列。**不要**在 `run_scan` 或 watcher 线程内同步跑 OCR；正确做法是在 `insert_batch` / `update_metadata_batch` 成功、且 hash 已知之后写入 `photo_ocr` 的 pending 行（DB 驱动队列），由独立低优先级 scheduler 消费。

---

## 2. photo row 与 file_hash 的更新时序

- `NewPhoto.file_hash` 在插入前由 `metadata::hasher::hash_file`（xxHash64）计算；哈希失败留空串，不伪造随机值。
- 插入：`db/photo.rs::insert_batch`（`:201`）使用 `conn.unchecked_transaction()`，整批提交。
- 更新：`update_metadata` / `update_metadata_batch`（`:251` / `:288`）重写 `file_hash`、EXIF 列与尺寸；`refresh_file_stats`（`:365`）只刷新 size/mtime。
- 缩略图以 `file_hash` 命名并分片（`thumbnails/xx/xxxx.s.webp`）；字节相同的照片共享缩略图，删除前必须检查是否仍有其他行引用该 hash（`state.rs::remove_thumbnails`，`:456`）。
- 永久删除/回收站清理：`purge` / `purge_old_trash` 返回 `(photo_id, file_path, file_hash)`，调用方删原文件与缩略图。
- OCR 结果同样应按 `file_hash` 去重（内容相同的照片只 OCR 一次）；任务完成写回前必须重新校验 hash 仍与任务记录一致，否则丢弃结果并重新入队。

---

## 3. 图像解码路径（OCR 输入来源）

| 格式 | 现有路径 | 位置 |
|---|---|---|
| JPEG / PNG / WebP / BMP / TIFF / GIF | Rust `image` 0.25（`default-features = false`，逐格式启用的 feature 集合） | `thumbnail/encoder.rs` |
| HEIC / HEIF | Sharp sidecar：`heic-decode`（libheif-js WASM，含 HEVC 解码）→ `sharp(raw)` | `sidecar/lib/image.js` |
| AVIF | Sharp sidecar（libvips） | `sidecar/lib/image.js` |
| 相机 RAW（CR2/CR3/NEF/ARW/DNG/ORF/RW2/RAF） | Rust `rawler` 0.8：优先容器内嵌 JPEG 扫描，失败回退 `extract_preview_pixels`；`decode_lock` 串行高内存路径 | `thumbnail/raw_preview.rs` |

- sidecar 的 `decode` 命令（`sidecar/handlers/decode.js`）支持 `format: jpeg|webp|png`、`maxDimension`（默认 3840，硬上限 8192）、`outputPath` 文件模式或 base64 模式；并发信号量：缩略图 3 / 原图解码 1 / 元数据 8。
- OCR 不应把推理放进 sidecar（简报约束）。可复用 sidecar 的**解码能力**：
  - HEIC/HEIF/AVIF：调用现有 `decode` 命令输出临时 PNG（文件模式），Rust 再用 `image` 读取；
  - 常规格式：Rust `image` 直接解码；
  - RAW：`raw_preview::extract_preview` 返回 `DynamicImage`。
- 图像方向：`image` 解码不自动应用 EXIF Orientation；`encoder.rs` 在生成缩略图时处理。OCR 输入必须显式应用方向（与缩略图一致），否则文字会横躺。
- OCR 初始输入长边建议 2048 px（简报），解码后按该上限等比缩小；大图不得多次全尺寸解码或无界 tile。

---

## 4. 缩略图请求与任务优先级（现有队列的形状）

- `thumbnail/pipeline.rs`：三条优先级队列（High / Normal / Low），容量 500 / 2000 / 10000；同一 photo 去重；Low 任务可被 High 提升。
- 工作线程：常规格式 rayon 池（默认 `min(CPU/2, 4)`，设置可调 1–8）；RAW 独立 lane（`CPU/2` clamp 1–3）；sidecar 独立 lane（1 个 worker）。
- dispatcher 用 `crossbeam_channel::bounded(worker_count)` 的槽位配额限制在途任务，避免 rayon 无界队列吞掉优先级。
- 事件：`thumb:ready`、`thumb:failed`、`thumb:batch_done`。
- 结论：缩略图 pipeline **不可**直接复用为 OCR 队列（OCR 任务是长耗时、可恢复、DB 驱动）。OCR 需要独立的 scheduler：默认 1 worker、硬上限（建议 2）、低优先级、暂停/恢复/退出可恢复。

---

## 5. 数据库连接池与事务惯例

- `AppState.db`：`r2d2` 连接池，`max_size = 5`、`min_idle = 0`、10s 连接超时；每个连接在 `ConnCustomizer` 中设置 WAL / `foreign_keys=ON` / `synchronous=NORMAL` / `mmap_size=256MB` / `cache_size=-32000` / `temp_store=MEMORY` / `busy_timeout=5000`（`state.rs:89-101`）。
- 事务惯例：批量写入使用 `conn.unchecked_transaction()`（如 `insert_batch`）；迁移逐版本执行，版本号 `PRAGMA user_version` 只在成功后更新；迁移前 `wal_checkpoint(FULL)` 并复制备份 `library.db.bak.{version}`（`schema.rs:64-76`）。
- `library_meta.revision` 持久化图库版本；`bump_revision` 在批次变化后 +1 并写盘。
- OCR 写入要求：
  - `photo_ocr` 状态行与 FTS 索引必须在同一事务内更新；
  - 任务认领（pending → processing）使用单条 `UPDATE ... WHERE state='pending' RETURNING` 或事务内 `SELECT` + `UPDATE`；
  - 不持有连接执行 ONNX 推理（先取任务、释放连接、推理、再取连接写回）。

---

## 6. 全局搜索与私密照片排除

- `db/search.rs::private_exclusion(conn)`（`:48`）：若图中没有任何私密相册，返回常量 `"1"` 跳过相关子查询；否则返回 `PRIVATE_EXCLUSION`（`:35`）——`NOT EXISTS (SELECT 1 FROM album_photos ... albums.is_private = 1)`。
- 已应用位置：`search()`、`suggestions()`、`library_stats()`。
- `query_paged()`（`db/photo.rs:697`）在 `filter.include_private == false` 时追加同样的排除条件；`photos_list` 命令（`commands/photo.rs:96-107`）先用 `ensure_album_access` 校验令牌，再按数据库中的 `albums.is_private` 覆盖 `include_private`，**绝不信任前端传值**。
- `ensure_photo_access` 用于按 ID 读取与缩略图；`ensure_undo_access` 用于撤销。
- OCR 搜索必须复用同一 `PRIVATE_EXCLUSION`（建议把 `private_exclusion` 提升为 `pub(crate)`，不要复制一份可能漂移的 SQL）；
  - enqueue SQL 排除任何关联私密相册的 photo；
  - 照片转入私密相册后，OCR 搜索/suggestion/snippet 立即不再返回；
  - 前端 flag 不得绕过排除条件。

---

## 7. IPC、事件信封与查询失效

- 命令注册：`src-tauri/src/lib.rs` 的 `generate_handler!`（`:57-120`）；前端契约：`src/types/commands.ts` 的 `IpcCommands`；调用统一经 `src/services/tauriIpc.ts` 的 `ipc()/api.*`（camelCase、错误 `{ code, message, detail? }`、`isIpcError`）。
- 事件类型表：`src/types/events.ts`（`TauriEventMap` + `TAURI_EVENTS`）；`useEventBus()` 包装为 `{ version, type, seq, revision, emittedAt, payload }`，交给 `src/data/events/eventRouter.ts`：seq 去重、revision 缺口整体重取、按类型 targeted invalidation。
- Query key 只能由 `src/data/photos/photoQueries.ts` 的 `photoQueryKeys` / `buildCollectionKey` 生成；`staleTime: Infinity`，对已挂载视图的失效必须带 `refetchType: 'active'`。
- 视图映射：`src/types/layout.ts` 的 `viewStateToFilter`；`search` 视图复用 `photos_list` keyset 分页，text 命中 `search_text`（回退 `file_name`）。
- OCR 新增 IPC（建议命名，最终以实现为准）：`ocr_status`、`ocr_set_enabled`、`ocr_pause`、`ocr_resume`、`ocr_retry_failed`、`ocr_rebuild_index`、`ocr_clear_index`、`ocr_search`（返回既有 `PhotoPage`）。需要同步修改 `lib.rs`、`commands.ts`、`tauriIpc.ts` 与测试。
- OCR 事件建议：`ocr:progress`、`ocr:indexed`、`ocr:failed`、`ocr:model`（下载/校验状态），并纳入信封与 eventRouter；不得在事件中携带 OCR 全文、绝对路径或私密照片文件名。

---

## 8. settings.json 的向后兼容

- Rust `AppSettings`（`state.rs:937`）所有字段带 `#[serde(default)]`；`read_settings_file` 在文件缺失或解析失败时整体回退默认值（`:967`）。
- 前端 `AppSettings` 在 `src/types/filters.ts`；`settings_update` 接收**部分补丁**，`apply_settings_patch`（`commands/settings.rs`）逐字段夹取范围、忽略未知字段；只有值真正变化才返回运行时副作用。
- 新增 OCR 设置（如 `ocr_enabled`、`ocr_auto_index`、`ocr_max_image_side`、`ocr_worker_count`）必须同步三处：Rust `AppSettings`、前端 `AppSettings`、设置页分区；旧 settings.json 缺字段会自动回退默认值。

---

## 9. 迁移版本与迁移测试

- 当前 `LATEST_VERSION = 7`；迁移函数依次 `v1..v7`，幂等（`column_exists` 检查、`CREATE ... IF NOT EXISTS`）。
- 迁移测试：`src-tauri/tests/schema_migration_test.rs`（幂等、表存在、revision 单调）。
- OCR 的下一版迁移必须是 **v8**（不能覆盖 v7）：创建 `photo_ocr` 状态/结果表与 FTS5 索引；迁移本身只建结构，不启动 OCR 全库。
- 需要新增迁移测试：v8 幂等、四档 FTS5/trigram 可用性探测、短 query 回退。

---

## 10. 前端搜索与设置的最小接入点

- `src/components/common/SearchBox.tsx`：200ms debounce → `setView({ type: 'search', query })`；300ms debounce 拉 suggestions；`Ctrl+F` 聚焦；历史存 localStorage（`la:search-history`，最多 8 条）。
- 搜索视图由 `usePhotoQuery` → `usePhotoCollection`（`['photos','collection',key]`）消费；不要在 SearchBox 内直接写集合 store。
- 设置页：`src/components/settings/SettingsPage.tsx` 动态分区（通用 / 外观 / 导入 / 性能 / 存储 / 关于），`SettingsUI.tsx` 提供 `SettingSection` / `SettingRow` / `SettingSelect` / `ToggleSwitch`。
- OCR UI 最小接线：SearchBox 增加搜索范围（全部 / 文件信息 / 图片文字）；设置页新增「图片文字」分区（模型状态、下载进度、索引计数、失败数、暂停/恢复/重试/重建/清除）；首次启用展示本地处理与 CPU 占用说明。

---

## 11. 与 OCR 相关的现有测试布局

- Vitest 仅扫 `src/**`（排除 `tests/` 与 `src-tauri/`），setup `src/__tests__/setup.ts`。
- Playwright：纯浏览器连 Vite，`tests/e2e/support/tauriStub.ts` 注入假 IPC；列表类命令默认返回 `[]`。
- Rust 集成测试：`src-tauri/tests/`（`db_test`、`photo_repository_test`、`private_access_test`、`schema_migration_test`、`filter_builder_test`、`undo_repository_test`、`photo_asset_test`、`data_integrity_test`）。
- 基准：`cargo bench --bench scan_throughput`、`thumbnail_latency`。
- OCR 需新增：前后处理单测、golden 图像推理测试、normalization 测试、迁移/FTS trigger/短 query 测试、scheduler 恢复/暂停/重试/重复 hash 测试、私密泄漏测试、模型清单校验测试、IPC 契约测试、Playwright 启用→索引→搜索→打开流程。

---

## 12. Phase 2：ONNX Spike 的事实基础（已核验）

### 12.1 运行时

- `ort` crate：**`=2.0.0-rc.15`**（crates.io 当前最新，2026-10-19 发布），绑定 ONNX Runtime **1.31.0**；`download-binaries` feature 从 pyke CDN 获取预编译运行时。
- 首发执行提供程序：CPU EP；Windows x64 已验证可获取依赖、模型并完成端到端推理。
- 链接方式：`ort` 2.0.0-rc.15 的预编译包在该主机上**静态链接** ONNX Runtime（可执行文件导入表中没有 `onnxruntime.dll`；Windows 只导入系统提供的 `DirectML.dll`，未使用 DirectML EP）。因此安装包不需要额外分发 ONNX Runtime 动态库；macOS / Linux 的预编译包链接方式需在对应主机复核（未实测）。

### 12.2 模型（官方 PaddlePaddle Hugging Face，Apache-2.0）

| 模型 | 仓库 | 仓库 revision | 文件 | 字节数 | SHA-256 |
|---|---|---|---|---|---|
| det | `PaddlePaddle/PP-OCRv6_small_det_onnx` | `28fe5895c24fd108c19eb3e8479f4ab385fbfc62` | `inference.onnx` | 9,880,512 | `d73e0058b7a8086bbd57f3d10b8bcd4ff95363f67e06e2762b5e814fe9c9410e` |
| det | 同上 | 同上 | `inference.yml` | 885 | `193f435274bf9f0b5f71a929bbfbcf148282df7e633b34e7c373e8f44741b516` |
| rec | `PaddlePaddle/PP-OCRv6_small_rec_onnx` | `b8f84f0b80c529de40b4fbb3544b84fa7233a513` | `inference.onnx` | 21,159,378 | `5435fd747c9e0efe15a96d0b378d5bd157e9492ed8fd80edf08f30d02fa24634` |
| rec | 同上 | 同上 | `inference.yml` | 150,579 | `ab078671bb49f06228eadccd34f1bb501e157f7a047095ffb943ba81512c77d1` |

识别字典：`inference.yml > PostProcess.character_dict` 共 **18,708** 个字符（含 emoji，不含空格与 `blank`）；PaddleX 解码时前置 `blank`、末尾追加空格，共 18,710 类。

### 12.3 前后处理契约（逐项来自官方源码，不靠猜测）

- det（`PaddleX release/3.8 text_detection/processors.py`）：
  - `DetResizeForTest` 默认 `limit_side_len = 736`、`limit_type = "min"`、`max_side_limit = 4000`；短边不足 736 时按比例放大，两维 `round(x/32)*32`（最小 32），超 4000 再缩回。
  - `NormalizeImage`：BGR、`(x/255 - mean) / std`，mean `[0.485, 0.456, 0.406]`、std `[0.229, 0.224, 0.225]`，HWC → CHW。
  - `DBPostProcess`：`thresh = 0.2`、`box_thresh = 0.45`、`unclip_ratio = 1.4`、`max_candidates = 3000`、`min_size = 3`、`score_mode = fast`、`box_type = quad`；`unclip` 距离 = `area * unclip_ratio / perimeter`；坐标映射回原图后 `get_rotate_crop_image`（四点透视变换，宽高比 ≥ 1.5 时 `rot90`）。
- rec（`PaddleX text_recognition/processors.py`）：
  - `OCRReisizeNormImg`：输入高 48；宽度 = `max(320, ceil(48 * w/h))`，上限 3200；等比缩放后右侧零填充；BGR；`(x/255 - 0.5) / 0.5`；CHW float32。
  - `CTCLabelDecode`：argmax → 去重复 → 去 blank(0) → 查字典；空格为最后一类。

### 12.4 Spike 验收项

1. 加载 det/rec 各一个 session，打印输入输出名称、shape、dtype；确认 ABI 与 ORT 运行时匹配。
2. 至少 5 张 golden fixture（本地生成的中英混排图 + 实际 UI 截图）端到端输出文字、boxes、置信度。
3. 记录 cold start、warm P50/P95（det / rec / total）、峰值内存、CPU。
4. 与 PaddleOCR 官方 Python 输出对比（若环境允许安装 paddleocr；否则以模型 README 的样例行为准并记录未对比项）。
5. Windows x64 CPU EP 为必过项；macOS Apple Silicon 与 Linux x64 的 runtime 加载/打包方式写入文档，未在对应主机实测的部分必须明确标注。

### 12.5 Spike 已完成的实际步骤（本次执行）

- 已固定 `ort = 2.0.0-rc.15`（`ort-sys` 同版本），在仓库外的 `_ocr_spike` 最小 crate 中完成依赖解析与编译准备。
- 已从官方 HF 仓库下载两个 ONNX 模型与配置，记录字节数与 SHA-256（见上表）；已用 Python 从 `rec/inference.yml` 导出识别字典（18,708 项）供 Rust 解码。
- 已按官方 PaddleX 代码实现 det resize/normalize/DB 后处理（轴对齐近似）与 rec resize/normalize/CTC greedy decode，并在 release 构建上跑通 5 张合成 golden fixture（已固化到 `src-tauri/tests/fixtures/ocr/` 与 `ocr_golden_test.rs`）：
  - 5 张样本的全部文本行识别正确（CER 0%，250 字符 0 编辑），置信度 0.969–0.999；
  - 5 张图的真实识别结果写入 v8 FTS 索引后，5 条唯一查询 Recall@1 = Precision@1 = 1.00；
  - 单张 warm 总耗时约 1.1–2.2 s（det ≈1.0–2.0 s，rec ≈0.1–0.2 s）；
  - 峰值工作集 620.9 MB，cold+warm 两次推理 CPU 时间 1.75 s；
  - 详细数据与复现步骤见 `docs/implementation/ocr-search-benchmark.md`。
- 模型下载首次实测在 40% 处遇到 CDN 断连（`Peer disconnected`），已实现 Range 断点续传与重试；重测完整下载 31,039,890 字节并通过 SHA-256 校验（过程记录见 benchmark 文档）。

> 后续阶段（Phase 3 起）的模块设计、数据库 v8、scheduler、隐私策略、IPC/UI 与测试计划，将在 Spike 数据确认后按简报要求继续实现；本审计只记录现状与已核验的事实。
