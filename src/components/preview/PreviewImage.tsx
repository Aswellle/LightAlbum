/**
 * @file src/components/preview/PreviewImage.tsx
 * @description 大图预览图片渲染区域（v7 — 直接显示磁盘原图）
 *
 * v7 改动：
 *   原版（v4-v6）在预览模式显示 WEBP 缩略图，导致：
 *     1. 有损压缩细节损失
 *     2. 缩略图尺寸与显示宽高比计算耦合，反复出现变形 bug
 *
 *   原图加载：后端签发绑定 photo_id 的资源能力 URL（la-photo://），
 *   <img> 直接加载原始文件；不再由前端把磁盘路径拼成 asset:// URL。
 *     - 完整像素内容，无压缩损失
 *     - naturalWidth/naturalHeight = 原图真实尺寸，无需额外校正
 *     - 彻底消除缩略图宽高比不匹配导致的变形问题
 *
 *   实现（最小改动，仅 ImageContent 内部）：
 *     1. useQuery(['photo', photoId]) — 与 ExifPanel 共用，TanStack Query 去重
 *     2. photo_asset_url(photoId) → originalUrl（后端签发的资源能力）
 *     3. 原图加载前用缩略图 thumbUrl 过渡，保证用户体验
 *     4. fitDim 仍用元数据宽高（orientation 校正），布局稳定
 *
 *   S-01：照片不再走 asset 协议的文件路径授权，改由 la-photo:// 协议
 *   做资源级鉴权；私密相册照片的 URL 绑定会话，锁定后立即失效。
 *
 * 继承 v4-v6 所有修复（flex 布局、useLayoutEffect、metaSize、objectFit:contain）
 */

import {
  useState,
  useEffect,
  useLayoutEffect,
  useRef,
  useCallback,
  useMemo,
  memo,
} from 'react'
import { motion, AnimatePresence, type Variants } from 'framer-motion'
import { useQuery, useQueryClient } from '@tanstack/react-query'
import { useThumbnail, useThumbnailWithFallback, usePreloadThumbnails } from '@/hooks/useThumbnail'
import { usePreviewGesture } from '@/hooks/usePreviewGesture'
import {
  usePreviewController,
  selectDirection,
  selectHasNext,
  selectHasPrev,
  selectIsExifOpen,
  selectPhotoIds,
} from '@/features/library/preview/PreviewController'
import {
  originalAssetQueryKey,
  ORIGINAL_ZOOM_THRESHOLD,
  resolvePreviewSource,
  shouldLoadOriginal,
  supportsOriginalPreview,
} from '@/features/library/preview/previewSource'
import { usePhotoEntityStore } from '@/stores/photoEntityStore'
import { usePhotoEntity } from '@/features/library/hooks/usePhotoEntity'
import { api } from '@/services/tauriIpc'
import { Icon } from '@/components/common/Icon'

// ─────────────────────────────────────────────────────────
//  左右切换动画变体
// ─────────────────────────────────────────────────────────

const slideVariants: Variants = {
  enter: (dir: number) => ({
    // 位移从 25% 收到 15% —— 相邻两张照片半透明对穿时位移过大显得凌乱
    x:       dir > 0 ? '15%' : '-15%',
    opacity: 0,
  }),
  center: {
    x:       0,
    opacity: 1,
    transition: {
      x:       { duration: 0.22, ease: [0.4, 0, 0.2, 1] },
      opacity: { duration: 0.16 },
    },
  },
  exit: (dir: number) => ({
    x:       dir > 0 ? '-15%' : '15%',
    opacity: 0,
    transition: {
      x:       { duration: 0.18, ease: [0.4, 0, 1, 1] },
      opacity: { duration: 0.14 },
    },
  }),
}

// ─────────────────────────────────────────────────────────
//  导航箭头（不变）
// ─────────────────────────────────────────────────────────

interface NavArrowProps {
  direction: 'prev' | 'next'
  visible:   boolean
  onClick:   () => void
  /** 距容器边缘的距离（信息面板打开时需让出面板宽度） */
  offset:    string
}

