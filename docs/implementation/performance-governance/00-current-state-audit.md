# 00 · 当前状态调查（Current-State Audit）

> 性能与资源治理专项的第一份文档。本阶段**只读调查，不修改实现代码**。
> 结论全部来自对当前工作树源码、依赖 crate 源码和 CI 配置的逐行阅读；
> 外部设计文档（`Performance-Optimization-Docs/`）只作为线索，每一条都在最新代码上重新核对。

## 1. 基线

| 项目 | 值 |
|---|---|
| 仓库 | `https://github.com/Aswellle/LightAlbum` |
| 分支 / HEAD | `main` / `d4a7ee1b3b0a8666216b4c12ebfa04b7c7770332` |
| 工作树 | `git status --short` 为空（干净）；最近 5 个提交均为 `chore: sync project files` |
| Schema | `LATEST_VERSION = 8`（`src-tauri/src/db/schema.rs:43`） |
| 工具链 | rustc / cargo 1.94.0；Node 24.19.0；pnpm 10.33.0 |
| 机器 | Windows 11（10.0.22631），8 逻辑核，16 GB RAM，D: 盘 NTFS |
| 日期 | 2026-12-19 |

### 阅读范围

- Rust：`commands/scan.rs`、`scanner/{watcher,walker,differ,mod}.rs`、`state.rs`、`metadata/{exif,hasher}.rs`、`db/{photo,schema}.rs`、`thumbnail/{pipeline,cache,sidecar,encoder,raw_preview,mod}.rs`、`ocr/{scheduler,queue,image_source}.rs`、`commands/{thumbnail,settings,export}.rs`、`folder_grant.rs`、`lib.rs`。
- Sidecar：`sidecar/index.js`、`lib/{concurrency,image}.js`、`handlers/{thumbnail,batch_thumbnail}.js`。
- 前端：`src/services/thumbnail/ThumbnailScheduler.ts`、`src/hooks/useThumbnail.ts`、`src/services/eventBus.ts`、`src/data/events/eventRouter.ts`。
- 依赖源码：`kamadak-exif 0.5.5`、`notify-debouncer-full 0.7.0`、`notify 8.2.2`、`file-id 0.2.3`（本机 cargo registry）。
- 既有文档：`docs/performance-baseline.md`、`docs/implementation/quality-audit/*`。

### 置信度定义

| 标记 | 含义 |
|---|---|
| Confirmed | 已读到直接证据的代码路径；行为可由单测或集成测试复现（尚未编写的测试标注为“待写”） |
| Likely | 代码路径高度支持，但依赖运行时条件（平台事件、负载、时序），未复现 |
| Unverified | 环境或数据不足，需要基准或实机验证 |
| Not Reproduced | 尝试在代码中确认，未成立或仅潜在存在 |

### 严重度

P1 = 核心导入/同步不可靠、持续积压、严重资源放大；P2 = 显著性能退化或可恢复的功能错误；P3 = 较小的性能/可维护性问题。

## 2. 架构与调用链

### 2.1 总览

```text
 前端                                 Rust 后端                                外部进程
 ─────────────────────────────────────────────────────────────────────────────────────
 ImportDialog
   │ import_pick_folder ────────────► 原生选目录 → canonicalize → 签发一次性 grant
   │ import_scan(path, grant) ──────► watched_folders 登记 ─┐
   │                                   register_watch() ◄────┘  (同步，持 watcher 锁)
   │                                   spawn_blocking ─► run_scan()      [tokio 阻塞线程池]
   │                                     FileWalker ─► diff_batch ─► par_iter(EXIF+尺寸+xxHash64)
   │                                     insert_batch / update_metadata_batch / refresh_file_stats
   │                                     find_missing ─► get_by_id ×N ─► mark_missing ×N
   │ ◄── scan:progress (300ms)           emit scan:completed / library:changed(全部路径)
   │ ◄── library:changed                 enqueue_pending_all (LIMIT 5000, Low)
   │
 │ notify (RDCW / inotify / FSEvents)
 │   └─► Debouncer 500ms (FileIdMap 缓存)
 │         └─► map_event ─► mpsc::channel (无界)
 │               └─► handle_watch_events [单线程]
 │                     Created: 查 watched_folders → stat×2 → EXIF → 尺寸 → 全文件 hash → insert
 │                     Modified: get_by_path → stat×2 → EXIF → hash → update
 │                     Removed: mark_missing
 │                     ─► emit library:changed (revision + 路径数组)
 │
 │ thumbnail_get_path (每个可见格子一次，前端 6 并发，未就绪每 1.5s 轮询)
 │   └─► 不存在 → enqueue(High) ─► 三条 lane: fast / raw / sidecar
 │         fast: dispatcher + 私有 rayon 池 (默认 4)      ─► image crate 解码 → WebP
 │         raw:  最多 3 线程 ─► 内嵌 JPEG 扫描 / rawler(全局锁+新线程) ─► WebP
 │         sidecar: 1 线程 ─► Mutex<SidecarHandle> ─► Node/Sharp (严格串行, HEIC 走 WASM)
 │         ─► thumb:ready ×2 (s, m)  /  thumb:failed
 │
 │ OCR scheduler (单线程, DB 队列) ─► ort 推理；HEIC/AVIF 借用 sidecar 互斥锁
 │
 └─ SQLite: r2d2 pool(max 5) · WAL · synchronous=NORMAL · mmap 256MB · cache 32MB/连接
```

### 2.2 导入链路

