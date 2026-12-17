/**
 * @file tests/e2e/ocr-search-scope.spec.ts
 * @description 搜索范围与 OCR 建议的端到端行为：
 *   - 「文件信息」范围只按文件名搜索，不发 ocrText
 *   - 「图片文字」范围只发 ocrText，不带 text
 *   - 「全部」范围同时带两者
 *   - OCR 建议下拉显示命中片段；无建议时不出现下拉
 *   - 清除搜索回到全部照片
 *
 * stub 的 `photos_list` 会记录 filter，因此这里断言真实发出的查询参数，
 * 而不只是断言 UI 文案。
 */

import { test, expect } from '@playwright/test'
import { installTauriStub, readInvokes, waitForGridItems } from './support/tauriStub'

type Filter = { text?: string; ocrText?: string }

async function lastFilter(page: Parameters<typeof waitForGridItems>[0]): Promise<Filter | undefined> {
  const calls = (await readInvokes(page)).filter((i) => i.cmd === 'photos_list')
  return calls.at(-1)?.filter as Filter | undefined
}

async function searchWithScope(
  page: Parameters<typeof waitForGridItems>[0],
  scopeClicks: number,
  query: string,
) {
  const input = page.getByPlaceholder('搜索照片…')
  await input.click()
  const scope = page.getByRole('button', { name: /搜索范围/ })
  for (let i = 0; i < scopeClicks; i += 1) await scope.click()
  await input.fill(query)
}

test.describe('搜索范围', () => {
  test('文件信息范围只发 text', async ({ page }) => {
    await installTauriStub(page, { photoCount: 4 })
    await page.goto('/')
    await waitForGridItems(page, 1)

    await searchWithScope(page, 1, 'invoice')

    await expect.poll(async () => (await lastFilter(page))?.text).toBe('invoice')
    const filter = await lastFilter(page)
    expect(filter?.ocrText).toBeUndefined()
  })

  test('图片文字范围只发 ocrText', async ({ page }) => {
    await installTauriStub(page, { photoCount: 4 })
    await page.goto('/')
    await waitForGridItems(page, 1)

    await searchWithScope(page, 2, '发票')
    await expect(page.getByRole('button', { name: /搜索范围/ })).toHaveAccessibleName(
      /图片文字/,
    )

    await expect.poll(async () => (await lastFilter(page))?.ocrText).toBe('发票')
    const filter = await lastFilter(page)
    expect(filter?.text).toBeUndefined()
  })

  test('全部范围同时发 text 与 ocrText', async ({ page }) => {
    await installTauriStub(page, { photoCount: 4 })
    await page.goto('/')
    await waitForGridItems(page, 1)

    await searchWithScope(page, 0, '发票')

    await expect
      .poll(async () => {
        const f = await lastFilter(page)
        return { text: f?.text, ocrText: f?.ocrText }
      })
      .toEqual({ text: '发票', ocrText: '发票' })
  })

  test('OCR 建议命中时显示片段，点击后保持搜索结果', async ({ page }) => {
    await installTauriStub(page, {
      photoCount: 4,
      ocrSnippets: [{ photoId: 'p-0', fileName: 'p-0.jpg', snippet: '发票 12345 元' }],
    })
    await page.goto('/')
    await waitForGridItems(page, 1)

    await searchWithScope(page, 2, '发票')

    const item = page.getByText('p-0.jpg — 发票 12345 元')
    await expect(item).toBeVisible({ timeout: 10_000 })
    await item.click()

    await expect.poll(async () => (await lastFilter(page))?.ocrText).toBe('发票')
  })

  test('OCR 无建议时不显示下拉', async ({ page }) => {
    await installTauriStub(page, { photoCount: 4, ocrSnippets: [] })
    await page.goto('/')
    await waitForGridItems(page, 1)

    await searchWithScope(page, 2, '发票')

    // 等待建议 debounce + 请求完成
    await page.waitForTimeout(600)
    await expect(page.getByText('图片文字', { exact: true })).toHaveCount(0)
  })

  test('清除搜索回到全部照片', async ({ page }) => {
    await installTauriStub(page, { photoCount: 4 })
    await page.goto('/')
    await waitForGridItems(page, 1)

    await searchWithScope(page, 2, '发票')
    // stub 对 ocrText 查询只返回 1 张，命中说明搜索视图已生效
    await expect(page.locator('[data-photo-id]')).toHaveCount(1)
    await expect(page.getByPlaceholder('搜索照片…')).toHaveValue('发票')

    await page.getByRole('button', { name: '清除搜索' }).click()

    // 回到缓存过的「全部照片」集合：4 张全部可见，输入框清空
    await expect(page.locator('[data-photo-id]')).toHaveCount(4)
    await expect(page.getByPlaceholder('搜索照片…')).toHaveValue('')
  })
})
