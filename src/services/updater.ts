/**
 * @file src/services/updater.ts
 * @description 应用内更新服务（tauri-plugin-updater）
 *
 * 更新源是 GitHub Releases 上的 latest.json：HTTPS 获取清单 → 版本比较 →
 * 下载更新包 → Tauri 校验清单与安装包签名 → 安装 → 由用户确认重启。
 *
 * 状态放在模块级 store 而不是组件里：
 *   - 下载可能持续数分钟，用户可以离开「关于」页；组件卸载后下载仍在继续，
 *     重新进入页面必须看到真实进度，而不是从 idle 开始。
 *   - 检查 / 下载 / 安装互斥由本模块统一保护，重复点击不会产生并发请求。
 *
 * UI 通过 `useUpdaterState()`（src/hooks/useUpdater.ts）订阅；本文件不依赖 React。
 */

import { check } from '@tauri-apps/plugin-updater'
import type { Update } from '@tauri-apps/plugin-updater'
import { relaunch } from '@tauri-apps/plugin-process'
import { getVersion } from '@tauri-apps/api/app'

// ─────────────────────────────────────────────────────────
//  对外类型
// ─────────────────────────────────────────────────────────

export type UpdateStatus =
  | 'idle'
  | 'checking'
  | 'available'
  | 'downloading'
  | 'installing'
  | 'restart-required'
  | 'up-to-date'
  | 'error'

export type UpdaterErrorKind =
  | 'network'
  | 'source'
  | 'manifest'
  | 'signature'
  | 'download'
  | 'install'
  | 'unknown'

export interface UpdateInfo {
  /** 当前运行版本 */
  currentVersion: string
  /** 更新清单声明的新版本 */
  version: string
  /** 发行日期（RFC 3339），清单未提供时为 null */
  date: string | null
  /** Release Notes，清单未提供或为空时为 null */
  body: string | null
}

export interface UpdateProgress {
  downloaded: number
  /** 服务端未返回 Content-Length 时为 null */
  total: number | null
  /** total 未知时为 null，禁止伪造百分比 */
  percent: number | null
}

export interface UpdaterError {
  kind: UpdaterErrorKind
  /** 原始错误文本，仅用于日志 / 测试；UI 按 kind 展示本地化文案 */
  message: string
}

export interface UpdaterState {
  status: UpdateStatus
  currentVersion: string | null
  info: UpdateInfo | null
  progress: UpdateProgress | null
  error: UpdaterError | null
}

// ─────────────────────────────────────────────────────────
//  模块级状态
// ─────────────────────────────────────────────────────────

type Listener = () => void

export const initialUpdaterState: UpdaterState = {
  status: 'idle',
  currentVersion: null,
  info: null,
  progress: null,
  error: null,
}

let state: UpdaterState = initialUpdaterState
const listeners = new Set<Listener>()

function setState(patch: Partial<UpdaterState>): void {
  state = { ...state, ...patch }
  for (const listener of listeners) listener()
}

export function getUpdaterState(): UpdaterState {
  return state
}

export function subscribeUpdater(listener: Listener): () => void {
  listeners.add(listener)
  return () => {
    listeners.delete(listener)
  }
}

// 当前 check() 返回的更新句柄。它持有 Rust 侧资源，不再需要时必须 close()。
let pendingUpdate: Update | null = null

async function closePendingUpdate(): Promise<void> {
  const update = pendingUpdate
  pendingUpdate = null
  if (!update) return
  try {
    await update.close()
  } catch {
    // 资源可能已被安装流程回收；关闭失败不影响后续检查。
  }
}

// ─────────────────────────────────────────────────────────
//  当前版本
// ─────────────────────────────────────────────────────────

let versionRequest: Promise<string> | null = null

/** 读取应用版本；非 Tauri 环境（浏览器 / E2E）返回 '—'。 */
export async function getCurrentVersion(): Promise<string> {
  if (state.currentVersion) return state.currentVersion
  versionRequest ??= getVersion().catch(() => '—')
  const version = await versionRequest
  if (!state.currentVersion) setState({ currentVersion: version })
  return version
}

// ─────────────────────────────────────────────────────────
//  错误归类
// ─────────────────────────────────────────────────────────

function errorMessage(error: unknown): string {
  if (error instanceof Error) return error.message
  if (typeof error === 'string') return error
  try {
    return JSON.stringify(error)
  } catch {
    return String(error)
  }
}