| 步骤 | 位置 | 行为 |
|---|---|---|
| 选目录 | `commands/scan.rs:93-113` `import_pick_folder` | 原生对话框 → `canonicalize_folder` → `folder_grants.issue` |
| 发起扫描 | `scan.rs:136-255` `import_scan` | `exists`/`is_dir` 检查；已监听路径免凭证，否则消费 grant；`ScanGuard` 占位；写 `watched_folders`；`register_watch`；`spawn_blocking(run_scan)`；扫描结束后 `enqueue_pending_all` |
| 遍历 | `scanner/walker.rs:64-105` | `ignore::WalkBuilder`，批 200；隐藏项跳过、不跟符号链接、跨挂载点；每个文件额外 `fs::metadata` |
| 差异 | `scanner/differ.rs:36-117` `diff_batch` | 每批一次 `IN (...)`；比较 size 与秒级 mtime 字符串；缺失复活行进入更新 |
| 新文件 | `scan.rs:331-373` | `to_add.par_iter()`（Rayon **全局池**）：EXIF → 尺寸 → 全文件 xxHash64 → `insert_batch` |
| 变更文件 | `scan.rs:406-540` | 先取旧哈希；`par_iter()` 全文件哈希；哈希相同只刷新 stat，不同才重提 EXIF |
| 缺失检测 | `scan.rs:603-641`、`differ.rs:158-225` | 拉取根+祖先+后代的全部候选 → 逐个 `Path::exists()`（持连接）→ 每个缺失 id `get_by_id` + `mark_missing` |
| 收尾 | `scan.rs:643-716` | 更新文件夹计数 → revision+1 → `scan:completed` → OCR 入队 → `library:changed`（携带全部新增/修改/缺失路径） |

### 2.3 Watcher 链路

| 步骤 | 位置 | 行为 |
|---|---|---|
| 创建 | `scanner/watcher.rs:38-63` | `new_debouncer(500ms)` + **无界** `mpsc::channel<Vec<FsChange>>`；错误只打日志 |
| 映射 | `watcher.rs:66-110` `map_event` | 先按扩展名过滤 `paths`，再按 kind 取 **`paths[0]`**；`Both` 取前两条 |
| 启动 | `state.rs:364-416` `start_watcher` | 读 `watched_folders`；不存在的目录跳过；为每个目录 `watch()`（Debouncer 在此同步遍历整棵树建立 FileIdMap）；消费线程 `thread::spawn` 后不保留句柄 |
| 消费 | `state.rs:575-870` `handle_watch_events` | 单线程逐事件串行处理；每批结束 revision+1 并发一次 `library:changed` |
| 归属 | `state.rs:880-901` `find_folder_for_path` | 每个新文件事件 `SELECT path FROM watched_folders`，分隔符归一后 `starts_with`，取最长 |
| 开关 | `commands/settings.rs:153-159` | 设置切换时 `start_watcher` / `stop_watcher`（drop Debouncer → 通道关闭 → 消费线程自然退出） |

Debouncer 实际行为（依赖源码 `notify-debouncer-full-0.7.0/src/lib.rs`）：

- 自己配对 `From`/`To`，对外只发一条 `RenameMode::Both`，`paths` 恰为 `[旧路径, 新路径]`（`push_rename_event`，413-490 行）；目标已存在时会在前面补一条 `Remove(新路径)`。
- 后端要求 rescan（Windows 缓冲区溢出等）时发出 `rescan_event`（282-286 行）。
- `RecommendedCache` 在 Windows / macOS 上是 `FileIdMap`（`cache.rs:62-65`）：`watch()` 时用 `WalkDir` + `follow_links(true)` 遍历整棵树并对每个文件取 file id（`file_id_map.rs:41-53`）；Linux 上是 `NoCache`。

### 2.4 缩略图流水线

| 组件 | 位置 | 行为 |
|---|---|---|
| Lane | `thumbnail/pipeline.rs:160-306` | 每个 lane 三条 deque + `pending` 去重表；单一 `QUEUE_CAP = 10_000`（118 行）；满时丢弃 Low 任务或拒绝新任务，仅 debug 日志 |
| 提权 | `pipeline.rs:203-211` | 在旧队列里线性查找后移到新队列（最坏 O(10k)，持 lane 锁） |
| fast | `pipeline.rs:412-474` | 私有 rayon 池（默认 `min(CPU/2, 4)`，可设 1–8）；dispatcher 用 `bounded(worker_count)` 槽位限制在途任务 |
| raw | `pipeline.rs:486-495`、`raw_preview.rs` | 线程数 `(CPU/2).clamp(1, 3)`；S/M 走内嵌 JPEG 字节扫描；rawler 显影用全局锁串行并每次新开线程 |
| sidecar | `pipeline.rs:498-504`、`thumbnail/sidecar.rs` | 单线程；所有请求持 `Mutex<SidecarHandle>` 串行；30 秒空闲仅在**下一次请求时**才回收 |
| 任务 | `pipeline.rs:591-795` `process_task` | 开始和结束各取一次 DB 连接；成功后发两次 `thumb:ready`；失败即 `thumb:failed` 并丢弃任务，不重试 |
| 补全 | `pipeline.rs:843-891` `enqueue_pending_all` | `WHERE thumbnail_s IS NULL OR thumbnail_m IS NULL ORDER BY imported_at DESC LIMIT 5000`；只在扫描结束后和启动后（延迟 2 秒）各调用一次 |

### 2.5 Sidecar

- `sidecar/index.js:160-168` 用 Promise 链逐条处理 stdin 请求，一次只有一个在途请求；Rust 侧同时持有互斥锁。`lib/concurrency.js:72-75` 的 Semaphore(3/1/8/2) 永远只有一个持有者，不构成实际并发限制。
- libvips 线程数未设置（全仓库无 `sharp.concurrency(` 调用），默认用满全部核心。
- HEIC 路径（`lib/image.js:31-40`）：`fs.readFileSync` → `heic-decode`（libheif-js WASM）全分辨率解码为 RGBA → `Buffer.from` 再复制一份 → 交给 Sharp 缩放。仅为生成 200/600 px 缩略图也要解完整张原图。
- 非 HEIC 路径 `limitInputPixels: false`（`lib/image.js:50-57`），像素上限被关闭。
- 内存保护：RSS ≥ 512 MB 时拒绝新请求并返回 `MEMORY_PRESSURE`（`index.js:127-133, 200-209`）。
- 输出直接 `.toFile(outPath)`（`handlers/thumbnail.js:130`），非原子写入。
- `batch_thumbnail` 命令存在但 Rust 侧没有调用方。

### 2.6 OCR

