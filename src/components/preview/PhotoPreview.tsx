/**
 * @file src/components/preview/PhotoPreview.tsx
 * @description 大图预览主容器（v3 — 纯 flex 布局，彻底修复高度链断裂）
 *
 * BugFix v3：
 *   v2 引入了 height:0 配合 flex:1 1 0，意图通过 flex-basis:0 让容器
 *   不占用固有空间。但这导致了高度链断裂：
 *
 *     content-div: height:0 （显式 CSS 高度 = 0）
 *       PreviewImage: height:'100%'  → 100% of 0 = 0！
 *
 *   CSS 百分比高度规则：只有当父元素有明确的（非百分比）高度时，
 *   子元素的 height:% 才能正确解析。flex:1 不是"明确高度"。
 *   height:0 是一个明确高度（= 0），所以 height:100% 解析为 0。
 *
 *   结果：PreviewImage 高度 = 0 → ResizeObserver 返回 containerH = 0
 *        → JS 计算 fitDim 失败 → 回退到 maxHeight:100% of 0 = 0
 *        → img 按自然尺寸渲染 → 高图溢出屏幕。
 *
 * 修复：
 *   完全移除 height:0，使用纯 flex 布局。
 *   关键是 content-div 和 PreviewImage 都不设置 height（不设 = auto，
 *   由 flex 决定），只设 minHeight:0（允许 flex 缩小到 0 以下）。
 *   PreviewImage 也不用 height:'100%'，同样只用 flex:1 + minHeight:0。
 *
 *   这样 ResizeObserver 读到的是真实的 flex 布局高度，
 *   JS fit 计算正确，img 精确像素定位不会溢出。
 */

import { useEffect } from 'react'
import { motion, type Variants } from 'framer-motion'
import { usePreviewController } from '@/features/library/preview/PreviewController'
import { PreviewImage } from './PreviewImage'
import { PreviewToolbar } from './PreviewToolbar'
import { Filmstrip } from './Filmstrip'
import { ExifPanel } from './ExifPanel'

const backdropVariants: Variants = {
  hidden:  { opacity: 0 },
  visible: { opacity: 1, transition: { duration: 0.2, ease: 'easeOut' } },
  exit:    { opacity: 0, transition: { duration: 0.22, ease: 'easeIn'  } },
}

export function PhotoPreview() {
  const currentPhotoId = usePreviewController((s) => s.photoId)
  const openedAt       = usePreviewController((s) => s.openedAt)
  const close          = usePreviewController((s) => s.close)

  useEffect(() => {
    const original = document.body.style.overflow
    document.body.style.overflow = 'hidden'
    return () => { document.body.style.overflow = original }
  }, [])

  useEffect(() => {
    const handler = (e: KeyboardEvent) => { if (e.key === 'Escape') close() }
    window.addEventListener('keydown', handler)
    return () => window.removeEventListener('keydown', handler)
  }, [close])

  if (!currentPhotoId) return null

  return (
    <motion.div
      key="photo-preview-root"
      data-testid="preview-root"
      variants={backdropVariants}
      initial="hidden"
      animate="visible"
      exit="exit"
      style={{
        position:         'fixed',
        inset:            0,
        zIndex:           'var(--la-z-preview)' as unknown as number,
        backgroundColor:  'rgba(0,0,0,0.92)',
        backdropFilter:   'blur(4px)',
        WebkitBackdropFilter: 'blur(4px)',
        // 根容器：flex 列，撑满视口
        display:          'flex',
        flexDirection:    'column',
        overflow:         'hidden',
        // ── 预览暗色作用域（深色阶梯，两种主题一致）──────────────────
        // 预览层背景恒为深色玻璃（rgba(0,0,0,0.92)）；若沿用主题令牌，
        // 浅色主题下 --la-text-* 解析为深色文字，叠在黑色遮罩上不可见。
        // 故在预览子树内固定为深色主题的令牌阶梯（与 tokens.css 深色档一致），
        // 由 Toolbar / Filmstrip / PreviewImage / ExifPanel 统一继承消费。
        '--la-text-primary':   '#F5F5F7',
        '--la-text-secondary': '#C6C6CD',
        '--la-text-tertiary':  '#A9A9B0',
        '--la-text-disabled':  '#83838B',
        '--la-bg-hover':       'rgba(255,255,255,0.10)',
        '--la-bg-active':      'rgba(255,255,255,0.16)',
        '--la-bg-overlay':     'rgba(255,255,255,0.10)',
        '--la-border':         'rgba(255,255,255,0.22)',
        '--la-border-strong':  'rgba(255,255,255,0.34)',
        '--la-divider':        'rgba(255,255,255,0.18)',
      } as React.CSSProperties}
      onClick={(e) => {
        if (e.target !== e.currentTarget) return
        // 打开预览的那次双击，第二下会落在背板上；不忽略就会立刻关闭（闪一下）
        if (performance.now() - openedAt < 300) return
        close()
      }}
    >
      {/* 工具栏：绝对定位，不占 flex 空间 */}
      <PreviewToolbar photoId={currentPhotoId} />

      {/* 主内容区：flex:1 + minHeight:0（不设 height，让 flex 决定）
          ✅ 这样子元素的 height 由 flex 布局确定，非 0
          ✅ overflow:hidden 确保 position:absolute 子元素被正确裁剪
          ❌ 不用 height:0（会导致 height:100% 子元素解析为 0）*/}
      <div style={{
        flex:      1,
        minHeight: 0,          // 允许 flex 收缩
        display:   'flex',
        overflow:  'hidden',
        position:  'relative',
      }}>
        <PreviewImage />
        <ExifPanel photoId={currentPhotoId} />
      </div>

      {/* 胶片条：绝对定位，不占 flex 空间 */}
      <Filmstrip />
    </motion.div>
  )
}
