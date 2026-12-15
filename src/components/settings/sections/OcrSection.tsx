/**
 * @file src/components/settings/sections/OcrSection.tsx
 * @description 图片文字搜索（本地 OCR）设置分区
 *
 * 只在用户主动启用后工作：模型下载、索引与服务全部在本机完成，
 * 图片、路径和识别结果不会离开设备。
 */

import { memo, useCallback, useState } from 'react'
import { useQuery, useQueryClient } from '@tanstack/react-query'
import {
  SettingSection,
  SettingRow,
  SettingSelect,
  ToggleSwitch,
  SettingNote,
  ActionButton,
} from '../SettingsUI'
import { api } from '@/services/tauriIpc'
import type { AppSettings, OcrStatus } from '@/types/ipc'

interface OcrSectionProps {
  settings: AppSettings
  onChange: (partial: Partial<AppSettings>) => void
}

const MAX_SIDE_OPTIONS: Array<{ value: string; label: string }> = [
  { value: '1024', label: '1024 px' },
  { value: '1536', label: '1536 px' },
  { value: '2048', label: '2048 px（推荐）' },
  { value: '3072', label: '3072 px' },
  { value: '4096', label: '4096 px' },
]

function formatMb(bytes: number): string {
  return `${(bytes / 1024 / 1024).toFixed(1)} MB`
}

export const OcrSection = memo(function OcrSection({
  settings,
  onChange,
}: OcrSectionProps) {
  const queryClient = useQueryClient()
  const { data: status } = useQuery<OcrStatus>({
    queryKey: ['ocr', 'status'],
    queryFn: () => api.ocr.status(),
    staleTime: Infinity,
  })

  const [backfill, setBackfill] = useState(true)
  const [busy, setBusy] = useState<string | null>(null)

  const applyStatus = useCallback((next: OcrStatus) => {
    queryClient.setQueryData(['ocr', 'status'], next)
  }, [queryClient])

  const run = useCallback(
    async (key: string, action: () => Promise<OcrStatus>) => {
      setBusy(key)
      try {
        applyStatus(await action())
      } catch {
        /* tauriIpc 已统一提示错误 */
      } finally {
        setBusy(null)
      }
    },
    [applyStatus],
  )

  const enabled = status?.enabled ?? settings.ocrEnabled
  const model = status?.model ?? { state: 'missing' as const }
  const counts = status?.counts

  const handleToggle = useCallback(
    (next: boolean) => {
      void run('toggle', () => api.ocr.setEnabled(next, next ? backfill : false))
    },
    [backfill, run],
  )

  const modelLabel =
    model.state === 'missing'
      ? '未下载'
      : model.state === 'installed'
        ? '已安装'
        : model.state === 'downloading'
          ? `下载中 ${Math.round((model.downloaded / Math.max(1, model.total)) * 100)}%`
          : '不可用'

  return (
    <div>
      <SettingSection title="图片文字" icon="search">
        <SettingRow
          label="启用本地文字识别"
          description="识别照片中真实可见的文字并支持搜索；全程在本机完成，不上传图片或识别结果。首次启用需要下载约 31 MB 的模型。"
        >
          <ToggleSwitch
            checked={enabled}
            onChange={handleToggle}
            label="启用本地文字识别"
          />
        </SettingRow>

        {!enabled && (
          <SettingRow
            label="索引已有照片"
            description="启用时为图库中已有的非私密照片建立文字索引；关闭则只处理之后新增或修改的照片。"
          >
            <ToggleSwitch
              checked={backfill}
              onChange={setBackfill}
              label="索引已有照片"
            />
          </SettingRow>
        )}

        <SettingRow label="模型状态" description={modelLabel}>
          {model.state === 'missing' || model.state === 'error' ? (
            <ActionButton
              label={busy === 'download' ? '下载中…' : '下载模型'}
              icon="download-cloud"
              loading={busy === 'download'}
              onClick={() => void run('download', () => api.ocr.downloadModel())}
            />
          ) : model.state === 'downloading' ? (
            <span style={{ fontSize: 'var(--la-text-sm)', color: 'var(--la-text-secondary)' }}>
              {formatMb(model.downloaded)} / {formatMb(model.total)}
            </span>
          ) : (
            <span style={{ fontSize: 'var(--la-text-sm)', color: 'var(--la-text-secondary)' }}>
              PP-OCRv6 small · ONNX Runtime
            </span>
          )}
        </SettingRow>

        {model.state === 'error' && (
          <SettingNote variant="warning">{model.message}</SettingNote>
        )}

        <SettingRow
          label="识别精度"
          description="送入识别的最长边。数值越高小字越清晰，但占用更多 CPU。"
        >
          <SettingSelect
            options={MAX_SIDE_OPTIONS}
            value={String(settings.ocrMaxImageSide ?? 2048)}
            onChange={(v) => onChange({ ocrMaxImageSide: Number(v) })}
            width={160}
          />
        </SettingRow>
      </SettingSection>

      <SettingSection title="索引" icon="database">
        <SettingRow
          label="索引进度"
          description={
            counts
              ? `已索引 ${counts.done + counts.empty + counts.unsupported} / ${counts.totalPhotos} · 待处理 ${counts.pending} · 失败 ${counts.failed}`
              : '尚未读取到索引状态'
          }
        >
          <ActionButton
            label={status?.paused ? '继续' : '暂停'}
            loading={busy === 'pause'}
            onClick={() =>
              void run('pause', () => api.ocr.pause(!(status?.paused ?? false)))
            }
          />
        </SettingRow>

        <SettingRow
          label="维护"
          description="失败任务可重试；重建会清空现有文字索引并重新识别。"
        >
          <div style={{ display: 'flex', gap: '8px', flexWrap: 'wrap' }}>
            <ActionButton
              label="重试失败"
              loading={busy === 'retry'}
              onClick={() => void run('retry', () => api.ocr.retryFailed())}
            />
            <ActionButton
              label="重建索引"
              loading={busy === 'rebuild'}
              onClick={() => void run('rebuild', () => api.ocr.rebuildIndex())}
            />
            <ActionButton
              label="清除索引"
              variant="danger"
              loading={busy === 'clear'}
              onClick={() => void run('clear', () => api.ocr.clearIndex())}
            />
          </div>
        </SettingRow>
      </SettingSection>

      <SettingNote>
        文字识别在后台以低优先级运行，默认一次只处理一张照片；私密相册中的照片不会被加入全局文字索引。
        识别只覆盖图片中真实出现的文字，不能按人物、物体或场景搜索。
      </SettingNote>
    </div>
  )
})
