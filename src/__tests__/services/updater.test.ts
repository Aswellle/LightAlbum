/**
 * @file src/__tests__/services/updater.test.ts
 * @description 应用内更新服务的状态流、进度计算与错误归类
 */

import { beforeEach, describe, expect, it, vi } from 'vitest'

const mocks = vi.hoisted(() => ({
  check: vi.fn(),
  relaunch: vi.fn(),
  getVersion: vi.fn(),
}))

vi.mock('@tauri-apps/plugin-updater', () => ({ check: mocks.check }))
vi.mock('@tauri-apps/plugin-process', () => ({ relaunch: mocks.relaunch }))
vi.mock('@tauri-apps/api/app', () => ({ getVersion: mocks.getVersion }))

import {
  __resetUpdaterStateForTests,
  checkForUpdate,
  dismissUpdate,
  downloadAndInstall,
  formatBytes,
  getCurrentVersion,
  getUpdaterState,
  normalizeReleaseNotes,
  relaunchApp,
} from '@/services/updater'

type DownloadEvent =
  | { event: 'Started'; data: { contentLength?: number } }
  | { event: 'Progress'; data: { chunkLength: number } }
  | { event: 'Finished' }

interface FakeUpdate {
  currentVersion: string
  version: string
  date?: string
  body?: string
  close: ReturnType<typeof vi.fn>
  downloadAndInstall: ReturnType<typeof vi.fn>
}

function makeUpdate(overrides: Partial<FakeUpdate> = {}): FakeUpdate {
  return {
    currentVersion: '0.5.1',
    version: '0.5.2',
    close: vi.fn().mockResolvedValue(undefined),
    downloadAndInstall: vi.fn().mockResolvedValue(undefined),
    ...overrides,
  }
}

beforeEach(async () => {
  await __resetUpdaterStateForTests()
  vi.clearAllMocks()
  vi.useRealTimers()
  mocks.getVersion.mockResolvedValue('0.5.1')
})

describe('getCurrentVersion', () => {
  it('读取并缓存当前版本', async () => {
    const version = await getCurrentVersion()

    expect(version).toBe('0.5.1')
    expect(getUpdaterState().currentVersion).toBe('0.5.1')

    await getCurrentVersion()
    expect(mocks.getVersion).toHaveBeenCalledTimes(1)
  })

  it('非 Tauri 环境回退为占位符', async () => {
    mocks.getVersion.mockRejectedValue(new Error('not in tauri'))

    await expect(getCurrentVersion()).resolves.toBe('—')
  })
})

describe('checkForUpdate', () => {
  it('服务端返回 null 时进入 up-to-date', async () => {
    mocks.check.mockResolvedValue(null)

    await expect(checkForUpdate()).resolves.toBeNull()
    expect(getUpdaterState().status).toBe('up-to-date')
    expect(getUpdaterState().error).toBeNull()
  })

  it('发现新版本时返回清单信息', async () => {
    mocks.check.mockResolvedValue(
      makeUpdate({
        date: '2026-12-03T12:00:00Z',
        body: '修复若干问题',
      }),
    )

    const info = await checkForUpdate()

    expect(info).toEqual({
      currentVersion: '0.5.1',
      version: '0.5.2',
      date: '2026-12-03T12:00:00Z',
      body: '修复若干问题',
    })
    expect(getUpdaterState().status).toBe('available')
  })

  it('更新说明为空时归一为 null', async () => {
    mocks.check.mockResolvedValue(makeUpdate({ body: '   ' }))

    const info = await checkForUpdate()

    expect(info?.body).toBeNull()
  })

  it('网络异常进入 error，绝不误报为最新版本', async () => {
    mocks.check.mockRejectedValue(
      new Error('error sending request for url: dns error'),
    )

    await checkForUpdate()

    expect(getUpdaterState().status).toBe('error')
    expect(getUpdaterState().error?.kind).toBe('network')
  })

  it('更新清单无效时归类为 manifest', async () => {
    mocks.check.mockRejectedValue(
      new Error('Could not fetch a valid release JSON from the remote'),
    )

    await checkForUpdate()

    expect(getUpdaterState().status).toBe('error')
    expect(getUpdaterState().error?.kind).toBe('manifest')
  })

  it('签名校验失败时归类为 signature', async () => {
    mocks.check.mockRejectedValue(
      new Error('signature verification failed: minisign key mismatch'),
    )

    await checkForUpdate()

    expect(getUpdaterState().status).toBe('error')
    expect(getUpdaterState().error?.kind).toBe('signature')
  })

  it('检查进行中忽略重复触发', async () => {
    let resolveCheck!: (value: FakeUpdate | null) => void
    mocks.check.mockReturnValue(
      new Promise((resolve) => {
        resolveCheck = resolve
      }),
    )

    const first = checkForUpdate()
    const second = checkForUpdate()

    // checkForUpdate 在调用 check() 之前会 await 上一个更新句柄的 close()
    await Promise.resolve()
    expect(mocks.check).toHaveBeenCalledTimes(1)

    resolveCheck(null)
    await Promise.all([first, second])

    expect(getUpdaterState().status).toBe('up-to-date')
  })
})

