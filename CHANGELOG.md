# Changelog

All notable changes to LightAlbum are documented in this file.
Format based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/).

## [Unreleased]

## [0.7.4] — 2026-12-21

### 安全与访问控制

#### Fixed

- **资源能力未随隐私归属失效** —— `la-photo` 能力 URL 在签发时记录相册归属；照片之后被加入私密相册时，先前签发的公开能力在有效期内仍可读取。现在协议处理器在每次请求时按**当前**相册归属重新判断：照片属于私密相册时，能力必须绑定该相册且会话令牌仍有效；修改私密状态/密码、删除相册或前端离开/锁定私密相册时，该相册已签发的全部能力立即作废。`src-tauri/src/photo_asset.rs`、`src-tauri/src/commands/album.rs`、`src/components/album/PrivateAlbum.tsx`
- **删除相册残留锁定记录** —— 删除私密相册时同步清理 `private_album_lockout` 中的失败计数与锁定时间。`src-tauri/src/commands/album.rs`
- **资源协议接受任意 HTTP 方法** —— `la-photo://` 处理器原本对任何方法都读取并返回文件字节；现在只接受 GET/HEAD，其余返回 405。`src-tauri/src/photo_asset.rs`
- **私密相册会话令牌未撤销** —— 锁定、修改私密状态/密码或删除私密相册原先只作废 `la-photo` 能力，已签发的 HMAC 会话令牌仍可使用到过期；现在令牌带签发毫秒时间，撤销后旧令牌立即失效，撤销后重新签发的令牌仍然有效。`src-tauri/src/auth/session.rs`、`src-tauri/src/commands/album.rs`
- **私密 OCR 文字残留** —— 照片移入私密相册时只在 OCR 开启时清理索引，关闭期间转入的私密照片会保留 OCR 行/FTS 文本；推理期间照片转为私密后也可能写回。现在无论 OCR 开关都清理私密照片的 OCR 行，写回前再次检查归属，相同 hash 的公开照片只复用公开结果，启动/启用/重建索引时也会清理遗留行。`src-tauri/src/ocr/queue.rs`、`src-tauri/src/commands/album.rs`、`src-tauri/src/commands/ocr.rs`
- **私密照片路径/数量/标签泄漏** —— `library:changed`、`scan:error`、扫描进度、回收站清理事件曾携带私密照片路径、文件名或数量；只被私密照片使用的标签与公开统计中的私密相册数量也会暴露。现在私密变化只触发通用 `refresh`，路径解析与标签查询/建议在 SQL 层排除私密照片，`total_albums` 不再统计私密相册。`src-tauri/src/commands/scan.rs`、`src-tauri/src/scanner/sync.rs`、`src-tauri/src/db/tag.rs`、`src-tauri/src/db/search.rs`、`src-tauri/src/state.rs`、`src-tauri/src/lib.rs`
- **多私密相册照片能力绑定错误 / 公开相册封面泄漏** —— 同一照片属于多个私密相册时能力可能绑定到令牌不匹配的相册；公开相册的显式/回退封面可能指向私密照片，`albums_update` 等返回原始缩略图路径。现在按会话令牌选择绑定相册，公开相册封面回退跳过私密照片，所有返回相册的封面都改为能力 URL 或清空。`src-tauri/src/photo_asset.rs`、`src-tauri/src/commands/album.rs`、`src-tauri/src/db/album.rs`
- **导出目录未授权** —— `photos_export` 接受渲染进程传入的任意目录写入文件；现在导出目录必须在 Rust 侧通过原生对话框选择并携带一次性凭证（10 分钟）。`src-tauri/src/commands/export.rs`、`src/components/grid/ExportDialog.tsx`
- **已监听文件夹重扫未重新解析位置** —— 已监听目录被换成指向别处的符号链接/联接点后仍按旧路径扫描；现在导入与重扫都重新 `canonicalize` 并核对已登记路径。`src-tauri/src/folder_grant.rs`、`src-tauri/src/commands/scan.rs`

### 缩略图

#### Added

- **缩略图后台补全按页走完整个图库** —— 原先每次补全只取最近 5000 张且没有续页，队列满时被丢弃的任务无人补回，失败照片每轮重复失败；现在按 `(imported_at, id)` 游标分页遍历全图库，队列满时保留当前页稍后重试，单轮失败照片不重复入队，内存不随图库规模增长。`src-tauri/src/thumbnail/backfill.rs`、`src-tauri/src/thumbnail/pipeline.rs`
- **图片解码与 TIFF 元数据内存预算** —— 解码位图与整文件读取 TIFF（含 DNG/RAW）原先没有总量约束；现在按物理内存的 1/4（限制在 256 MB–4 GB）设置字节许可池，超过 2 GB 的解码请求按内存不足拒绝，超过 4 GB 的 TIFF 按无元数据处理。`src-tauri/src/mem_budget.rs`、`src-tauri/src/thumbnail/encoder.rs`、`src-tauri/src/metadata/exif.rs`、`src-tauri/src/ocr/image_source.rs`
- **缩略图 WebP 编码改用 method 2** —— 编码耗时降到 method 4 的约 39%–50%，体积增加约 1%–8%（画质指标仍在 39–48 dB）；编码失败返回错误而不是 panic。`src-tauri/src/thumbnail/encoder.rs`
- **Sharp 升级到 0.35.6 并独立打包平台原生模块** —— 修复 libvips / libheif / librsvg 高危公告与 semver 中危公告；原生包复制到可执行文件旁并核对版本与文件，Linux/macOS 同时携带 libvips 包，三平台统一。`sidecar/package.json`、`sidecar/scripts/bundle.js`、`src-tauri/src/thumbnail/sidecar.rs`

#### Fixed

- **同内容照片并发写缩略图冲突** —— 原子写入的临时文件名只含进程 ID；两份字节相同的照片（同 `file_hash`）被并行 worker 同时写入同一路径时会共用临时文件，可能导致缩略图损坏。现在临时文件名对每次写入唯一。`src-tauri/src/thumbnail/pipeline.rs`
- **sidecar 半成品缩略图与无界像素解码** —— sidecar 直接写最终文件，超时/崩溃留下的半个 WebP 会被 Rust 当成有效缩略图；`limitInputPixels` 被关闭且 HEIC WASM 解码无尺寸限制。现在输出先写同目录临时文件再原子 rename，已存在但损坏的缩略图重新生成，像素上限设为 268,435,456 并在 HEIC 解码前检查元数据。`sidecar/lib/atomic.js`、`sidecar/lib/image.js`、`sidecar/handlers/*.js`
- **sidecar 非对象 JSON 卡死请求链** —— 单独的 `null` 行会让处理链永久 rejected，后续请求全部被丢弃；现在非对象 JSON 返回错误且链路有 catch 兜底。`sidecar/index.js`
- **锁定私密相册后旧缩略图 URL 仍被复用** —— 前端 React Query 与 `ThumbnailScheduler` 缓存未清理，`clear()` 也不取消在途任务。现在离开/锁定会清空缓存并取消任务，晚到响应不会写回已撤销的能力 URL，客户端也会在令牌 1 小时到期时自动上锁。`src/services/thumbnail/ThumbnailScheduler.ts`、`src/components/album/PrivateAlbum.tsx`
- **sidecar 空闲进程常驻与首请求失败不重试** —— 空闲 30 秒退出原先只在下一次请求到来时检查，最后一批任务后进程一直存活；新进程首个请求卡死或退出时错误直接交给调用方。现在独立回收线程每 5 秒检查并在空闲后结束进程，首请求失败会重新拉起进程并重试一次。`src-tauri/src/thumbnail/sidecar.rs`、`src-tauri/src/lib.rs`

### 导入、扫描与文件监听

#### Added

- **启动时核对一次图库（可选设置）** —— 新增设置项 `reconcileOnStartup`（默认关闭，旧 `settings.json` 缺少该字段时保持原行为）。打开后在实时监听开启时于启动后台登记一次覆盖全部监听根的对账，捕获应用未运行期间发生的变化；实时监听关闭时该项置灰。`src-tauri/src/state.rs`、`src-tauri/src/commands/settings.rs`、`src/components/settings/sections/ImportSection.tsx`、`src/types/filters.ts`
- **扫描可取消** —— 状态栏扫描进度旁新增「取消」按钮；后端在批次之间协作式检查取消，已入库部分保留，未读完的部分不做缺失判定，移出文件夹与退出应用时也会取消对应扫描。`src-tauri/src/commands/scan.rs`、`src-tauri/src/state.rs`、`src/components/layout/StatusBar.tsx`
- **监听根看护与丢失事件恢复** —— 每 15 秒检查监听根：离线/未挂载目录回来后重新注册并对账，消失时注销；Windows 通过不会被写满的内核变化通知与事件计数交叉核对，发现事件丢失时先注销再重新注册该根并对账；每 5 分钟执行一次被动 WAL checkpoint。`src-tauri/src/scanner/supervisor.rs`、`src-tauri/src/scanner/watcher.rs`、`src-tauri/src/state.rs`
- **文件稳定等待与不可读路径上报** —— 读文件前等待稳定、读后再校验；写入中/不可读/读取中消失的文件不入库并逐个通过 `scan:error` 报告，遍历读不了的位置也上报且不参与缺失判定，避免暂时不可读目录下的照片被误标缺失。`src-tauri/src/scanner/settle.rs`、`src-tauri/src/scanner/sync.rs`、`src-tauri/src/scanner/walker.rs`、`src-tauri/src/scanner/differ.rs`、`src-tauri/src/commands/scan.rs`

#### Changed

- **监听事件先核实再落库** —— 事件仅视为「路径可能变了」：删除先确认磁盘状态，新增/修改走与磁盘比对的同步并等待稳定；处理失败的路径按指数退避重试；目录新增/删除/改名及整棵树移入触发对应对账；入口通道有界（32768 条）并在溢出处登记对账；`library:changed` 路径明细限制 2000 条并始终携带真实总数与扫描状态。`src-tauri/src/scanner/consumer.rs`、`src-tauri/src/scanner/watcher.rs`、`src-tauri/src/commands/scan.rs`、`src-tauri/src/state.rs`
- **扫描与元数据读取优化** —— 单个源文件只打开一次句柄（EXIF、尺寸、哈希共用），索引读取受共享读预算约束，JPEG 文件头一次读取同时得到 EXIF 与尺寸，长期未修改的文件跳过稳定等待，缺失检测分页读取并批量标记，监听提示并行读取。`src-tauri/src/scanner/source.rs`、`src-tauri/src/scanner/budget.rs`、`src-tauri/src/scanner/sync.rs`、`src-tauri/src/scanner/settle.rs`、`src-tauri/src/scanner/differ.rs`、`src-tauri/src/db/photo.rs`、`src-tauri/src/metadata/jpeg.rs`、`src-tauri/src/metadata/dimensions.rs`、`src-tauri/src/scanner/consumer.rs`
- **冷缓存淘汰移出缩略图缓存锁** —— 启动或缓存过大时的清理不再持有缓存锁阻塞缩略图请求。`src-tauri/src/thumbnail/cache.rs`、`src-tauri/src/thumbnail/pipeline.rs`

### 图片文字搜索

#### Added

- **本地 OCR 图片文字搜索** —— 新增基于 PP-OCRv6 small（ONNX Runtime，CPU）的本地文字识别：照片文字在后台索引后可直接搜索，搜索框支持「全部 / 文件信息 / 图片文字」范围切换并显示命中片段；OCR 默认关闭，首次启用可选择是否回填已有图库。`src-tauri/src/ocr/`、`src-tauri/src/commands/ocr.rs`、`src/components/common/SearchBox.tsx`、`src/components/settings/sections/OcrSection.tsx`
- **SQLite v8 与 FTS5 trigram** —— 新增 `photo_ocr` 状态表和 `photo_ocr_fts` 索引；3 个字符及以上的查询走 FTS，1–2 个字符回退 `instr()`，FTS 不可用时应用仍可启动。私密相册照片不会入队，所有 OCR 搜索复用既有的私密照片排除规则。`src-tauri/src/db/schema.rs`、`src-tauri/src/ocr/search.rs`
- **可恢复的后台索引队列** —— DB 驱动的低优先级队列（默认 1 个 worker），支持暂停/恢复、失败重试、重建与清除；相同 `file_hash` 的照片只识别一次，写回前重新校验内容哈希。`src-tauri/src/ocr/queue.rs`、`src-tauri/src/ocr/scheduler.rs`
- **模型下载与校验** —— 在内置清单中固定 Hugging Face 官方模型 revision 与 SHA-256，支持断点续传、原子安装与失败回滚；不接受任意模型地址。`src-tauri/src/ocr/models.rs`

