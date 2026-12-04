# 大图库性能基线

> 对应 `tests/e2e/performance.spec.ts`。断言的是架构性质，不是某台机器的绝对帧率。

## 数据集

- 10,000 / 50,000 / 100,000 张照片，在浏览器内由 `tests/e2e/support/tauriStub.ts`
  的 `photoCount` 直接生成，避免 Playwright 序列化十万对象。
- 全部照片同尺寸、同格式、同一文件夹，按拍摄时间倒序返回；用于验证虚拟化与
  布局热路径，不覆盖 EXIF/缩略图解码耗时。

## 测量

- 打开「所有照片」，等待状态栏总数与网格内容一致。
- 记录初始可见格子数（`.la-grid-item`）。
- 在内容区执行 40 步从顶到底的滚动，每步等待一个 `requestAnimationFrame`。
- 同时采集：
  - rAF 帧间隔（p95 / 平均 FPS）
  - `PerformanceObserver` 的 `longtask`
  - 滚动结束后的可见 DOM 数量

## 门槛

| 指标 | 门槛 | 说明 |
|---|---|---|
| 可见 DOM | < 500 | 不得随库大小线性增长 |
| 帧间隔 p95 | < 150ms | 回归上限而非目标；本地约 60ms，headless CI 波动更大 |
| 长任务 | 无 > 250ms | 防止全量布局/全表重排回到主线程 |

## 基线样本（2026-12-05，headless Chromium）

| 数据集 | 可见 DOM | 帧 p95 | 平均 FPS | 最大长任务 |
|---|---|---|---|---|
| 10,000 | 24 | 63.9ms | 24.1 | 59ms |
| 50,000 | 26 | 64.3ms | 25.0 | 60ms |
| 100,000 | 23 | 60.3ms | 26.6 | 60ms |

可见 DOM 与长任务不随 10K → 100K 增长；帧率主要受 headless 合成器与
每步跳转整个视口影响。真实桌面 WebView2 的滚动应显著高于该样本。

> 开发态 console 日志曾主导该测量：滚动时每格缩略图与标签查询都会写入
> `console.debug`，Playwright 逐条序列化后 p95 被推到 90–125ms。
> `silent` 的高频 IPC 现在不再记录 DEBUG 日志，基线随之回到 60ms 左右。

## 缩略图生成延迟

`tests/bench/thumbnail_latency.rs` 用 4000×3000 的 JPEG 测一次完整原生调用
（解码 + 缩放/裁切 + WEBP 编码），覆盖 S/M/L/XL 四档。HEIC/RAW 走 sidecar，
不在该基准内。Criterion 报告会给出各档中位数与置信区间，用于比较算法或
依赖升级前后的回归；不同机器的绝对值不可直接比较。

样本（2026-12-05，Windows 开发机，release + LTO，12MP JPEG）：

| 档位 | 中位数 |
|---|---|
| S (200px) | ~130ms |
| M (600px) | ~280ms |
| L (1600px) | ~1.06s |
| XL (2560px) | ~2.26s |

耗时主要来自全分辨率解码与 Lanczos 重采样；L/XL 只在预览/放大时按需生成，
不影响网格首屏。

```bash
cd src-tauri
cargo bench --bench thumbnail_latency
```

## 运行

```bash
corepack pnpm exec playwright test tests/e2e/performance.spec.ts
```

日志中的 `[perf] size=...` 行即本次测量结果。
