# 02 · 导入流水线

> 对应审计 `00-current-state-audit.md` 里 LA-PERF-008 至 017、025、026，以及 LA-PERF-003 的扫描一侧。
> 本文说明 `import_scan` / `run_scan` 现在怎么工作、改了什么、还剩什么。
> 资源预算（并发、内存）与缩略图、补全见 `04-resource-budget.md`；性能数字见 `07-performance-results/`。

## 1. 流程

`import_scan(path, grant)`（`commands/scan.rs`）

1. **授权**。新路径必须携带 `import_pick_folder` 签发的一次性凭证；消费凭证之前重新
   `canonicalize`，解析结果必须与凭证绑定的路径相同。扫描、登记监听、写入 `watched_folders`
   都用这个规范化之后的路径（`folder_grant::authorize_new_folder`）。
2. **独占**。`ScanGuard` 在同一个临界区里占用扫描槽位并登记取消句柄；已有扫描在跑时返回
   `ScanInProgress`。
3. `spawn_blocking` 里跑 `run_scan`，结束后为没有缩略图的照片补排缩略图。

`run_scan`（同步，不依赖 Tauri 运行时，基准与测试直接调用）

| 步骤 | 做什么 | 关键点 |
|---|---|---|
| 遍历 | `FileWalker::walk`：`ignore` crate，跳过隐藏项、不读 `.gitignore`、不跟随符号链接，每 200 个文件一批 | 流式，不先把整棵树收进内存；读不了的目录 / 文件作为 `WalkError` 交给调用方 |
| 差异 | `differ::diff_batch`：一批路径一次 `IN` 查询 | 新增；更新 = 大小或 mtime 变了、之前标记为缺失的行重新出现、**可见行没有哈希** |
| 读取 | Rayon 并行，每个文件走 `sync::read_stable`：先等稳定、读完再 `stat` 比对 | 新增读 EXIF + 尺寸 + 哈希；更新先只算哈希，变了才解析 EXIF |
| 写库 | 一批一次 `INSERT OR IGNORE` / 批量 `UPDATE`；内容未变的只刷新 stat 列 | 读取期间不持有数据库连接 |
| 缺失检测 | `differ::MissingScan` 按 `file_path` 范围分页（2 000 行），每页到磁盘上核对后批量标记 | 跳过这次没读到的位置之下的行；取消、或者读不了的位置多到记不下时整体不做 |
| 事件 | 进度每批一次（300 ms 节流）；结束时 `library:changed` 与 `scan:completed` | 变化明细最多 2 000 条，另带三类总数 |

### 1.1 取消

`ScanControl` 带着“被扫描的目录 / 任务 id / 取消标志”。`run_scan` 在每批之间检查一次，
取消后当前批次处理完就停：已经入库的行保留，没读到的部分不做任何判定——**不做缺失检测**，
也不记 `last_scan_at`。`scan:completed` 里 `cancelled = true`。

触发点：状态栏进度区的“取消”按钮（`import_scan_cancel`）；移出文件夹时取消该文件夹的扫描；
应用退出事件里取消当前扫描并停止监听。

### 1.2 事件契约

| 事件 | 载荷 | 说明 |
|---|---|---|
| `scan:error` | `{ path, error }` | 读不了的位置；扫描时还在写、没能读取的文件 |
| `scan:progress` | 任务 id、目录、已发现 / 已索引 / 错误数、速度、百分比 | 总数未知，百分比按“已索引 / 已发现”估算，最高 99 |
| `scan:completed` | `{ folder, totalNew, totalUpdated, errors, durationMs, cancelled, revision }` | `errors` = 读不了的位置数 + 没能读取的文件数，大于 0 表示这次扫描不完整 |
| `library:changed` | `{ added[], modified[], removed[], addedCount, modifiedCount, removedCount, revision }` | 明细三类合计最多 2 000 条；`*Count` 是真实数量。前端发现明细被截断时整体刷新照片视图 |

`errors` 里的两类项目都会在下一次扫描时重新处理，所以完成提示写的是“N 项未处理（正在写入或
无法读取），下次扫描时重试”，而不是“读取失败”。

## 2. 逐项修复

| Finding | 原来的问题 | 现在 | 提交 |
|---|---|---|---|
| LA-PERF-012 | 遍历错误降级为 debug 日志后被吞掉；目录入库后变为不可读，一次重扫把里面的照片全部标成缺失 | 读不了的位置上报 `scan:error`、计入 `errors`，不在它们之下判定“已消失” | `d56d78e` |
| LA-PERF-013 | 缺失检测持着连接逐个 `exists()`、逐个 `get_by_id` + `mark_missing`；扫描不完整时照常执行 | 分页读行、释放连接后核对磁盘、一页一次事务批量标记；取消或读不了的位置过多时跳过 | `c0decc8` |
| LA-PERF-014 | 扫描结束的 `library:changed` 带全部路径（10 万张约 10 MB） | 明细上限 2 000，另带总数；前端据此整体刷新 | `b3e6880` |
| LA-PERF-015 | 哈希 / EXIF 读不出来时生成空哈希行；缩略图请求永远返回 null，前端每 1.5 秒无限轮询 | 读不出来的文件不入库、上报；没有哈希的可见行在下一次扫描重新读取 | `ca9b2a2` |
| LA-PERF-016 | `spawn_blocking` 里的扫描没有取消令牌 | 见 §1.1；状态栏的取消按钮 | `add9422`、`ec633e8` |
| LA-PERF-017 | `import_scan` 不重新规范化路径（LA-FS-01） | 见 §1 | `eb6a0ab` |
| LA-PERF-025 | 更新分支把文件路径赋给 `folder_path`（`SET` 不含该列，未落库） | 新增与更新都通过 `sync::photo_record` 构造行，归属显式使用扫描根 | `3029098` |
| （同 LA-PERF-037） | 扫描不等文件稳定，相机 / 同步盘还在写时导入会以中途状态入库 | 读取走 `read_stable`：写完才读 | `ca9b2a2` |
| LA-PERF-008 | 导入与 watcher 各写一套索引逻辑 | 行的定义（`photo_record`）与读取步骤（`inspect`、`read_stable`）共用 | `3029098`、`ca9b2a2` |
| LA-PERF-007 | 注册监听前同步遍历整棵树（发生在导入的请求线程上） | debouncer 不再带文件 id 缓存 | `c1e670f` |

LA-PERF-026（“无变化重扫仍全文件哈希”）经核对不成立：未变化的文件只比较 stat，不读内容。

## 3. 实测

见 `07-performance-results/`。

## 4. 已知限制（Step 3 / Step 4）

1. **并发没有预算**。读取走 Rayon 全局池的 `par_iter`，按批把所有核心占满；缩略图、RAW 预览、
   OCR、libvips 各自独立并发，彼此不知道对方的存在（LA-PERF-010）。对账扫描与用户导入同时跑时
   也是这样。Step 3 / 4：统一的有界并发池。
2. **进度没有总数**。遍历是流式的，完成之前不知道一共有多少文件。
3. **重复读取**。TIFF 系 RAW 的 EXIF 提取整文件读入，再加哈希、内嵌 JPEG 扫描，一张 RAW 被读
   3–4 次；`image::image_dimensions` 对 JPEG 也读了整个文件，12 MP 的 JPEG 读尺寸比算哈希还慢
   （LA-PERF-011）。
4. **子目录扫描的归属**。对账总是扫描整个监听根；移入一个子目录时不能只扫这个子目录，因为
   `run_scan` 用扫描根作为行的 `folder_path`。
5. **隐藏项**。以点开头的文件与目录被跳过，这是原有行为，没有改。