#### Fixed

- **识别字典来源未校验** —— 模型下载只校验两个 ONNX 文件，识别字典来源 `inference.yml` 未做 SHA-256/大小校验；现在三个文件都按内置清单校验。`src-tauri/src/ocr/models.rs`
- **移除非维护的 YAML 依赖** —— 用纯 Rust 的 `yaml-rust2` 替换 `serde_yaml_ng`，消除 `unsafe-libyaml`（RUSTSEC-2024-0449）告警；字典解析兼容字符串、整数、实数与布尔标量。`src-tauri/Cargo.toml`、`src-tauri/src/ocr/models.rs`
- **图片文字建议不显示** —— 搜索下拉的可见性原先只看文件名/相机/标签三路建议，OCR 命中片段单独有结果时下拉不会出现；现在任一路有结果就显示，清除搜索时一并丢弃已加载的 OCR 建议。`src/components/common/SearchBox.tsx`
- **已安装模型内容未校验** —— `verify_installed` 只检查清单与文件大小，同大小替换模型可通过；现在按内置 SHA-256 流式校验 `det.onnx`/`rec.onnx`。`src-tauri/src/ocr/models.rs`
- **OCR 识别输入窄裁剪被拉伸** —— `rec_preprocess` 把小于 320 宽的裁剪直接横向拉伸到 320 而不是等比缩放后右侧补零；现在按 PaddleOCR 契约缩放补零，并提高 `OCR_ENGINE_ID` 使旧索引按新预处理重建。`src-tauri/src/ocr/preprocess.rs`、`src-tauri/src/ocr/mod.rs`

### 数据完整性

#### Fixed

- **永久删除失败留下孤儿原文件** —— `photos_purge` 与回收站自动清理先删数据库行再 best-effort 删原文件；现在每行在独立事务中删除记录并删除原文件，失败则回滚保留记录，批量结果按成功/失败分别返回。`src-tauri/src/db/photo.rs`、`src-tauri/src/commands/photo.rs`、`src-tauri/src/state.rs`
- **缩略图清理/缓存扫描跟随符号链接** —— 缩略图目录里的符号链接或联接点会被递归统计/删除/逐出；现在只处理真实目录与普通文件。`src-tauri/src/commands/settings.rs`、`src-tauri/src/thumbnail/cache.rs`
- **统计缓存与相册封面路径** —— 相册创建/删除/切换私密/照片增删后未失效 `search_stats` 缓存。现在相关命令后主动失效缓存。`src-tauri/src/commands/album.rs`
- **扫描/监听/批量查询边界** —— 扫描遍历关闭 `.ignore` 规则；`Stamp` 增加创建时间比对以识别同大小同 mtime 的文件替换；`wait_stable` 对临时 stat 错误重试而不是当成消失；自动清理删除时重新核对保留期并累积单行数据库错误；`get_batch`/`ensure_photos_access` 分批查询并为导出 ID 数设上限；`library_get_sync_state` 在单读事务中取一致快照。`src-tauri/src/scanner/walker.rs`、`src-tauri/src/scanner/settle.rs`、`src-tauri/src/db/photo.rs`、`src-tauri/src/auth/access.rs`、`src-tauri/src/db/repositories/photo.rs`、`src-tauri/src/commands/export.rs`、`src-tauri/src/commands/library.rs`
- **设置文件写入被截断** —— `settings.json` 改为同目录临时文件写完再 rename，崩溃或磁盘写满不会留下截断配置。`src-tauri/src/state.rs`
- **依赖库日志不可见** —— 把 `log` 记录桥接到 `tracing`，`notify` 等依赖库的告警进入应用日志（默认 warn 及以上）。`src-tauri/src/log_bridge.rs`、`src-tauri/src/lib.rs`

### 界面与交互

#### Fixed

- **瀑布流切换视图复用旧布局** —— 不同视图的新集合 `epoch` 都从 1 开始，切换视图时沿用上一视图几何；现在同时按集合 key 触发重建。`src/features/library/hooks/useWaterfallLayout.ts`
- **切换私密相册复用解锁状态** —— 从一个已解锁私密相册切换到另一个缓存相册时组件实例被复用；现在按 `albumId` 重新挂载并在卸载时复位解锁标记。`src/components/layout/AppShell.tsx`、`src/components/album/PrivateAlbum.tsx`
- **全局 Space 劫持按钮、瀑布流格子无法键盘/拖拽操作** —— 焦点在控件上时 Space 被全局快捷键阻止；瀑布流格子缺少 `data-photo-id` 与键盘处理。现在控件上的 Space/Enter 交给控件自己，瀑布流补齐语义、焦点与键盘操作。`src/hooks/useKeyboard.ts`、`src/features/library/grid/WaterfallGridV2.tsx`
- **封面选择器缩略图与头像缓存失效** —— 封面选择器把磁盘路径传给能力 URL 转换得到空值，更新后把原始路径写入缓存；现在使用缩略图能力 URL 并刷新相册查询。`src/components/album/CoverPicker.tsx`
- **模态框焦点与键盘、锁定提示、Ctrl+滚轮误改密度** —— 设置、标签编辑、封面选择、新建私密相册、移除文件夹对话框补焦点陷阱/Escape/对话框语义；标签颜色可用键盘选择；`TOO_MANY_ATTEMPTS` 显示锁定提示；预览中的 Ctrl+滚轮不再改网格密度；删除/恢复/撤销后补齐相册/文件夹/统计/标签缓存失效。`src/components/settings/**`、`src/components/common/TagEditor.tsx`、`src/components/album/**`、`src/components/layout/Toolbar.tsx`、`src/components/grid/**`、`src/components/preview/PreviewToolbar.tsx`、`src/components/trash/TrashView.tsx`、`src/hooks/useKeyboard.ts`

### 发布流程与构建

#### Changed

- **依赖升级** —— Tauri 2.13.1（修复 Windows release 构建在注册大量命令时的栈溢出、后台线程窗口列表死锁、MSI 注册表位置问题，移除冗余依赖）、tauri-action 1.0.1（修复多平台矩阵并发上传 `latest.json` 互相覆盖与重试）、Sharp 0.35.6；依赖审计覆盖 sidecar 并在 Sharp 升级后恢复阻断。`src-tauri/Cargo.lock`、`.github/workflows/release.yml`、`.github/dependabot.yml`、`sidecar/package.json`

#### Fixed

- **发布演练向任意分支暴露签名私钥** —— `release-rehearsal.yml` 现在只允许 `refs/heads/main`，否则在 preflight 失败且不启动构建。`.github/workflows/release-rehearsal.yml`
- **发布构建 checkout 可移动 tag** —— 改为按 `github.sha` 检出已校验提交，并在 preflight 校验 tag 提交位于 `main` 历史。`.github/workflows/release.yml`
- **macOS 发布构建缺少编译器运行时符号** —— `ort-sys` 预编译 ONNX Runtime 的 CoreML 目标文件引用 `___isPlatformVersionAtLeast`，开启 LTO 后 Rust 标准库弱符号被裁剪；macOS 构建脚本显式链接 `libclang_rt.osx.a` 提供该符号。`src-tauri/build.rs`
- **macOS 发布构建 runner 排队被取消** —— `macos-26` 托管 runner 在容量受限时会排队 15 分钟后被取消；发行与演练矩阵改用同为 Apple Silicon 的 `macos-15`。`.github/workflows/release.yml`、`.github/workflows/release-rehearsal.yml`
- **版本政策同值绕过 / sidecar 未纳入 Dependabot / `bundle.js --all` 覆盖运行时 / OCR 声明未打包** —— `version:set` 对非已发布 tag 的同值版本也执行政策校验；Dependabot 增加 `/sidecar`；打包脚本在全部目标前只清理一次运行时目录；安装包资源加入 OCR 声明与 Apache-2.0 全文。`scripts/version.mjs`、`.github/dependabot.yml`、`sidecar/scripts/bundle.js`、`src-tauri/tauri.conf.json`

### 测试与工具

#### Added

- **OCR 实机验证脚本** —— `scripts/deskdive-*.py`、`scripts/ui-*.ps1` 用 DeskDive 与本机窗口 API 驱动真实应用：导入文件夹、搜索、预览、私密排除。产物写入 `out/`（已忽略）。

## [0.7.3] — 2026-12-10

### 应用内更新

#### Fixed

- **更新包下载反复失败** —— `latest.json` 的平台下载地址原先指向 `api.github.com` 的资产端点，该端点对未认证请求按 IP 限流（60 次/小时）；更新客户端不带令牌，重试几次后只能收到 403，界面显示「下载失败」。现在发布前把清单改写为 `https://github.com/<repo>/releases/download/<tag>/<file>` 的稳定下载地址并回写 Draft，客户端不再经过 API 端点。`scripts/updater-manifest.mjs`、`.github/workflows/release.yml`
- **下载中断后只能手动重试** —— 下载阶段因网络中断失败时自动重试两次（间隔 2s / 5s）；403 / 429 归类为更新源不可用，不做无效重试。`src/services/updater.ts`

## [0.7.2] — 2026-12-09

### 安全与访问控制

#### Added

- **照片改用能力令牌协议加载** —— 照片与缩略图原本通过 `asset:` 协议按文件路径读取，为此必须把整个图库根目录递归授权给渲染进程，私密相册的照片因此可以绕过命令层令牌被直接读出。现在改用 `la-photo://` 自定义协议：URL 里只有绑定照片 ID、资源类型与过期时间的不可猜测令牌，真实路径只在协议处理器内部由数据库解析，私密照片每次请求都重新校验会话；`asset_scope` 随之删除，图库目录不再出现在 asset scope 中。`src-tauri/src/photo_asset.rs`、`src-tauri/src/commands/thumbnail.rs`、`src-tauri/src/lib.rs`
- **导入路径需要一次性凭证** —— `import_scan` 原本直接信任渲染进程传入的路径字符串。现在选择动作在 Rust 侧完成：弹出原生文件夹对话框，`canonicalize` 后签发一次性、120 秒、绑定该路径的凭证，新路径必须消费匹配凭证才能扫描；已在监听列表中的路径允许免凭证增量重扫。`src-tauri/src/folder_grant.rs`、`src-tauri/src/commands/scan.rs`
- **私密相册锁定状态跨重启保留** —— 失败计数与锁定截止时间写入 `private_album_lockout` 表（绝对 Unix 秒），重启后不再清零；同一相册的并发密码验证在按相册的互斥锁内串行，不同相册互不影响。`src-tauri/src/auth/lockout.rs`、`src-tauri/src/db/schema.rs`、`src-tauri/src/commands/album.rs`

#### Fixed

- **撤销绕过私密相册授权** —— `undo_last` 原先不校验会话令牌，任何人在解锁者操作后按 Ctrl+Z 即可把照片移出私密相册，并在提示中看到私密照片/相册 ID；现在按撤销动作校验受影响照片与相册，无令牌时拒绝执行并保留撤销记录。`src-tauri/src/auth/access.rs`、`src-tauri/src/commands/undo.rs`
- **公开相册可用私密照片作封面** —— 封面 ID 可以是任意照片，从而绕过密码读到私密缩略图；现在封面必须是本相册成员，公开相册不能选用私密照片，自动封面也只从公开照片中挑选。`src-tauri/src/commands/album.rs`、`src-tauri/src/db/album.rs`
- **私密相册照片数量泄漏** —— 全量相册列表把私密相册的精确照片数返回给未解锁调用方；现在与 `albums_get` 一致地脱敏为 0。`src-tauri/src/commands/album.rs`
- **移除文件夹会误删私密照片** —— 移除被监听文件夹（连同照片）没有令牌校验，会把私密照片移入回收站并在保留期后被永久删除；现在跳过属于私密相册的照片。`src-tauri/src/db/photo.rs`、`src-tauri/src/commands/scan.rs`
- **开发日志泄漏会话令牌** —— IPC 调试日志会打印 `sessionToken`、`album_check_token` 参数与 `album_verify_password` 返回的令牌；现在统一打码。`src/services/tauriIpc.ts`

### 数据完整性

#### Fixed

