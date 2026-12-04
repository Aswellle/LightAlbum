/**
 * @file tests/e2e/preview-boundary.spec.ts
 * @description 预览层验收测试：真实用户交互 + 边界情况
 *
 * 覆盖的不变量（都通过真实的预览控制器与 DOM 交互驱动）：
 *   1. 点击任意格子都能打开预览，初始图源立即可见
 *   2. 左右切换在首尾停止，不循环、不越界
 *   3. 胶片条是 5 张滑动窗口，点击跳转到正确索引
 *   4. Esc / 关闭按钮退出预览，退出后不残留覆盖层
 *   5. 滚轮缩放上限 400%，缩回 100% 后 HUD 消失
 *   6. 快速连按方向键不崩溃、不闪空帧，最终停在边界
 *   7. 单张照片时左右键与导航箭头都不可用
 *   8. 空图库时预览相关快捷键不崩溃，也不会打开覆盖层
 *   9. 瀑布流入口打开预览后使用同一份 orderedIds
 *  10. 大数据集滚动到底部后打开最后一张，计数与全量集合一致
 */

import { test, expect, type Page, type Locator } from '@playwright/test'
import {
  drainProbe,
  expectNoRenderCrash,
  installTauriStub,
  makePhotos,
  waitForGridItems,
} from './support/tauriStub'

const PREVIEW = '[data-testid="preview-root"]'

async function openPreviewAt(page: Page, nth: number): Promise<Locator> {
  await waitForGridItems(page, nth + 1)
  await page.locator('.la-grid-item').nth(nth).click()
  const preview = page.locator(PREVIEW)
  await expect(preview).toBeVisible({ timeout: 10_000 })
  await expect(preview.locator('img').first()).toBeVisible({ timeout: 10_000 })
  return preview
}

/** 工具栏计数与文件名（工具栏 2s 后会隐藏，调用方需在此之前读取） */
async function expectPreviewAt(
  preview: Locator,
  index: number,
  total: number,
  fileName: string,
): Promise<void> {
  const header = preview.locator('header')
  await expect(header).toContainText(`${index} / ${total}`)
  await expect(header).toContainText(fileName)
}