const NavArrow = memo(function NavArrow({ direction, visible, onClick, offset }: NavArrowProps) {
  return (
    <AnimatePresence>
      {visible && (
        <motion.button
          initial={{ opacity: 0 }} animate={{ opacity: 1 }} exit={{ opacity: 0 }}
          transition={{ duration: 0.15 }}
          onClick={(e) => { e.stopPropagation(); onClick() }}
          aria-label={direction === 'prev' ? '上一张' : '下一张'}
          style={{
            position: 'absolute', top: '50%', transform: 'translateY(-50%)',
            [direction === 'prev' ? 'left' : 'right']: offset,
            zIndex: 10, display: 'flex', alignItems: 'center', justifyContent: 'center',
            width: '44px', height: '44px', borderRadius: '50%',
            backgroundColor: 'rgba(0,0,0,0.45)', backdropFilter: 'blur(8px)',
            border: '1px solid var(--la-border)', color: 'var(--la-text-primary)',
            cursor: 'default', transition: 'background-color 120ms ease',
          }}
          onMouseEnter={(e) => { e.currentTarget.style.backgroundColor = 'rgba(0,0,0,0.65)' }}
          onMouseLeave={(e) => { e.currentTarget.style.backgroundColor = 'rgba(0,0,0,0.45)' }}
        >
          <Icon name={direction === 'prev' ? 'chevron-left' : 'chevron-right'} size={20} strokeWidth={2} />
        </motion.button>
      )}
    </AnimatePresence>
  )
})

// ─────────────────────────────────────────────────────────
//  缩放比例 HUD（不变）
// ─────────────────────────────────────────────────────────

function ScaleHud({ scale }: { scale: number }) {
  return (
    <motion.div
      initial={{ opacity: 0, scale: 0.85 }} animate={{ opacity: 1, scale: 1 }} exit={{ opacity: 0 }}
      transition={{ duration: 0.12 }}
      style={{
        position: 'absolute', bottom: '80px', left: '50%', transform: 'translateX(-50%)',
        backgroundColor: 'rgba(0,0,0,0.55)', backdropFilter: 'blur(8px)',
        color: 'var(--la-text-primary)', fontSize: 'var(--la-text-sm)',
        fontWeight: 'var(--la-weight-medium)' as unknown as number,
        borderRadius: 'var(--la-radius-full)', padding: '4px 14px',
        pointerEvents: 'none', zIndex: 20, fontVariantNumeric: 'tabular-nums',
      }}
    >
      {Math.round(scale * 100)}%
    </motion.div>
  )
}

// ─────────────────────────────────────────────────────────
//  useContainerSize（v4，不变）
// ─────────────────────────────────────────────────────────

function useContainerSize(ref: React.RefObject<HTMLDivElement | null>) {
  const [size, setSize] = useState<{ w: number; h: number; left: number; top: number }>({
    w: 0, h: 0, left: 0, top: 0,
  })

  useLayoutEffect(() => {
    const el = ref.current
    if (!el) return
    const read = () => {
      // 用 getBoundingClientRect 同时取得尺寸与视口偏移（飞入几何需要容器在视口中的位置）
      const rect = el.getBoundingClientRect()
      if (rect.width > 0 && rect.height > 0) {
        setSize({ w: rect.width, h: rect.height, left: rect.left, top: rect.top })
      }
    }
    read()
    const ro = new ResizeObserver(read)
    ro.observe(el)
    return () => ro.disconnect()
  }, [ref])

  return size
}

// ─────────────────────────────────────────────────────────
//  calcFitDimensions（不变）
// ─────────────────────────────────────────────────────────

function calcFitDimensions(cw: number, ch: number, nw: number, nh: number) {
  if (!cw || !ch || !nw || !nh) return null
  const scale = Math.min(cw / nw, ch / nh)
  return {
    width:  Math.floor(nw * scale),
    height: Math.floor(nh * scale),
  }
}

// ─────────────────────────────────────────────────────────
//  getPhotoDisplaySize（v5，orientation 校正，不变）
// ─────────────────────────────────────────────────────────

function getPhotoDisplaySize(
  photo: { width: number; height: number; orientation: number } | null | undefined,
): { w: number; h: number } | null {
  if (!photo || !photo.width || !photo.height) return null
  const { width, height, orientation } = photo
  // orientation 5-8：传感器横拍，显示时宽高互换
  if (orientation >= 5 && orientation <= 8) {
    return { w: height, h: width }
  }
  return { w: width, h: height }
}

// ─────────────────────────────────────────────────────────
//  ImageContent（v7：原图加载，缩略图作占位）
// ─────────────────────────────────────────────────────────