- `ocr/scheduler.rs:138-220`：单线程循环，每次从 DB 认领一个任务，推理期间不持有连接；每完成一个任务调用 `emit_status`，其中 `queue::counts` 聚合多条 COUNT。
- HEIC/AVIF 走 `image_source.rs:47-75` → sidecar `export` 到临时 PNG，占用同一把 sidecar 互斥锁；RAW 走 `raw_preview::extract_preview`（与缩略图争 rawler 全局锁）。
- 与扫描、缩略图之间没有任何让路或预算协调。

### 2.7 DB 与连接池

- `state.rs:197-208`：`max_size(5)`、`min_idle(0)`、`connection_timeout(10s)`；每连接 PRAGMA：WAL、`foreign_keys`、`synchronous=NORMAL`、`mmap_size=256MB`、`cache_size=-32000`、`temp_store=MEMORY`、`busy_timeout=5000`。
- 连接的主要占用方：扫描（同一时刻 ≤1）、watcher（Modified 分支跨 stat/EXIF/hash 持有 1 个）、缩略图 worker（每任务开始/结束各一次，最多 8 个 worker）、OCR（每任务数次短连接）、IPC（`thumbnail_get_path` 每次调用 2–3 条查询 + 可选 UPDATE，前端 6 并发 + 1.5 秒轮询）。
- V5 触发器 `trg_search_text_insert`（`schema.rs:449-458`）使每条插入再跟随一次同行 UPDATE。
- `watched_folders` 只有 `path / added_at / last_scan_at / photo_count`，没有同步状态列。

### 2.8 生命周期与设置

- `lib.rs:133-228`：setup 中依次 `init_db` → `start_pipeline` → `start_watcher`（主线程）→ OCR 调度器 → 后台线程 `rebuild_usage`（持缓存锁遍历缩略图目录）→ 2 秒后补全缩略图 → 30 秒后开始每 24 小时清回收站。没有 `on_window_event` / `RunEvent` 处理，退出时不做任何收尾。
- 后台线程全部为 `thread::spawn` 分离线程，无 join、无停止信号、无 supervisor。
- 设置：`thumbnail_threads`（下次启动生效）、`thumbnail_backfill_on_startup`、`thumbnail_cache_limit_mb`、`file_watcher_enabled`（即时启停）、OCR 开关。没有任何与扫描并发、I/O 并发、后台优先级相关的设置。`settings.json` 以 `fs::write` 非原子写入（`state.rs:456-461`）。

## 3. 各阶段成本

“已测”指仓库内已有数字；“待测”在 Step 1 的基准中补齐。

| 阶段 | 工作内容 | I/O 形态 | 内存 | 状态 |
|---|---|---|---|---|
| 遍历 + stat | 每文件一次目录项 + 一次 `fs::metadata` | 元数据，随文件数线性 | 批内 200 条 | 待测 |
| EXIF（JPEG/PNG/WebP） | 读头部段 | 小读 | 可忽略 | 待测 |
| EXIF（TIFF/CR2/NEF/ARW/DNG） | **整文件读入内存** | 全文件顺序读 | 等于文件大小 × 并发数（默认最多 8） | 依赖源码 Confirmed，数值待测 |
| 全文件 xxHash64 | 64 KB 分块读完整文件 | 全文件顺序读（冷导入的主导 I/O） | 64 KB | 待测 |
| 尺寸探测 | `image::image_dimensions` 再开一次文件 | 小读 | 可忽略 | 待测 |
| DB 写入 | 每批一个事务，行级 `INSERT OR IGNORE` + 触发器 UPDATE | WAL 追加 | 批内 | 已有基准 `scan_throughput`，待重跑 |
| 缺失检测 | 全部候选 `Path::exists()` + 每个缺失两次 SQL | 元数据 + N+1 SQL | 候选全量 `Vec` | 待测 |
| 缩略图 S+M（JPEG，原生） | 全分辨率解码 → 预缩放 → Lanczos ×2 → WebP 编码 ×2 | CPU 密集 | 解码后的全尺寸位图（12 MP ≈ 36–48 MB/worker） | 历史样本：单尺寸 S ~130 ms、M ~280 ms（`performance-baseline.md`，各含一次完整解码）；成对路径待测 |
| 缩略图 S+M（RAW） | `fs::read` 整文件 + `windows()` 字节扫描 + 解码内嵌 JPEG | 全文件读 + 单线程扫描 | 等于文件大小 × 3 worker | 待测 |
| 缩略图 S+M（HEIC） | WASM 全分辨率解码 + RGBA 拷贝 + Sharp 缩放 | 严格串行，CPU 密集 | 约 2 × 宽 × 高 × 4 字节 | 待测 |
| 缩略图 L/XL | 同上，按需 | 按需 | 更大 | 历史样本：L ~1.06 s、XL ~2.26 s |
| OCR | 解码 + ort 推理 | 持续后台 | 模型 + 输入图 | 不在本次范围（仅让路策略） |
| 事件 | 每张缩略图 2 次 `thumb:ready`；扫描结束一次性 `library:changed` 携带全部路径 | IPC | 路径字符串 × 文件数 | 待测（100k 约 10 MB JSON） |

成本模型（定性）：在 SSD 上，冷导入耗时由 **缩略图生成（CPU）** 主导，其次是**全文件哈希（磁盘吞吐）**；在 HDD / 外置盘上两者接近，且 EXIF 的整文件读入会让 RAW 的读取次数翻倍。无变化重扫不重新哈希未变文件（已确认），成本来自遍历、stat 与缺失检测。

## 4. Findings

### 4.1 Finding register

