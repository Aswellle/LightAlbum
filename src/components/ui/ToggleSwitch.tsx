/**
 * @file src/components/ui/ToggleSwitch.tsx
 * @description 开关原语，动效时长走设计令牌。
 */

import { memo } from 'react'

interface ToggleSwitchProps {
  checked: boolean
  onChange: (v: boolean) => void
  disabled?: boolean
  label?: string
}

export const ToggleSwitch = memo(function ToggleSwitch({
  checked,
  onChange,
  disabled,
  label,
}: ToggleSwitchProps) {
  return (
    <button
      role="switch"
      aria-checked={checked}
      aria-label={label}
      disabled={disabled}
      onClick={() => !disabled && onChange(!checked)}
      style={{
        position: 'relative',
        width: '38px',
        height: '22px',
        borderRadius: '11px',
        backgroundColor: checked ? 'var(--la-accent)' : 'var(--la-bg-overlay)',
        border: `1px solid ${checked ? 'var(--la-accent)' : 'var(--la-border)'}`,
        cursor: disabled ? 'not-allowed' : 'default',
        opacity: disabled ? 0.45 : 1,
        transition:
          'background-color var(--la-motion-normal) var(--la-ease-standard), ' +
          'border-color var(--la-motion-normal) var(--la-ease-standard)',
        padding: 0,
        flexShrink: 0,
      }}
    >
      <div
        style={{
          position: 'absolute',
          top: '2px',
          left: checked ? '17px' : '2px',
          width: '16px',
          height: '16px',
          borderRadius: '50%',
          backgroundColor: '#fff',
          boxShadow: '0 1px 3px rgba(0,0,0,0.3)',
          transition: 'left var(--la-motion-normal) var(--la-ease-standard)',
        }}
      />
    </button>
  )
})
