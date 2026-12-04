# `src/features/library` — 下一代（V2）视图层

> **状态（2026-12-04）：固定网格、瀑布流与预览层均已接线。**
> `src/components/grid/PhotoGrid.tsx` 渲染 `VirtualPhotoGrid` / `WaterfallGridV2`，
> 数据直接来自 `collectionStore` 的 facade 集合（`selectFacadeCollection`）。
> 大图预览统一由 `preview/PreviewController.ts` 驱动，`preview/previewSource.ts`
> 负责 M → L/XL → original 图源阶梯；HEIC/RAW/TIFF 跳过 WebView 无法解码的原图，
> 直接使用后端 L 预览图。旧 `stores/previewStore.ts` 已删除。
> 布局或预览状态机有改动时，请跑 `src/__tests__/features/library/` 下的对拍测试。

## 它是什么

一套替代视图层：把「虚拟化网格 + 瀑布流 + 大图预览」按归一化集合（collection）驱动重写。

| 文件 | 职责 |
|---|---|
| `grid/VirtualPhotoGrid.tsx` | 固定网格渲染器，props 为 `{ collection, isLoading, isSynced, viewKey, onLoadMore, hasMore }`，保留 `data-testid="photo-grid"` / `data-grid-state` |
| `grid/WaterfallGridV2.tsx` | 瀑布流渲染器，props 同固定网格；`layoutId` 按 `photo-${id}` 设定，可与共享元素动画配合 |
| `hooks/usePhotoCollection.ts` | 生产查询层：分页 → 归一化写入 `photoEntityStore` / `collectionStore`，并设置当前活跃集合 |
| `hooks/usePhotoEntity.ts` | 单实体订阅（避免整表重渲染） |
| `hooks/useVirtualCollection.ts` | 可见范围计算（行/偏移/总高），支持 `resetKey` 滚动复位 |
| `hooks/useWaterfallLayout.ts` | 瀑布流布局状态封装，按 `collection.epoch` 区分重建与增量追加，并输出可见/中心 ID 供缩略图分层调度 |
| `layout/fixedGridLayout.ts` | 固定网格布局算法（几何与 `VirtualPhotoGrid` 对齐） |
| `layout/waterfallLayout.ts` | 贪心最短列瀑布流算法 + `globalIndex` 映射 |
| `layout/spatialIndex.ts` | 可见项空间索引 |
| `layout/layout.worker.ts` | 瀑布流全量重建 Worker（超过 2000 项时由 `useWaterfallLayout` 实例化） |
| `layout/types.ts` | 布局类型 |
| `preview/PreviewController.ts` | 预览状态机（打开/切换/关闭、飞入矩形、信息面板、胶片条、UI 隐藏、缩放、图源阶段）——生产预览的唯一状态源 |
| `preview/previewSource.ts` | 预览图源解析（M 缩略图 → L/XL → original 阶梯；原图仅在放大后加载，HEIC/RAW/TIFF 只到 L） |

## 与现状的关系

- **数据层已经是 V2**：`photoEntityStore` + `collectionStore`（见 `AGENTS.md` → ADR-002）在生产路径上，
  视图层直接消费 `PhotoCollection`（`orderedIds` + `sections`），省掉了 facade `groups[]` 的派生与整表重建。
- **`collection.epoch`**：`replaceFirstPage` / `removeIds` 时自增，`appendPage` 不自增。
  布局层据此区分「视图切换后的全量重建」与「分页增量追加」。
- **预览层**：`PreviewController` 是唯一预览状态源。`PhotoPreview` / `PreviewImage` /
  `PreviewToolbar` / `Filmstrip` / `ExifPanel`、网格格子与 `useKeyboard` 均直接订阅它；
  `PreviewImage` 把当前可用的最高质量图源写入控制器（`setSource` / `setLoadingStage`），
  手势缩放通过 `setTransform` 回写。旧 `stores/previewStore.ts` 已删除。

## 数据层现状

生产视图已由 `usePhotoCollection`（普通视图）与 `useTagPhotoQuery`（标签视图）
写入 `photoEntityStore` + `collectionStore`。预览、批量操作栏、状态栏、键盘与
右键菜单都直接消费实体/集合 store。`photoStore` facade、`usePhotoData`、旧
`VirtualGrid` / `WaterfallGrid` 及其布局 Hook、`thumbnailLoader` 兼容层均已删除。