- **哈希失败写入伪造 ID** —— 扫描新文件时哈希失败会写入随机 UUID，永远无法命中或清理；现在留空（缩略图管线跳过），后续扫描可重新计算。更新路径同样回退到旧哈希，避免把有效哈希覆盖成空串并清掉缩略图。`src-tauri/src/commands/scan.rs`
- **文件改名后索引不更新** —— 监听器丢弃 rename 事件，旧路径记录残留、新路径不入库；现在处理 Both/From/To 三种重命名模式。`src-tauri/src/scanner/watcher.rs`
- **文件重新出现不复活** —— 磁盘暂时离线被标记缺失的照片，在文件回来后仍不可见；现在监听器检测到并重新激活。`src-tauri/src/state.rs`、`src-tauri/src/db/photo.rs`
- **撤销失败即丢失** —— 撤销应用失败时记录已被弹出，一次数据库抖动就永久失去撤销机会；现在失败后写回日志，且弹出改为单条 `DELETE ... RETURNING` 保证原子。`src-tauri/src/commands/undo.rs`、`src-tauri/src/db/repositories/undo.rs`
- **迁移备份缺 WAL 数据** —— WAL 模式下已提交但未 checkpoint 的数据不在备份文件里；迁移前先 `wal_checkpoint(FULL)`。`src-tauri/src/db/schema.rs`
- **部分更新先写后报错** —— `photos_update` 先写收藏再校验评分，失败时状态已被部分修改；现在先整体校验。`src-tauri/src/commands/photo.rs`
- **嵌套目录缺失检测不到** —— `find_missing` 只按 `folder_path` 精确匹配，父目录重扫永远看不到嵌套子目录的照片；改为先按祖先/后代路径粗筛，再用路径组件比较确认（`/Photos/A` 不会匹配 `/Photos/AB`）。`src-tauri/src/db/photo.rs`
- **回收站清理可能误删** —— 删除资格写进最终 `DELETE` 的 `WHERE`（`is_deleted = 1` 且 `deleted_at` 非空），并用 `RETURNING` 只清理确实被删除的行对应的磁盘文件；回收站列表与计数同样排除监听器标记缺失的行。`src-tauri/src/db/photo.rs`
- **缩略图写入可能留下截断文件** —— 改为同目录临时文件 + rename 的原子写入，崩溃或磁盘写满不会再留下被截断的 `.webp` 被当成有效缩略图；缩略图计数查询失败时按「仍被引用」处理，避免误删共享缩略图。`src-tauri/src/thumbnail/pipeline.rs`
- **sidecar 挂起会永久阻塞** —— `read_line` 没有超时，子进程挂起时请求线程永久阻塞；改为独立读线程 + `recv_timeout`（120 秒），超时或断连时杀掉子进程并返回可重试错误。在途任务数限制为 worker 数，后到的高优先级任务不再排在整批低优先级任务之后。`src-tauri/src/thumbnail/sidecar.rs`、`src-tauri/src/thumbnail/pipeline.rs`

### 界面与交互

#### Added

- **对话框焦点陷阱** —— 新增 `useFocusTrap` 并接入四个对话框：Tab 循环、打开时聚焦、关闭后把焦点还给打开前的元素。`src/hooks/useFocusTrap.ts`、`src/components/common/ConfirmDialog.tsx`

#### Fixed

- **键盘无法到达侧边栏条目** —— 相册与文件夹行是纯 `div`，键盘无法到达也无法激活；现在加上 `role="button"`、`tabIndex`、`aria-current` 与 Enter/Space 处理。同时补齐导出对话框与封面选择器的 `role="dialog"`、`aria-modal`、`aria-labelledby`，并移除 7 处内联 `outline: 'none'`，让全局 `:focus-visible` 焦点环重新生效。`src/components/layout/Sidebar.tsx`、`src/components/album/`、`src/components/grid/ExportDialog.tsx`
- **网格语义与暗色对比度** —— 网格与瀑布流补上 `grid`/`gridcell` 语义与 `aria-label`/`selected`/`current`，右键菜单支持方向键与 Shift+F10；状态栏进度条带 `progressbar` 语义，并按 25% 台阶节流 `aria-live` 播报。暗色主题的 secondary/tertiary/placeholder 提高到 4.5:1 以上，新增对比度测试防止回退。`src/components/common/ContextMenu.tsx`、`src/components/grid/GridItem.tsx`、`src/styles/tokens.css`
- **查询失败时界面像「没有照片」** —— 网格会落到空态或无限骨架屏；现在新增错误态与重试入口，已有内容时保留画面不清空。`src/components/grid/GridErrorState.tsx`、`src/features/library/grid/VirtualPhotoGrid.tsx`
- **删除/恢复后侧边栏统计不刷新** —— 删除、恢复、清空后侧边栏统计、文件夹计数与同步状态现在会同步更新；回收站批量操作部分失败不再留下幽灵条目；`collectionStore.removeIds` 按实际命中数扣减 total；主题不再在设置加载完成前把默认值写回磁盘。`src/components/trash/TrashView.tsx`、`src/stores/collectionStore.ts`、`src/hooks/useTheme.ts`
- **标签视图空提示与实际查询不一致** —— 空态提示改为与标签查询使用同一份计数来源。`src/features/library/hooks/useViewContentHint.ts`
- **空态插画没有居中** —— 空态圆形底板中的图案整体偏上，视觉重心失衡；改为几何居中的简约照片图案，并补充几何回归测试。`src/components/grid/GridEmptyState.tsx`
- **空视图闪骨架屏** —— 首次进入没有照片的视图时会先播放一小段骨架屏动画；现在用视图计数提前判断空/非空，空视图直接显示空态，只有已知有照片的视图才播放骨架屏。`src/features/library/grid/gridState.ts`、`src/features/library/hooks/useViewContentHint.ts`
- **空视图仍可进入批量选择** —— 当前视图没有照片时禁用「选择」按钮、忽略 Ctrl+A，并在视图变空时自动退出选择模式。`src/components/layout/Toolbar.tsx`、`src/hooks/useKeyboard.ts`、`src/components/grid/BatchActionBar.tsx`
- **点击遮罩误关设置与对话框** —— 设置、标签编辑、封面选择、新建相册、导出、确认框等模态框不再因为点击遮罩而关闭，减少误触导致的操作丢失。`src/components/settings/SettingsPage.tsx`、`src/components/common/`、`src/components/album/`
- **侧边栏与工具栏、状态栏之间的缝隙** —— 侧边栏右侧的拖拽分隔条原本是一条 4px 宽、背景透明的布局列，透出应用背景色，把窗口切成互不相连的三块；改为不占布局宽度的绝对定位命中区后，侧边栏边框直接与内容区相接，拖拽调整宽度的能力保持不变。`src/components/layout/AppShell.tsx`
- **切换排序方向时闪骨架屏** —— 拍摄时间「从早到晚 / 从晚到早」切换会清空当前集合再重新加载，期间闪一帧骨架屏与空态；现在只在排序变化时沿用上一份照片，新顺序到达后原地重排，切视图或改筛选仍会重新加载。`src/features/library/hooks/usePhotoCollection.ts`

### 大图库性能

#### Changed

- **图库统计按 revision 缓存** —— `library_stats` 是 7 条全表聚合，10 万行图库上单次约 60–120 ms，而同一 revision 下结果不会变化；改为按 revision 缓存，计算在锁外执行，迟到的旧结果不会覆盖新缓存。新增 `photos_resolve_paths` 批量把路径解析成照片 ID，供局部刷新使用。`src-tauri/src/db/stats_cache.rs`、`src-tauri/src/commands/photo.rs`
- **文件名排序走复合索引** —— `ORDER BY`、游标比较与索引三处统一使用 `file_name COLLATE NOCASE`，保留 `id` 作为稳定次级键，keyset 分页不会因同名文件重复或漏项；`EXPLAIN QUERY PLAN` 断言不再出现 `TEMP B-TREE`。`src-tauri/src/db/photo.rs`、`src-tauri/tests/data_integrity_test.rs`
- **翻页不再重复统计** —— 前端只读取首页的 `total`，但每次翻页都会重新执行 `COUNT(*)`；现在 cursor 存在时跳过统计。私密相册排除改用走索引的 `EXISTS` 先判断有无私密相册，绝大多数图库直接省掉这个条件。`src-tauri/src/db/photo.rs`、`src-tauri/src/db/search.rs`
- **实体存储改用可变 Map** —— `photoEntityStore` 每次 mutation 都展开整个键集合，10 万实体下 patch 84 ms、连续 100 次 8.1 秒；改为 `Map` 就地增删改，整体变化信号交给 `version` 计数器，实体对象本身仍不可变。`src/stores/photoEntityStore.ts`
- **文件变化改为合并窗口与局部刷新** —— `library:changed` 在 200 ms 窗口内合并，窗口结束时解析一次路径：删除直接移除实体，修改只失效该照片详情，新增才让当前视图重取首页；路径数超限、解析失败或检测到 revision 缺口时退回整表刷新。`src/data/events/eventRouter.ts`

### 设置

#### Added

- **性能设置可配置** —— 缩略图工作线程数（下次启动生效）、滚动预加载、启动时补全缩略图。`src/components/settings/sections/PerformanceSection.tsx`、`src-tauri/src/state.rs`、`src-tauri/src/lib.rs`
- **存储清理策略可配置** —— 回收站保留期（7–90 天）与缩略图缓存上限（1–20 GB）；缓存上限调低后立即按 LRU 清理。`src/components/settings/sections/StorageSection.tsx`、`src-tauri/src/db/photo.rs`、`src-tauri/src/thumbnail/cache.rs`
- **删除前确认开关** —— 可将照片移入回收站前是否弹出确认框；永久删除始终确认。`src/components/settings/sections/GeneralSection.tsx`、`src/components/grid/PhotoGrid.tsx`
- **文件监听开关** —— 可在导入设置中关闭实时监听，关闭后仍可手动重新扫描；无需重启即可切换。`src/components/settings/sections/ImportSection.tsx`、`src-tauri/src/commands/settings.rs`

#### Changed

- **设置面板重组** —— 主题移入外观分区，与布局、密度、侧边栏宽度聚合；删除性能面板中的线程优先级、连接池、缓存实现等纯展示技术项；导入面板的扫描说明合并为监听文件夹下的提示；存储面板保留照片库统计。`src/components/settings/`
- **侧边栏宽度与默认布局真正持久化** —— 启动时恢复侧边栏宽度；网格/瀑布流切换会保存为默认布局，重新启动后保持。`src/hooks/useTheme.ts`、`src/stores/layoutStore.ts`、`src/components/layout/AppShell.tsx`
- **设置读写串行化** —— 设置更新接收的是部分补丁而非完整配置，逐字段夹取范围并忽略非法枚举与未知字段；读写由同一把锁串行化，快速连续修改不会互相覆盖。`src-tauri/src/commands/settings.rs`、`src-tauri/src/state.rs`
- **缩略图缓存大小统计与清理** —— 缩略图按哈希分桶存放，`storage_get_info` 原先只扫顶层目录、统计永远是 0；改为递归统计，并补一个断言分桶目录被计入的单元测试。清空缓存改由系统级对话框二次确认，删除过程记录失败数量，不再把「一个都没删掉」当成成功返回。`src-tauri/src/commands/settings.rs`

### 发行与工程

#### Changed

- **版本递增改为小步 Patch，并由脚本与 CI 强制** —— 0.x 阶段 Patch 成为常规发行单位，新功能、修复、性能、安全、重构都走 Patch；Minor 必须是 `version-policy.json` 中精确授权的产品里程碑；`0.x → 1.0.0` 需要 `kind: "stable"` 授权；1.x 起恢复严格 SemVer。任何阶段都拒绝跳号，候选版本必须是最近已占用 Tag 的合法直接后继，版本按整数比较（`0.7.10 > 0.7.9`）。规则集中在 `scripts/version-policy.mjs` 与 `scripts/release-policy.mjs`，本地命令、发行预检、发行演练和 Tag 触发的 workflow 共用同一套判断。`scripts/`、`version-policy.json`、`docs/RELEASE.md`
- **发行演练与依赖审计分流** —— 新增不创建 Tag / Release 的三平台构建演练，Tag 前必须在拟发布 commit 上跑通；依赖审计从每次 push 移到锁文件变化与每日定时，避免外部 advisory 数据库让无关推送随机变红。`.github/workflows/release-rehearsal.yml`、`.github/workflows/audit.yml`

## [0.7.1] — 2026-12-05

> 注：**0.7.0 未发布** —— Linux AppImage 在 linuxdeploy 依赖扫描阶段失败（找不到 Sharp 内置的 `libvips-cpp.so`），未产出任何资产；本版本内容与 0.7.0 相同，仅修复 Linux AppImage 打包。

### Linux AppImage 打包修复

#### Fixed

- **linuxdeploy 找不到 Sharp 内置的 libvips** —— AppImage 打包会遍历 AppDir 中的 ELF，`sharp` 自带的 `libvips-cpp.so` 不在动态链接器搜索路径中，导致 linuxdeploy 失败而 deb/rpm 正常。构建 Linux 包时把 `src-tauri/binaries/sharp/vendor/lib` 加入 `LD_LIBRARY_PATH`，让依赖扫描能解析并部署该库。`.github/workflows/release.yml`