function classifyError(
  message: string,
  phase: 'check' | 'download' | 'install',
): UpdaterErrorKind {
  const text = message.toLowerCase()

  // 签名错误必须优先识别：这类失败绝不能提示「已是最新」或允许继续安装。
  if (/signature|public key|pubkey|verify|minisign/.test(text)) {
    return 'signature'
  }
  if (
    /release json|latest\.json|manifest|deserialize|invalid json|missing field|failed to parse|parse error/.test(
      text,
    )
  ) {
    return 'manifest'
  }
  // 403 / 429 是更新源的限流或拒绝：重试在短时间内不会恢复，按「源不可用」处理。
  if (/404|403|429|not found|no release|status code|bad status|rate limit/.test(text)) {
    return 'source'
  }
  if (
    /network|dns|connect|timed? ?out|timeout|tls|certificate|failed to fetch|sending request|offline|socket|http/.test(
      text,
    )
  ) {
    return 'network'
  }
  if (phase === 'download') return 'download'
  if (phase === 'install') return 'install'
  return 'unknown'
}

function toUpdaterError(
  error: unknown,
  phase: 'check' | 'download' | 'install',
): UpdaterError {
  const message = errorMessage(error)
  return { kind: classifyError(message, phase), message }
}

// ─────────────────────────────────────────────────────────
//  Release Notes 展示
// ─────────────────────────────────────────────────────────

/**
 * latest.json 的 notes 是 release_notes.md 原文（Markdown）。
 * 关于页用纯文本展示，因此：
 *   - 去掉末尾的「## 下载」表格（客户端不由这里下载）；
 *   - 去掉标题 / 粗体 / 行内代码 / 链接标记，保留可读文本。
 * 更新说明本身缺失时返回 null，由 UI 显示默认文案。
 */
