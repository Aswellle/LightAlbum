# 06 · 性能测试计划

> 性能与资源治理专项的测试计划。规定在什么环境、用什么数据、跑哪些场景、记录什么、
> 怎样才算通过。结果写在 `07-performance-results/<commit>.md`。

## 1. 原则

1. **同条件对比**：优化前后使用同一台机器、同一构建 profile、同一份数据集（清单一致）、同样的后台负载。任何一条不满足，对比作废。
2. **没有数字就没有结论**：不得凭阅读代码声称提升了多少。每个优化提交必须附上对应场景前后各一组数字。
3. **正确性门槛优先于吞吐**：一个场景如果正确性门槛不过，它的耗时数字不作为“结果”引用，只作为缺陷的量化。
4. **没跑的写 NOT RUN**：本机只有 Windows；macOS / Linux、外置盘、网络盘、WSL 的条目全部标注 NOT RUN，并写明原因，不推测结果。
5. **不以调参掩盖设计问题**：不通过增大线程数、连接池或队列容量来换取单个场景的数字。若确实修改了默认参数，必须单独说明理由并给出改动前后的资源曲线。

## 2. 环境

| 项目 | 值 |
|---|---|
| 机器 | Windows 11（10.0.22631），8 逻辑核，16 GB RAM |
| 数据盘 | D:，NTFS；数据集位于被 gitignore 的 `src-tauri/target/la-bench/` |
| 工具链 | rustc / cargo 1.94.0 |
| 构建 | bench profile（继承 release：`lto = true`、`codegen-units = 1`、`opt-level = 3`），与应用发布构建一致 |
| 运行方式 | 每个模式单独一个进程，运行期间不启动 LightAlbum，不运行其它编译任务 |

页缓存无法在不使用管理员工具的情况下清空。“冷”指数据集是刚生成或首次被该模式读取，“热”指同一数据集在短时间内的第二次及以后的运行；结果中逐条注明是冷还是热。

这台机器上还有一笔**每个文件第一次被打开**的开销，与基准和代码都无关（见
`07-performance-results/131354d.md` 的“第一个打开的人付钱”）：一批文件隔了较久没被打开时，
第一个以读取方式打开它们的进程每个文件要多花约 10 ms（单线程直接量到的 p50 是 10.4–10.9 ms；
4 个读取槽位并行时折合每个文件 3–7 ms），紧接着的下一个进程不再付。它按文件算，不按打开的
次数算。因此：

- 两个二进制交替运行时，每个成对的场景跑偶数轮，谁先跑逐轮交替；读结果时把“第一个跑的”和
  “第二个跑的”分开看。
- 分段测量（`stages`）每个二进制连着跑两遍，只比较各自的第二遍。
- 开跑前确认机器空闲。机器被别的进程占满时所有数字慢 5–10 倍并且随时间漂移；
  `07-performance-results/bb2be9a.md` 就是在这种条件下跑的，绝对值只能连同那个条件一起读。
- 每种配置只跑两三次时不取中位数，逐次列出。

## 3. 数据集

由 `import_bench generate` 生成，合成 JPEG / PNG / WebP 加 `tests/assets/images/` 的真实 HEIC / HEIF / AVIF / RAW 样本（每 20 张 1 张），按年 / 月 / 日嵌套。

| 编号 | 规模 | 分辨率 | 用途 | 预计体积 |
|---|---|---|---|---|
| A | 1 000 | 4000×3000（12 MP） | 单张成本：EXIF、尺寸、哈希、缩略图（含 12 MP 解码） | 约 3 GB |
| B | 10 000 | 800×600 | 主基线：导入全链路、重扫、各类变更、缩略图、watcher | 约 1.5 GB |
| C | 50 000 | 800×600 | 规模：扫描 / 差异 / 缺失检测随行数的增长 | 约 7 GB |
| D | 100 000 | 800×600 | 规模上限：事件载荷、DB 体积、内存是否随图库规模增长 | 约 14 GB |
| E | 2 000 | 800×600，`--depth 30` | 路径长度超过 MAX_PATH（260 字符） | 约 0.3 GB |

