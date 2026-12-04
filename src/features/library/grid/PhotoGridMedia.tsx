/**
 * @file src/features/library/grid/PhotoGridMedia.tsx
 * @description 网格格子的媒体层：缩略图 / 骨架屏 / 生成失败占位。
 *
 * 只负责视觉内容，不处理选择、拖拽、右键或预览。
 */

import { motion } from 'framer-motion'
import { Icon } from '@/components/common/Icon'

export function SkeletonCell({ size }: { size: number }) {
  return (
    <div style={{
      width:           size,
      height:          size,
      backgroundColor: 'var(--la-bg-overlay)',
      backgroundImage: 'linear-gradient(90deg, var(--la-bg-overlay) 0%, var(--la-bg-hover) 50%, var(--la-bg-overlay) 100%)',
      backgroundSize:  '200% 100%',
      animation:       'la-shimmer 1.5s linear infinite',
    }} />
  )
}

/** 缩略图生成失败时的静态占位（不再无限闪烁骨架屏） */
export function FailedCell({ size, fileName }: { size: number; fileName: string }) {
  const ext = fileName.split('.').pop()?.toUpperCase() ?? ''
  return (
    <div style={{
      width:           size,
      height:          size,
      display:         'flex',
      flexDirection:   'column',
      alignItems:      'center',
      justifyContent:  'center',
      gap:             6,
      backgroundColor: 'var(--la-bg-overlay)',
      color:           'var(--la-text-secondary)',
      userSelect:      'none',
    }}>
      <Icon name="images" size={22} color="currentColor" />
      {ext && (
        <span style={{
          fontSize:   'var(--la-text-xs)',
          fontWeight: 'var(--la-weight-medium)',
          opacity:    0.75,
        }}>
          {ext}
        </span>
      )}
    </div>
  )
}

interface GridThumbProps {
  url: string
  fileName: string
  /** 挂载时缓存已命中 → 不做淡入，避免滚动回收时整屏闪动 */
  hasThumbAtMount: boolean
}

export function GridThumb({ url, fileName, hasThumbAtMount }: GridThumbProps) {
  return (
    <motion.img
      src={url}
      alt={fileName}
      initial={hasThumbAtMount ? false : { opacity: 0 }}
      animate={{ opacity: 1 }}
      transition={{ duration: 0.15 }}
      className="la-thumb"
      style={{
        width: '100%',
        height: '100%',
        objectFit: 'cover',
        objectPosition: 'center',
        display: 'block',
        pointerEvents: 'none',
        userSelect: 'none',
      }}
      draggable={false}
    />
  )
}