| ID | 等级 | 置信度 | 位置 | 摘要 |
|---|---|---|---|---|
| LA-PERF-001 | P1 | Confirmed | `scanner/watcher.rs:38-51` | watcher 入口通道无界，`tx.send` 不阻塞；消费端慢时事件无限积压 |
| LA-PERF-002 | P1 | Confirmed | `scanner/watcher.rs:66-110` | `map_event` 先按扩展名过滤再配对，且只取 `paths[0]`：`x.part → x.jpg`、`tmp → 已存在的.jpg` 都会变成 `Removed(新路径)` |
| LA-PERF-003 | P1 | Confirmed | `state.rs:575-870` | 单消费线程对每个事件做 stat×2 + EXIF + 尺寸 + 全文件哈希；无文件稳定性检测；Modified 分支持 DB 连接做这些 I/O |
| LA-PERF-004 | P1 | Confirmed | `scanner/watcher.rs:53-57,108`、`state.rs:364-416` | rescan 事件被丢弃、错误只打日志、启动不对账、启动时不存在的目录永不监听 |
| LA-PERF-005 | P1 | Confirmed | `state.rs:596-728,742` | `Created` 命中已索引路径时不复核内容；`Modified` 命中未知路径时忽略 |
| LA-PERF-006 | P2 | Confirmed | `state.rs:880-901` | 每个新文件事件读全表 `watched_folders`；字符串 `starts_with` 在嵌套根下归属错误（`/data` 与 `/data/Photos` 同时监听时，`/data/Photos-Backup/a.jpg` 归到 `/data/Photos`） |
| LA-PERF-007 | P1 | Confirmed | `state.rs:403,429-438`、依赖 `file_id_map.rs:41-53` | Debouncer 的 FileIdMap 在 `watch()` 时同步遍历整棵树并逐文件打开取 id；发生在 `import_scan` 的 tokio 线程和应用启动的主线程；全量路径常驻内存；`follow_links(true)` 与扫描器的 `follow_links(false)` 不一致 |
| LA-PERF-008 | P1 | Confirmed | `scan.rs:331-540` vs `state.rs:596-819` | 导入与 watcher 各写一套索引逻辑，行为已出现分叉（批处理/串行、哈希失败处理、字段合并方式、`folder_path` 取值） |
| LA-PERF-009 | P1 | Confirmed | `thumbnail/pipeline.rs:843-891,233-246` | 缩略图补全固定 `LIMIT 5000` 且无续页；lane 满时 Low 任务静默丢弃，无持久化恢复 |
| LA-PERF-010 | P1 | Confirmed | `scan.rs:331,432`、`pipeline.rs:412,486`、`sidecar/index.js` | 无共享资源预算：扫描走 Rayon 全局池满核并发，缩略图/RAW/rawler/libvips/OCR 各自独立 |
| LA-PERF-011 | P2 | Confirmed | 依赖 `kamadak-exif reader.rs:100-103`、`raw_preview.rs:121` | TIFF 系 RAW 的 EXIF 提取整文件读入内存；加上哈希、内嵌 JPEG 扫描、rawler，一张 RAW 被整文件读取 3–4 次 |
| LA-PERF-012 | P2 | Confirmed | `scanner/walker.rs:85-88`、`scan.rs:290-303` | 遍历错误降级为 debug 日志后被吞掉；`run_scan` 的错误分支是死代码；不记录扫描是否完整 |
| LA-PERF-013 | P2 | Confirmed | `differ.rs:158-225`、`scan.rs:603-641` | 缺失检测 N+1（持连接逐个 `exists`，逐个 `get_by_id` + `mark_missing`）；扫描不完整时照常执行 |
| LA-PERF-014 | P2 | Confirmed | `scan.rs:281-282,697,708-716` | 扫描结束的 `library:changed` 携带全部路径（100k ≈ 10 MB），前端超过 2000 条即丢弃明细 |
| LA-PERF-015 | P2 | Confirmed | `scan.rs:335,340`、`state.rs:623,629`、`useThumbnail.ts:145-151` | 哈希/EXIF 失败静默生成空哈希行，不计数、不重试；这类照片的缩略图请求永远返回 null，前端每 1.5 秒无限轮询 |
| LA-PERF-016 | P2 | Confirmed | `scan.rs:236-252` | `spawn_blocking` 中的扫描没有取消令牌，无法取消，也没有中断恢复 |
| LA-PERF-017 | P2 | Confirmed | `scan.rs:142-177` | `import_scan` 不重新 canonicalize（即既有 LA-FS-01） |
| LA-PERF-018 | P2 | Confirmed | `thumbnail/cache.rs:175-207,258-285`、`lib.rs:175-181` | 冷清理与启动重建在持有全局缓存锁时遍历、收集并排序全部缩略图文件 |
| LA-PERF-019 | P2 | Confirmed | `thumbnail/encoder.rs:49-60`、`sidecar/lib/image.js:31-57` | 原生解码无 `Limits`/像素上限；sidecar 关闭 `limitInputPixels`；HEIC 全分辨率 WASM 解码 + 一次 RGBA 拷贝 |
| LA-PERF-020 | P2 | Confirmed | `thumbnail/pipeline.rs:461-470`、`sidecar/handlers/thumbnail.js:130` | sidecar 的 `MEMORY_PRESSURE`/超时失败对任务是一锤定音（不重试）；sidecar 输出非原子写入 |
| LA-PERF-021 | P3 | Confirmed | `pipeline.rs:764-765`、`ocr/scheduler.rs:214-216,302-322` | 每张缩略图发两次 `thumb:ready`；OCR 每个任务后发带聚合 COUNT 的 `ocr:status`；`thumb:batch_done` 前端有类型、Rust 从不发送 |
| LA-PERF-022 | P2 | Confirmed | `commands/thumbnail.rs:85-92`、`pipeline.rs:203-211` | 前端所有缩略图请求到后端都是 `High`（`thumbnail_request` 无调用方）；提权在 lane 锁内线性扫描最多 1 万条 |
| LA-PERF-023 | P2 | Confirmed | `state.rs:411-413`、`lib.rs:228`、`sidecar.rs:238-241` | watcher 消费线程无句柄/无 supervisor；应用无退出收尾；sidecar 空闲回收只在下次请求时评估 |
| LA-PERF-024 | P2 | Confirmed | `.github/workflows/audit.yml`、`sidecar/package.json` | sidecar 依赖未纳入 CI 审计（即既有 LA-CI-01）；sharp 0.32.6 因 pkg 无法内嵌新布局而无法升级（LA-DEP-01） |
| LA-PERF-025 | P3 | Not Reproduced（潜在） | `scan.rs:435,481`、`db/photo.rs:296-306` | 更新分支把文件路径赋给 `folder_path`，但 `update_metadata_batch` 的 SET 不含该列，未落库 |
| LA-PERF-026 | P3 | Not Reproduced | `differ.rs:98-112` | “无变化重扫仍全文件哈希”不成立：未变文件只做 stat 与差异比较 |
| LA-PERF-027 | P3 | Confirmed | `state.rs:831-835,854-866` | `mark_missing` 对未索引路径也返回 Ok，任何带图片扩展名的临时文件删除都会推进 revision 并发事件 |
| LA-PERF-028 | P3 | Confirmed | `pipeline.rs:118` | 文档（CLAUDE.md、README）写三档队列 500/2000/10000，代码只有单一 `QUEUE_CAP = 10_000` |
| LA-PERF-029 | P3 | Confirmed | `db/schema.rs:449-458` | `AFTER INSERT` 触发器使每条照片写入两次 |
| LA-PERF-030 | P3 | Confirmed | `state.rs:456-461` | `settings.json` 非原子写入，写到一半崩溃会静默回退默认值 |
| LA-PERF-031 | P3 | Confirmed | `pipeline.rs:368-383`、`commands/thumbnail.rs:194-235` | `enqueue_batch` / `thumbnail_request` 对每个 id 做整行 `get_by_id` |
| LA-PERF-032 | P3 | Unverified | `differ.rs:91-102`、`walker.rs:177-180` | mtime 秒级精度：同秒内等长内容变化检测不到；取不到 mtime 时回退当前时间会导致每次重扫都重新哈希 |
| LA-PERF-033 | P3 | Unverified | `state.rs:199` | 连接池 5 个在扫描 + 缩略图 + OCR + 前端轮询下是否耗尽（历史上有过同类 bug，见 `commands/thumbnail.rs:41-46`） |
| LA-PERF-034 | P3 | Confirmed | `differ.rs:137-145`、`schema.rs:241` | Windows 大小写比较只做 ASCII 折叠；`file_path UNIQUE` 在大小写不敏感文件系统上是区分大小写的 |
| LA-PERF-035 | P2 | Likely | `scanner/watcher.rs:66-74` | 监听树内的目录改名/移动不产生任何事件（目录没有图片扩展名被过滤），其下所有照片停留在旧路径直到手动重扫 |
| LA-PERF-036 | P1 | Confirmed | `scanner/watcher.rs:100-108`、notify 8.2.2 `src/windows.rs:470-471` | Windows 后端对内容 / 属性修改只发 `Modify(ModifyKind::Any)`，`map_event` 没有 `Any` 分支：已索引文件的原地修改在 Windows 上永远不产生 `Modified`，`handle_watch_events` 的 Modified 分支是死代码 |
| LA-PERF-037 | P1 | Confirmed | notify-debouncer-full 0.7.0 `src/lib.rs:518-528`、`state.rs:602-734` | Create 事件发出之前到达的修改事件被 debouncer 丢弃；消费者处理 Create 时文件可能还在写，读到的是中途的 size 和前缀哈希，之后没有任何事件来纠正 |
| LA-PERF-038 | P3 | Confirmed | `pipeline.rs:843-891`、`pipeline.rs:680-689` | 永久失败的照片（如 `dng-Blackmagic.dng`）没有失败状态：每次 `enqueue_pending_all` 都重新入队并再失败一次 |
| LA-META-01 | P3 | Confirmed | `metadata/exif.rs:92-99,186-194` | `created_at` 两种格式并存：kamadak 的 `display_value()` 已把日期里的冒号换成短横线，`normalize_exif_datetime` 只认冒号格式所以从不触发；EXIF 来源是 `YYYY-MM-DD HH:MM:SS`，mtime 回退来源是 `YYYY-MM-DDTHH:MM:SSZ` |