生成命令（在 `src-tauri` 下）：

```bash
S=../tests/assets/images
cargo bench --bench import_bench -- generate --count 1000  --res 4000x3000 --samples $S
cargo bench --bench import_bench -- generate --count 10000 --res 800x600   --samples $S
cargo bench --bench import_bench -- generate --count 50000 --res 800x600   --samples $S
cargo bench --bench import_bench -- generate --count 100000 --res 800x600  --samples $S
cargo bench --bench import_bench -- generate --count 2000  --res 800x600 --depth 30 --samples $S
```

生成器会在目录里留下清单；规格与清单不一致时拒绝运行，不会悄悄换掉数据集。

## 4. 导入与缩略图场景

| 场景 | 命令（`cargo bench --bench import_bench --` 之后） | 记录 | 通过条件 |
|---|---|---|---|
| 阶段分解 | `stages --count N --samples $S` | 遍历、EXIF、尺寸、哈希、写库、差异、缺失各自耗时与按格式的 p50 / p95 / p99；各格式缩略图单张延迟 | 各格式样本全部成功（已知失败样本单独列出） |
| 冷导入 | `cold --count N --samples $S` | 墙钟、files/s、MB/s、CPU 时间、平均核心数、读字节、峰值 RSS、事件数与载荷字节、DB 体积 | `rows_active` = 数据集文件数；`events_walk_error` = 0；`rehash_mb` ≈ 数据集体积 |
| 无变化重扫 | `noop --count N` | 同上 | `event_paths` 为 `0 / 0 / 0`；不读文件内容（`read_mb` 接近 0） |
| 1% 内容修改 | `modify --pct 1 --generation k`（k 递增） | 同上，另记 `rehash_mb` | `modified` = 改动文件数；`added` = `removed` = 0 |
| 1% 只改 mtime | `touch --pct 1` | 同上 | `modified` = 0（内容未变不应触发重建）；需重新哈希的字节数 = 被触碰文件的体积 |
| 1% 新增 / 删除 / 改名 | `churn --pct 1` | 同上 | 新增与改名后的新路径入库；删除与改名前的旧路径标记缺失 |
| 大文件 | `large --large-files 4 --large-mb 200` | 哈希吞吐、峰值 RSS | 4 个文件全部入库；RSS 增量与文件大小无关（流式读取）。量完即删（`131354d`）；之后的 `noop` 会把这 4 行记成缺失，再做小文件场景之前先跑 `cold` |
| 长路径 | E 上跑 `cold` / `noop` / `thumbs` | 同冷导入 | 全部入库，无遍历错误 |
| 权限失败 | `perm --n 20` | 是否上报遍历错误；是否误标缺失 | A）`walk_errors_reported` ≥ 1 且其余文件照常处理；B）`rows_marked_missing` = 0 |
| 缩略图全量 | `thumbs --count N` | 总耗时、photos/s、平均核心数、峰值 RSS、轮数、缩略图体积 | `still_pending` = 0（已知失败样本除外）；无失败 |

仓库既有的目标（`tests/bench/scan_throughput.rs` 头部）：缩略图 ≥ 200 张/秒（S + M，8 核）、完整索引（含 EXIF）≥ 500 张/秒、10 万张照片的数据库 ≤ 50 MB。这些是 12 MP 真实照片之外的口径，本计划如实记录是否达到，不修改目标。

## 5. Watcher 场景

每个场景都是真实的 `notify` + 真实的 watcher 回调与消费线程（`scanner::consumer`），沙箱在数据集的隐藏目录里，不污染导入场景。

