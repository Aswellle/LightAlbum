/**
 * @file src/components/ui/IconButton.tsx
 * @description 方形图标按钮原语（工具栏、分段控件、对话框共用）。
 */

import { forwardRef } from 'react'
import { Icon } from '@/components/common/Icon'
import type { IconName } from '@/components/common/Icon'

export interface IconButtonProps extends React.ButtonHTMLAttributes<HTMLButtonElement> {
  icon: IconName
  size?: number
  active?: boolean
  danger?: boolean
}

export const IconButton = forwardRef<HTMLButtonElement, IconButtonProps>(function IconButton(
  { icon, size = 15, active = false, danger = false, style, ...rest },
  ref,
) {
  const color = danger
    ? 'var(--la-danger-text)'
    : active
      ? 'var(--la-text-primary)'
      : 'var(--la-text-secondary)'

  return (
    <button
      ref={ref}
      style={{
        display: 'flex',
        alignItems: 'center',
        justifyContent: 'center',
        width: 'var(--la-control-sm-h)',
        height: 'var(--la-control-sm-h)',
        borderRadius: 'var(--la-radius-sm)',
        border: 'none',
        backgroundColor: active ? 'var(--la-bg-raised)' : 'transparent',
        color,
        boxShadow: active ? 'var(--la-shadow-sm)' : 'none',
        cursor: 'default',
        transition:
          'background-color var(--la-motion-fast) var(--la-ease-standard), ' +
          'color var(--la-motion-fast) var(--la-ease-standard)',
        flexShrink: 0,
        ...style,
      }}
      {...rest}
    >
      <Icon name={icon} size={size} color="currentColor" />
    </button>
  )
})
