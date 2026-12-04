/**
 * @file src/components/ui/Button.tsx
 * @description 共享按钮原语。尺寸/动效全部走设计令牌，避免各组件各写一套。
 */

import { forwardRef } from 'react'
import { Icon } from '@/components/common/Icon'
import type { IconName } from '@/components/common/Icon'

export type ButtonVariant = 'primary' | 'secondary' | 'ghost' | 'danger'
export type ButtonSize = 'sm' | 'md' | 'lg'

export interface ButtonProps extends React.ButtonHTMLAttributes<HTMLButtonElement> {
  variant?: ButtonVariant
  size?: ButtonSize
  icon?: IconName
  loading?: boolean
}

const HEIGHT: Record<ButtonSize, string> = {
  sm: 'var(--la-control-sm-h)',
  md: 'var(--la-control-md-h)',
  lg: 'var(--la-control-lg-h)',
}

function palette(variant: ButtonVariant, disabled: boolean): React.CSSProperties {
  if (disabled) {
    return {
      backgroundColor: 'var(--la-bg-overlay)',
      color: 'var(--la-text-disabled)',
      borderColor: 'var(--la-border)',
    }
  }
  switch (variant) {
    case 'primary':
      return {
        backgroundColor: 'var(--la-accent-fill)',
        color: 'var(--la-text-on-accent)',
        borderColor: 'transparent',
      }
    case 'danger':
      return {
        backgroundColor: 'var(--la-danger-subtle)',
        color: 'var(--la-danger-text)',
        borderColor: 'transparent',
      }
    case 'secondary':
      return {
        backgroundColor: 'var(--la-bg-overlay)',
        color: 'var(--la-text-primary)',
        borderColor: 'var(--la-border)',
      }
    default:
      return {
        backgroundColor: 'transparent',
        color: 'var(--la-text-secondary)',
        borderColor: 'transparent',
      }
  }
}

export const Button = forwardRef<HTMLButtonElement, ButtonProps>(function Button(
  {
    variant = 'secondary',
    size = 'md',
    icon,
    loading = false,
    disabled,
    children,
    style,
    ...rest
  },
  ref,
) {
  const blocked = disabled || loading
  const colors = palette(variant, !!disabled)
  return (
    <button
      ref={ref}
      disabled={blocked}
      style={{
        display: 'flex',
        alignItems: 'center',
        justifyContent: 'center',
        gap: '6px',
        height: HEIGHT[size],
        padding: size === 'sm' ? '0 8px' : '0 12px',
        borderRadius: 'var(--la-radius-md)',
        border: `1px solid ${colors.borderColor}`,
        backgroundColor: colors.backgroundColor,
        color: colors.color,
        fontSize: size === 'lg' ? 'var(--la-text-md)' : 'var(--la-text-sm)',
        fontWeight: 'var(--la-weight-medium)',
        cursor: blocked ? 'not-allowed' : 'default',
        opacity: loading ? 0.75 : 1,
        transition:
          'background-color var(--la-motion-fast) var(--la-ease-standard), ' +
          'color var(--la-motion-fast) var(--la-ease-standard), ' +
          'border-color var(--la-motion-fast) var(--la-ease-standard)',
        whiteSpace: 'nowrap',
        flexShrink: 0,
        ...style,
      }}
      {...rest}
    >
      {loading ? (
        <span
          aria-hidden
          style={{
            width: 12,
            height: 12,
            border: '1.5px solid currentColor',
            borderTopColor: 'transparent',
            borderRadius: '50%',
            animation: 'la-spin 0.7s linear infinite',
            flexShrink: 0,
          }}
        />
      ) : icon ? (
        <Icon name={icon} size={14} color="currentColor" />
      ) : null}
      {children}
    </button>
  )
})
