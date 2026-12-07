/**
 * @file tests/e2e/layout.spec.ts
 * @description 主框架视觉连续性回归：
 *   - 侧边栏与右侧工具栏 / 状态栏之间不能出现透明缝隙
 *   - 侧边栏分隔条不占布局宽度，但拖拽调整宽度的能力保持不变
 *
 * 背景：
 *   侧边栏右侧曾有一条 4px 宽、背景透明的拖拽分隔条布局列。它透出的是
 *   应用背景色（深色 #000 / 浅色 #FFF），于是窗口被切成互不相连的三块：
 *   顶部工具栏、内容区与侧边栏之间，以及底部状态栏与侧边栏「设置」之间
 *   各有一条明显缝隙。分隔条改为绝对定位后，缝隙消失，命中区仍然存在。
 */

import { test, expect } from '@playwright/test'
import { installTauriStub, waitForGridItems } from './support/tauriStub'

test.describe('主框架布局', () => {
  test.beforeEach(async ({ page }) => {
    await installTauriStub(page)
    await page.goto('/')
    await page.waitForSelector('nav', { timeout: 15_000 })
    await waitForGridItems(page, 1)
  })

  test('侧边栏与工具栏、状态栏之间没有透明缝隙', async ({ page }) => {
    const boxes = await page.evaluate(() => {
      const rect = (selector: string) => {
        const el = document.querySelector(selector)
        if (!el) throw new Error(`missing ${selector}`)
        const b = el.getBoundingClientRect()
        return { left: b.left, right: b.right, top: b.top, bottom: b.bottom }
      }
      return { aside: rect('aside'), header: rect('header'), footer: rect('footer'), main: rect('main') }
    })

    // 侧边栏右缘必须与工具栏 / 状态栏 / 内容区的左缘相接（允许 1px 亚像素误差）。
    expect(Math.abs(boxes.header.left - boxes.aside.right)).toBeLessThanOrEqual(1)
    expect(Math.abs(boxes.footer.left - boxes.aside.right)).toBeLessThanOrEqual(1)
    expect(Math.abs(boxes.main.left - boxes.aside.right)).toBeLessThanOrEqual(1)

    // 工具栏、内容区、状态栏三者纵向也要连续，不能出现缝隙。
    expect(Math.abs(boxes.main.top - boxes.header.bottom)).toBeLessThanOrEqual(1)
    expect(Math.abs(boxes.footer.top - boxes.main.bottom)).toBeLessThanOrEqual(1)
  })

  test('侧边栏宽度仍可拖拽调整', async ({ page }) => {
    const before = await page.evaluate(
      () => document.querySelector('aside')?.getBoundingClientRect().width ?? 0,
    )

    const handle = page.getByRole('separator', { name: '调整侧边栏宽度' })
    await expect(handle).toHaveCount(1)

    await page.mouse.move(before, 400)
    await page.mouse.down()
    await page.mouse.move(before + 60, 400, { steps: 6 })
    await page.mouse.up()

    await expect
      .poll(async () => page.evaluate(() => document.querySelector('aside')?.getBoundingClientRect().width ?? 0))
      .toBeGreaterThan(before + 40)
  })
})