test.describe('预览层边界验收', () => {
  test('点击首尾之外的任意格子：打开的就是该照片', async ({ page }) => {
    await installTauriStub(page)
    await page.goto('/')
    await page.waitForSelector('nav', { timeout: 15_000 })

    const preview = await openPreviewAt(page, 4)
    await expectPreviewAt(preview, 5, 12, 'p-4.jpg')
    await expectNoRenderCrash(page)
  })

  test('方向键切图：首尾停止，不循环', async ({ page }) => {
    await installTauriStub(page)
    await page.goto('/')
    await page.waitForSelector('nav', { timeout: 15_000 })

    const preview = await openPreviewAt(page, 0)
    await expectPreviewAt(preview, 1, 12, 'p-0.jpg')

    // 首张再按左：必须停在 1 / 12
    await page.keyboard.press('ArrowLeft')
    await page.waitForTimeout(150)
    await expectPreviewAt(preview, 1, 12, 'p-0.jpg')

    // 一路到末张，再多按一次：必须停在 12 / 12
    for (let i = 0; i < 11; i++) await page.keyboard.press('ArrowRight')
    await expectPreviewAt(preview, 12, 12, 'p-11.jpg')
    await page.keyboard.press('ArrowRight')
    await page.waitForTimeout(150)
    await expectPreviewAt(preview, 12, 12, 'p-11.jpg')

    await expectNoRenderCrash(page)
  })

  test('工具栏导航箭头同样在边界停止', async ({ page }) => {
    await installTauriStub(page)
    await page.goto('/')
    await page.waitForSelector('nav', { timeout: 15_000 })

    const preview = await openPreviewAt(page, 0)
    // 悬停唤出箭头；首张没有「上一张」。
    // 用鼠标坐标而不是 locator.hover()：原图/底图两层在交接期会互相遮挡，
    // locator.hover() 会因「另一个 div 拦截指针」而一直重试。
    await page.mouse.move(640, 400)
    await page.waitForTimeout(100)
    await expect(preview.getByRole('button', { name: '下一张' })).toBeVisible()
    await expect(preview.getByRole('button', { name: '上一张' })).toHaveCount(0)

    await preview.getByRole('button', { name: '下一张' }).click()
    await expectPreviewAt(preview, 2, 12, 'p-1.jpg')

    // 末张没有「下一张」
    for (let i = 0; i < 10; i++) await page.keyboard.press('ArrowRight')
    await expectPreviewAt(preview, 12, 12, 'p-11.jpg')
    await page.mouse.move(640, 400)
    await page.waitForTimeout(100)
    await expect(preview.getByRole('button', { name: '上一张' })).toBeVisible()
    await expect(preview.getByRole('button', { name: '下一张' })).toHaveCount(0)

    await expectNoRenderCrash(page)
  })

  test('胶片条：固定 5 张窗口，末张时点击首格跳到正确索引', async ({ page }) => {
    await installTauriStub(page)
    await page.goto('/')
    await page.waitForSelector('nav', { timeout: 15_000 })

    const preview = await openPreviewAt(page, 0)
    const thumbs = preview.locator('button[aria-label^="跳转到照片 "]')
    await expect(thumbs).toHaveCount(5)
    await expect(thumbs.first()).toHaveAttribute('aria-label', '跳转到照片 p-0')
    await expect(thumbs.first()).toHaveAttribute('aria-current', 'true')

    for (let i = 0; i < 11; i++) await page.keyboard.press('ArrowRight')
    await expectPreviewAt(preview, 12, 12, 'p-11.jpg')

    // 末张时窗口为 p-7…p-11；点第一格应回到 8 / 12
    await expect(thumbs).toHaveCount(5)
    await expect(thumbs.first()).toHaveAttribute('aria-label', '跳转到照片 p-7')
    await thumbs.first().click()
    await expectPreviewAt(preview, 8, 12, 'p-7.jpg')

    await expectNoRenderCrash(page)
  })

  test('关闭预览：Esc 与关闭按钮都能退出且不残留覆盖层', async ({ page }) => {
    await installTauriStub(page)
    await page.goto('/')
    await page.waitForSelector('nav', { timeout: 15_000 })

    let preview = await openPreviewAt(page, 2)
    await page.keyboard.press('Escape')
    await expect(preview).toHaveCount(0, { timeout: 5_000 })

    // 再次打开，用工具栏关闭按钮
    preview = await openPreviewAt(page, 3)
    await preview.locator('button[aria-label^="关闭预览"]').click()
    await expect(preview).toHaveCount(0, { timeout: 5_000 })

    await expect(page.locator('.la-grid-item')).toHaveCount(12)
    await expectNoRenderCrash(page)
  })

  test('滚轮缩放：上限 400%，缩回 100% 后 HUD 消失', async ({ page }) => {
    await installTauriStub(page)
    await page.goto('/')
    await page.waitForSelector('nav', { timeout: 15_000 })

    const preview = await openPreviewAt(page, 0)
    const image = preview.locator('img').first()
    await expect(image).toBeVisible()

    // 合成 ctrl+wheel：deltaY=-1000 两次 → 1 → 2 → 4（上限）
    const wheel = (deltaY: number) =>
      image.evaluate((el, dy) => {
        el.dispatchEvent(
          new WheelEvent('wheel', {
            deltaY: dy,
            deltaMode: 0,
            ctrlKey: true,
            bubbles: true,
            cancelable: true,
          }),
        )
      }, deltaY)

    await wheel(-1000)
    await wheel(-1000)
    await expect(preview.getByText('400%')).toBeVisible({ timeout: 5_000 })

    // 继续放大：仍应停在 400%
    await wheel(-1000)
    await expect(preview.getByText('400%')).toBeVisible()

    // 缩回：400% → 0% 被 clamp 到 100%，HUD 应消失
    await wheel(1000)
    await wheel(1000)
    await expect(preview.getByText('400%')).toHaveCount(0, { timeout: 5_000 })

    // 缩放后仍可正常切换，且新照片回到 Fit
    await page.keyboard.press('ArrowRight')
    await expectPreviewAt(preview, 2, 12, 'p-1.jpg')

    await expectNoRenderCrash(page)
  })

  test('快速连按方向键：不崩溃、不闪空帧，最终停在边界', async ({ page }) => {
    await installTauriStub(page)
    await page.goto('/')
    await page.waitForSelector('nav', { timeout: 15_000 })

    const preview = await openPreviewAt(page, 0)
    await page.waitForTimeout(250)
    await drainProbe(page)

    for (let i = 0; i < 30; i++) await page.keyboard.press('ArrowRight')
    for (let i = 0; i < 30; i++) await page.keyboard.press('ArrowLeft')
    await page.waitForTimeout(300)

    await expectPreviewAt(preview, 1, 12, 'p-0.jpg')
    const frames = await drainProbe(page)
    expect(frames.filter((f) => f.crashed).length).toBe(0)
    expect(frames.filter((f) => f.previewOpen && f.previewImgs === 0).length).toBe(0)

    await expectNoRenderCrash(page)
  })

  test('单张照片：左右键与导航箭头都无效，计数始终 1 / 1', async ({ page }) => {
    await installTauriStub(page, { photos: makePhotos('solo', 1) })
    await page.goto('/')
    await page.waitForSelector('nav', { timeout: 15_000 })

    const preview = await openPreviewAt(page, 0)
    await expectPreviewAt(preview, 1, 1, 'solo-0.jpg')

    await page.keyboard.press('ArrowLeft')
    await page.keyboard.press('ArrowRight')
    await page.waitForTimeout(150)
    await expectPreviewAt(preview, 1, 1, 'solo-0.jpg')

    await page.mouse.move(640, 400)
    await page.waitForTimeout(100)
    await expect(preview.getByRole('button', { name: '上一张' })).toHaveCount(0)
    await expect(preview.getByRole('button', { name: '下一张' })).toHaveCount(0)

    await expectNoRenderCrash(page)
  })

  test('空图库：预览快捷键安全，且不会打开覆盖层', async ({ page }) => {
    await installTauriStub(page, { photos: [], favorites: [], tagged: [], tags: [] })
    await page.goto('/')
    await page.waitForSelector('nav', { timeout: 15_000 })
    await expect(page.locator('[data-testid="photo-grid"]')).toHaveAttribute(
      'data-grid-state',
      'empty',
      { timeout: 15_000 },
    )

    for (const key of ['ArrowLeft', 'ArrowRight', 'Escape', 'i', 'f', ' ']) {
      await page.keyboard.press(key)
    }
    await page.waitForTimeout(200)

    await expect(page.locator(PREVIEW)).toHaveCount(0)
    await expectNoRenderCrash(page)
  })

  test('瀑布流入口：预览使用同一份 orderedIds，末张停止', async ({ page }) => {
    await installTauriStub(page)
    await page.goto('/')
    await page.waitForSelector('nav', { timeout: 15_000 })
    await waitForGridItems(page, 1)

    await page.getByRole('button', { name: '瀑布流布局' }).click()
    await expect(page.locator('[data-testid="photo-grid"]')).toHaveAttribute(
      'data-grid-state',
      'content',
      { timeout: 10_000 },
    )
    await waitForGridItems(page, 1)

    const preview = await openPreviewAt(page, 0)
    await expectPreviewAt(preview, 1, 12, 'p-0.jpg')

    for (let i = 0; i < 12; i++) await page.keyboard.press('ArrowRight')
    await expectPreviewAt(preview, 12, 12, 'p-11.jpg')

    await expectNoRenderCrash(page)
  })

  test('大数据集：滚动到底部打开最后一张，计数对齐全量集合', async ({ page }) => {
    await installTauriStub(page, { photos: makePhotos('big', 200) })
    await page.goto('/')
    await page.waitForSelector('nav', { timeout: 15_000 })
    await waitForGridItems(page, 1)

    const grid = page.locator('[data-testid="photo-grid"]')
    await grid.evaluate((el) => {
      el.scrollTop = el.scrollHeight
    })

    const lastCell = page.locator('[data-photo-id="big-199"]')
    await expect(lastCell).toBeVisible({ timeout: 10_000 })
    await lastCell.click()

    const preview = page.locator(PREVIEW)
    await expect(preview).toBeVisible({ timeout: 10_000 })
    await expectPreviewAt(preview, 200, 200, 'big-199.jpg')

    await page.keyboard.press('ArrowLeft')
    await expectPreviewAt(preview, 199, 200, 'big-198.jpg')

    await expectNoRenderCrash(page)
  })
})