## [0.7.0] — 2026-12-05

### HEIC / 相机 RAW 与大图预览

#### Added

- **HEIC/HEIF 解码与预览** —— Sharp sidecar 负责解码 HEIC/HEIF，网格与预览不再把这类照片显示为占位图；同时保留完整宽高比，避免裁切。`sidecar/`、`src-tauri/src/thumbnail/sidecar.rs`、`src-tauri/src/thumbnail/pipeline.rs`
- **相机 RAW 内嵌预览** —— CR2/CR3/NEF/ARW/DNG/ORF/RW2/RAF 先从容器中提取内嵌 JPEG 生成 S/M 缩略图，L/XL 再按需解析，导入后网格不会长时间空白。`src-tauri/src/thumbnail/raw_preview.rs`
- **XL 高清预览** —— 放大查看 HEIC/RAW 等 WebView 无法直接解码的格式时，按需生成 XL 预览并渐进替换低分辨率图源。`src-tauri/src/commands/thumbnail.rs`、`src/features/library/preview/previewSource.ts`、`src/components/preview/PreviewImage.tsx`
- **HEIC/AVIF 格式标准化** —— 扫描与元数据层统一识别 `heic` / `avif`，避免导出和预览走错处理分支。`src-tauri/src/metadata/exif.rs`、`src-tauri/src/scanner/mod.rs`

#### Fixed

- **安装包缺少 Sharp 运行库** —— Sharp 的版本化 vendor 库与 sidecar 一起打包，安装版不再因找不到运行库而无法生成 HEIC/RAW 缩略图。`sidecar/scripts/bundle.js`、`src-tauri/tauri.conf.json`、`src-tauri/src/thumbnail/sidecar.rs`
- **RAW 与 sidecar 队列互相阻塞** —— 拆分快速、RAW、sidecar 三条队列，HEIC/RAW 大批量导入不会拖住普通 JPEG 的缩略图。`src-tauri/src/thumbnail/pipeline.rs`
- **扫描后待生成缩略图未入队** —— 扫描完成会重新入队缺失缩略图，重启后也能补齐。`src-tauri/src/state.rs`

### 大图库性能与视图层

#### Added

- **统一照片集合与视图数据流** —— 视图通过归一化集合读取照片与顺序，扫描、筛选和分页只更新对应实体，不再依赖全量列表订阅。`src/stores/collectionStore.ts`、`src/data/`、`src/features/library/`
- **后台瀑布流布局** —— 大图库的瀑布流布局在 Worker 中计算，主线程只负责绘制，减少滚动与筛选时的掉帧。`src/features/library/grid/WaterfallGridV2.tsx`
- **视口附近缩略图预取** —— 瀑布流按视口中心优先级提前加载缩略图，快速滚动时更少出现空白格子。`src/services/thumbnail/ThumbnailScheduler.ts`
- **预览控制器状态机** —— 预览的打开、切图、缩放、关闭与边界行为统一由控制器管理，胶片条、键盘和工具栏共享同一份状态。`src/features/library/preview/`
- **标签搜索分页** —— 标签数量较多时按页加载，侧边栏与标签筛选不再一次渲染全部标签。`src/components/layout/TagFilterPanel.tsx`
- **大图库性能基线** —— 增加 1 万、5 万、10 万张照片的网格与滚动基准，以及缩略图生成延迟基准。`tests/e2e/performance.spec.ts`、`tests/bench/`

#### Changed

- **原图延迟加载** —— 普通格式打开预览时先显示已缓存的缩略图，只有放大超过适配尺寸后才读取原图；HEIC/RAW 直接使用生成的预览。`src/features/library/preview/previewSource.ts`、`src/components/preview/PreviewImage.tsx`
- **网格交互统一** —— 固定网格与瀑布流复用同一套点击、长按、拖拽框选和右键菜单逻辑；键盘导航按集合顺序取 ID。`src/features/library/grid/usePhotoInteraction.ts`、`src/features/library/grid/usePhotoContextMenu.ts`
- **移除旧数据层与视图兼容层** —— 删除 `photoStore`、旧预览 store、旧网格实现与缩略图兼容层，减少重复状态和隐式更新。`src/stores/photoStore.ts`、`src/stores/previewStore.ts`、`src/services/thumbnailLoader.ts`

### 私密相册与访问控制

#### Added

- **服务端令牌校验** —— 按照片 ID 读取、修改、收藏、删除、恢复、清除、标签与缩略图路径等命令都会校验绑定相册的会话令牌，不再只依赖界面隐藏。`src-tauri/src/auth/access.rs`、`src-tauri/src/commands/photo.rs`、`src-tauri/src/commands/album.rs`
- **锁定元数据遮蔽** —— 未解锁的私密相册不再返回描述、封面和照片数量。`src-tauri/src/commands/album.rs`
- **私密相册密码对话框** —— 网格右键菜单向私密相册添加照片时直接弹出密码框，token 过期可重试，不必转到批量操作栏。`src/components/album/PrivateAlbumAddDialog.tsx`、`src/stores/privateAlbumAddStore.ts`
- **生产内容安全策略** —— 正式版启用 CSP，限制脚本、样式、图片与连接来源。`src-tauri/tauri.conf.json`
- **asset 协议按图库授权** —— 启动时从数据库重建允许目录（缩略图、监听文件夹、照片父目录），图库外文件返回 403；新增图库根目录时即时授权。`src-tauri/src/asset_scope.rs`、`src-tauri/src/lib.rs`

#### Fixed

- **私密照片通过搜索/统计泄露** —— 全局搜索、搜索建议、统计数字、文件夹计数与公开相册成员查询统一排除私密相册照片。`src-tauri/src/db/search.rs`、`src-tauri/src/commands/scan.rs`、`src-tauri/src/db/album.rs`
- **私密相册创建/解锁流程与密码规则不一致** —— 前端改为普通密码框，创建时校验至少 8 位 ASCII 字母或数字，解锁与创建共用同一规则。`src/components/album/PrivateAlbum.tsx`、`src/components/album/privatePassword.ts`
- **公开相册暴露私密照片** —— 同一张照片同时属于公开相册与私密相册时，公开相册列表、封面与计数不再显示它。`src-tauri/src/db/album.rs`

### 扫描、缩略图与回收站

#### Changed

- **内容哈希确认的增量扫描** —— 文件大小与修改时间未变且哈希一致时跳过元数据重建，大图库重复扫描明显加快。`src-tauri/src/scanner/differ.rs`、`src-tauri/src/scanner/walker.rs`
- **缺失文件与主动删除分离** —— 扫描中暂时找不到的文件标记为缺失，重新出现自动恢复；只有用户主动删除的照片进入 30 天回收站清理。`src-tauri/src/commands/scan.rs`、`src-tauri/src/db/photo.rs`
- **内容变化后重新生成缩略图** —— watcher 检测到文件内容变化时清空旧缩略图并重新入队，不再继续显示旧图。`src-tauri/src/state.rs`

#### Fixed

- **缩略图缓存误删新文件** —— 重建使用量后不再淘汰刚插入的缩略图；缓存损坏时按磁盘文件重建。`src-tauri/src/thumbnail/cache.rs`
- **懒更新覆盖其他尺寸** —— 补齐某一尺寸缩略图时使用 `COALESCE`，不会把其他尺寸的路径置空。`src-tauri/src/db/photo.rs`
- **竖拍照片缩略图横躺** —— 原生图片与 RAW 内嵌预览都会应用 EXIF Orientation。`src-tauri/src/thumbnail/encoder.rs`、`src-tauri/src/thumbnail/raw_preview.rs`
- **清除缩略图只删顶层文件** —— 递归删除哈希分桶，设置页「清除缩略图缓存」释放完整空间。`src-tauri/src/commands/settings.rs`
- **回收站批量操作只处理当前页/超过 1000 张失败** —— 全选跨页读取完整 ID 列表，恢复、永久清除与数据清除按 1000 条分批执行。`src/components/trash/TrashView.tsx`
- **设置页快速连续修改丢失** —— 待保存修改合并后按顺序串行提交，卸载前提交最后一次修改。`src/components/settings/SettingsPage.tsx`
- **撤销后界面不刷新** —— 撤销命令推进图库 revision 并发出 `library:changed`，照片、相册、标签与统计同步刷新。`src-tauri/src/commands/undo.rs`、`src/hooks/useKeyboard.ts`
- **瀑布流拖拽/长按与右键菜单缺失** —— 瀑布流复用网格交互 hook，补齐框选、长按与右键操作。`src/features/library/grid/WaterfallGridV2.tsx`
- **扫描完成提示打断浏览** —— 扫描 toast 不再抢焦点或遮挡当前浏览。`src/data/events/eventRouter.ts`

### 构建、依赖与文档

#### Changed

- **Rust 依赖审计清理** —— 更新 `bitstream-io`、`pin-project-lite`、`rand`、`chacha20`，关闭未使用的原生 AVIF 编码特性，`cargo audit` 从 8 条告警降至 1 条（剩余 `chrono` 由 RAW 解析库引入，已在 `SECURITY.md` 说明）。
- **前端工具链更新** —— Tailwind CSS 4.3.5、React 类型 19.3、TypeScript ESLint 8.74；`minimatch` override 升至 11.0.10，修复 `GHSA-3924-r96c-gp9w`。
- **CI 与发行流程** —— 修复干净 checkout 缺少 Sharp 资源占位目录导致的构建失败；发行预检与资产校验继续覆盖三平台更新包、签名和 `latest.json`。
- **文档** —— 更新视图层、增量扫描、HEIC/RAW 预处理、私密相册授权与发行流程说明。

## [0.6.1] — 2026-12-03

> 注：**0.6.0 未发布** —— 发行构建在 Tauri 版本检查阶段失败（`tauri-plugin-dialog` 2.9.0 与 `@tauri-apps/plugin-dialog` 2.7.1 次版本不一致），未产出任何资产；本版本内容与 0.6.0 相同，仅修正该依赖不一致。

### 修复发行构建

#### Fixed

- **`tauri build` 因 Tauri 插件版本不一致而直接退出** —— Rust 侧 `tauri-plugin-dialog` 已解析到 2.9.0，而 JS 侧仍锁在 2.7.1；Tauri CLI 要求同一插件的 crate 与 JS 包处于同一 major/minor，构建在版本检查阶段即失败。将 `@tauri-apps/plugin-dialog` 对齐到 `^2.9.0`。`package.json`、`pnpm-lock.yaml`

## [0.6.0] — 2026-12-03

### 应用内更新

#### Added

- **真实的检查 / 下载 / 安装 / 重启流程** —— 关于页不再用 `setTimeout` 模拟；调用 `tauri-plugin-updater` 读取 GitHub Releases 的签名清单，下载进度来自真实事件（无 Content-Length 时只显示已下载字节数），安装完成后由用户确认重启。`src/services/updater.ts`、`src/hooks/useUpdater.ts`、`src/components/settings/sections/AboutSection.tsx`、`src/locales/zh-CN.ts`
- **签名与发布资产** —— 启用 `bundle.createUpdaterArtifacts`，客户端内置 minisign 公钥；Release 注入签名密钥，`updaterJsonPreferNsis: true` 保证 Windows 走 NSIS；verify 作业校验三平台更新包、`.sig` 与 `latest.json` 的版本 / URL / 签名。`src-tauri/tauri.conf.json`、`src-tauri/Cargo.toml`、`src-tauri/src/lib.rs`、`src-tauri/capabilities/default.json`、`.github/workflows/release.yml`
- **测试** —— 更新服务状态流 / 进度 / 错误归类 / 并发保护，以及关于页的检查、新版本、空说明、进度、重启、错误恢复。`src/__tests__/services/updater.test.ts`、`src/__tests__/components/AboutSection.test.tsx`

#### Changed

- **Rust 最低版本提升到 1.90** —— `tauri-plugin-updater 2.14` 与 `tauri-plugin-process 2.4` 的最低 Rust 版本为 1.90。`src-tauri/Cargo.toml`、`README.md`
- **README 的离线表述** —— 除用户主动发起的更新检查外仍不联网；补充三平台更新边界（MSI / DEB / RPM 手动升级）。`README.md`
- **文档** —— 签名密钥生成、GitHub Secrets、更新资产与清单校验、密钥丢失 / 轮换。`docs/RELEASE.md`、`SECURITY.md`

### 发行矩阵移除 macOS Intel

#### Changed