describe('downloadAndInstall', () => {
  it('按真实事件计算进度，安装完成后要求重启', async () => {
    let emit!: (event: DownloadEvent) => void
    let finish!: () => void

    const update = makeUpdate()
    update.downloadAndInstall.mockImplementation(
      (callback: (event: DownloadEvent) => void) => {
        emit = callback
        callback({ event: 'Started', data: { contentLength: 1000 } })
        callback({ event: 'Progress', data: { chunkLength: 400 } })
        return new Promise<void>((resolve) => {
          finish = resolve
        })
      },
    )

    vi.useFakeTimers()
    vi.setSystemTime(0)

    mocks.check.mockResolvedValue(update)
    await checkForUpdate()

    const installing = downloadAndInstall()
    await Promise.resolve()

    expect(getUpdaterState().status).toBe('downloading')
    // 首次 Progress 在节流窗口内，只保留 Started 的状态
    expect(getUpdaterState().progress).toEqual({
      downloaded: 0,
      total: 1000,
      percent: 0,
    })

    vi.setSystemTime(200)
    emit({ event: 'Progress', data: { chunkLength: 600 } })

    expect(getUpdaterState().progress).toEqual({
      downloaded: 1000,
      total: 1000,
      percent: 100,
    })

    emit({ event: 'Finished' })
    expect(getUpdaterState().status).toBe('installing')

    finish()
    await installing

    expect(getUpdaterState().status).toBe('restart-required')
    expect(getUpdaterState().progress).toBeNull()
  })

  it('无 Content-Length 时不伪造百分比', async () => {
    let finish!: () => void

    const update = makeUpdate()
    update.downloadAndInstall.mockImplementation(
      (callback: (event: DownloadEvent) => void) => {
        callback({ event: 'Started', data: {} })
        callback({ event: 'Progress', data: { chunkLength: 2048 } })
        return new Promise<void>((resolve) => {
          finish = resolve
        })
      },
    )

    mocks.check.mockResolvedValue(update)
    await checkForUpdate()

    const installing = downloadAndInstall()
    await Promise.resolve()

    expect(getUpdaterState().progress?.total).toBeNull()
    expect(getUpdaterState().progress?.percent).toBeNull()

    finish()
    await installing

    expect(getUpdaterState().status).toBe('restart-required')
  })

  it('未检查到更新时拒绝启动下载', async () => {
    await downloadAndInstall()

    expect(getUpdaterState().status).toBe('error')
    expect(getUpdaterState().error?.kind).toBe('unknown')
  })

  it('下载中断会自动重试，重试仍失败后归类为 download', async () => {
    const update = makeUpdate()
    update.downloadAndInstall.mockRejectedValue(
      new Error('download interrupted by server'),
    )

    mocks.check.mockResolvedValue(update)

    vi.useFakeTimers()
    await checkForUpdate()

    const installing = downloadAndInstall()
    await vi.advanceTimersByTimeAsync(2_000)
    await vi.advanceTimersByTimeAsync(5_000)
    await installing

    expect(update.downloadAndInstall).toHaveBeenCalledTimes(3)
    expect(getUpdaterState().status).toBe('error')
    expect(getUpdaterState().error?.kind).toBe('download')
  })

  it('下载中断后重试成功则进入 restart-required', async () => {
    const update = makeUpdate()
    update.downloadAndInstall
      .mockRejectedValueOnce(new Error('connection reset by peer'))
      .mockImplementationOnce((callback: (event: DownloadEvent) => void) => {
        callback({ event: 'Finished' })
        return Promise.resolve()
      })

    mocks.check.mockResolvedValue(update)

    vi.useFakeTimers()
    await checkForUpdate()

    const installing = downloadAndInstall()
    await vi.advanceTimersByTimeAsync(2_000)
    await installing

    expect(update.downloadAndInstall).toHaveBeenCalledTimes(2)
    expect(getUpdaterState().status).toBe('restart-required')
  })

  it('限流（403）归类为 source，且不重试', async () => {
    const update = makeUpdate()
    update.downloadAndInstall.mockRejectedValue(
      new Error('Download request failed with status: 403 Forbidden'),
    )

    mocks.check.mockResolvedValue(update)
    await checkForUpdate()
    await downloadAndInstall()

    expect(update.downloadAndInstall).toHaveBeenCalledTimes(1)
    expect(getUpdaterState().status).toBe('error')
    expect(getUpdaterState().error?.kind).toBe('source')
  })

  it('安装失败归类为 install，且不报告成功', async () => {
    const update = makeUpdate()
    update.downloadAndInstall.mockImplementation(
      (callback: (event: DownloadEvent) => void) => {
        callback({ event: 'Finished' })
        return Promise.reject(new Error('installer failed to launch'))
      },
    )

    mocks.check.mockResolvedValue(update)
    await checkForUpdate()
    await downloadAndInstall()

    expect(getUpdaterState().status).toBe('error')
    expect(getUpdaterState().error?.kind).toBe('install')
  })
})

