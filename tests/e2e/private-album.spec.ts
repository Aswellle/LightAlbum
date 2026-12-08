/**
 * @file tests/e2e/private-album.spec.ts
 * @description T-01：私密相册锁定 / 解锁 / 过期 / 主动退出的 E2E 覆盖
 *
 * 覆盖场景（对应开发文档 T-01 的 A–E）：
 *   A. 初始锁定：不显示封面、不显示数量
 *   B. 正常解锁：输入正确密码后进入相册
 *   C. 密码错误：显示剩余次数，连续失败进入冷却
 *   D. 会话过期：旧 token 失效后回到锁定态
 *   E. 主动退出：离开相册后会话被清除
 *
 * 这些断言针对用户真正看到的界面，而不是函数返回值。后端行为（HMAC
 * token 校验、锁定持久化）由 Rust 侧单元/集成测试覆盖，两者互补。
 */

import { test, expect, type Page } from '@playwright/test'
import { installTauriStub } from './support/tauriStub'

const ALBUM = {
  id: 'private-1',
  name: '私密相册',
  password: 'secret1234',
  maxAttempts: 3,
}

/** 打开应用并进入私密相册（未解锁状态）。 */
async function openPrivateAlbum(page: Page) {
  await page.goto('/')
  await page.waitForSelector('#root', { timeout: 10_000 })
  await page.waitForSelector('nav', { timeout: 10_000 })

  // 侧边栏的私密相册入口
  const entry = page.locator('nav').getByText(ALBUM.name, { exact: false }).first()
  await expect(entry).toBeVisible({ timeout: 10_000 })
  await entry.click()
}

/** 锁屏上的密码输入框与解锁按钮。 */
function lockScreen(page: Page) {
  return {
    input: page.locator('input[aria-label="相册密码"], input[placeholder="请输入密码"]').first(),
    submit: page.locator('button[type="submit"]').first(),
  }
}

test.describe('私密相册', () => {
  test.beforeEach(async ({ page }) => {
    await installTauriStub(page, { privateAlbum: ALBUM })
  })

  test('锁定状态下不显示封面与照片数量', async ({ page }) => {
    await openPrivateAlbum(page)

    const { input } = lockScreen(page)
    await expect(input).toBeVisible({ timeout: 10_000 })

    // 锁定态的封面与数量必须被后端脱敏；界面上不应出现任何缩略图
    const albumView = page.locator('[data-testid="album-view"], main').first()
    await expect(albumView.locator('img')).toHaveCount(0)

    // 数量文案不应出现具体张数
    const body = await page.locator('body').textContent()
    expect(body ?? '').not.toMatch(/\d+\s*张/)
  })

  test('输入正确密码后解锁并显示照片', async ({ page }) => {
    await openPrivateAlbum(page)

    const { input, submit } = lockScreen(page)
    await expect(input).toBeVisible({ timeout: 10_000 })

    await input.fill(ALBUM.password)
    await submit.click()

    // 锁屏消失，照片网格出现
    await expect(input).toHaveCount(0, { timeout: 10_000 })
    await expect(page.locator('[data-testid="photo-grid"]')).toBeVisible({ timeout: 10_000 })
    await expect(page.locator('[data-testid="photo-grid"] [role="gridcell"]').first()).toBeVisible({
      timeout: 10_000,
    })
  })

  test('密码错误时提示剩余次数，连续失败进入冷却', async ({ page }) => {
    await openPrivateAlbum(page)

    const { input, submit } = lockScreen(page)
    await expect(input).toBeVisible({ timeout: 10_000 })

    // 第 1 次错误 → 还剩 2 次
    await input.fill('wrong-password')
    await submit.click()
    await expect(page.getByText(/还剩\s*2\s*次/)).toBeVisible({ timeout: 10_000 })

    // 第 2 次错误 → 还剩 1 次
    await input.fill('wrong-password')
    await submit.click()
    await expect(page.getByText(/还剩\s*1\s*次/)).toBeVisible({ timeout: 10_000 })

    // 第 3 次错误 → 进入冷却
    await input.fill('wrong-password')
    await submit.click()
    await expect(page.getByText(/冷却/)).toBeVisible({ timeout: 10_000 })

    // 冷却期间不能再次提交
    await expect(submit).toBeDisabled()
  })

  test('会话过期后回到锁定状态', async ({ page }) => {
    await openPrivateAlbum(page)

    const { input, submit } = lockScreen(page)
    await expect(input).toBeVisible({ timeout: 10_000 })
    await input.fill(ALBUM.password)
    await submit.click()
    await expect(page.locator('[data-testid="photo-grid"]')).toBeVisible({ timeout: 10_000 })

    // 模拟后端会话失效（token 过期 / 被撤销），再触发一次受保护读取
    await page.evaluate(async () => {
      const internals = (window as unknown as {
        __TAURI_INTERNALS__?: { invoke: (cmd: string, args?: unknown) => Promise<unknown> }
      }).__TAURI_INTERNALS__
      await internals?.invoke('e2e_expire_private_session', {})
    })

    // 重新进入相册：必须重新要求密码，而不是沿用旧会话
    await page.locator('nav').getByText('所有照片', { exact: false }).first().click()
    await openPrivateAlbum(page)

    await expect(lockScreen(page).input).toBeVisible({ timeout: 10_000 })
    await expect(page.locator('[data-testid="photo-grid"]')).toHaveCount(0)
  })

  test('主动退出相册后会话被清除', async ({ page }) => {
    await openPrivateAlbum(page)

    const { input, submit } = lockScreen(page)
    await expect(input).toBeVisible({ timeout: 10_000 })
    await input.fill(ALBUM.password)
    await submit.click()
    await expect(page.locator('[data-testid="photo-grid"]')).toBeVisible({ timeout: 10_000 })

    // 离开到「所有照片」
    await page.locator('nav').getByText('所有照片', { exact: false }).first().click()
    await page.waitForTimeout(300)

    // 返回私密相册：必须重新解锁
    await openPrivateAlbum(page)
    await expect(lockScreen(page).input).toBeVisible({ timeout: 10_000 })
  })
})
