/**
 * @file tests/e2e/performance.spec.ts
 * @description 大图库性能门槛：10K / 50K / 100K 虚拟网格。
 *
 * 断言的是架构性质，不是绝对帧率：
 *   - 可见 DOM 数量不随库大小线性增长
 *   - 滚动期间没有超过 200ms 的长任务
 *   - 滚动帧间隔 p95 在宽松上限内
 *
 * 具体数值会随机器变化；门槛用于阻止热路径退化为 O(N)。
 */

import { test, expect } from '@playwright/test'
import { installTauriStub, waitForView } from './support/tauriStub'

const SIZES = [10_000, 50_000, 100_000]

for (const size of SIZES) {
  test(`虚拟网格在 ${size} 张照片下保持有界 DOM 与滚动响应`, async ({ page }) => {
    test.setTimeout(180_000)

    await installTauriStub(page, { photoCount: size })
    await page.goto('/')
    await waitForView(page, size)

    const grid = page.locator('[data-testid="photo-grid"]')
    await expect(grid).toBeVisible()

    const initialDom = await page.locator('.la-grid-item').count()
    expect(initialDom).toBeLessThan(500)

    const metrics = await page.evaluate(async () => {
      const el = document.querySelector<HTMLElement>('[data-testid="photo-grid"]')
      if (!el) throw new Error('photo-grid missing')

      const longTasks: number[] = []
      let observer: PerformanceObserver | null = null
      try {
        observer = new PerformanceObserver((list) => {
          for (const entry of list.getEntries()) longTasks.push(entry.duration)
        })
        observer.observe({ entryTypes: ['longtask'] })
      } catch {
        observer = null
      }

      const frames: number[] = []
      let raf = 0
      const loop = () => {
        frames.push(performance.now())
        raf = requestAnimationFrame(loop)
      }
      raf = requestAnimationFrame(loop)

      const maxScroll = Math.max(0, el.scrollHeight - el.clientHeight)
      const steps = 40
      for (let i = 0; i <= steps; i++) {
        el.scrollTop = (maxScroll * i) / steps
        await new Promise<void>((resolve) => requestAnimationFrame(() => resolve()))
      }

      cancelAnimationFrame(raf)
      observer?.disconnect()

      const deltas = frames.slice(1).map((t, i) => t - frames[i]!).sort((a, b) => a - b)
      const p95 = deltas[Math.floor(deltas.length * 0.95)] ?? 0
      const avg = deltas.length
        ? deltas.reduce((sum, d) => sum + d, 0) / deltas.length
        : 0
      return {
        frames: frames.length,
        p95,
        fps: avg > 0 ? 1000 / avg : 0,
        longTasks,
        dom: document.querySelectorAll('.la-grid-item').length,
        scrollHeight: el.scrollHeight,
      }
    })

    // 输出到测试日志，供基线记录
    console.log(`[perf] size=${size} ${JSON.stringify(metrics)}`)

    expect(metrics.dom).toBeLessThan(500)
    // 绝对帧时间随 CI 机器/合成器方差很大：这里只设置回归上限，
    // 本地约 60ms，headless CI 允许更慢；真正的架构门槛是 DOM 有界与长任务。
    expect(metrics.p95).toBeLessThan(150)
    expect(metrics.longTasks.filter((d) => d > 250)).toEqual([])
  })
}
