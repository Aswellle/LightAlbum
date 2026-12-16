# OCR 图片文字搜索：准确率与性能实测

> 执行日期：2026-12-15 / 2026-12-16
> 测量环境：Windows 11 Home China（10.0.22631），Intel Core i5-1135G7（4 核 / 8 线程，2.40 GHz），16 GB RAM。
> 运行时：`ort` 2.0.0-rc.15，ONNX Runtime **1.31.0**，CPU Execution Provider（预编译包静态链接；系统提供 `DirectML.dll`，但未使用 DirectML EP）。
> 模型：`PP-OCRv6_small_det`（9,880,512 B）+ `PP-OCRv6_small_rec`（21,159,378 B），SHA-256 见 `ocr-search-implementation-audit.md` §12.2。
> 参数：单 worker；det `limit_side_len=736`、`max_side_limit=4000`；rec 高 48、宽 ≤ 3200；OCR 输入最长边 2048 px（产品默认）。
> 构建：`cargo build --release`（opt-level 3、LTO）。

## 1. 测试样本

| 样本 | 尺寸 | 内容 | 说明 |
|---|---|---|---|
| `fixture_text.png` | 1100×320 | 中英混排 3 行（LightAlbum / 本地照片文字搜索 / invoice-2026-0042） | 合成，ground truth 已知 |
| `fixture_receipt.png` | 1200×360 | 中文发票 3 行 | 合成 |
| `fixture_mixed.png` | 1200×360 | 英文登机牌 3 行 | 合成 |
| `fixture_dense.png` | 1200×520 | 英文铭牌 5 行（含长序列号） | 合成 |
| `fixture_street.png` | 1200×360 | 中英混排 3 行（咖啡招牌 / 营业时间 / 欢迎语） | 合成 |
| `docs/images/screenshot-library.png` | 约 2000×1300 | 真实应用截图 | 小字号 UI 文本，仅作压力样本，无逐字 ground truth |

## 2. 识别准确率（字符错误率 CER）

合成样本按「行文本完全一致」判定，规范化后与 ground truth 比较：

| 样本 | 参考行数 | 正确行数 | CER |
|---|---|---|---|
| `fixture_text` | 3 | 3 | **0%** |
| `fixture_receipt` | 3 | 3 | **0%** |
| `fixture_mixed` | 3 | 3 | **0%** |
| `fixture_dense` | 5 | 5 | **0%** |
| `fixture_street` | 3 | 3 | **0%** |

- 检测框全部命中，识别置信度 0.969–0.999。
- 以上 5 张 fixture 已固化为 `src-tauri/tests/fixtures/ocr/` 与自动化测试 `src-tauri/tests/ocr_golden_test.rs`（默认 `#[ignore]`，需要真实模型目录）；测试输出 `overall CER = 0.00% (0 edits / 250 chars)`，逐图耗时（debug 构建）1.7–4.0 s。
- 真实 UI 截图上，字号较大的文本（“设置”“全选本组”“9张照片 网格”“Ctrl+滚轮”）识别正确；大量 10–14 px 的界面小字出现低置信度误识别。该样本不作为产品准确率指标，只说明 OCR 对小字号文本的边界。

## 3. 速度

单张 `fixture_text.png`（det 输入约 2528×736），release 构建，同一进程 cold + warm 各一次：

| 阶段 | cold | warm（3 次稳定的中位数） |
|---|---|---|
| Session 初始化（det + rec） | 255–320 ms | — |
| det 推理 | 732 ms | **705 ms** |
| rec 推理（3 行） | 67 ms | **60 ms** |
| 合计 | — | **765 ms** |

说明：

- 首次测量时后台同时运行 cargo 编译，det 曾出现 1.4–2.0 s 的偏高值；上表
  为编译结束、机器空闲后的三次测量（705.5 / 705.8 / 705.2 ms，rec 59.9 /
  54.2 / 63.4 ms），波动小于 3%。
- 5 个合成样本的 warm 合计为 0.82 / 0.86 / 1.12 / 0.66 / 0.84 s（测量时后台在编译，存在噪声）；
  det 成本主要随输入像素数变化。
- 以单 worker 计，本机吞吐约 **1.3 张/秒**（约 **78 张/分钟**）。
  10 万张图库的首次全量索引约需 **21 小时**，属于后台低优先级任务；
  用户可暂停、退出后恢复，或只索引新照片。
- 官方 Python/PaddlePaddle 参考实现的对照未在当前环境执行（未安装
  paddleocr），因此不对“与官方完全一致”做断言；前后处理逐项取自官方源码
  （见审计文档 §12.3），端到端结果如上。

## 4. 内存与 CPU