- **不再为 macOS Intel（`x86_64-apple-darwin`）出安装包** — 保留 Windows x64 / macOS Apple Silicon / Linux x64。Intel macOS 已不在新系统更新的支持范围内，且它是矩阵里最慢的一个：本轮 `Build macOS Intel` 耗时 23m53s，`Build macOS ARM64` 为 11m23s。`.github/workflows/release.yml`、`docs/RELEASE.md`
- **资产校验改为逐平台校验存在性** — 原先用「资产总数 ≥ 4」判断「四个平台都报到了」，但单个平台可能有多个产物，该阈值既可能放过「其实只有一个平台成功」，也会在平台增删时失效。现在要求 Windows / macOS Apple Silicon / Linux 各自的产物名都出现。`.github/workflows/release.yml`
- **`sidecar/scripts/bundle.js` 保留 `mac_x64` 能力** — 只是发行矩阵不再调用它，本地手动构建 Intel 版仍可用。
- **三平台成为受校验的固定约定** — `scripts/release-platforms.mjs` + `pnpm release:preflight` 校验发行矩阵的平台集合：缺少任一保留平台、或重新引入 macOS Intel，预检直接失败；`scripts/release-platforms.test.mjs` 覆盖「齐全 / 缺平台 / 恢复 Intel」三种情形，并包含一条针对真实 `release.yml` 的契约断言。

### 发行说明版式约定

#### Changed

- **下载表格固定放在发行正文末尾，并去掉指向 Releases 页面的链接** —— 正文本身就显示在发行页面上，再放「前往 Releases 页面」的链接没有意义；表格放末尾则先读更新内容、再看下载。`pnpm release:preflight` 校验这两条（`scripts/release-notes.mjs` 的 `checkReleaseNotesFormat`，测试含对真实 `release_notes.md` 的契约断言）。`release_notes.md`、`docs/RELEASE.md`

### 移除未实现的导出占位

#### Removed

- **批处理栏的「导出」按钮占位** — 该按钮一直是 `disabled` + `TODO`（PRD M-11 v1.1 的占位），占着位置却点不动，只会让用户以为功能坏了。对**原地索引**的本地图库来说，「导出原件」等于复制用户文件夹里已经有的文件，系统资源管理器更顺手；应用真正缺的是「在资源管理器中显示」。「导出」若要做，应按**格式转换**定义（HEIC/RAW → JPEG/PNG，可选尺寸与质量），而不是复制原件。`src/components/grid/BatchActionBar.tsx`

### 导出为 JPEG/PNG + 在资源管理器中显示

#### Added

- **导出为 JPEG/PNG（HEIC/RAW 转码）** — 批处理栏选中照片后导出到指定文件夹。HEIC/RAW 这类系统打不开的格式由侧车转码；JPEG/PNG 且未指定尺寸/质量时直接复制（最快且无损）。可选格式（自动 / JPEG / PNG）、JPEG 质量与最长边；目标同名文件自动改名 `name (2).jpg`，**绝不覆盖**；单张失败不中断整批，结束时汇总成功/失败张数；每完成一张发 `export:progress`。`src-tauri/src/commands/export.rs`、`src-tauri/src/thumbnail/sidecar.rs`、`sidecar/handlers/export.js`、`src/components/grid/ExportDialog.tsx`、`src/components/grid/BatchActionBar.tsx`
- **「在资源管理器中显示」** — 照片右键菜单（单张时）与预览工具栏各一个入口，用系统文件管理器定位并选中该文件：Windows `explorer /select`、macOS `open -R`、Linux 打开所在目录。`src-tauri/src/commands/reveal.rs`、`src/components/grid/GridItem.tsx`、`src/components/preview/PreviewToolbar.tsx`
- **`docs/decisions/ADR-009-export-semantics.md`** — 导出语义决策：图库是原地索引，因此「导出」定义为**格式转换**而非复制原件；直拷与转码的分派规则、绝不覆盖、失败不中断。
- **侧车 smoke 覆盖 `export`** — 产物存在、可被 sharp 重读、`maxDim` 约束生效、异常入参返回 `ok:false` 且不留副作用文件；另有一条可选 HEIC fixture 用例（仓库暂无 HEIC 素材时打印 skip）。
- **E2E 覆盖两条 UI→IPC 链路** — 右键菜单发出的 `photos_reveal`（恰好一次、带 photoId），以及批处理栏 → 选项对话框发出的 `photos_export`（`destDir` / `format` / `quality` / `maxDim` / `photoIds` 与所选一致）。为此给共用打桩补上通用 `args` 记录、文件夹对话框与两条命令的响应。`tests/e2e/export-reveal.spec.ts`、`tests/e2e/support/tauriStub.ts`

## [0.5.1] — 2026-09-30

> 注：**0.5.0 未产出任何构建产物** —— 其发布流水线在 Full CI 关口失败（回归测试假失败），未创建 draft；本版本内容与 0.5.0 相同，仅修正该测试。

### 预览几何回归测试修正

#### Fixed

- **E2E「信息面板不改变照片几何」在 CI 上假失败** — 断言读的是 `boundingBox()`（含祖先 transform），而预览图在飞入动画期间正处于缩放中：实测同一元素 `getBoundingClientRect().width` 会从 700.6 → 1176.4 → 1199.99 才收敛到 1200，而 `offsetWidth` 全程恒为 1200。打开后等 250ms 在本地机器上已经落定，在更慢的 CI runner 上仍是动画尾帧，于是取到 1198.7 而失败（本地通过、CI 必现）。改为读布局几何（`offsetWidth/offsetHeight`）并给 2px 取整容差；并用「把面板改回占用 flex 行宽」的注入样式验证过：该断言仍能抓住真实回归（实测 delta 240 ≫ 2）。`tests/e2e/preview-animation.spec.ts`

## [0.5.0] — 2026-09-30

### 设置项生效性 + 发版流程自动化

#### Added

- **`scripts/release-notes.mjs`** — 发行说明（GitHub Release 正文的唯一来源）的版本号同步与校验：`version:set` / `version:bump` 会一并改写标题与 6 个下载文件名（只匹配这两类形状，正文里的历史版本引用不动），`version:check` 在二者不一致时直接失败。`scripts/release-notes.test.mjs` 覆盖替换、幂等、历史引用不改写与不一致报错（6 条）。
- **`tests/e2e/settings-behavior.spec.ts`** — 断言两个预览开关**真的改变行为**，而不是只断言设置页上有个开关。
- **E2E 共用 stub 支持覆盖 `settings_get`** — `installTauriStub(page, { settings: { … } })`。

#### Fixed

- **两个「死」设置项** — `previewOnDoubleClick` 与 `autoHidePreviewUI` 此前只存在于设置页与类型定义，网格与预览从未读取（点它没有任何效果）。现在前者决定单击 / 双击进入预览（固定网格与两种瀑布流都遵循），后者决定预览工具栏与胶片条是否在闲置 2 秒后自动隐藏；两者启动时从 AppSettings 初始化，设置页改动后即时生效。`src/stores/uiStore.ts`、`src/hooks/useTheme.ts`、`src/components/grid/GridItem.tsx`、`src/components/grid/WaterfallGrid.tsx`、`src/features/library/grid/WaterfallGridV2.tsx`、`src/components/preview/PreviewToolbar.tsx`、`src/components/settings/sections/GeneralSection.tsx`
- **双击打开预览会「闪一下就被关掉」** — 双击的第二下落在遮罩背板上会触发「点背板关闭」；现在忽略打开后 300ms 内的背板点击。`src/components/preview/PhotoPreview.tsx`、`src/stores/previewStore.ts`

### 预览共享元素飞入 / 飞出（ADR-007）

#### Added

- **预览飞入 / 飞出** — 从网格点开大图时，预览图从被点击的格子位置等比长大到适应窗口；关闭时反向飞回（仅限「从格子点开」的那张，左右切换过之后退化为淡出）。位移与缩放全部走 transform，符合「动画只用 transform/opacity」约定；源矩形是打开瞬间的快照，虚拟化卸载源格子也不会让飞行失效。`src/components/preview/PreviewImage.tsx`、`src/stores/previewStore.ts`
- **`docs/decisions/ADR-007-preview-shared-element-transition.md`** — 飞入/飞出契约：入口快照、方向判定（`direction === 0` 才算「来自格子」）、虚拟化兜底、减弱动效、帧级不变量，以及「与挂载时机无关」的关键帧实现约束。
- **`src/features/library/README.md`** — 标明 V2 视图层（13 文件 / 1923 行）状态：计划中、未接线、外部零引用，删除前需确认。
- **E2E 探针字段 `previewImgW`** — 逐帧记录预览图渲染宽度，用于断言飞入确实发生（起点明显小于终态，而不是直接出现在最终位置）。

#### Changed

- **预览遮罩合成：先测量后决定（不改动）** — 用一次性 rAF 帧间隔探针测得：空闲 60fps 干净，打开动画 p95 73.3ms（9 帧 >33ms），关闭 p95 70.9ms；**关掉 `backdrop-filter` 后 p95 降至 35.9ms**，但仍剩 5 帧 >33ms。结论与候选修法记入 `docs/decisions/ADR-008-preview-backdrop-compositing.md`：不以 headless 软件合成的数字改架构，待真机 GPU 复测后再决定是否拆分「静态模糊层 + 遮罩层」。
- **`previewStore.open()` 恢复 `rect` 参数** — 与 v0.4.4 删掉的死管道不是一回事：这次它被真正消费（飞入起点），入参来自格子 `getBoundingClientRect()` 的快照。

### 注释与文档整理

#### Changed

- **移除源码注释与 E2E 标题里的内部批次编号** — 这些标记对仓库读者没有意义，注释正文本身已说明代码在做什么；E2E 标题改为按行为命名（`内容区无闪烁` / `大图预览无闪烁` / `启动阶段`），CHANGELOG 段标题改为按内容命名。`src/**`、`tests/e2e/*.spec.ts`、`docs/decisions/ADR-007-*.md`

## [0.4.4] — 2026-09-29

### 预览相邻预取 / 测试基建 / 死代码清理

#### Added

- **预览相邻预取** — 打开大图预览后立即预取前后各一张的 `m` 缩略图与 `['photo', id]` 元数据：方向键连按时下一张已是完整画面，而不是「先放大一张缩略图再等原图」。`src/components/preview/PreviewImage.tsx`
- **`tests/e2e/support/tauriStub.ts`** — 共用的假 Tauri IPC 与逐帧探针。契约兜底：所有 `*_list` / `*_all` / `*_batch` 命令一律返回数组（组件里的 `= []` 默认值只对 `undefined` 生效，stub 返回 `null` 会崩进错误边界——曾让断言时好时坏并阻断过一次发行）；探针同时用 rAF 与 50ms 心跳采样，并统一记录「是否已崩进错误边界」。

#### Changed

- **三个 E2E spec 迁移到共用 stub** — `flicker` / `preview-animation` / `startup` 不再各写一份假 IPC，并新增「不得出现『界面渲染出错』」断言。`tests/e2e/*.spec.ts`
- **启动测试窗口放大** — `startup.spec.ts` 的列表查询延迟提到 1500ms，消除启动窗口的时序竞争。

#### Removed

- **previewStore 死代码** — `sourceRect` / `updateSourceRect` / `selectSourceRect`、`isLoadingOriginal` / `setLoadingOriginal`、`toggleFilmstrip`：仅存在于定义处、无任何读取方；`open()` 随之去掉 `rect` 参数，`GridItem` / `WaterfallGrid` / `WaterfallGridV2` / `useKeyboard` 里的取矩形与传参一并删除，`SourceRect` 类型（`types/layout.ts`）随之移除。
- **未使用的预览 CSS** — `.la-preview-backdrop`、`.la-preview-container`（无任何引用）。`src/styles/animations.css`

## [0.4.3] — 2026-09-29

> 注：**0.4.2 未发行** —— 该次运行的 Full CI 被启动回归 spec 的崩溃挡住，未走到构建阶段；标签留在原地，同样内容以 0.4.3 发行（本节的用户可见内容即 0.4.2 那一批）。

### 大图预览观感 + 缩略图缓存上限

#### Added

- **`src/services/thumbnail/ThumbnailScheduler.test.ts`** — 覆盖缓存命中、LRU 淘汰、`invalidate` 代际失效、`preload` 跳过、容量受控。
- **`tests/e2e/preview-animation.spec.ts`** — 预览逐帧回归：打开与方向键切换全程有图像（不闪骨架占位）；信息面板打开不改变照片几何（覆盖层判别式）；删除确认弹窗位于预览之上且可点击。
- **`MotionConfig reducedMotion="user"`** — 系统「减少动态效果」现在也能约束 framer-motion（此前全局 CSS 的 `prefers-reduced-motion` 只能管 CSS 动画，管不到 JS 动画）。
- **`tests/e2e/startup.spec.ts`** — 启动回归：列表数据到达前不闪「暂无相册 / 暂无标签」，到达后提示照常出现；首屏数据仍在途中时外壳已可交互（点击收藏即发出收藏查询）。帧采样同时使用 `requestAnimationFrame` 与 50ms 定时心跳：页面静止时 CI 合成器可能不再产生 rAF 帧，只靠 rAF 会漏采「数据到达之后」的窗口，让「不闪空态」的断言假通过；并加守卫断言要求采样确实覆盖该窗口。