LA-PERF-036 至 038 与 LA-META-01 来自基准工具（`import_bench`，见 5.2）的实测与对应的依赖源码核对，在初版调查之后补充。

### 4.2 关键 finding 说明

**LA-PERF-002（重命名配对）**
最小复现（单测）：`map_event(Event{ kind: Modify(Name(Both)), paths: ["/p/a.part", "/p/a.jpg"] })` 期望索引 `a.jpg`，实际返回 `[Removed("/p/a.jpg")]`。集成复现：在监听目录里把 `a.jpg` 复制为 `b.jpg.tmp`，再改名为 `b.jpg`，等待 1 秒 → `b.jpg` 不入库。同理会命中“编辑器临时文件覆盖保存”（`tmp → 已索引.jpg`）：内容已变但哈希、尺寸、缩略图永不更新。

**LA-PERF-005（Created 不复核）**
`insert_batch` 返回 0 行且 `reactivate_missing` 返回 false 时直接跳过（`state.rs:691-716`）。只要路径已索引，任何“内容被替换”的事件都无效。

**LA-PERF-007（watch() 的整树遍历）**
最小复现：准备 5 万个文件的目录，计时 `create_watcher(500)` 后的 `watcher.watch(path, Recursive)`。在 `import_scan` 中这一步位于扫描开始之前（`scan.rs:193` 先于 `spawn_blocking`），所以用户点“导入”后要先等它跑完。

**LA-PERF-009（补全不续页）**
最小复现：入库 2 万张没有缩略图的照片，启动应用 → 日志 `Enqueued 5000 photos for thumbnail generation`，其余 1.5 万张在用户滚动到之前永远是骨架屏；再次扫描只再补 5000。

**LA-PERF-013（缺失检测）**
最小复现：在 1 万张的图库上做一次无变化重扫，统计 `find_missing` 的 `Path::exists()` 调用次数（= 1 万）与耗时；在扫描中途移除一个子目录，观察该子目录下全部照片被标记缺失。

**LA-PERF-015（空哈希行）**
最小复现：以独占方式打开一张照片使其不可读，再扫描 → 照片以 `file_hash = ''` 入库，`errors` 计数为 0；之后该格子的前端查询每 1.5 秒重试一次且永远拿不到缩略图。

