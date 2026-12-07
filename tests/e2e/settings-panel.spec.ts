/**
 * @file tests/e2e/settings-panel.spec.ts
 * @description 设置面板交互回归：
 *   - 点击遮罩不会关闭面板（避免误触丢失配置）
 *   - 外观/导入/性能/存储分区都包含可交互的设置项
 */

import { test, expect } from '@playwright/test'
import { installTauriStub, waitForGridItems } from './support/tauriStub'

test.describe('设置面板', () => {
  test.beforeEach(async ({ page }) => {
    await installTauriStub(page)
    await page.goto('/')
    await page.waitForSelector('nav', { timeout: 15_000 })
    await waitForGridItems(page, 1)
  })

  test('点击遮罩不会关闭设置面板', async ({ page }) => {
    await page.getByRole('button', { name: '设置' }).click()

    const dialog = page.getByRole('dialog', { name: '设置' })
    await expect(dialog).toBeVisible()

    // 面板居中，视口左上角属于遮罩区域。
    await page.mouse.click(5, 120)
    await page.waitForTimeout(200)
    await expect(dialog).toBeVisible()
  })

  test('各分区包含真正的可配置项', async ({ page }) => {
    await page.getByRole('button', { name: '设置' }).click()
    await expect(page.getByRole('dialog', { name: '设置' })).toBeVisible()

    await page.getByRole('button', { name: '外观' }).click()
    await expect(page.getByText('默认布局')).toBeVisible()
    await expect(page.getByText('外观主题')).toBeVisible()

    await page.getByRole('button', { name: '导入', exact: true }).click()
    await expect(page.getByText('实时监听文件变化')).toBeVisible()
    await expect(page.getByText('扫描行为')).toHaveCount(0)

    await page.getByRole('button', { name: '性能' }).click()
    await expect(page.getByText('工作线程数')).toBeVisible()
    await expect(page.getByText('滚动时预加载')).toBeVisible()
    await expect(page.getByText('启动时补全缩略图')).toBeVisible()

    await page.getByRole('button', { name: '存储' }).click()
    await expect(page.getByText('回收站保留期')).toBeVisible()
    await expect(page.getByText('缩略图缓存上限')).toBeVisible()
  })
})
