/**
 * P-03 基准：photoEntityStore 的批量更新开销。
 *
 * 目标不是「证明 Map 更快」，而是测量在十万级实体下：
 *   1. 一次 upsertMany(100) 的耗时（当前 Record 实现的复制成本）
 *   2. 一次 patch(id) 的耗时（单条更新是否也复制整个集合）
 *   3. 连续 100 次 patch 的总耗时（真实交互：滚动中不断到达收藏/缩略图更新）
 *
 * 运行：npx tsx tests/bench/entity_store.bench.ts
 */

import { usePhotoEntityStore } from '../../src/stores/photoEntityStore'
import type { PhotoEntity } from '../../src/domain/photo/photoTypes'

const TOTAL = 100_000

function makeEntity(i: number): PhotoEntity {
  return {
    id: `photo-${i}`,
    fileName: `IMG_${String(i).padStart(6, '0')}.jpg`,
    width: 4000,
    height: 3000,
    orientation: 1,
    createdAt: `2024-01-${String((i % 28) + 1).padStart(2, '0')}T10:00:00Z`,
    isFavorite: false,
    isDeleted: false,
    thumbnailS: null,
    thumbnailM: null,
    format: 'jpeg',
    folderPath: '/photos',
  }
}

function seed(): void {
  const store = usePhotoEntityStore.getState()
  store.clear()
  // 分块灌入，避免一次性构造 10 万个对象的数组把内存打满
  const chunk = 5_000
  for (let start = 0; start < TOTAL; start += chunk) {
    const batch: PhotoEntity[] = []
    for (let i = start; i < Math.min(start + chunk, TOTAL); i++) batch.push(makeEntity(i))
    store.upsertMany(batch)
  }
}

function time(label: string, fn: () => void, iterations = 1): number {
  // 预热一次，避免把 JIT 编译时间算进来
  fn()
  const start = performance.now()
  for (let i = 0; i < iterations; i++) fn()
  const elapsed = performance.now() - start
  const per = elapsed / iterations
  console.log(`${label}: ${per.toFixed(3)} ms/op (${iterations} ops, total ${elapsed.toFixed(1)} ms)`)
  return per
}

console.log(`seed: ${TOTAL.toLocaleString()} entities`)
seed()

const store = usePhotoEntityStore.getState()
console.log(`store size: ${store.byId.size.toLocaleString()}`)

// 1. 批量追加一页（100 条，分页加载的真实规模）
time(
  'upsertMany(100)',
  () => {
    const batch: PhotoEntity[] = []
    for (let i = 0; i < 100; i++) batch.push(makeEntity(TOTAL + i))
    usePhotoEntityStore.getState().upsertMany(batch)
  },
  20,
)

// 2. 单条 patch（收藏切换、缩略图就绪）
time(
  'patch(id)',
  () => {
    usePhotoEntityStore.getState().patch(`photo-${Math.floor(Math.random() * TOTAL)}`, {
      isFavorite: true,
    })
  },
  200,
)

// 3. 连续 100 次 patch（滚动时事件批量到达）
time(
  'patch x100',
  () => {
    for (let i = 0; i < 100; i++) {
      usePhotoEntityStore.getState().patch(`photo-${i * 37 % TOTAL}`, { isFavorite: true })
    }
  },
  10,
)

// 4. 批量移除（删除 100 张）
time(
  'removeMany(100)',
  () => {
    const ids: string[] = []
    for (let i = 0; i < 100; i++) ids.push(`photo-${i}`)
    usePhotoEntityStore.getState().removeMany(ids)
  },
  10,
)