#### Changed

- **逐张切换不再硬切** — 预览改为「缩略图底图 + 原图」双层交叉淡变：切换照片时网格里已缓存的 `s` 缩略图立即顶上，原图 `onLoad` 后淡入。原实现在同一个 `<img>` 上换 `src`，并用未纳入过渡的 `filter: brightness(0.92)` 提示占位，切换当帧跳变。`src/components/preview/PreviewImage.tsx`
- **占位几何与最终图像一致** — 骨架占位改用 `fitDim`，不再固定 3:2（换成 `<img>` 时会跳尺寸）。
- **切换照片的手势重置改到绘制前** — `useEffect` → `useLayoutEffect`：新照片不会再先按上一张的缩放/偏移绘制一帧。`src/hooks/usePreviewGesture.ts`
- **平移边界钳制生效** — 原图尺寸由图片层上抛给手势钩子（原先恒传 `null`，`clampOffset` 直接早退，照片可被拖出屏幕）。`src/components/preview/PreviewImage.tsx`
- **信息面板改为覆盖层** — 原为 flex 兄弟节点（`width:320px` + `flexShrink:0`），面板出现的第一帧就把照片挤窄（重排），250ms 后面板才滑到位；现在绝对定位覆盖，照片几何不变，滑动仍是纯 transform。`src/components/preview/ExifPanel.tsx`
- **切换动画更克制** — 位移 25% → 15%；去掉两张绝对定位图层之间的 `mode="popLayout"`（无效测量）。`src/components/preview/PreviewImage.tsx`
- **导航箭头让出面板宽度** — 信息面板打开时箭头左移，不再叠在面板边缘。`src/components/preview/PreviewImage.tsx`
- **快速「关闭 → 重开」不再有空白窗口** — 覆盖层 `AnimatePresence` 去掉 `mode="wait"`（wait 会等 0.22s 退出动画走完才挂载新的覆盖层）。`src/app/App.tsx`
- **侧边栏加载态不再误显示为空** — 相册与标签区块在查询 pending 期间不渲染「暂无相册 / 暂无标签」，避免首屏闪一下空态（实测未门控时，数据到达前会画出 ~24 帧空态，约 400ms）；数据到达后若确实为空，引导文案照常出现。`src/components/layout/Sidebar.tsx`、`src/components/layout/TagFilterPanel.tsx`

#### Fixed

- **预览内的确认弹窗点不到** — `--la-z-modal` 400 < `--la-z-preview` 500，删除确认被压在预览覆盖层之下（Playwright 实测：`<div id="root">` 拦截了点击）；令牌提升到 550，仍低于 toast(600)/tooltip(700)/标题栏(800)。`src/styles/tokens.css`
- **`ThumbnailScheduler` 的「LRU」从不淘汰** — 只有 Map、无容量判断，长时间浏览内存只增不减；改为真正按访问序淘汰（默认 20000 条 URL 记忆）。淘汰只影响「重复解析路径」的优化，不影响已显示照片（URL 由 React Query 持有，gcTime 30 分钟）。`src/services/thumbnail/ThumbnailScheduler.ts`

## [0.4.1] — 2026-09-28

### 内容区闪烁消除（切换视图 / 筛选 / 启动过渡）

#### Added

- **`src/components/grid/GridSkeleton.tsx`** — 固定网格与瀑布流共用骨架屏，几何参数与真实网格一致（骨架 → 照片不发生跳动）；瀑布流此前加载期间完全没有占位。
- **`src/services/themePreference.ts`** — 主题的「首帧前」持久化读取（`localStorage('la-theme')`）。
- **`docs/decisions/ADR-006-content-transition-flicker.md`** — 内容替换时机、三态渲染、跨视图不重挂载的决策记录。
- **`tests/e2e/flicker.spec.ts`** — 逐帧回归测试：以 `requestAnimationFrame` 采样内容区 `data-grid-state`，断言启动、切换未缓存/已缓存选项卡、标签筛选四条路径均不出现空态帧、空白内容帧；已缓存视图切换必须当帧完成。

#### Changed

- **内容替换时机** — `photoStore` 同步从 `useEffect`（绘制之后）改为 `useLayoutEffect`（绘制之前），并按视图键原子替换：缓存命中当帧完成；缓存未命中先清空并由骨架屏承接。`src/hooks/usePhotoData.ts`
- **三态渲染** — `VirtualGrid` / `WaterfallGrid` 内容区改为互斥三态（内容 / 骨架屏 / 空态），空态只在「已同步 + 无照片 + 不在加载中」时出现；新增 `data-grid-state` 观测点。`src/components/grid/VirtualGrid.tsx`、`WaterfallGrid.tsx`
- **虚拟化切片时机** — 可见范围改为渲染期从视口状态推导（原实现由 effect 回填，数据到达当帧先渲染空数组）；视口测量改为 `useLayoutEffect` + `ResizeObserver`，新增 `resetKey`：切换视图滚动回顶部。`src/hooks/useVirtualGrid.ts`、`useWaterfallGrid.ts`
- **视图路由** — `MainContent` 移除 `AnimatePresence mode="wait"` + `key` 重挂载：网格实例跨视图保持挂载，切换选项卡当帧完成，不再有 120ms 淡出/淡入造成的空白帧。`src/components/layout/AppShell.tsx`
- **容器宽度测量** — 改到 `useLayoutEffect`，首帧即有 `gridConfig`（原实现首帧为 `null`，两个网格都返回 `null` → 空白内容区）。`src/components/layout/AppShell.tsx`
- **缩略图淡入** — 挂载时缩略图已缓存则不做淡入（`initial={false}`），消除滚动回收/重挂载时的整屏重复淡入。`src/components/grid/GridItem.tsx`、`WaterfallGrid.tsx`
- **失效重取语义** — 网格不再随视图切换重挂载，事件路由因此不能再依赖 `refetchOnMount`：`scan:completed` / `photo:created` / `library:changed(added)` 改为 `refetchType: 'active'`；重取中间态保留现有画面，取数结束后整体替换（避免已加载内容先缩短再长回）。`src/data/events/eventRouter.ts`、`src/hooks/usePhotoData.ts`
- **标签视图写入方** — 标签视图下禁用基础查询（`enabled:false`），标签结果不再被「全部照片」覆盖。`src/hooks/usePhotoQuery.ts`、`src/hooks/useTagPhotoQuery.ts`、`src/components/grid/PhotoGrid.tsx`
- **启动主题** — 上次生效主题写入 `localStorage`，`index.html` 首帧前优先采用，`uiStore` 初始值同源，消除「显式主题与系统主题不同」时的启动跳变。`index.html`、`src/stores/uiStore.ts`

#### Fixed

- **切换选项卡闪空白网格** — 可见行范围不再由 post-paint effect 回填，数据到达当帧即渲染正确切片。
- **闪「没有照片」空态** — 空态不再在加载中/内容未同步时出现。
- **启动空白内容区** — 首帧即有 `gridConfig`，且首帧即为骨架屏而非空白。
- **筛选闪烁** — 标签视图与基础查询不再竞争同一个 store（一个视图一个写入方）。
- **已生效主题在启动时跳变** — 浅色用户不再先闪一帧深色。


### 发布流程修复（v0.4.0 发布期间发现）

#### Fixed

- **发布作业缺 checkout** — `publish` 作业没有 `actions/checkout`，`gh release edit` 无法解析仓库而失败（`failed to run git: fatal: not a git repository`）；已补 checkout（`fetch-depth: 0` + `fetch-tags`）并注明不可删除。`.github/workflows/release.yml`
- **发布环境缺少 tag 部署规则** — `release` environment 的 *Deployment branches and tags* 未允许 tag，publish 作业被环境保护规则拒绝；已把该要求写入一次性设置清单与发布指南。`AGENTS.md`、`docs/RELEASE.md`
- **产物文件名与实际不符** — 下载表按 Tauri 实际命名修正（Linux 为大写 `LightAlbum_` 前缀，另含 `.rpm` 与两个 `.app.tar.gz` 更新包）。`release_notes.md`、`docs/RELEASE.md`

## [0.4.0] — 2026-09-27

### 全应用可见度改造（对比度 / 字号 / 字重 / 图标）

#### Added

- **`docs/decisions/ADR-005-ui-visibility-baseline.md`** — 可见度基线决策记录：对比度下限、字号下限、字重角色、填充色令牌、禁用态与悬浮策略。
- **令牌** — `--la-text-placeholder`、`--la-text-on-warning`、`--la-accent-text`、`--la-danger-text`、`--la-accent-fill` / `-fill-hover` / `-fill-pressed`、`--la-danger-fill` / `-fill-hover` / `-fill-pressed`、`--la-warning` / `--la-warning-subtle`、`--la-fill-disabled`、`--la-shadow-xl`。
- **`src/components/grid/GridEmptyState.tsx`** — 共用空态组件（固定网格与瀑布流共用；瀑布流此前完全没有空态）。
- **图标** — `book-plus`（新建相册）、`lock-plus`（新建私密相册）、`folder-plus`（添加文件夹），统一为「父级图形 + 加号」家族。
- **`prefers-contrast: more`** — 系统高对比度偏好下自动提升次要/弱化文字与描边。

#### Changed

- **文字令牌对比度**（相对各自实际所在表面）：深色 secondary `#98989D → #A9A9B0`（7.3:1）、tertiary `#636366 → #96969E`（5.8:1）、disabled `#48484A → #83838B`；浅色 secondary `#86868B → #4A4A52`（8.8:1）、tertiary `#AEAEB2 → #68686D`（5.5:1）、disabled `#C7C7CC → #7C7C84`。
- **字号阶梯** — `--la-text-xs` 11 → 12px，`--la-text-sm` 13 → 14px；组件内硬编码的 9/10/11/12/13px 全部改为令牌。
- **字重角色** — 交互标签 500、标题与选中态 600、分组标题（大写）700。
- **填充色** — `--la-accent-fill`（深 `#0A66D0` / 浅 `#0071EB`）与 `--la-danger-fill`，保证白字 ≥4.5:1；`--la-accent` 保留为图形色。
- **图标线宽随尺寸自适应** — `Icon` 在 16px 以下按比例加粗，消除 12–14px 图标的亚像素发丝线；侧边栏动作按钮 18×18/12px → 24×24/15px。
- **悬浮策略** — 取消文字「由浅入深」的淡化过渡，悬浮只改背景/描边（或向更强的文字档位过渡）；禁用态不再叠加 `opacity`。
- **侧边栏** — 未选中导航项使用 medium 字重 + 提升后的 secondary 色；分组标题 tertiary → secondary + 700；相册/文件夹行与计数改令牌；标签区块标题、计数、空态文案与折叠态图标统一。
- **状态栏** — 计数、扫描阶段、百分比、布局/密度标签全部改令牌；密度图标保留点阵图案，点径与对比度提升、热区扩大到 ≥22×22。
- **搜索框** — 静止态改用可承载 4.5:1 的 `--la-bg-raised` + `--la-border-strong`，占位符改用专用令牌（并新增全局 `::placeholder` 规则），清除按钮与历史/建议下拉改令牌。
- **空态** — 插画描边 1.5 → 1.75 并提升为 secondary；主文案 base/semibold/primary，辅助文案 sm/secondary。
- **表单控件** — 全局 `input/textarea/select { font: inherit }`，消除 WebView2 默认的 Arial 13.33px；新增 `::selection` 主题化。
- 标签系统（TagBadge / TagEditor / 侧边栏标签面板 / 照片标签角标）、批量操作条、右键菜单、Toast、确认弹窗、标题栏、设置页与大图预览面板同步按基线改造。

#### Fixed

- **瀑布流无空态** — 照片为空时瀑布流视图不再是一片空白。
- **侧边栏重命名监听泄漏** — `useState` 初始化器被当作 effect 使用，导致 `album:start-rename` 监听器永不注销；改为 `useEffect` 并正确清理。
- **未定义令牌** — `--la-shadow-xl`、`--la-warning`、`--color-muted`、`--color-accent` 的引用（前三者导致阴影/警告色静默失效）。
- **大图预览浅色主题** — 预览界面在浅色主题下继承浅色文字令牌导致暗底暗字（2.39:1）；改为在预览根节点声明固定深色作用域。

