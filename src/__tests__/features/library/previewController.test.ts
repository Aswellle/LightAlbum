import { beforeEach, describe, expect, it } from 'vitest'
import {
  PREVIEW_INITIAL_STATE,
  usePreviewController,
} from '@/features/library/preview/PreviewController'

const get = () => usePreviewController.getState()

beforeEach(() => {
  usePreviewController.setState(PREVIEW_INITIAL_STATE)
})

describe('PreviewController', () => {
  it('open 记录照片、索引与飞入矩形，并复位图源与缩放', () => {
    get().open('b', ['a', 'b', 'c'], { x: 10, y: 20, width: 30, height: 40 })

    expect(get()).toMatchObject({
      isOpen: true,
      photoId: 'b',
      orderedIds: ['a', 'b', 'c'],
      index: 1,
      sourceRect: { x: 10, y: 20, width: 30, height: 40 },
      direction: 0,
      source: null,
      loadingStage: 'placeholder',
      scale: 1,
      offset: { x: 0, y: 0 },
    })
    expect(get().openedAt).toBeGreaterThan(0)
  })

  it('open 的照片不在列表里时索引回退到 0', () => {
    get().open('missing', ['a', 'b'])
    expect(get().index).toBe(0)
  })

  it('next / prev 不循环，方向与索引同步', () => {
    get().open('a', ['a', 'b', 'c'])

    get().next()
    expect(get()).toMatchObject({ photoId: 'b', index: 1, direction: 1 })
    get().next()
    expect(get()).toMatchObject({ photoId: 'c', index: 2, direction: 1 })
    get().next()
    expect(get()).toMatchObject({ photoId: 'c', index: 2, direction: 1 })

    get().prev()
    expect(get()).toMatchObject({ photoId: 'b', index: 1, direction: -1 })
    get().prev()
    get().prev()
    expect(get()).toMatchObject({ photoId: 'a', index: 0, direction: -1 })
  })

  it('goTo 计算方向并忽略越界索引', () => {
    get().open('b', ['a', 'b', 'c'])

    get().goTo(2)
    expect(get()).toMatchObject({ photoId: 'c', index: 2, direction: 1 })

    get().goTo(0)
    expect(get()).toMatchObject({ photoId: 'a', index: 0, direction: -1 })

    get().goTo(99)
    expect(get()).toMatchObject({ photoId: 'a', index: 0 })
  })

  it('close 保留退出动画所需内容，但关闭 UI 状态', () => {
    get().open('a', ['a', 'b'], { x: 1, y: 2, width: 3, height: 4 })
    get().toggleExif()
    get().setUiHidden(true)
    get().setSource({ kind: 'thumbnail', size: 'm', url: 'thumb://a' })

    get().close()

    expect(get()).toMatchObject({
      isOpen: false,
      photoId: 'a',
      orderedIds: ['a', 'b'],
      sourceRect: { x: 1, y: 2, width: 3, height: 4 },
      source: { kind: 'thumbnail', size: 'm', url: 'thumb://a' },
      isExifOpen: false,
      isUiHidden: false,
    })
  })

  it('切换照片时清空上一张的图源与缩放', () => {
    get().open('a', ['a', 'b'])
    get().setSource({ kind: 'original', url: 'file://a' })
    get().setTransform(2, { x: 5, y: 6 })
    get().toggleExif()
    get().setUiHidden(true)

    get().next()

    expect(get()).toMatchObject({
      photoId: 'b',
      source: null,
      loadingStage: 'placeholder',
      scale: 1,
      offset: { x: 0, y: 0 },
      isUiHidden: false,
    })
  })

  it('setTransform 限制在 1x–4x，并复制偏移对象', () => {
    get().open('a', ['a'])
    const offset = { x: 12, y: 34 }

    get().setTransform(2.5, offset)
    expect(get().scale).toBe(2.5)
    expect(get().offset).toEqual(offset)
    expect(get().offset).not.toBe(offset)

    get().setTransform(99, { x: 0, y: 0 })
    expect(get().scale).toBe(4)

    get().setTransform(0.2, { x: 0, y: 0 })
    expect(get().scale).toBe(1)
  })

  it('zoomIn / zoomOut / resetZoom 在边界内工作', () => {
    get().open('a', ['a'])

    get().zoomIn()
    expect(get().scale).toBeGreaterThan(1)
    get().zoomOut()
    expect(get().scale).toBe(1)
    get().zoomOut()
    expect(get().scale).toBe(1)

    get().setTransform(3, { x: 1, y: 2 })
    get().resetZoom()
    expect(get()).toMatchObject({ scale: 1, offset: { x: 0, y: 0 } })
  })

  it('UI 开关与图源阶段可独立更新', () => {
    get().open('a', ['a'])

    get().toggleExif()
    expect(get().isExifOpen).toBe(true)
    get().setFilmstripVisible(false)
    expect(get().isFilmstripVisible).toBe(false)
    get().setUiHidden(true)
    expect(get().isUiHidden).toBe(true)

    get().setSource({ kind: 'preview', size: 'l', url: 'thumb://l' })
    get().setLoadingStage('preview')
    expect(get()).toMatchObject({
      source: { kind: 'preview', size: 'l', url: 'thumb://l' },
      loadingStage: 'preview',
    })
  })
})
