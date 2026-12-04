/**
 * @file src/components/ui/Popover.tsx
 * @description 浮动面板与菜单项原语。定位由调用方的锚点容器负责。
 */

import { AnimatePresence, motion } from 'framer-motion'
import { Icon } from '@/components/common/Icon'
import type { IconName } from '@/components/common/Icon'

interface PopoverProps {
  open: boolean
  children: React.ReactNode
  width?: number | string
  align?: 'start' | 'end'
  role?: string
  style?: React.CSSProperties
}

export function Popover({
  open,
  children,
  width = 176,
  align = 'end',
  role,
  style,
}: PopoverProps) {
  return (
    <AnimatePresence>
      {open && (
        <motion.div
          role={role}
          initial={{ opacity: 0, y: -6, scaleY: 0.94 }}
          animate={{ opacity: 1, y: 0, scaleY: 1 }}
          exit={{ opacity: 0, y: -6, scaleY: 0.94 }}
          transition={{ duration: 0.14, ease: 'easeOut' }}
          style={{
            position: 'absolute',
            top: 'calc(100% + 6px)',
            [align === 'end' ? 'right' : 'left']: 0,
            width,
            backgroundColor: 'var(--la-bg-raised)',
            border: '1px solid var(--la-border)',
            borderRadius: 'var(--la-radius-lg)',
            boxShadow: 'var(--la-shadow-lg)',
            overflow: 'hidden',
            zIndex: 'var(--la-z-dropdown)' as unknown as number,
            transformOrigin: align === 'end' ? 'top right' : 'top left',
            padding: '4px 0',
            ...style,
          }}
        >
          {children}
        </motion.div>
      )}
    </AnimatePresence>
  )
}

interface MenuItemProps {
  children: React.ReactNode
  selected?: boolean
  danger?: boolean
  disabled?: boolean
  icon?: IconName
  onClick?: () => void
}

export function MenuItem({
  children,
  selected = false,
  danger = false,
  disabled = false,
  icon,
  onClick,
}: MenuItemProps) {
  return (
    <button
      role="option"
      aria-selected={selected}
      disabled={disabled}
      onClick={onClick}
      style={{
        display: 'flex',
        alignItems: 'center',
        justifyContent: 'space-between',
        width: '100%',
        padding: '8px 12px',
        fontSize: 'var(--la-text-sm)',
        color: disabled
          ? 'var(--la-text-disabled)'
          : danger
            ? 'var(--la-danger-text)'
            : selected
              ? 'var(--la-text-primary)'
              : 'var(--la-text-secondary)',
        backgroundColor: 'transparent',
        border: 'none',
        cursor: disabled ? 'not-allowed' : 'default',
        fontWeight: selected ? 'var(--la-weight-medium)' : undefined,
        transition: 'background-color var(--la-motion-fast) var(--la-ease-standard)',
      }}
      onMouseEnter={(e) => {
        if (!disabled) e.currentTarget.style.backgroundColor = 'var(--la-bg-hover)'
      }}
      onMouseLeave={(e) => {
        e.currentTarget.style.backgroundColor = 'transparent'
      }}
    >
      <span style={{ display: 'flex', alignItems: 'center', gap: 8 }}>
        {icon && <Icon name={icon} size={14} color="currentColor" />}
        {children}
      </span>
      {selected && <Icon name="check" size={13} color="var(--la-accent)" strokeWidth={2} />}
    </button>
  )
}