## [0.3.0] — 2026-09-12

### V2 Data Flow Architecture — 全面重构

#### Added

22 个新文件，覆盖 `src/domain/`、`src/data/`、`src/stores/`、`src/features/library/`、`src/services/thumbnail/` 五大模块。

- **规范化 Entity Store** (`src/stores/photoEntityStore.ts`) — `byId: Record<string, PhotoEntity>` 单一实体源，O(1) 查找/patch/upsertMany/removeMany。
- **轻量 Collection Store** (`src/stores/collectionStore.ts`) — `orderedIds: string[]` + `sections: SectionMeta[]`（仅保存 `start/count` 边界，不复制 Photo 对象），增量追加 O(pageSize + newSections)。
- **Domain 类型** (`src/domain/photo/photoTypes.ts`) — `PhotoEntity`、`PhotoPageResult`、`SectionDelta`、`SectionMeta`、`getDisplayAspectRatio`（EXIF 方向感知）。
- **Collection Repository** (`src/data/photos/photoRepository.ts`) — 纯 IPC 仓库层，游标分页 100 条/批。
- **Query Key 工厂** (`src/data/photos/photoQueries.ts`) — 稳定 `buildCollectionKey(filter)` 序列化。
- **usePhotoCollection Hook** (`src/features/library/hooks/usePhotoCollection.ts`) — 替代原 `usePhotoData`，管理 `useInfiniteQuery` + 归一化写入 EntityStore + CollectionStore。
- **usePhotoEntity Hook** (`src/features/library/hooks/usePhotoEntity.ts`) — O(1) 单实体订阅。
- **Fixed Grid V2** (`src/features/library/layout/fixedGridLayout.ts`) — Section 前缀偏移 + 二分查找，O(log S + V) 可见行计算。
- **VirtualPhotoGrid** (`src/features/library/grid/VirtualPhotoGrid.tsx`) — 虚拟化固定网格 + GridSkeleton/EmptyState。
- **useVirtualCollection Hook** (`src/features/library/hooks/useVirtualCollection.ts`) — 固定网格集合管理。
- **Waterfall V2** (`src/features/library/layout/waterfallLayout.ts`) — Float32Array/Float64Array 布局数据 + 列内二分视口查询。
- **Spatial Index** (`src/features/library/layout/spatialIndex.ts`) — 列内二分查找可见项，O(C log(N/C) + V)。
- **Layout Worker** (`src/features/library/layout/layout.worker.ts`) — Web Worker 离主线程布局计算。
- **WaterfallGridV2** (`src/features/library/grid/WaterfallGridV2.tsx`) — 虚拟化瀑布流 + WaterfallSkeleton/WaterfallEmptyState。
- **useWaterfallLayout Hook** (`src/features/library/hooks/useWaterfallLayout.ts`) — 瀑布流布局 + 视口查询。
- **Thumbnail Scheduler V2** (`src/services/thumbnail/ThumbnailScheduler.ts`) — 任务状态机 (queued/running/fulfilled/failed/cancelled) + 优先级提升 + 代际失效 + O(1) 双端队列。
- **Event Bus V2** (`src/data/events/`) — EventEnvelope (version/seq/revision/mutationId) + EventRouter domain handlers + LibrarySyncState revision gap 检测。
- **Preview Pipeline V2** (`src/features/library/preview/`) — M → L/XL → original 渐进加载 + PreviewController 状态管理。
- **Motion System** (`src/styles/tokens.css`) — `--la-motion-fast/normal/slow` + `--la-ease-standard/emphasized` + `prefers-reduced-motion` 媒体查询。

#### Changed

- **photoStore 重构为兼容 Facade** — `src/stores/photoStore.ts` 保持原 API 不变，内部委托给 EntityStore + CollectionStore，订阅机制仅同步活跃集合实体变更（避免无关变更触发全量派生）。
- **瀑布流 photoId 映射修复** — `useWaterfallLayout` 中使用 `orderedIds[index]` 替代错误的 `Object.keys(byId)[index]`，确保瀑布流单元格渲染正确照片。
- **photo:updated 事件处理器修复** — 使用 `invalidateQueries` 触发后端重新获取，替代原先的空 `patch({})` 无操作。
- **ThumbnailScheduler.promoteExisting 修复** — 在修改 `task.priority` 之前捕获 `oldBucket`，确保优先级提升（如 low → high）正确执行。
- **collectionStore 缓存隔离** — 每个集合使用独立的 `Map<key, cache>` 查找表，消除跨集合数据泄漏。
- **WaterfallGridV2 作用域修复** — 使用集合作用域 `allIds` 替代全局实体存储，确保键盘导航和选择仅在当前集合内生效。
- **EventRouter 单例修复** — `latestRevision` 移入类实例，避免 HMR/测试时状态不一致。
- **layout.worker 方向感知** — 使用 `getDisplayAspectRatio()` 处理 EXIF 旋转方向，与主线程计算一致。
- **useWaterfallLayout 重算触发** — `recompute` 依赖数组添加 `orderedIds`，确保布局变化后可见项正确更新。
- **usePhotoCollection 多页缓存** — 正确处理多页缓存数据，避免 `replaceFirstPage` 丢弃已缓存页。
- **selectPhotoById 边界检查** — 添加索引边界验证 + ID 匹配验证，防止索引漂移返回错误照片。

#### Fixed

- **瀑布流渲染错误** — `Object.keys(byId)[index]` 返回插入顺序而非有序索引，导致瀑布流单元格渲染错误照片或空白。
- **实时更新丢失** — `photo:updated` 事件处理器 `patch({})` 为空操作，后端推送的收藏/元数据编辑永远不反映到 UI。
- **缩略图优先级失效** — `promoteExisting()` 在修改 priority 后计算 bucket，导致 `oldBucket === newBucket` 永远为 true，优先级提升从未执行。
- **跨集合数据泄漏** — 模块级 `entityLookupCache` 被所有集合共享，切换视图时实体互相覆盖。
- **Worker 方向忽略** — layout.worker 使用原始 width/height 计算宽高比，旋转照片布局高度错误。
- **forceUpdate 不触发重算** — `recompute` 的 `useCallback` 依赖数组为空，布局变化后 visibleItems 不更新。
- **多页缓存竞争** — `prevPageCountRef.current === 0` 时 `replaceFirstPage` 仅同步首页，丢弃已缓存的后续页。

#### Documentation

- **README 架构图** — 新增完整 V2 数据流 ASCII 架构图（中英双语）。
- **README 徽章修复** — `LightAblum` → `LightAlbum`，新增 V2 Architecture + Tests passing 徽章。
- **README 性能章节** — 扩展为完整 V2 性能架构（8 项子特性）。
- **Commit Policy (AGENTS.md)** — 写入禁止 AI 署名的铁律。
- **Code Quality Review Report** — `CODE_QUALITY_REVIEW.md` 记录全部 13 项发现与修复。

#### Commit Policy

- **禁止 AI 署名** — 所有提交去除 `Co-Authored-By` 行，AGENTS.md 写入硬规则，确保提交作者仅为人类开发者。

 ## [0.2.0] — 2026-09-11
## [0.2.0] — 2026-09-11

### Release System — 不可变发行体系正式上线

### V2 Refactor Phase 1 — Entity Normalization
### V2 Refactor Phase 2–8 — Data Flow Architecture

#### Added

- **V2 数据流架构** — 完整的 8 阶段重构落地，新架构通过兼容 Facade 与旧组件并行运行。
- **Collection Repository** (`src/data/photos/`) — 纯 IPC 仓库层 + 统一 Query Key 工厂 + 稳定 `buildCollectionFilter` 序列化。
- **Fixed Grid V2** (`src/features/library/layout/fixedGridLayout.ts`) — Section 前缀偏移 + 二分查找，O(log S + V) 可见行计算，不再创建全量 row 对象。
- **Waterfall V2** (`src/features/library/layout/waterfallLayout.ts`) — Float32Array/Float64Array 布局数据 + 列内二分视口查询 + Web Worker 支持。
- **Thumbnail Scheduler V2** (`src/services/thumbnail/ThumbnailScheduler.ts`) — 任务状态机 (queued/running/fulfilled/failed/cancelled) + 优先级提升 + 代际失效 + O(1) 双端队列。
- **Event Bus V2** (`src/data/events/`) — EventEnvelope (version/seq/revision/mutationId) + EventRouter domain handlers + LibrarySyncState revision gap 检测，替代 `resetQueries(['photos'])` 全量刷新。
- **Preview Pipeline V2** (`src/features/library/preview/`) — M → L/XL → original 渐进加载 + PreviewController 状态管理。
- **Motion System** (`src/styles/tokens.css`) — `--la-motion-fast/normal/slow` + `--la-ease-standard/emphasized` + reduced motion 媒体查询。

#### Changed

- **规范化 Entity Store** — 新增 `src/stores/photoEntityStore.ts`，以 `byId: Record<string, PhotoEntity>` 替代原 `photos[] + _photoIndex`，实现 O(1) 单实体查找与 patch。同一实体全局仅存一份。
- **轻量 Collection Store** — 新增 `src/stores/collectionStore.ts`，以 `orderedIds: string[]` + `sections: SectionMeta[]`（仅保存 `start/count` 边界，不复制 Photo 对象）替代原 `groups[].photos[]`。增量追加从 O(N_total) 降至 O(pageSize + newSections)。
- **Domain 类型下沉** — 新增 `src/domain/photo/photoTypes.ts`，定义 `PhotoEntity`、`PhotoPageResult`（轻量分页契约）、`SectionDelta`、`SectionMeta` 等 V2 基石类型。
- **photoStore 重构为兼容 Facade** — `src/stores/photoStore.ts` 保持原 API 不变，内部委托给新的 EntityStore + CollectionStore，并通过订阅机制自动同步。所有旧组件（PhotoGrid / WaterfallGrid / PreviewToolbar 等）无需修改即可运行在新架构上。

#### Added

- **统一版本管理器 `scripts/version.mjs`** — 将 `package.json` / `tauri.conf.json` / `Cargo.toml` / `Cargo.lock` 四份版本号视为一个同步组；人只改 `package.json`，脚本负责同步其余三文件。支持 `check`（校验四文件版本一致）、`set X.Y.Z`（统一设定）、`bump major|minor|patch`（自动递增）三个命令。
- **安全本地发行入口 `scripts/release.mjs`** — 提供 `preflight` 与 `tag` 两个命令。只允许"创建新 Tag"，绝不提供删除 / force / 覆盖功能。preflight 校验：Tag 格式、package.json 版本匹配、当前分支为 main、工作区干净、origin/main 与本地一致、Tag 在本地和远程均不存在。通过后才创建 annotated tag 并 push。
- **全新 CI workflow (`.github/workflows/ci.yml`)** — 增加 `workflow_call` 触发器使 Release workflow 能真正调用 CI；E2E 删除 `--update-snapshots`（禁止 CI 在测试过程中修改快照基线）；全部 step 加 name 提升日志可读性；Runner 升级到 ubuntu-24.04 / windows-2022（ubuntu-22.04 已于 2026-09-17 起弃用）；Action 版本升级到 v7。
- **全新 Release workflow (`.github/workflows/release.yml`)** — 固定管线：`preflight`（Tag 合法 / 版本全一致 / 指向当前 commit / Release 不可重复）→ `ci`（workflow_call 全量检查）→ `prepare-release`（创建唯一 Draft Release → 输出 `release_id`）→ `build`（Windows / macOS ARM64 / macOS Intel / Linux 四平台 matrix，全部上传到同一个 `release_id`）→ `verify`（校验 Draft 状态 + 4 平台资产就位）→ `publish`（需 release Environment 人工批准后执行 `gh release edit --draft=false`，进入 immutable 状态）。
- **Release Safety Rules (AGENTS.md)** — 12 条发行铁律（版本号↔commit↔Release 一对一、Published 永远不回写、AI Agent 禁止删除/重建历史 Release 等），直接写入 AGENTS.md 让 AI 编程代理从源头不再执行错误操作。

#### Security