interface ImageContentProps {
  photoId:    string
  direction:  number
  scale:      number
  offset:     { x: number; y: number }
  containerW: number
  containerH: number
  /** 飞入起点（相对容器中心的位移 + 缩放）；null = 不做飞入（胶片条等入口） */
  flyFrom?:   { x: number; y: number; scale: number } | null
  /** 原图真实像素尺寸回调（父级据此启用平移边界钳制） */
  onNaturalSizeChange?: (size: { width: number; height: number }) => void
}

const ImageContent = memo(function ImageContent({
  photoId, direction, scale, offset, containerW, containerH, flyFrom, onNaturalSizeChange,
}: ImageContentProps) {

  // ── v7 核心：查询原图路径（与 ExifPanel 共用 queryKey，TanStack Query 自动去重）
  const { data: photo } = useQuery({
    queryKey:  ['photo', photoId],
    queryFn:   () => api.photos.get(photoId),
    staleTime: Infinity,          // 文件路径不变，永不过期
    gcTime:    10 * 60 * 1000,
  })

  // HEIC/RAW/TIFF 等 WebView 无法解码的格式不加载原图，改用后端 L 预览图。
  // 即便格式支持，也只在用户放大后才请求原图：打开预览先用 M/L 出图。
  //
  // S-01：原图 URL 由后端签发（绑定 photo_id 的资源能力），前端不能再用
  // 磁盘路径拼 asset:// URL。能力 URL 有时效，因此只在真正需要时才查询，
  // 并把当前 scale 作为 query 的启用条件。
  const canUseOriginal = supportsOriginalPreview(photo?.format, photo?.fileName)
  const wantsOriginal = shouldLoadOriginal(scale, canUseOriginal)
  const { data: originalUrl } = useQuery({
    queryKey: originalAssetQueryKey(photoId),
    queryFn: () => api.photos.assetUrl(photoId),
    enabled: wantsOriginal && Boolean(photo),
    staleTime: 5 * 60 * 1000, // 能力 URL 有效期 15 分钟，缓存 5 分钟后重取
    gcTime: 10 * 60 * 1000,
  })

  // 底图：'s' 在网格里通常已缓存 → 切换照片时立即可见；
  // 'm' 更清晰；'l'（1600px）就绪后作为预览级底图。原图加载完成后再覆盖。
  const { url: smallUrl } = useThumbnail(photoId, 's', 'high')
  const { url: fallbackUrl, currentSize, isFailed: previewFailed } = useThumbnailWithFallback(photoId, 'm')
  const largeUrl = currentSize === 'l' ? fallbackUrl ?? null : null
  const mediumUrl = currentSize !== 'l' ? fallbackUrl ?? null : null

  // XL 只服务 WebView 不能直接解码的格式（HEIC/RAW 等）：放大后请求 2560px
  // 后端预览图；可解码格式放大时直接加载原图，不需要额外的 XL。
  const wantsZoom = scale > ORIGINAL_ZOOM_THRESHOLD
  const { url: xlUrl } = useThumbnail(
    photoId,
    'xl',
    'normal',
    wantsZoom && !canUseOriginal,
  )

  // ── V2 预览控制器：只有当前照片可以写共享的 source / loadingStage ──
  const controllerPhotoId = usePreviewController((s) => s.photoId)
  const isActive = controllerPhotoId === photoId
  const controllerSource = usePreviewController((s) => s.source)
  const setSource = usePreviewController((s) => s.setSource)
  const setLoadingStage = usePreviewController((s) => s.setLoadingStage)

  // ── 元数据宽高（v5，不变）
  const entity   = usePhotoEntity(photoId)
  const metaSize = getPhotoDisplaySize(entity)

  const [naturalSize, setNaturalSize] = useState<{ w: number; h: number } | null>(null)
  const [originalLoaded, setOriginalLoaded] = useState(false)
  const imgRef = useRef<HTMLImageElement>(null)

  // 原图已在缓存中（complete）时无需等待 onLoad 事件。
  // URL 变化（进入/退出放大、切换照片）时先复位，避免旧的原图状态
  // 让控制器把已经卸载的原图当成当前图源。
  useEffect(() => {
    setOriginalLoaded(false)
    const img = imgRef.current
    if (img?.complete && img.naturalWidth > 0) {
      const size = { w: img.naturalWidth, h: img.naturalHeight }
      setNaturalSize(size)
      onNaturalSizeChange?.({ width: size.w, height: size.h })
      setOriginalLoaded(true)
    }
  }, [originalUrl, onNaturalSizeChange])

  const handleLoad = useCallback((e: React.SyntheticEvent<HTMLImageElement>) => {
    const img = e.currentTarget
    if (img.naturalWidth > 0) {
      const size = { w: img.naturalWidth, h: img.naturalHeight }
      setNaturalSize(size)
      onNaturalSizeChange?.({ width: size.w, height: size.h })
    }
    setOriginalLoaded(true)
  }, [onNaturalSizeChange])

  // ── 把当前可用的最高质量图源写入控制器 ──
  //   M 就绪 → thumbnail；L 就绪 → preview；原图 onLoad → original。
  //   退场中的 ImageContent 不写共享状态，避免覆盖新照片的 source。
  useEffect(() => {
    if (!isActive) return

    const next = resolvePreviewSource({
      thumbnailM: mediumUrl ?? smallUrl ?? null,
      previewL: largeUrl,
      previewXL: xlUrl ?? null,
      original: originalLoaded ? originalUrl ?? null : null,
    })
    setSource(next)
    setLoadingStage(
      next?.kind === 'original'
        ? 'original'
        : next?.kind === 'preview'
        ? 'preview'
        : next?.kind === 'thumbnail'
        ? 'placeholder'
        : 'none',
    )
  }, [
    isActive,
    mediumUrl,
    smallUrl,
    largeUrl,
    xlUrl,
    originalLoaded,
    originalUrl,
    setSource,
    setLoadingStage,
  ])

  // 底图 URL：优先用控制器当前 source（同一张照片时），否则退回本地缩略图。
  // 原图层始终独立加载，source 到达 original 后底图淡出。
  const baseUrl =
    isActive && controllerSource && controllerSource.kind !== 'original'
      ? controllerSource.url
      : mediumUrl ?? smallUrl

  // 宽高比：元数据优先（立即），naturalSize 次之（onLoad 后）
  const displaySize = metaSize ?? naturalSize
  const fitDim = displaySize
    ? calcFitDimensions(containerW, containerH, displaySize.w, displaySize.h)
    : null

  // 图像框：两个图层共用，保证底图与原图占据完全相同的几何
  const imgBox: React.CSSProperties = {
    position:       'absolute',
    inset:          0,
    margin:         'auto',
    width:          fitDim ? `${fitDim.width}px`  : undefined,
    height:         fitDim ? `${fitDim.height}px` : undefined,
    maxWidth:       fitDim ? 'none' : (containerW > 0 ? `${containerW}px` : '100%'),
    maxHeight:      fitDim ? 'none' : (containerH > 0 ? `${containerH}px` : '100%'),
    objectFit:      'contain',
    objectPosition: 'center',
    userSelect:     'none',
    pointerEvents:  'none',
    display:        'block',
    transform:       `scale(${scale}) translate(${offset.x / scale}px, ${offset.y / scale}px)`,
    transformOrigin: 'center',
    // 缩放态下 transform 必须即时跟随指针；回到适应尺寸时给一段过渡。
    // 透明度过渡始终保留 → 底图↔原图的切换是淡变而不是硬切（原来 filter 不在过渡里，会当帧跳变）
    transition: scale === 1
      ? 'transform 200ms ease, opacity 200ms ease'
      : 'opacity 200ms ease',
    willChange: 'transform',
  }

  // 占位几何与最终图像一致 → 图像出现时不再跳尺寸
  const placeholderW = fitDim ? fitDim.width  : (containerW > 0 ? Math.min(containerW * 0.6, 600) : 360)
  const placeholderH = fitDim ? fitDim.height : placeholderW * 2 / 3

  // ── 飞入 / 飞出（ADR-007）──
  // 关闭后覆盖层仍会挂载到退出动画结束，因此这里用 isOpen 翻转驱动「回飞」，
  // 不依赖变体名的继承语义（显式 initial/animate 更可预测）。
  const isOpen = usePreviewController((s) => s.isOpen)
  const [flyClosing, setFlyClosing] = useState(false)
  useEffect(() => {
    if (!isOpen) setFlyClosing(true)
  }, [isOpen])

  return (
    <motion.div
      key={photoId}
      custom={direction}
      variants={slideVariants}
      // initial 只在挂载时读取：容器测量落地的第二次渲染（绘制前）才拿到 flyFrom，
      // 因此同时用关键帧数组驱动 animate —— 关键帧总是从第一个值开始，不依赖挂载时机。
      initial={flyFrom ? { x: flyFrom.x, y: flyFrom.y, scale: flyFrom.scale } : false}
      animate={
        flyFrom
          ? flyClosing
            ? { x: [0, flyFrom.x], y: [0, flyFrom.y], scale: [1, flyFrom.scale] }
            : { x: [flyFrom.x, 0], y: [flyFrom.y, 0], scale: [flyFrom.scale, 1] }
          : 'center'
      }
      exit={flyFrom ? { x: flyFrom.x, y: flyFrom.y, scale: flyFrom.scale } : 'exit'}
      transition={
        flyFrom
          ? flyClosing
            ? { duration: 0.22, ease: [0.4, 0, 1, 1] }
            : { duration: 0.34, ease: [0.16, 1, 0.3, 1] }
          : undefined
      }
      style={{
        position:       'absolute',
        inset:          0,
        display:        'flex',
        alignItems:     'center',
        justifyContent: 'center',
        overflow:       'hidden',
        willChange:     'transform',
      }}
    >
      {/* 底图：缩略图立即可见（切换照片不闪占位，也不必等原图解码） */}
      {baseUrl && (
        <img
          src={baseUrl}
          alt=""
          draggable={false}
          style={{ ...imgBox, opacity: originalLoaded ? 0 : 1 }}
        />
      )}

      {/* 原图：onLoad 后淡入，与底图交叉淡变（原实现在同一个 <img> 上硬切 src） */}
      {originalUrl && (
        <img
          ref={imgRef}
          src={originalUrl}
          alt=""
          draggable={false}
          onLoad={handleLoad}
          style={{ ...imgBox, opacity: originalLoaded ? 1 : 0 }}
        />
      )}

      {/* 两者都不可用：可生成时显示骨架，明确失败时显示静态提示 */}
      {!baseUrl && !originalUrl && (
        <div style={{
          width:           placeholderW,
          height:          placeholderH,
          borderRadius:    'var(--la-radius-md)',
          backgroundColor: 'var(--la-bg-overlay)',
          backgroundImage: previewFailed
            ? undefined
            : 'linear-gradient(90deg, var(--la-bg-overlay) 0%, var(--la-bg-hover) 50%, var(--la-bg-overlay) 100%)',
          backgroundSize:  '200% 100%',
          animation:       previewFailed ? undefined : 'la-shimmer 1.5s linear infinite',
          display:         'flex',
          flexDirection:   'column',
          alignItems:      'center',
          justifyContent:  'center',
          gap:             10,
          color:           'var(--la-text-secondary)',
        }}>
          {previewFailed && (
            <>
              <Icon name="images" size={28} color="currentColor" />
              <span style={{ fontSize: 'var(--la-text-sm)' }}>无法生成此格式的预览</span>
            </>
          )}
        </div>
      )}
    </motion.div>
  )
})

