/**
 * @file src/components/grid/GridErrorState.tsx
 * @description 照片网格错误态
 *
 * 查询失败时既不能显示「没有照片」（误导用户以为图库为空），
 * 也不能继续播放骨架屏（永远不会结束的加载动画）。这里给出
 * 明确的失败说明和一个重试入口。
 */

import { memo } from 'react'
import { locale } from '@/locales'

interface GridErrorStateProps {
  /** 失败原因（可选，用于排查；不直接展示给普通用户） */
  detail?: string | null
  /** 重试回调；缺省时不渲染按钮 */
  onRetry?: () => void
}

export const GridErrorState = memo(function GridErrorState({
  detail,
  onRetry,
}: GridErrorStateProps) {
  return (
    <div style={{
      height:         '100%',
      display:        'flex',
      flexDirection:  'column',
      alignItems:     'center',
      justifyContent: 'center',
      gap:            '14px',
      userSelect:     'none',
      padding:        '32px',
    }}>
      <div style={{
        width:           '96px',
        height:          '96px',
        borderRadius:    '50%',
        backgroundColor: 'var(--la-bg-overlay)',
        border:          '1px solid var(--la-border)',
        display:         'flex',
        alignItems:      'center',
        justifyContent:  'center',
        flexShrink:      0,
      }}>
        <svg
          width="44"
          height="44"
          viewBox="0 0 48 48"
          fill="none"
          aria-hidden="true"
          focusable="false"
          style={{ display: 'block' }}
        >
          <circle
            cx="24"
            cy="24"
            r="15"
            stroke="var(--la-text-secondary)"
            strokeWidth="1.75"
          />
          <path
            d="M24 16.5v9"
            stroke="var(--la-text-secondary)"
            strokeWidth="1.75"
            strokeLinecap="round"
          />
          <circle cx="24" cy="31.5" r="1.5" fill="var(--la-text-secondary)" />
        </svg>
      </div>

      <p style={{
        fontSize:   'var(--la-text-base)',
        fontWeight: 'var(--la-weight-semibold)',
        color:      'var(--la-text-primary)',
        margin:     0,
      }}>
        {locale.grid.loadFailed}
      </p>

      <p style={{
        fontSize:   'var(--la-text-sm)',
        color:      'var(--la-text-secondary)',
        textAlign:  'center',
        maxWidth:   '320px',
        lineHeight: 'var(--la-leading-relaxed)',
        margin:     0,
      }}>
        {detail ? `${locale.grid.loadFailedHint}（${detail}）` : locale.grid.loadFailedHint}
      </p>

      {onRetry && (
        <button
          type="button"
          onClick={onRetry}
          style={{
            fontSize:        'var(--la-text-sm)',
            fontWeight:      'var(--la-weight-medium)' as unknown as number,
            color:           'var(--la-accent-text)',
            backgroundColor: 'var(--la-bg-overlay)',
            border:          '1px solid var(--la-border)',
            borderRadius:    'var(--la-radius-sm)',
            padding:         '6px 16px',
            cursor:          'pointer',
          }}
        >
          {locale.grid.retry}
        </button>
      )}
    </div>
  )
})