export function normalizeReleaseNotes(body: string | undefined): string | null {
  const trimmed = body?.trim()
  if (!trimmed) return null

  const downloadHeading = /^##\s*下载\s*$/m.exec(trimmed)
  const content = (
    downloadHeading ? trimmed.slice(0, downloadHeading.index) : trimmed
  ).trim()

  const plain = content
    .replace(/^#{1,6}\s+/gm, '')
    .replace(/\*\*([^*]+)\*\*/g, '$1')
    .replace(/`([^`]+)`/g, '$1')
    .replace(/\[([^\]]+)\]\([^)]+\)/g, '$1')
    .trim()

  return plain.length > 0 ? plain : null
}

// ─────────────────────────────────────────────────────────
//  检查更新
// ─────────────────────────────────────────────────────────

/**
 * 检查更新。
 *
 * - 返回 null 表示服务端确认「没有更新」（或检查失败，此时 state.status 为 error）。
 * - 只有 check() 正常返回 null 才会进入 up-to-date；网络、清单或签名错误一律进入 error。
 */
export async function checkForUpdate(): Promise<UpdateInfo | null> {
  if (
    state.status === 'checking' ||
    state.status === 'downloading' ||
    state.status === 'installing'
  ) {
    // 并发保护：检查/下载/安装进行中时忽略重复触发。
    return state.info
  }

  setState({ status: 'checking', info: null, progress: null, error: null })

  try {
    await closePendingUpdate()

    const update = await check({ timeout: 30_000 })

    if (!update) {
      setState({ status: 'up-to-date', info: null })
      return null
    }

    pendingUpdate = update

    const currentVersion = update.currentVersion || state.currentVersion || '—'
    const body = normalizeReleaseNotes(update.body)
    const info: UpdateInfo = {
      currentVersion,
      version: update.version,
      date: update.date ?? null,
      body,
    }

    setState({ status: 'available', currentVersion, info })
    return info
  } catch (error) {
    setState({ status: 'error', error: toUpdaterError(error, 'check') })
    return null
  }
}

// ─────────────────────────────────────────────────────────
//  下载并安装
// ─────────────────────────────────────────────────────────

const PROGRESS_INTERVAL_MS = 100

function computeProgress(
  downloaded: number,
  total: number | null,
): UpdateProgress {
  return {
    downloaded,
    total,
    percent:
      total && total > 0
        ? Math.min(100, Math.round((downloaded / total) * 100))
        : null,
  }
}

/** 导出给单元测试 / 其他需要展示字节数的组件使用。 */
export function formatBytes(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes <= 0) return '0 B'
  const units = ['B', 'KB', 'MB', 'GB']
  const exponent = Math.min(
    units.length - 1,
    Math.floor(Math.log(bytes) / Math.log(1024)),
  )
  const value = bytes / 1024 ** exponent
  const digits = exponent === 0 ? 0 : value >= 10 ? 1 : 2
  return `${value.toFixed(digits)} ${units[exponent]}`
}

/**
 * 下载阶段失败后的自动重试间隔。网络抖动、连接被重置或 CDN 限流都可能让
 * 一次 30–130 MB 的下载中途失败；插件不支持断点续传，重试会从头开始。
 * 只重试下载阶段：签名、清单与安装错误重试也不会变好。
 */
const DOWNLOAD_RETRY_DELAYS_MS = [2_000, 5_000]

function delay(ms: number): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, ms))
}

function isRetryableDownloadError(kind: UpdaterErrorKind): boolean {
  return kind === 'download' || kind === 'network'
}

/**
 * 下载并安装已检查到的更新。
 *
 * 必须在 checkForUpdate() 进入 available 后调用；下载进度来自插件真实事件。
 * 安装成功后在 macOS / Linux 上进入 restart-required，等待用户确认重启；
 * Windows 的 NSIS 安装器会接管进程（passive 模式显示安装进度并自动重启），
 * 因此该状态可能不会出现。
 */
export async function downloadAndInstall(): Promise<void> {
  if (state.status === 'downloading' || state.status === 'installing') return
  if (state.status !== 'available' || !pendingUpdate) {
    setState({
      status: 'error',
      error: { kind: 'unknown', message: 'No update available to install' },
    })
    return
  }

  const update = pendingUpdate
  let lastError: UpdaterError | null = null

  for (let attempt = 0; ; attempt += 1) {
    let downloaded = 0
    let total: number | null = null
    let lastEmit = 0
    let downloadFinished = false

    setState({
      status: 'downloading',
      progress: computeProgress(0, null),
      error: null,
    })

    if (attempt > 0) {
      await delay(DOWNLOAD_RETRY_DELAYS_MS[attempt - 1])
    }

    const emitProgress = (force: boolean): void => {
      const now = Date.now()
      if (!force && now - lastEmit < PROGRESS_INTERVAL_MS) return
      lastEmit = now
      setState({ progress: computeProgress(downloaded, total) })
    }

    try {
      await update.downloadAndInstall((event) => {
        switch (event.event) {
          case 'Started':
            total = event.data.contentLength ?? null
            emitProgress(true)
            break

          case 'Progress':
            downloaded += event.data.chunkLength
            emitProgress(false)
            break

          case 'Finished':
            downloadFinished = true
            // 下载结束、安装开始。Content-Length 已知时把进度钉在 100%。
            if (total !== null) downloaded = Math.max(downloaded, total)
            setState({
              status: 'installing',
              progress: computeProgress(downloaded, total),
            })
            break
        }
      })

      pendingUpdate = null
      setState({ status: 'restart-required', progress: null })
      return
    } catch (error) {
      lastError = toUpdaterError(error, downloadFinished ? 'install' : 'download')

      const canRetry =
        !downloadFinished &&
        isRetryableDownloadError(lastError.kind) &&
        attempt < DOWNLOAD_RETRY_DELAYS_MS.length

      if (!canRetry) break
    }
  }

  pendingUpdate = null
  // 安装失败后句柄可能已失效，关闭失败不影响错误上报。
  void update.close().catch(() => {})
  setState({
    status: 'error',
    error: lastError ?? { kind: 'unknown', message: 'Update failed' },
  })
}

/** 「稍后提醒」：关闭更新句柄，回到正常状态。 */
export async function dismissUpdate(): Promise<void> {
  if (state.status === 'downloading' || state.status === 'installing') return
  await closePendingUpdate()
  setState({ status: 'idle', info: null, progress: null, error: null })
}

/** 安装完成后重启应用；失败时回到 error，绝不提前调用。 */
export async function relaunchApp(): Promise<void> {
  if (state.status !== 'restart-required') return
  try {
    await relaunch()
  } catch (error) {
    setState({ status: 'error', error: toUpdaterError(error, 'install') })
  }
}

/** 仅供测试：清空模块级状态与更新句柄。 */
export async function __resetUpdaterStateForTests(): Promise<void> {
  await closePendingUpdate()
  versionRequest = null
  setState({ ...initialUpdaterState })
}