**LA-PERF-036（Windows 上修改事件被丢弃）**
来源：`notify` 的 Windows 后端把 `FILE_ACTION_MODIFIED` 映射为 `Modify(ModifyKind::Any)`（`windows.rs:470-471`），这是它在 Windows 上对内容和属性修改发出的唯一类型；debouncer 原样转发（`lib.rs:333-340` 落入 `_ =>` 分支调用 `push_event`，不改类型）。`map_event`（`watcher.rs:77-109`）只匹配 `Data(_)`、`Metadata(_)`、`Name(_)`，`Any` 落入 `_ => Vec::new()`。
实测（Windows，`import_bench watch-modify`：40 个已索引文件原地改写）：事件 `0 / 0 / 0`，哈希更新 0/40，40 行“过期但仍可见”。
影响：用户在图库目录里编辑照片（修图软件原地保存、同步工具更新文件）后，哈希、尺寸、方向、缩略图都停留在旧版本，直到手动重扫该目录。Linux（inotify 产生 `Data` / `Metadata`）与 macOS（FSEvents）的事件类型不同，需在各自平台验证（NOT RUN）。

**LA-PERF-037（写入中的文件被过早索引）**
来源：debouncer 的 `push_event` 对“已排队 Create”的路径丢弃后续的修改事件（源码注释：*Skip duplicate create events and modifications right after creation*）；Create 在 500 ms 防抖之后才发出，此时文件可能仍在写入。
实测（`watch-slowwrite`：60 MB、约 1.2 s 写完，重复 3 次）：3/3 次最终状态过期，数据库停在 `34716235 bytes / 5040e5ba…`——大小是中途值，哈希是文件**前缀**的哈希，不对应任何真实内容；事件 `3 / 0 / 0`。40 MB（0.8 s）时 2 次里有 1 次过期（只有大小过期，哈希正确），说明这是时序竞争。
影响：相机或同步工具边写边被监听时，照片以错误的哈希入库，内容去重、缩略图键、之后“内容是否变化”的判断全部失真。

**LA-PERF-002 实测补充**
`watch-saveas`（写临时文件后改名覆盖 40 个已索引文件）：事件 `40 / 0 / 40`（先移除再新增），最终 40 行可见但哈希全部是旧值——覆盖保存之后元数据和缩略图不更新，而不是初版推断的“照片消失”。普通改名（`watch-rename`）在 Windows 上工作正常：旧路径标记缺失、新路径在库，40/40。

**LA-PERF-012 实测补充**
`perm`（数据集里放一个当前进程读不了的目录）：目录从未入库时 `walk_error` 事件 0 条、扫描“成功”结束，20 个文件被静默跳过；目录入库后变为不可读时，一次重扫把 20/20 行标记为缺失（文件其实都还在）。

### 4.3 任务书 C2 清单逐项结论

| 核对项 | 结论 | 对应 finding |
|---|---|---|
| watcher channel 是否 unbounded | Confirmed | LA-PERF-001 |
| `map_event` 是否漏掉一个 event 中多个 paths | Confirmed（且过滤顺序导致重命名方向错误） | LA-PERF-002 |
| watcher 是否单消费线程执行 EXIF/尺寸/full hash | Confirmed | LA-PERF-003 |
| watcher 创建事件是否缺少稳定文件等待 | Confirmed | LA-PERF-003 |
| watcher error/overflow 是否有 reconcile | Confirmed 无 | LA-PERF-004 |
| watched-folder prefix 是否使用不安全字符串 `starts_with` | Confirmed | LA-PERF-006 |
| `find_folder_for_path` 是否每事件加载全根目录列表 | Confirmed | LA-PERF-006 |
| import/watcher 是否重复实现同一索引逻辑 | Confirmed | LA-PERF-008 |
| FileWalker 是否静默吞掉遍历错误 | Confirmed | LA-PERF-012 |
| import 对新文件是否重复读取 EXIF/尺寸/hash | 常规格式为三次打开、两次小读（影响小）；TIFF 系 RAW 为整文件重复读 | LA-PERF-011 |
| no-op rescan 是否仍发生全文件 hash | Not Reproduced | LA-PERF-026 |
| 更新 metadata 时 `folder_path` 是否误赋成 file path | 赋值错误存在，但未落库 | LA-PERF-025 |
| 缺失文件确认是否在不完整扫描期间误执行 | Confirmed | LA-PERF-013 |
| missing 检查是否 N 次 DB lookup/update | Confirmed | LA-PERF-013 |
| backfill 是否 `LIMIT 5000` 但无 continuation | Confirmed | LA-PERF-009 |
| queue full 时 Low tasks 是否丢失且没有持久化恢复 | Confirmed | LA-PERF-009 |
| `spawn_blocking` 是否缺少 cooperative cancellation | Confirmed | LA-PERF-016 |
| `import_scan` 对 picker path 是否重新 canonicalize | Confirmed 未做 | LA-PERF-017 |
| thumbnail cache cold cleanup 是否全量读元信息并排序 | Confirmed，且持全局锁 | LA-PERF-018 |
| Sidecar sharp 依赖安全审计是否纳入 CI | Confirmed 未纳入 | LA-PERF-024 |
| DB pool 是否被 scan/thumbnail/OCR 同时耗尽 | Unverified，需基准与池等待计数 | LA-PERF-033 |
| Windows 上内容修改事件是否被处理 | Confirmed 否（`Modify(Any)` 无对应分支，实测 0 事件） | LA-PERF-036 |
| 写入中的文件是否会在写完前被索引 | Confirmed（3/3 次以中途状态入库） | LA-PERF-037 |

## 5. 基准与验证命令

### 5.1 现有

```bash
cd src-tauri
cargo bench --bench scan_throughput      # 纯 DB：insert / 分页 / 搜索，不含文件 I/O
cargo bench --bench thumbnail_latency    # 单尺寸原生缩略图，合成 12MP JPEG
cd ..
corepack pnpm exec playwright test tests/e2e/performance.spec.ts   # 前端虚拟化，合成数据
```

