/**
 * @file src/features/library/grid/gridState.ts
 * @description 网格四态判定（内容 / 骨架屏 / 空态 / 等待）
 *
 * 背景：
 *   旧实现只在 `isLoading || !isSynced` 时显示骨架屏，因此首次进入一个
 *   **本来就没有照片** 的视图时，也会先闪一小段骨架屏动画，再切换成空态。
 *   空视图没有任何内容可加载，骨架屏只是视觉残留。
 *
 * 新规则：
 *   - `contentHint === 'unknown'` 时先渲染静态的等待态（不播放加载动画），
 *     等查询结果到达后再决定内容或空态；
 *   - 只有已知该视图有照片（`nonEmpty`）时才显示骨架屏；
 *   - 已知为空（`empty`）时直接显示空态，即使在首次加载中也不播放动画；
 *   - 查询已经同步且确实为 0 张时始终显示空态（兜底 hint 缺失/失败）。
 */

export type ViewContentHint = 'empty' | 'nonEmpty' | 'unknown'

export type GridViewState = 'content' | 'skeleton' | 'empty' | 'pending' | 'error'

export interface GridStateInput {
  /** 集合内容是否已对应当前视图 */
  synced: boolean
  /** 首页是否仍在加载 */
  loading: boolean
  /** 当前集合中的照片数 */
  itemCount: number
  /** 视图元数据提供的空/非空提示 */
  contentHint?: ViewContentHint
  /** 查询是否失败（失败时不能伪装成空态或无限骨架屏） */
  error?: boolean
}

export function resolveGridState({
  synced,
  loading,
  itemCount,
  contentHint = 'unknown',
  error = false,
}: GridStateInput): GridViewState {
  // 已同步且确实有内容 —— 唯一会渲染照片的状态。
  // 已有内容时即使后台刷新失败也保留画面，不清空用户正在看的照片。
  if (synced && itemCount > 0) return 'content'

  // 查询失败且没有可显示的内容：显示错误态（可重试），
  // 不能落到空态（会误导为“没有照片”），也不能继续播放骨架屏。
  if (error) return 'error'

  // 元数据已确认该视图为空：直接显示空态，绝不播放骨架屏。
  if (contentHint === 'empty') return 'empty'

  // 已同步、未在加载且没有照片 —— 即使 hint 缺失也必须落到空态。
  if (synced && !loading) return 'empty'

  // 只有已知该视图有照片时才显示加载骨架屏。
  if (contentHint === 'nonEmpty') return 'skeleton'

  // 不知道是否为空：渲染静态等待态，避免空视图闪骨架屏。
  return 'pending'
}
