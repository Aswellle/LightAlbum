/**
 * @file tests/e2e/ocr-search.spec.ts
 * @description 图片文字搜索（OCR）的最小端到端链路：
 *   切换搜索范围为「图片文字」→ 输入命中文字 → 网格只显示命中照片 → 打开预览。
 *
 * Tauri IPC 由 tests/e2e/support/tauriStub.ts 注入：OCR 状态默认为已启用、
 * 模型已安装，`photos_list` 在 filter.ocrText 存在时只返回第一张照片。
 */

import { test, expect } from '@playwright/test'
import { installTauriStub, readInvokes, waitForGridItems } from './support/tauriStub'

test.describe('图片文字搜索', () => {
  test('切换范围、按图片文字筛选并打开照片', async ({ page }) => {
    await installTauriStub(page, { photoCount: 4 })
    await page.goto('/')
    await waitForGridItems(page, 1)

    const input = page.getByPlaceholder('搜索照片…')
    await input.click()

    const scopeButton = page.getByRole('button', { name: /搜索范围/ })
    await expect(scopeButton).toBeVisible()
    // 全部 → 文件信息 → 图片文字
    await scopeButton.click()
    await scopeButton.click()
    await expect(scopeButton).toHaveAccessibleName(/图片文字/)

    await input.fill('发票')
    await waitForGridItems(page, 1)

    const cells = page.locator('[data-photo-id]')
    await expect(cells).toHaveCount(1)

    // 默认设置下单击打开大图预览
    await cells.first().click()
    await expect(
      page
        .locator('[data-testid="preview-root"]')
        .first(),
    ).toBeVisible({ timeout: 10_000 })
  })

  test('从设置页启用 OCR 并回填已有照片', async ({ page }) => {
    await installTauriStub(page, { photoCount: 4, ocrEnabled: false })
    await page.goto('/')
    await waitForGridItems(page, 1)

    await page.getByRole('button', { name: '设置' }).click()
    const dialog = page.getByRole('dialog', { name: '设置' })
    await expect(dialog).toBeVisible()

    await page.getByLabel('设置分类').getByRole('button', { name: '文字' }).click()
    const enableSwitch = page.getByRole('switch', { name: '启用本地文字识别' })
    await expect(enableSwitch).toBeVisible()
    await expect(enableSwitch).toHaveAttribute('aria-checked', 'false')

    // 默认勾选「索引已有照片」，打开开关即携带 backfill: true
    await enableSwitch.click()
    await expect(enableSwitch).toHaveAttribute('aria-checked', 'true')

    await expect
      .poll(async () => {
        const calls = (await readInvokes(page)).filter((i) => i.cmd === 'ocr_set_enabled')
        return calls.length
      })
      .toBeGreaterThan(0)
    const call = (await readInvokes(page)).find((i) => i.cmd === 'ocr_set_enabled')
    expect(call?.args).toMatchObject({ enabled: true, backfill: true })
  })
})
