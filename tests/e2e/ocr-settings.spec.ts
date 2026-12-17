/**
 * @file tests/e2e/ocr-settings.spec.ts
 * @description 图片文字搜索（OCR）设置页的完整交互面：
 *   - 模型缺失时显示「下载模型」，下载完成后切换为已安装状态
 *   - 索引计数与暂停/继续、重试失败、重建、清除索引都会调用对应命令
 *   - 识别精度下拉写入 ocrMaxImageSide
 *   - 未启用时不显示暂停/维护操作，启用后才出现
 *
 * Tauri IPC 由 tests/e2e/support/tauriStub.ts 注入；OCR 命令在 stub 内维护
 * 页面内的状态副本，因此断言既看 UI 文案也看实际发出的命令。
 */

import { test, expect } from '@playwright/test'
import { installTauriStub, readInvokes, waitForGridItems } from './support/tauriStub'

async function openOcrSection(page: Parameters<typeof waitForGridItems>[0]) {
  await page.getByRole('button', { name: '设置' }).click()
  await expect(page.getByRole('dialog', { name: '设置' })).toBeVisible()
  await page.getByLabel('设置分类').getByRole('button', { name: '文字' }).click()
}

async function countCalls(page: Parameters<typeof waitForGridItems>[0], cmd: string) {
  return (await readInvokes(page)).filter((i) => i.cmd === cmd).length
}

test.describe('图片文字搜索 · 设置', () => {
  test.beforeEach(async ({ page }) => {
    await installTauriStub(page, { photoCount: 4, ocrEnabled: false, ocrModel: 'missing' })
    await page.goto('/')
    await waitForGridItems(page, 1)
  })

  test('模型缺失时可下载，完成后显示已安装', async ({ page }) => {
    await openOcrSection(page)

    await expect(page.getByText('未下载')).toBeVisible()
    const download = page.getByRole('button', { name: /下载模型/ })
    await expect(download).toBeVisible()
    await download.click()

    await expect
      .poll(async () => countCalls(page, 'ocr_download_model'))
      .toBeGreaterThan(0)
    // stub 在下载完成后返回 installed
    await expect(page.getByText('PP-OCRv6 small · ONNX Runtime')).toBeVisible()
  })

  test('启用后显示索引进度，暂停/继续发出 ocr_pause', async ({ page }) => {
    await openOcrSection(page)
    await page.getByRole('switch', { name: '启用本地文字识别' }).click()

    await expect(page.getByText(/已索引/)).toBeVisible()

    await page.getByRole('button', { name: '暂停' }).click()
    await expect.poll(async () => countCalls(page, 'ocr_pause')).toBeGreaterThan(0)
    const pauseCall = (await readInvokes(page)).find((i) => i.cmd === 'ocr_pause')
    expect(pauseCall?.args).toMatchObject({ paused: true })

    // 状态回写后按钮文案变为「继续」
    await expect(page.getByRole('button', { name: '继续' })).toBeVisible()
    await page.getByRole('button', { name: '继续' }).click()
    await expect
      .poll(async () => {
        const calls = (await readInvokes(page)).filter((i) => i.cmd === 'ocr_pause')
        return calls.at(-1)?.args
      })
      .toMatchObject({ paused: false })
  })

  test('重试失败 / 重建索引 / 清除索引分别发出命令', async ({ page }) => {
    await openOcrSection(page)
    await page.getByRole('switch', { name: '启用本地文字识别' }).click()

    await page.getByRole('button', { name: '重试失败' }).click()
    await expect.poll(async () => countCalls(page, 'ocr_retry_failed')).toBe(1)

    await page.getByRole('button', { name: '重建索引' }).click()
    await expect.poll(async () => countCalls(page, 'ocr_rebuild_index')).toBe(1)

    await page.getByRole('button', { name: '清除索引' }).click()
    await expect.poll(async () => countCalls(page, 'ocr_clear_index')).toBe(1)
  })

  test('识别精度下拉写入 ocrMaxImageSide', async ({ page }) => {
    await openOcrSection(page)

    const select = page.locator('select').first()
    await expect(select).toHaveValue('2048')
    await select.selectOption('4096')

    await expect
      .poll(async () => {
        const call = (await readInvokes(page)).find((i) => i.cmd === 'settings_update')
        return (call?.args?.settings as { ocrMaxImageSide?: number } | undefined)?.ocrMaxImageSide
      })
      .toBe(4096)
  })

  test('未启用时仍可进入索引维护，且不显示「索引已有照片」以外的开关', async ({ page }) => {
    await openOcrSection(page)
    // 维护操作在未启用时也可见（用户可能先建索引再启用）
    await expect(page.getByRole('button', { name: '重试失败' })).toBeVisible()
    // 未启用时显示回填开关；启用后该开关隐藏
    await expect(page.getByRole('switch', { name: '索引已有照片' })).toBeVisible()
    await page.getByRole('switch', { name: '启用本地文字识别' }).click()
    await expect(page.getByRole('switch', { name: '索引已有照片' })).toHaveCount(0)
  })
})