现有基准不覆盖：真实目录遍历、stat、EXIF、全文件哈希、缺失检测、watcher 事件、HEIC/RAW 路径、内存峰值。

### 5.2 新增：`import_bench`

真实文件集上的基准，调用生产代码本身（`run_scan`、`handle_watch_events`、缩略图流水线），只把事件出口换成内存实现：

```bash
cd src-tauri
cargo bench --bench import_bench -- --help
cargo bench --profile dev --bench import_bench -- <mode> ...   # 功能验证，复用 dev 产物
```

| 模式 | 度量 / 验证的内容 |
|---|---|
| `generate` | 生成数据集：JPEG / PNG / WebP 渲染编码并带合成 EXIF，HEIC / AVIF / RAW 复制 `tests/assets/images` 的真实样本；年/月/日嵌套，`--depth` 制造长路径 |
| `stages` | 单线程阶段分解：遍历 + stat、EXIF、尺寸、哈希、写库、差异、缺失检测与标记、各格式缩略图（含 RAW 内嵌扫描与 sidecar），按格式给 p50 / p95 / p99 |
| `cold` / `noop` / `modify` / `touch` / `churn` / `large` | 空库导入、无变化重扫、P% 内容修改、P% 只改 mtime、P% 新增/删除/改名、大文件 |
| `perm` | 读不了的目录：遍历错误是否上报、是否被误标缺失 |
| `thumbs` | 真实缩略图流水线为整个库生成 S + M（按生产的 5000 条一轮补全） |
| `watch-register` | `watch()` 注册耗时与内存 |
| `watch-burst` / `watch-overflow` | 突发创建、8 线程高速创建后的同步覆盖率与收敛时间 |
| `watch-rename` / `watch-delete` / `watch-modify` / `watch-saveas` | 改名、删除、原地改写、写临时文件后改名覆盖 |
| `watch-slowwrite` | 边写边读，多次试验统计最终状态过期的比例 |
| `exif-probe` | 用生产解析器读单个文件，核对样本 |

所有模式输出墙钟、CPU 时间、读写字节、峰值 RSS、吞吐；`--json` 输出单行 JSON。生成器在清单与规格不一致、或目录里已有非基准内容时拒绝写入，不会把合成文件写进用户自己的照片目录。

### 5.3 每步验证

```bash
pnpm lint && pnpm typecheck && pnpm test && pnpm build
pnpm exec playwright test
cd src-tauri && cargo fmt --check && cargo clippy --all-targets -- -D warnings && cargo test -j 2
cd ../sidecar && npm ci && npm audit --audit-level=high && node test/smoke.js
```

## 6. 风险与待确认事项

1. **平台覆盖**：本机只有 Windows。Linux 的 Debouncer 使用 `NoCache`，LA-PERF-007 不存在但 rename 依赖 inotify cookie；macOS 的 FSEvents 事件形态不同。三平台行为必须在各自平台验证，无法验证的部分标注 NOT RUN。
2. **外置盘 / 网络盘 / WSL**：exFAT 的 file id 与 mtime 精度、SMB 上的 RDCW 可靠性、WSL2 路径的通知缺失都需要实机；当前代码对“根目录离线”没有任何状态区分。
3. **既有 finding 的边界**：LA-FS-01（grant 复验）并入本专项 Step 2；LA-FS-02（永久删除语义）、LA-DEP-01/02（依赖升级）与性能无直接关系，保持独立立项；LA-CI-01 并入 Step 6。
4. **产品语义待确认**：(a) 缩略图补全是否应该在后台把整个图库补完（会长时间占用 CPU），还是只补“最近导入 + 可见区域”；(b) 是否需要新增“后台工作强度”用户设置；(c) 旧库中已经存在的空哈希行是否需要一次修复扫描。
5. **基准环境**：D: 盘 NTFS，基准数据集放在被 gitignore 的 `src-tauri/target/la-bench/` 下；`src-tauri/target` 已占约 20 GB（dev profile），bench profile 需要另建一套产物，100k 文件集必须使用小尺寸合成图。无法在不使用管理员工具的情况下清空 Windows 文件缓存，冷/热页缓存状态会在结果中如实标注。
6. **文档漂移**：README 与 CLAUDE.md 的队列容量、迁移版本（v7 vs v8）、CONTRIBUTING 的 Rust 版本（1.77 vs 1.90）与代码不一致，另提交修正。

## 7. 止血建议（不在本阶段实施）

调查中未发现会直接造成原图损坏或越权读取的问题；下面三项属于“数据正确性会静默变坏”，优先级最高，将在 Step 2 首先处理：

1. **LA-PERF-002 + LA-PERF-005**：把 watcher 事件当作“路径提示”——对所有事件中的全部路径重新 stat，存在的路径一律走统一的核对逻辑，不依赖重命名配对和扩展名过滤的顺序。
2. **LA-PERF-036 + LA-PERF-037**：`map_event` 把 `Modify(Any)` 也当作 `Modified`（否则 Windows 上内容修改完全不可见）；对 Create / Modify 提示的路径先等文件稳定（大小在短时间内不再变化）再读，读之前重新 stat，读之后与 stat 结果对不上就重新排队，而不是把中途状态写进库。
3. **LA-PERF-004**：rescan 事件、通道满、监听错误都把对应根目录标为“需要对账”，由对账补偿丢失的事件。

## 8. 处理状态

调查完成于 `d4a7ee1`，以上各节描述的是当时的状态。这里是每条 finding 之后的状态；提交都在本地 `main` 上。
每一步的验证命令与结果见 `08-agent-execution-report.md`。

### 8.1 已处理

