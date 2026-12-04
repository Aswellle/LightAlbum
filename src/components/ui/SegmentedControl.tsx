/**
 * @file src/components/ui/SegmentedControl.tsx
 * @description 分段选择器原语（主题、布局、设置页共用）。
 */

import { Icon } from '@/components/common/Icon'
import type { IconName } from '@/components/common/Icon'

export interface SegmentOption<T extends string> {
  value: T
  label: string
  icon?: IconName
  title?: string
}

interface SegmentedControlProps<T extends string> {
  options: SegmentOption<T>[]
  value: T
  onChange: (v: T) => void
}

export function SegmentedControl<T extends string>({
  options,
  value,
  onChange,
}: SegmentedControlProps<T>) {
  return (
    <div
      role="group"
      style={{
        display: 'flex',
        backgroundColor: 'var(--la-bg-overlay)',
        borderRadius: 'var(--la-radius-md)',
        padding: '2px',
        gap: '1px',
      }}
    >
      {options.map((opt) => {
        const isActive = opt.value === value
        return (
          <button
            key={opt.value}
            onClick={() => onChange(opt.value)}
            title={opt.title ?? opt.label}
            aria-pressed={isActive}
            style={{
              display: 'flex',
              alignItems: 'center',
              justifyContent: 'center',
              gap: '5px',
              padding: '5px 12px',
              height: 'var(--la-control-sm-h)',
              borderRadius: '5px',
              backgroundColor: isActive ? 'var(--la-bg-raised)' : 'transparent',
              border: 'none',
              color: isActive ? 'var(--la-text-primary)' : 'var(--la-text-secondary)',
              fontSize: 'var(--la-text-sm)',
              fontWeight: isActive ? 'var(--la-weight-semibold)' : 'var(--la-weight-medium)',
              cursor: 'default',
              boxShadow: isActive ? 'var(--la-shadow-sm)' : 'none',
              transition:
                'background-color var(--la-motion-fast) var(--la-ease-standard), ' +
                'color var(--la-motion-fast) var(--la-ease-standard)',
              whiteSpace: 'nowrap',
            }}
          >
            {opt.icon && (
              <Icon
                name={opt.icon}
                size={14}
                color={isActive ? 'var(--la-accent-text)' : 'currentColor'}
              />
            )}
            {opt.label}
          </button>
        )
      })}
    </div>
  )
}
