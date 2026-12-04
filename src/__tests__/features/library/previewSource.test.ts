import { describe, expect, it } from 'vitest'
import { resolvePreviewSource } from '@/features/library/preview/previewSource'

describe('resolvePreviewSource', () => {
  it('优先选择原图', () => {
    expect(
      resolvePreviewSource({
        thumbnailM: 'thumb://m',
        previewL: 'thumb://l',
        previewXL: 'thumb://xl',
        original: 'asset://original',
      }),
    ).toEqual({ kind: 'original', url: 'asset://original' })
  })

  it('没有原图时依次降级到 XL、L、M', () => {
    expect(
      resolvePreviewSource({
        thumbnailM: 'thumb://m',
        previewL: 'thumb://l',
        previewXL: 'thumb://xl',
        original: null,
      }),
    ).toEqual({ kind: 'preview', size: 'xl', url: 'thumb://xl' })

    expect(
      resolvePreviewSource({
        thumbnailM: 'thumb://m',
        previewL: 'thumb://l',
        original: null,
      }),
    ).toEqual({ kind: 'preview', size: 'l', url: 'thumb://l' })

    expect(
      resolvePreviewSource({
        thumbnailM: 'thumb://m',
        original: null,
      }),
    ).toEqual({ kind: 'thumbnail', size: 'm', url: 'thumb://m' })
  })

  it('所有图源都不可用时返回 null', () => {
    expect(resolvePreviewSource({ thumbnailM: null, original: null })).toBeNull()
  })
})
