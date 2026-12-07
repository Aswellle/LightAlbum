/**
 * @file src/components/grid/GridEmptyState.tsx
 * @description 照片网格空态
 *
 * 设计：
 *   - 圆形底板作为视觉焦点，内部是一枚几何居中的简约「照片」图案
 *   - 图案外框在 48×48 viewBox 中严格居中（x/y 中心均为 24），
 *     避免旧的「双相框 + 山峰」插画在圆形容器里整体偏上造成的失衡感
 *   - 描边使用 --la-text-secondary，太阳点缀使用 --la-accent-text，
 *     与网格、预览等界面的设计令牌保持一致
 *   - 主文案 --la-text-base / semibold / --la-text-primary
 *   - 辅助文案 --la-text-sm / --la-text-secondary
 *
 * 使用方：VirtualPhotoGrid（固定网格）、WaterfallGridV2（瀑布流）
 */

import { memo } from 'react'

interface GridEmptyStateProps {
  /** 主文案 */
  title?: string
  /** 辅助说明 */
  hint?:  string
}

export const GridEmptyState = memo(function GridEmptyState({
  title = '没有照片',
  hint  = '点击「导入」按钮添加照片文件夹',
}: GridEmptyStateProps) {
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
      {/* 空态插画：几何居中的简约照片图案 */}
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
          {/* 外框：x 9..39、y 10..38，中心正好是 (24, 24) */}
          <rect
            x="9"
            y="10"
            width="30"
            height="28"
            rx="6"
            stroke="var(--la-text-secondary)"
            strokeWidth="1.75"
          />
          {/* 太阳 */}
          <circle
            cx="19"
            cy="19"
            r="3.25"
            stroke="var(--la-accent-text)"
            strokeWidth="1.75"
          />
          {/* 山峦：完全落在外框内，视觉重心与外框一致 */}
          <path
            d="M13 32.5l6.5-7 4.5 4.5 5-6 6 8.5"
            stroke="var(--la-text-secondary)"
            strokeWidth="1.75"
            strokeLinecap="round"
            strokeLinejoin="round"
          />
        </svg>
      </div>

      <p style={{
        fontSize:   'var(--la-text-base)',
        fontWeight: 'var(--la-weight-semibold)',
        color:      'var(--la-text-primary)',
        margin:     0,
      }}>
        {title}
      </p>

      <p style={{
        fontSize:   'var(--la-text-sm)',
        color:      'var(--la-text-secondary)',
        textAlign:  'center',
        maxWidth:   '280px',
        lineHeight: 'var(--la-leading-relaxed)',
        margin:     0,
      }}>
        {hint}
      </p>
    </div>
  )
})