// ─────────────────────────────────────────────────────────
//  PreviewImage — 主组件（结构完全不变）
// ─────────────────────────────────────────────────────────

export const PreviewImage = memo(function PreviewImage() {
  const currentPhotoId = usePreviewController((s) => s.photoId)
  const direction      = usePreviewController(selectDirection)
  const hasNext        = usePreviewController(selectHasNext)
  const hasPrev        = usePreviewController(selectHasPrev)
  const next           = usePreviewController((s) => s.next)
  const prev           = usePreviewController((s) => s.prev)
  const isUiHidden     = usePreviewController((s) => s.isUiHidden)
  // 信息面板是覆盖层，打开时箭头需向左让出面板宽度，避免叠在面板上
  const isExifOpen     = usePreviewController(selectIsExifOpen)
  const arrowOffset    = isExifOpen ? 'calc(var(--la-exif-panel-w) + 20px)' : '20px'

  // ── 相邻照片预取 ─────────────────────────────────────────────
  // 方向键连按时，下一张的 'm' 缩略图底图与 ['photo', id]（原图路径）都已在手，
  // 切过去即是完整画面，而不是「先放大一张缩略图再等原图」。
  const photoIds    = usePreviewController(selectPhotoIds)
  const queryClient = useQueryClient()

  const neighborKey = useMemo(() => {
    const idx = currentPhotoId ? photoIds.indexOf(currentPhotoId) : -1
    if (idx === -1) return ''
    return [photoIds[idx - 1], photoIds[idx + 1]].filter(Boolean).join(',')
  }, [photoIds, currentPhotoId])

  const neighborIds = useMemo(
    () => (neighborKey ? neighborKey.split(',') : []),
    [neighborKey],
  )

  usePreloadThumbnails(neighborIds, 'm')

  useEffect(() => {
    for (const id of neighborIds) {
      void queryClient.prefetchQuery({
        queryKey:  ['photo', id],
        queryFn:   () => api.photos.get(id),
        staleTime: Infinity,   // 文件路径不变，与 ImageContent 的查询策略一致
      })
    }
  }, [neighborIds, queryClient])

  // 飞入几何的数据源（几何本身在容器测量之后计算，见下方 flyFrom）
  const sourceRect = usePreviewController((s) => s.sourceRect)

  const [showHud, setShowHud]   = useState(false)
  const [hovering, setHovering] = useState(false)
  const hudTimerRef             = useRef<ReturnType<typeof setTimeout> | null>(null)

  // 原图尺寸由 ImageContent 上抛（onNaturalSizeChange）→ 平移边界钳制才能生效
  // （原实现传 null，clampOffset 直接早退，照片可以被拖出屏幕）
  const [naturalSize, setNaturalSize] = useState<{ width: number; height: number } | null>(null)

  // 切换照片时清空尺寸（绘制前完成），避免用上一张的尺寸做边界判断
  useLayoutEffect(() => {
    setNaturalSize(null)
  }, [currentPhotoId])

  const { gestureState, containerRef } = usePreviewGesture(naturalSize)
  const { scale, offset, isFit }       = gestureState

  const containerSize = useContainerSize(containerRef)

  // ── 飞入几何（ADR-007）────────────────────────────────────────
  // 仅在「从网格格子点开」时成立：direction === 0 表示本次预览是全新打开（±1 为左右切换）。
  // 源矩形是打开瞬间的快照，因此虚拟化卸载源格子也不会让飞行失效。
  const flyFrom = useMemo(() => {
    if (!sourceRect || !currentPhotoId || direction !== 0) return null
    const { w: cw, h: ch, left, top } = containerSize
    if (!cw || !ch) return null
    const meta = getPhotoDisplaySize(
      usePhotoEntityStore.getState().byId.get(currentPhotoId),
    )
    const fit  = meta ? calcFitDimensions(cw, ch, meta.w, meta.h) : null
    if (!fit) return null

    // 等比缩放让「适应窗口的图框」落到源格子尺寸内（只从小飞入，不放大飞入）
    const scale = Math.min(sourceRect.width / fit.width, sourceRect.height / fit.height)
    if (!Number.isFinite(scale) || scale <= 0 || scale >= 1) return null

    return {
      x:     sourceRect.x + sourceRect.width  / 2 - (left + cw / 2),
      y:     sourceRect.y + sourceRect.height / 2 - (top  + ch / 2),
      scale,
    }
  }, [sourceRect, currentPhotoId, direction, containerSize])

  useEffect(() => {
    if (scale === 1) { setShowHud(false); return }
    setShowHud(true)
    if (hudTimerRef.current) clearTimeout(hudTimerRef.current)
    hudTimerRef.current = setTimeout(() => setShowHud(false), 1500)
    return () => { if (hudTimerRef.current) clearTimeout(hudTimerRef.current) }
  }, [scale])

  if (!currentPhotoId) return null

  return (
    <div
      ref={containerRef}
      onMouseEnter={() => setHovering(true)}
      onMouseLeave={() => setHovering(false)}
      style={{
        flex:            1,
        minWidth:        0,
        minHeight:       0,
        position:        'relative',
        overflow:        'hidden',
        backgroundColor: '#000',
        cursor:          scale > 1 ? 'grab' : 'default',
      }}
    >
      {/* mode 用默认值（sync）：两个图层都是绝对定位，切换本就需要交叠；
          popLayout 会为绝对定位于元素做额外测量，收益为零。 */}
      <AnimatePresence initial={false} custom={direction}>
        <ImageContent
          key={currentPhotoId}
          photoId={currentPhotoId}
          direction={direction}
          scale={scale}
          offset={offset}
          containerW={containerSize.w}
          containerH={containerSize.h}
          flyFrom={flyFrom}
          onNaturalSizeChange={setNaturalSize}
        />
      </AnimatePresence>

      <NavArrow direction="prev" offset={arrowOffset} visible={hovering && !isUiHidden && hasPrev && isFit} onClick={prev} />
      <NavArrow direction="next" offset={arrowOffset} visible={hovering && !isUiHidden && hasNext && isFit} onClick={next} />

      <AnimatePresence>
        {showHud && <ScaleHud key="hud" scale={scale} />}
      </AnimatePresence>
    </div>
  )
})
