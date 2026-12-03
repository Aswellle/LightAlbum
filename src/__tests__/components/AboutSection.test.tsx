/**
 * @file src/__tests__/components/AboutSection.test.tsx
 * @description 关于页更新交互：检查 / 新版本 / 进度 / 重启 / 错误恢复
 */

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { cleanup, fireEvent, render, screen } from '@testing-library/react'

import type { UpdaterState } from '@/services/updater'

const mocks = vi.hoisted(() => ({
  state: {
    current: {
      status: 'idle',
      currentVersion: '0.5.1',
      info: null,
      progress: null,
      error: null,
    } as UpdaterState,
  },
  checkForUpdate: vi.fn(),
  downloadAndInstall: vi.fn(),
  dismissUpdate: vi.fn(),
  relaunchApp: vi.fn(),
  getCurrentVersion: vi.fn(),
}))

vi.mock('@/hooks/useUpdater', () => ({
  useUpdaterState: () => mocks.state.current,
}))

vi.mock('@/services/updater', () => ({
  checkForUpdate: mocks.checkForUpdate,
  downloadAndInstall: mocks.downloadAndInstall,
  dismissUpdate: mocks.dismissUpdate,
  relaunchApp: mocks.relaunchApp,
  getCurrentVersion: mocks.getCurrentVersion,
  formatBytes: (bytes: number) => `${bytes} B`,
}))

import { AboutSection } from '@/components/settings/sections/AboutSection'

function setState(patch: Partial<UpdaterState>): void {
  mocks.state.current = { ...mocks.state.current, ...patch }
}

beforeEach(() => {
  mocks.state.current = {
    status: 'idle',
    currentVersion: '0.5.1',
    info: null,
    progress: null,
    error: null,
  }
  vi.clearAllMocks()
})

afterEach(() => {
  cleanup()
})

describe('AboutSection 更新状态', () => {
  it('显示当前版本，点击按钮触发真实检查', () => {
    render(<AboutSection />)

    expect(screen.getByText('版本 0.5.1')).toBeInTheDocument()

    fireEvent.click(screen.getByRole('button', { name: '检查更新' }))
    expect(mocks.checkForUpdate).toHaveBeenCalledTimes(1)
  })

  it('检查中禁用按钮', () => {
    setState({ status: 'checking' })
    render(<AboutSection />)

    const button = screen.getByRole('button', { name: '正在检查…' })
    expect(button).toBeDisabled()

    fireEvent.click(button)
    expect(mocks.checkForUpdate).not.toHaveBeenCalled()
  })

  it('已是最新版本时保留再次检查能力', () => {
    setState({ status: 'up-to-date' })
    render(<AboutSection />)

    expect(screen.getByText('✓ 当前已是最新版本')).toBeInTheDocument()

    fireEvent.click(screen.getByRole('button', { name: '检查更新' }))
    expect(mocks.checkForUpdate).toHaveBeenCalledTimes(1)
  })

  it('发现新版本时展示版本对比与 Release Notes', () => {
    setState({
      status: 'available',
      info: {
        currentVersion: '0.5.1',
        version: '0.5.2',
        date: '2026-12-03T12:00:00Z',
        body: '修复若干问题',
      },
    })
    render(<AboutSection />)

    expect(screen.getAllByText('发现新版本 v0.5.2').length).toBeGreaterThan(0)
    expect(
      screen.getByText(/当前版本：v0\.5\.1.*最新版本：v0\.5\.2/),
    ).toBeInTheDocument()
    expect(screen.getByText('修复若干问题')).toBeInTheDocument()

    fireEvent.click(screen.getByRole('button', { name: '立即更新' }))
    expect(mocks.downloadAndInstall).toHaveBeenCalledTimes(1)

    fireEvent.click(screen.getByRole('button', { name: '稍后提醒' }))
    expect(mocks.dismissUpdate).toHaveBeenCalledTimes(1)
  })

  it('更新说明为空时显示默认文案', () => {
    setState({
      status: 'available',
      info: {
        currentVersion: '0.5.1',
        version: '0.5.2',
        date: null,
        body: null,
      },
    })
    render(<AboutSection />)

    expect(screen.getByText('该版本未提供更新说明。')).toBeInTheDocument()
  })

  it('下载中展示真实进度并禁用检查按钮', () => {
    setState({
      status: 'downloading',
      progress: { downloaded: 1024, total: 2048, percent: 50 },
    })
    render(<AboutSection />)

    expect(screen.getByText('50%')).toBeInTheDocument()
    expect(screen.getByText('已下载 1024 B / 2048 B')).toBeInTheDocument()
    expect(
      screen.getByRole('button', { name: '正在下载更新…' }),
    ).toBeDisabled()
  })

  it('无 Content-Length 时显示已下载大小而非百分比', () => {
    setState({
      status: 'downloading',
      progress: { downloaded: 1024, total: null, percent: null },
    })
    render(<AboutSection />)

    expect(screen.getByText('已下载 1024 B')).toBeInTheDocument()
    expect(screen.queryByText(/%$/)).not.toBeInTheDocument()
  })

  it('安装完成后提示立即重启', () => {
    setState({ status: 'restart-required' })
    render(<AboutSection />)

    expect(
      screen.getByText('需要重新启动 LightAlbum 以完成版本更新。'),
    ).toBeInTheDocument()

    fireEvent.click(screen.getByRole('button', { name: '立即重启' }))
    expect(mocks.relaunchApp).toHaveBeenCalledTimes(1)
  })

  it('检查失败展示具体原因并允许重试', () => {
    setState({
      status: 'error',
      error: { kind: 'network', message: 'dns error' },
    })
    render(<AboutSection />)

    expect(
      screen.getByText('网络连接失败，请检查网络后重试。'),
    ).toBeInTheDocument()

    fireEvent.click(screen.getByRole('button', { name: '重试' }))
    expect(mocks.checkForUpdate).toHaveBeenCalledTimes(1)
  })

  it('签名失败时给出明确提示', () => {
    setState({
      status: 'error',
      error: { kind: 'signature', message: 'signature mismatch' },
    })
    render(<AboutSection />)

    expect(
      screen.getByText('更新包签名验证失败，已拒绝安装。'),
    ).toBeInTheDocument()
  })
})