| 场景 | 命令 | 通过条件 |
|---|---|---|
| 注册耗时 | `watch-register --count N` | 只记录；用于评估 `watch()` 对导入和启动的影响 |
| 突发创建 | `watch-burst --n 3000` | 覆盖率 100%；记录收敛时间与收敛期间的内存增长 |
| 高速创建 | `watch-overflow --n 10000` | 覆盖率 100%（直接索引或随后的对账补齐） |
| 改名 | `watch-rename --n 500` | 旧路径标记缺失、新路径在库：100% |
| 删除 | `watch-delete --n 500` | 标记缺失：100%；不产生多余的 `added` |
| 原地改写 | `watch-modify --n 500` | 哈希更新：100%；“过期但仍可见” = 0 |
| 覆盖保存 | `watch-saveas --n 500` | 同上；不出现“先移除再新增”的闪动（`removed` = 0） |
| 边写边读 | `watch-slowwrite --large-files 5 --large-mb 200` | `stale_trials` = 0：最终大小与哈希必须等于写完的文件 |
| 整棵树移入 | `watch-treein --n 3000` | 覆盖率 100%：在监听范围之外建好一棵目录树，再整体移入监听目录（里面的文件不产生单个事件，只能靠目录提示触发的对账） |

“正在写入的文件”是时序竞争，必须重复多次；单次通过不算通过。

监听存活探针：每个 watcher 场景结束后，基准在监听目录里再写一个文件并等待它入库（最多 30 秒），把结果记为
`watch_alive_after_run` 与 `watch_alive_wait`。覆盖率不达标时先看这两个字段——监听已经失效和事件丢失是两种不同的故障。

## 6. 流程

1. 固定基线提交：`git status --short` 为空，记录 `git rev-parse HEAD`。
2. 构建一次 bench profile；中途不改动 `src-tauri` 下的任何文件。
3. 生成数据集，记录 `generate` 输出中的文件数与体积。
4. 每个场景跑 3 次，取中位数；第 1 次标注冷，后两次标注热。会改动数据集的场景（`modify` / `touch` / `churn` / `large`）每轮前重跑 `cold`。
5. watcher 场景每轮单独起进程，`--timeout-secs` 足够长以免把“未收敛”误判为“很慢”。
6. 结果写入 `07-performance-results/<commit>.md`，列出每条命令的原始输出摘要。
7. 之后每个优化提交重复第 4–6 步，只跑受影响的场景，并在同一份结果文件里追加“改动后”一节。

前后对比的方法（基线 `af1fc49` 的实测表明同一二进制在不同时刻可以差 4–14 倍，见该结果文件的“环境噪声”）：

- 基线二进制另存一份（`target/la-bench/bin/import_bench-<基线>.exe`），与新二进制在**同一段连续时间内交替运行**（A-B-A-B），各取中位数；不拿新数字去比另一天记下的旧数字。
- 运行期间记录可用内存、CPU 负载和占用 CPU 的其它进程；有持续占用的后台进程时在结果里写明。
- 两边都用 bench profile。dev profile 的数字只用于归因实验和功能验证，不写进对比结论。
- 正确性场景（覆盖率、过期状态）先于耗时：一边不达标时，耗时对比没有意义。

## 7. 结果文件格式

```markdown
# 性能结果 · <短哈希>

- 日期 / 机器 / 构建 profile / HEAD
- 数据集清单（编号、规模、文件数、体积、冷热）

## 导入
| 场景 | 数据集 | 墙钟 | files/s | MB/s | CPU s | 平均核心 | 读 MB | 峰值 RSS | 备注 |

## Watcher
| 场景 | 期望 | 达成 | 覆盖率 | 收敛时间 | 结论 |

## 命令与原始输出
（逐条）

## NOT RUN
（逐条并写明原因）
```

## 8. 本计划不覆盖的内容

| 项目 | 原因 | 由谁覆盖 |
|---|---|---|
| 前端滚动 fps、交互延迟 | 本基准不运行前端 | `tests/bench/scroll_fps.ts` 与 Playwright（`tests/e2e/performance.spec.ts`） |
| OCR 能耗 | OCR 默认关闭，模型加载与推理另有一套基准 | `ocr_search_bench.rs` |
| macOS / Linux | 本机只有 Windows | 各平台 CI 或实机，结果标注 NOT RUN |
| 外置盘 / 网络盘 / WSL | 本机只有本地 NTFS | 实机，结果标注 NOT RUN |
| 冷页缓存下的读取量 | Windows 上无法无管理员清空缓存 | 以 `read_mb` 的 I/O 计数为准，冷热分别标注 |