| Finding | 处理 | 提交 | 说明 |
|---|---|---|---|
| LA-PERF-001 | 入口按提示数计容量，满了不收并登记对账 | `d2707c5` | `03` §2 |
| LA-PERF-002 | 先按位置映射每个路径、再按格式过滤 | `3329d5a` | |
| LA-PERF-003 | 读取前等文件稳定；读取期间不持有数据库连接；处理不了的进重试队列 | `d6fe5eb`、`3e64d59`、`e32c9de` | 文件读取在读取预算里并行，写库保持单线程（`6502976`）；吞吐数字见 `07` |
| LA-PERF-005 | 任何提示都走 `sync_present` 与磁盘比对 | `3e64d59`、`e32c9de` | |
| LA-PERF-006 | `WatchedRoots` 缓存，按路径组件匹配 | `3e64d59` | |
| LA-PERF-007 | debouncer 不带文件 id 缓存 | `c1e670f` | |
| LA-PERF-009 | 按页补全整个图库；被队列拒绝的 Low 任务留在补全手里 | `12de3cb` | `04` §3.2 |
| LA-PERF-010 | 索引读取共用一份预算（线程、读取并发）；解码与 TIFF 读取共用一份内存许可 | `428a971`、`004bce1` | `02` §1.3、`04` |
| LA-PERF-012 | 遍历错误上报并计入 `errors`；不在读不了的位置之下判定缺失 | `d56d78e` | |
| LA-PERF-013 | 缺失检测分页、批量标记；扫描不完整时跳过 | `c0decc8` | |
| LA-PERF-014 | `library:changed` 明细上限 2 000，另带三类总数 | `b3e6880` | |
| LA-PERF-015 | 读不出来的文件不入库、上报；没有哈希的可见行在下次扫描重新读取 | `ca9b2a2` | |
| LA-PERF-016 | 协作取消；状态栏的取消按钮 | `add9422`、`ec633e8` | |
| LA-PERF-017 | 消费凭证前重新规范化路径并比对 | `eb6a0ab` | |
| LA-PERF-018 | 冷逐出移到缓存锁外，候选有上限，分批删除 | `cea60fa` | `04` §3.3 |
| LA-PERF-023 | 文件监听看护线程；停止监听有明确的顺序与时限；sidecar 空闲回收线程 | `754a5e9`、`cc34c69` | `05` §2.2、§3 |
| LA-PERF-025 | 新增与更新都通过 `photo_record` 构造行 | `3029098` | |
| LA-PERF-027 | `confirm_removed` 只对可见的行生效 | `3e64d59` | |
| LA-PERF-030 | `settings.json` 先写临时文件、落盘、再改名 | `02c10f1` | `05` §4 |
| LA-PERF-035 | 目录的出现与消失也出提示；新目录触发对账 | `d2707c5` | |
| LA-PERF-036 | `Modify(_)` 一律当作修改提示 | `3329d5a` | |
| LA-PERF-037 | 等文件稳定再读，读完再比对；扫描与 watcher 共用 | `d6fe5eb`、`e0765ea`、`ca9b2a2`、`e32c9de` | |
| LA-PERF-038 | 本轮失败过的照片不再由补全重复入队 | `12de3cb` | `04` §3.2 |

LA-PERF-026（“无变化重扫仍全文件哈希”）经核对不成立，无需处理。

### 8.2 部分处理

| Finding | 已做 | 未做 |
|---|---|---|
| LA-PERF-004 | rescan / 监听出错 / 入口满 / 重试队列满 / 新目录 → 对账（`e32c9de`、`d2707c5`）；离线的根回来后重新注册并对账；交叉核对丢掉的事件（`754a5e9`） | 启动时对账是可选设置（默认关闭）；交叉核对有盲区（`03` §5.1） |
| LA-PERF-008 | 行的构造与读取步骤共用：`Source`、`read_stable`、`apply_present`（`3029098`、`ca9b2a2`、`fec569c`、`428a971`） | 批处理（导入）与逐个处理（watcher）的编排不同；对账只能扫整个监听根；读取预算不分用户导入 / watcher / 对账 |
| LA-PERF-011 | JPEG 读尺寸、读 EXIF 只走文件头，且走一遍文件头同时取两样（`e1d209e`、`2b40f78`、`4bbdf43`）；一个文件只开一个句柄（`fec569c`）；TIFF 系读入前取许可、超过 4 GB 不读（`004bce1`） | TIFF 系与其它容器的 EXIF 仍整文件读入（`04` §2.3、§2.4） |
| LA-PERF-019 | 原生解码前按尺寸取许可，离谱的尺寸在分配之前拒绝（`004bce1`） | sidecar 关闭 `limitInputPixels`；HEIC 全分辨率 WASM 解码 |
| LA-PERF-020 | 刚拉起的 sidecar 进程在第一个请求上失败时重试一次（`cc34c69`） | sidecar 输出非原子写入；`MEMORY_PRESSURE` 对任务仍是一锤定音 |
| LA-PERF-024 | sidecar 的 npm 依赖纳入 CI 审计，修复前只报告、不拦截；补上 `.github/audit-allowlist.md`（`7beeddc`） | sharp 0.32.6 → 0.35.6：要改三个平台的打包与运行时定位，暂定 2027-01-31 之前 |

### 8.3 未处理（按计划归属）

| 计划 | Finding |
|---|---|
| Step 5（仅当基准证明是瓶颈） | 异步哈希：基准没有证明它是瓶颈——单线程哈希 2 000 个样本文件（1 644 MB）要 1.3–1.5 s，同一批文件完整读取（EXIF + 尺寸 + 哈希）要 2.8 s，哈希基本就是把文件读一遍的时间；而读文件是导入本来就要做的事，改成后台任务只是把同一份 I/O 挪到别处，还要新增一张任务表（Schema 迁移）。未做；依据见 `07-performance-results/131354d.md` |
| — | LA-PERF-022（缩略图请求全是 High、提权在通道锁内线性扫描）、LA-PERF-031（`enqueue_batch` / `thumbnail_request` 逐个 `get_by_id`）、LA-PERF-033（连接池是否耗尽，需基准与池等待计数） |
| 待验证 | LA-PERF-032（mtime 秒级精度）、LA-PERF-034（大小写不敏感文件系统上的路径比较） |
| 未排期 | LA-PERF-021（事件条数）、LA-PERF-028（文档与代码的队列容量不一致）、LA-PERF-029（插入触发器，需 Schema 迁移）、LA-META-01（`created_at` 两种格式） |
