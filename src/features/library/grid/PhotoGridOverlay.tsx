/**
 * @file src/features/library/grid/PhotoGridOverlay.tsx
 * @description 网格格子的叠加层：选择 checkbox、选中标记、收藏心形、标签色点。
 */

import { motion } from 'framer-motion'
import { Icon } from '@/components/common/Icon'
import type { Tag } from '@/types/ipc'

export function CheckboxOverlay({ isSelected }: { isSelected: boolean }) {
  return (
    <motion.div
      initial={{ opacity: 0, scale: 0.7 }}
      animate={{ opacity: 1, scale: 1 }}
      exit={{ opacity: 0, scale: 0.7 }}
      transition={{ duration: 0.12, ease: [0.34, 1.56, 0.64, 1] }}
      style={{
        position:        'absolute',
        top:             6, left: 6,
        width:           22, height: 22,
        borderRadius:    '50%',
        backgroundColor: isSelected ? 'var(--la-accent-fill)' : 'rgba(0,0,0,0.45)',
        border:          `2px solid ${isSelected ? 'var(--la-accent)' : 'rgba(255,255,255,0.85)'}`,
        display:         'flex', alignItems: 'center', justifyContent: 'center',
        boxShadow:       '0 1px 4px rgba(0,0,0,0.35)',
        transition:      'background-color 120ms ease, border-color 120ms ease',
        zIndex:          2,
        pointerEvents:   'none',
      }}
    >
      {isSelected && <Icon name="check" size={13} color="var(--la-text-on-accent)" strokeWidth={2.6} />}
    </motion.div>
  )
}

/** 正常模式下（非选择模式）的选中标记 */
export function SelectionBadge() {
  return (
    <motion.div
      initial={{ opacity: 0, scale: 0.5 }}
      animate={{ opacity: 1, scale: 1 }}
      transition={{ duration: 0.1, ease: [0.34, 1.56, 0.64, 1] }}
      style={{
        position: 'absolute', top: 6, left: 6,
        width: 22, height: 22, borderRadius: '50%',
        backgroundColor: 'var(--la-accent-fill)',
        display: 'flex', alignItems: 'center', justifyContent: 'center',
        boxShadow: '0 1px 4px rgba(0,0,0,0.4)',
      }}
    >
      <Icon name="check" size={13} color="var(--la-text-on-accent)" strokeWidth={2.6} />
    </motion.div>
  )
}

export function FavoriteBadge() {
  return (
    <div style={{
      position:        'absolute',
      top:             5, right: 5,
      width:           '22px',
      height:          '22px',
      borderRadius:    '50%',
      backgroundColor: 'rgba(255,255,255,0.94)',
      display:         'flex',
      alignItems:      'center',
      justifyContent:  'center',
      boxShadow:       '0 1px 3px rgba(0,0,0,0.25), 0 0 0 0.5px rgba(0,0,0,0.08)',
      flexShrink:      0,
    }}>
      <span style={{ color: 'var(--la-favorite)', lineHeight: 0 }}>
        <Icon name="heart-fill" size={14} color="currentColor" />
      </span>
    </div>
  )
}

/** 标签角标 — 底部左侧，最多显示 3 个色点（Apple Photos 风格） */
export function TagDots({ tags }: { tags: Tag[] }) {
  if (tags.length === 0) return null
  return (
    <div style={{
      position:      'absolute',
      bottom:        4,
      left:          4,
      display:       'flex',
      gap:           '3px',
      alignItems:    'center',
      pointerEvents: 'none',
    }}>
      {tags.slice(0, 3).map((tag) => (
        <div
          key={tag.id}
          title={tag.name}
          style={{
            width:           '7px',
            height:          '7px',
            borderRadius:    '50%',
            backgroundColor: tag.color,
            boxShadow:       '0 0 0 1.5px rgba(0,0,0,0.3), 0 1px 2px rgba(0,0,0,0.4)',
            flexShrink:      0,
          }}
        />
      ))}
      {tags.length > 3 && (
        <div style={{
          fontSize:     'var(--la-text-xs)',
          color:        'var(--la-text-on-accent)',
          lineHeight:   1,
          textShadow:   '0 1px 3px rgba(0,0,0,0.85)',
          fontWeight:   'var(--la-weight-semibold)',
        }}>+{tags.length - 3}</div>
      )}
    </div>
  )
}