- **修复 crossbeam-epoch 高危漏洞** — `crossbeam-epoch 0.9.18 → 0.9.21`，关闭 [RUSTSEC-2026-0204](https://rustsec.org/advisories/RUSTSEC-2026-0204)（Atomic/Shared 的 fmt::Pointer 实现对无效指针解引用）。
- **修复 quick-xml 高危漏洞** — `quick-xml 0.38.4 → 0.41.0`，关闭 [RUSTSEC-2026-0194](https://rustsec.org/advisories/RUSTSEC-2026-0194)（重复属性名检查的二次时间复杂度 DoS）+ [RUSTSEC-2026-0195](https://rustsec.org/advisories/RUSTSEC-2026-0195)（NsReader 无界命名空间声明分配导致内存耗尽 DoS），Severity 7.5 (high)。同步升级传递依赖 `plist 1.8.0 → 1.10.0`。

#### CI

- **移除 `pnpm audit` 步骤** — 项目使用 npmmirror（淘宝镜像）作为 npm 注册表，该镜像不支持 audit 端点，每次 CI 必然失败且与真实安全性无关，已移除。
- **修复 E2E 快照断言** — 移除 `grid.spec.ts` 中 `toHaveScreenshot('app-initial.png')` 调用；该测试的基线文件 `app-initial-chromium-linux.png` 从未提交到仓库，旧 CI 用 `--update-snapshots` 掩盖了此问题（测试在 CI 中自动写基线 → 永远通过 → 实际从未验证过视觉回归）。移除后 DOM 断言仍完整验证布局结构。
- **修复 Rust 格式** — 运行 `cargo fmt` 修正 `settings.rs` / `state.rs` / `pipeline.rs` / `photo_repository_test.rs` 中 rustfmt 不符项（长行折行、多行格式化）。
 ## [0.1.1] — 2026-08-04


### 2026-08-04 — Settings storage white screen & view-transition rendering fixes

#### Fixed

- **设置→存储 白屏** — Rust `storage_get_info` 返回的字段名（`thumbCacheBytes`/`thumbFileCount`）与前端 `StorageInfo` 契约（`thumbnailSizeBytes`/`thumbnailCount`）不一致，前端对 `undefined` 调用 `.toLocaleString()` 抛 TypeError，React 无错误边界 → 整树白屏。Rust 侧已按契约补齐 `thumbnailSizeBytes`/`thumbnailCount`/`dbSizeBytes`/`totalSizeBytes`；前端读取全部加 `?? 0` 兜底。
- **新增全局 ErrorBoundary** — 任何子组件渲染抛错不再白屏整棵应用，而是显示可恢复的降级界面（同类"字段缺失→崩溃"问题的系统性防护）。
- **启动闪屏** — `index.html` 硬编码 `class="dark"`，浅色/跟随系统用户在首帧会先闪一帧深色再被 `useTheme` 切换。改为首帧前内联脚本按 `prefers-color-scheme` 立即设主题；`MainContent` 首次挂载不再淡入。
- **切选项卡黑色停留动画 + 缩略图网格虚影** — `MainContent` 用 `mode="sync"` 让旧视图（含旧缩略图）与新视图在过渡期间重叠渲染，且新视图从透明淡入，露出黑色背景。改为 `mode="wait"`（旧视图完全卸载后才挂载新视图，消除虚影重叠）+ 视图容器实心 `bg-app` 背景（过渡间隙不再透出黑色）。

#### Security

#### Fixed

- **Dev/production data collision** — `AppState::new()` resolved the same `%APPDATA%\LightAlbum\` folder regardless of build mode, so `pnpm tauri dev` and the installed release shared one `library.db` and `thumbnails\` — locally-imported test photos showed up in the production app. Debug builds now use a sibling `LightAlbum-dev\` folder.
- **Orphaned thumbnail files on purge** — `photos_purge` / `photos_purge_data` deleted the DB row (and, for `photos_purge`, the original file) but never removed the generated `{hash}.{s,m,l}.webp` thumbnail files, leaving them on disk permanently. `ThumbnailCache`'s 5GB eviction threshold meant caches well under that size never got cleaned up at all. Both commands now delete the matching thumbnail files and evict the in-memory cache entry.
- **Trash auto-purge was dead code** — `purge_old_trash()` (the 30-day recycle-bin expiry) existed in the DB layer but was never called from anywhere in `lib.rs`, so items never actually expired. Wired up as a background task that runs shortly after startup and every 24h, and extended to also delete the expired items' original + thumbnail files (previously it only deleted DB rows).
- **Uninstaller left `%APPDATA%\LightAlbum\` behind** — the NSIS uninstaller only removed installed program files. Added a `NSIS_HOOK_POSTUNINSTALL` (`src-tauri/installer-hooks.nsh`) that prompts the user and, if they opt in, removes the app data folder (library.db + thumbnail cache; never the original photo files, which always live outside this folder).

### 2026-08-03 — Code-review hardening of the trash auto-purge & purge fixes

The initial fixes introduced two irreversible data-loss paths; both were caught in review and closed.

#### Fixed

- **Auto-purge deleted originals of watcher-marked photos (data loss)** — `mark_missing` (file watcher, triggered when a file disappears from disk — e.g. unplugged drive) set `is_deleted=1, deleted_at=now`, identical to user trash. The new 30-day purge would then permanently `remove_file` the original if it had reappeared on disk 30 days later. `mark_missing` now leaves `deleted_at` NULL, and `purge_old_trash` requires `deleted_at IS NOT NULL` — watcher-missing photos are never auto-purged (their files may just be temporarily offline).
- **Purge vs. restore race (data loss)** — `purge_old_trash` did a `SELECT` then an unguarded per-id `DELETE`; a photo restored between the two was still hard-deleted. Rewritten as a single atomic `DELETE ... RETURNING id, file_path, file_hash` with `is_deleted = 1` in the WHERE, closing the TOCTOU window (also removes the N+1 DELETE loop).
- **Shared-hash thumbnail deletion broke surviving photos** — thumbnails are keyed by `file_hash`, so byte-identical photos share the same `.webp` files; purging one deleted them all. `remove_thumbnails` now skips deletion when any other photo row (including trashed ones) still references the hash, and skips entirely for empty `file_hash` (which would otherwise collide on `{thumb_dir}/.s.webp`).
- **Queued thumbnail task regenerated orphan files after purge** — an in-flight `PipelineTask` could write thumbnails for a photo purged while queued, recreating the exact orphans the fix removed. `process_task` now checks the photo row is still active (exists and not trashed) before generating; DB failures do not skip (would lose legitimate thumbnails).
- **Auto-purge never told the frontend** — the background purge deleted rows/files but emitted no event, leaving ghost entries in TanStack Query (`staleTime: Infinity`) and the Zustand store. It now emits `library:changed` (`removed: [...]`) like every other library mutation.
- **Purge N+1 DB queries** — `photos_purge`/`photos_purge_data` prefetched via a per-id `get()` loop (up to 1000 serialized pool checkouts on a max-5 pool); replaced with a single `get_batch` IN(...) query. `remove_thumbnails` also takes the cache lock once instead of once per size.

#### Security

- **SEC-H3 — HMAC session token for private album authorization**
  - `album_verify_password` now returns a signed `base64url(payload).base64url(sig)` token on success instead of a plain boolean; `null` on failure
  - Token payload = `"{album_id}\n{expires_at_unix}"` signed with HMAC-SHA256; TTL = 3600 s
  - `AppState.hmac_secret` — 32-byte secret derived from two UUID v4 values (OS CSPRNG), regenerated on every app restart so tokens are automatically invalidated across sessions
  - `photos_list` now performs a backend authorization check: if `album_id` refers to a private album, a valid `session_token` is **required** in the filter; missing or expired tokens return `AppError::Other("TOKEN_REQUIRED")`
  - New `album_check_token` IPC command for proactive token validation from the frontend
  - Constant-time HMAC comparison (`constant_time_eq`) prevents timing-oracle attacks
  - New crate deps: `hmac 0.12`, `sha2 0.10`, `base64 0.22`
  - **Frontend wiring**: `AlbumContext` carries `sessionToken` + `onTokenExpired`; `PasswordLockScreen.onUnlock(token)` stores the token in `PrivateAlbumView`; `usePhotoQuery` injects `sessionToken` into `PhotoFilter`; `usePhotoData` detects `TOKEN_REQUIRED` errors and calls `onTokenExpired()` to re-lock the UI; navigating away from the album clears the token immediately

#### Fixed

- **PrivateAlbum PIN color consistency (v3)** — Replaced Framer Motion spring animation on filled `PinDot` cells with a plain `<div>` + CSS `transition` (`opacity`/`transform`); spring interpolation caused concurrently-mounted dots to be at different animation stages, making them appear different shades — CSS transition is deterministic and all filled cells now render identically
- **PrivateAlbum multi-album keydown isolation (v3)** — During an `AnimatePresence` transition between two private albums (~120 ms), both `PasswordLockScreen` instances were mounted simultaneously and both registered `window keydown` handlers, causing a single keystroke to trigger both `handleComplete` callbacks; fixed with a module-level `activeAlbumToken` string that the newest instance claims on mount, silencing stale listeners

#### Documentation

- **DOC-H1 — Rustdoc on all public Tauri commands** — Added `///` doc comments to every `#[tauri::command]` function in `commands/photo.rs`, `commands/album.rs`, `commands/settings.rs`, `commands/tag.rs`, and `commands/thumbnail.rs`; documents parameters, return types, error conditions, and key invariants (pagination cursors, private-album token requirement, bcrypt rate-limit behaviour, thumbnail priority queue)

---

### 2026-05-18 ~ 2026-05-19 — Comprehensive bug-fix batch

#### Security

- Private album PIN upgraded from 6-digit numeric to 8+ alphanumeric; bcrypt hash/verify moved off the async executor with `spawn_blocking`
- `AppState.db` field changed to `pub(crate)` to prevent direct SQL access bypassing the repository layer
- Added exponential back-off (≥3 failed attempts → lockout up to 5 min) on private album verification
- DEV-mode IPC log now redacts `password` field for `album_create_private`, `album_set_private`, `album_verify_password`
- **PrivateAlbum PIN input (v2)** — Replaced hidden `<input>` focus hack with `window.addEventListener('keydown')` to fix PIN digits being silently dropped when the hidden input lost focus; overlay click no longer dismisses the creation wizard mid-flow

#### Performance

- N+1 `get_batch` SQL replaced with single `IN (…)` query
- `usePhotoData` no longer re-flatMaps all pages on each scroll; uses `appendPhotos` for page 2+ (O(N²) → O(pageSize))
- `updatePhoto` in `photoStore` is now O(1) via `_photoIndex` map instead of O(N) `.map()` scan
- `thumb:batch_done` event now uses `resetQueries` to bypass `staleTime: Infinity`

#### Correctness

- `photos_purge` now collects file paths before DB delete (no dangling paths on rollback failure)
- `photos_update` uses repository `set_rating()` instead of raw SQL
- `AppError` gains explicit `ScanInProgress` and `UndoEmpty` variants; error codes align with frontend `IpcError` types
- `photoGroupKey` uses UTC methods to avoid timezone-induced month boundary shifts
- Undo recording errors now emit `tracing::warn` instead of silently discarding with `let _ =`
- `useEventBus` unlisten cleanup is now synchronous (was an async `Promise.allSettled` race)
- `albums_list_all` masks `cover_thumbnail` for private albums
- `AlbumUpdateParams` type unifies two-argument album update calls to a single typed object

#### React

- `usePhotoData` merges two separate `useEffect`s into one to prevent split-frame state
- Store updates in `usePhotoData` wrapped in `startTransition` for concurrency safety
- `PreviewToolbar` `favMutation` moved to true optimistic pattern (`onMutate` + `onError` rollback)
- `invalidateQueries(['photos'])` replaced with `resetQueries` at all favorite/batch-favorite call sites

#### CI

- Rust tests now use `--test-threads=$(nproc)` instead of hardcoded `4`
- Added `cargo audit` security scan to Rust job
- Added `pnpm audit --audit-level=high` to frontend job
- Added sidecar smoke test to frontend CI job
- Added E2E test job with `xvfb-run`
- `windows-compat` job upgraded with Clippy, frontend lint, and typecheck steps
- Added `release.yml` workflow triggered on version tags
- Added Dependabot config for npm, Cargo, and GitHub Actions

## [0.1.0] — 2026-04-26

### Added
- Photo import with recursive folder scanning and live file watching
- Virtualized waterfall grid with 4 density presets
- Full-screen photo preview with EXIF metadata panel and filmstrip navigation
- Album management with private album support (bcrypt password protection)
- Color-coded tag system with tag filter panel
- Full-text search across filenames, camera models, and metadata
- Trash with 30-day soft delete and restore
- Three-tier thumbnail pipeline with LRU cache and Sharp sidecar for HEIC/RAW
- Dark / Light / System theme support
- Batch operations (multi-select, drag-select, batch favorite/delete with undo)
- Undo support (Ctrl+Z) for delete, favorite, album add operations

### Architecture
- Tauri v2 + React 19 + TypeScript + Rust backend
- SQLite with WAL mode and r2d2 connection pool
- Repository trait pattern for decoupled data access layer
- Zustand v5 stores + TanStack Query v5 for state and cache management