| 指标 | 数值 | 方法 |
|---|---|---|
| 峰值工作集 | **621.9 MB** | PowerShell 每 50 ms 轮询 `WorkingSet64` |
| 进程 CPU 时间 | 1.02 s（cold + warm 两次完整推理） | `TotalProcessorTime` |
| 平均 CPU 占用 | 约 30% 单核（1.02 s CPU / 3.35 s 墙钟）；推理阶段约 0.5 s CPU / 0.76 s | 无独立功耗读数，仅作 proxy |
| 模型磁盘占用 | 31.2 MB（det 9.4 MB + rec 20.2 MB + 字典/清单） | 文件大小 |
| 安装包新增 | 模型按需下载，安装包不包含模型；ONNX Runtime 静态链接进可执行文件 | 构建产物 |

功耗：本机没有可信的硬件功耗读数，**未报告 Wh 或节能百分比**；CPU 时间与
利用率仅作为相对 proxy。

## 5. 检索质量（Query Recall@K / Precision@K）

**真实图库语料上的 Recall@K / Precision@K 尚未测量**（没有带标注的真实图库）。
已完成两层替代验证：

1. **微型语料（5 张合成图）**：`ocr_golden_test.rs` 把 5 张图的真实识别结果写入
   SQLite v8 的 FTS5 索引，每张图用第一行文本作为查询词（5 条查询均唯一命中）：
   **Recall@1 = 1.00，Precision@1 = 1.00**（5/5）。语料规模很小，只证明检索
   链路与 OCR 输出正确连接，不能代表真实图库质量。
2. **规模基准**（`src-tauri/tests/ocr_search_bench.rs`，debug 构建，含 FTS 触发器）：

| 语料规模 | 构建耗时 | FTS trigram 长查询 | `instr()` 2 字符短查询 | 无命中查询 |
|---|---|---|---|---|
| 10,000 | 3.5 s | **18.0 ms**（命中 200） | **47.9 ms**（命中 200） | 13.9 ms |
| 50,000 | 17.9 s | **85.8 ms**（命中 1,000） | **169.5 ms**（命中 1,000） | 39.6 ms |
| 100,000 | 50.3 s | **109.8 ms**（命中 2,000） | **334.4 ms**（命中 2,000） | 47.6 ms |

短查询回退仍是一次全表 `instr()` 扫描（10 万行约 334 ms），这是 1–2 字符查询的
成本上限；长查询走 FTS 索引。两者都沿用 keyset 分页，不加载全部结果。

3. **滚动性能回归**（`pnpm exec playwright test performance.spec.ts`，3/3 通过）：
   10,000 / 50,000 / 100,000 张照片下 DOM 节点保持 23–26 个，无退化。

功能正确性：

- 长查询（≥3 字符）走 FTS5 trigram，短查询（1–2 字符）走 `instr()` 回退，
  两者在 5 张合成样本的文本库上均返回正确照片；
- 私密相册照片不出现在全局结果中，也不进入队列；
- 同一内容（`file_hash` 相同）只识别一次，结果可复用。

后续需要真实图库（含中英文招牌、收据、截图）建立标注集，再补 Recall@K /
Precision@K 与 10k/50k/100k 检索延迟。

## 6. 复现步骤

```bash
# 1. 模型（固定 revision，SHA-256 见审计文档）
#    直接使用应用内下载，或手动下载到 _ocr_spike/models/{det,rec}

# 2. spike（仓库外的临时 crate，用于验证契约与基准）
cd _ocr_spike
cargo build --release
./target/release/ocr-spike.exe models/det/inference.onnx \
  models/rec/inference.onnx models/rec_chars.json fixture_text.png

# 3. 应用内测试
cd src-tauri
cargo test --test ocr_search_test
# 手动验证模型下载（约 31 MB）：
cargo test --test ocr_model_download -- --ignored --nocapture
# golden 图像推理 + 微型语料检索（需要模型目录）：
LIGHTALBUM_OCR_MODEL_DIR=<含 det.onnx/rec.onnx/rec_dict.json 的目录> \
  cargo test --test ocr_golden_test -- --ignored --nocapture
# 10k/50k/100k 检索基准：
cargo test --test ocr_search_bench -- --ignored --nocapture
```

## 7. 已知限制

- 检测框为轴对齐近似（官方为 minAreaRect 四边形），旋转文字会带入少量背景；
  后续可在 `ocr/preprocess.rs` 内替换为四点变换，不影响队列与检索契约。
- 单 worker、固定 1 张并发是刻意的低优先级设计；提高并发会增加 CPU 与内存占用。
- 小字号 UI 截图识别质量有限；产品定位是照片中的招牌、文档、收据等文字。
- macOS Apple Silicon 与 Linux x64 的构建/实测未在当前 Windows 主机执行，
  不能宣称已通过这些平台验证。
