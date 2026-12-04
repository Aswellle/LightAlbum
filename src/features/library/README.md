# `src/features/library` — 下一代（V2）视图层

> **状态（2026-12-04）：固定网格与瀑布流已接线；预览层尚未接线。**
> `src/components/grid/PhotoGrid.tsx` 已改为渲染 `VirtualPhotoGrid` / `WaterfallGridV2`，
> 数据直接来自 `collectionStore` 的 facade 集合（`selectFacadeCollection`）。
> 大图预览仍使用 `src/components/preview/**` + `previewStore`；
> `preview/PreviewController.ts` 与 `preview/previewSource.ts` 尚未接入。
> 布局或接线有改动时，请跑 `src/__tests__/features/library/` 下的布局对拍测试。

## 它是什么

一套替代视图层：把「虚拟化网格 + 瀑布流 + 大图预览」按归一化集合（collection）驱动重写。

| 文件 | 职责 |
|---|---|
| `grid/VirtualPhotoGrid.tsx` | 固定网格渲染器，props 为 `{ collection, isLoading, isSynced, viewKey, onLoadMore, hasMore }`，保留 `data-testid="photo-grid"` / `data-grid-state` |
| `grid/WaterfallGridV2.tsx` | 瀑布流渲染器，props 同固定网格；`layoutId` 按 `photo-${id}` 设定，可与共享元素动画配合 |
| `hooks/usePhotoCollection.ts` | 独立查询 → 归一化写入 `collectionStore`（当前生产路径未使用；生产数据由 `usePhotoData` / `useTagPhotoQuery` 写入 facade 集合） |
| `hooks/usePhotoEntity.ts` | 单实体订阅（避免整表重渲染） |
| `hooks/useVirtualCollection.ts` | 可见范围计算（行/偏移/总高），支持 `resetKey` 滚动复位 |
| `hooks/useWaterfallLayout.ts` | 瀑布流布局状态封装，按 `collection.epoch` 区分重建与增量追加 |
| `layout/fixedGridLayout.ts` | 固定网格布局算法（几何与现役 `VirtualGrid` 对齐） |
| `layout/waterfallLayout.ts` | 贪心最短列瀑布流算法 + `globalIndex` 映射 |
| `layout/spatialIndex.ts` | 可见项空间索引 |
| `layout/layout.worker.ts` | 布局 worker（**尚未被实例化**：仓库内没有 `new Worker(...)`） |
| `layout/types.ts` | 布局类型 |
| `preview/PreviewController.ts` | 预览状态机（打开/切换/关闭）— **尚未接线** |
| `preview/previewSource.ts` | 预览图源解析（缩略图 → 原图阶梯）— **尚未接线** |

## 与现状的关系

- **数据层已经是 V2**：`photoEntityStore` + `collectionStore`（见 `AGENTS.md` → ADR-002）在生产路径上，
  视图层直接消费 `PhotoCollection`（`orderedIds` + `sections`），省掉了 facade `groups[]` 的派生与整表重建。
- **`collection.epoch`**：`replaceFirstPage` / `removeIds` 时自增，`appendPage` 不自增。
  布局层据此区分「视图切换后的全量重建」与「分页增量追加」。
- **后续步骤**：把预览层切到 `PreviewController`，需要替换 `previewStore` 的全部消费方
  （`PhotoPreview` / `PreviewImage` / `Filmstrip` / `PreviewToolbar` / 网格格子），
  并完成一次全量视觉回归；建议单独排期。

## 为什么保留 `usePhotoCollection`

生产视图暂时仍由 `usePhotoData` / `useTagPhotoQuery` 写 facade 集合（其他组件——
预览、批量操作栏、状态栏——仍依赖 `photoStore`）。`usePhotoCollection` 是将来
去掉 facade 时使用的查询层；当前不要让它与 `usePhotoData` 同时写同一个集合。