describe('dismissUpdate / relaunchApp', () => {
  it('稍后提醒关闭句柄并回到 idle', async () => {
    const update = makeUpdate()
    mocks.check.mockResolvedValue(update)
    await checkForUpdate()

    await dismissUpdate()

    expect(update.close).toHaveBeenCalledTimes(1)
    expect(getUpdaterState().status).toBe('idle')
    expect(getUpdaterState().info).toBeNull()
  })

  it('仅在 restart-required 状态允许重启', async () => {
    await relaunchApp()
    expect(mocks.relaunch).not.toHaveBeenCalled()

    const update = makeUpdate()
    mocks.check.mockResolvedValue(update)
    await checkForUpdate()
    await downloadAndInstall()

    await relaunchApp()
    expect(mocks.relaunch).toHaveBeenCalledTimes(1)
  })
})

describe('normalizeReleaseNotes', () => {
  it('去掉下载小节与 Markdown 标记，保留正文', () => {
    const notes = normalizeReleaseNotes(
      [
        '## 新增',
        '- **应用内更新**：读取 `latest.json` 后安装',
        '',
        '## 下载',
        '| 平台 | 文件 |',
        '| Windows | setup.exe |',
      ].join('\n'),
    )

    expect(notes).toContain('新增')
    expect(notes).toContain('- 应用内更新：读取 latest.json 后安装')
    expect(notes).not.toContain('下载')
    expect(notes).not.toContain('|')
  })

  it('空说明返回 null', () => {
    expect(normalizeReleaseNotes(undefined)).toBeNull()
    expect(normalizeReleaseNotes('   ')).toBeNull()
  })
})

describe('formatBytes', () => {
  it('按量级格式化', () => {
    expect(formatBytes(0)).toBe('0 B')
    expect(formatBytes(512)).toBe('512 B')
    expect(formatBytes(1024)).toBe('1.00 KB')
    expect(formatBytes(12.5 * 1024 * 1024)).toBe('12.5 MB')
    expect(formatBytes(1024 ** 3)).toBe('1.00 GB')
  })
})
