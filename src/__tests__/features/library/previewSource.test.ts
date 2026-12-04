import { describe, expect, it } from 'vitest'
import {
  resolvePreviewSource,
  shouldLoadOriginal,
  supportsOriginalPreview,
} from '@/features/library/preview/previewSource'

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

describe('shouldLoadOriginal', () => {
  it('适配尺寸下不加载原图', () => {
    expect(shouldLoadOriginal(1, true)).toBe(false)
    expect(shouldLoadOriginal(0.8, true)).toBe(false)
  })

  it('放大后才加载原图', () => {
    expect(shouldLoadOriginal(1.2, true)).toBe(true)
  })

  it('WebView 无法解码的格式始终不加载原图', () => {
    expect(shouldLoadOriginal(4, false)).toBe(false)
  })
})

describe('supportsOriginalPreview', () => {
  it('WebView 可解码的格式允许使用原图', () => {
    for (const format of ['jpeg', 'png', 'webp', 'avif', 'bmp', 'gif']) {
      expect(supportsOriginalPreview(format)).toBe(true)
    }
  })

  it('HEIC/TIFF/RAW 不使用原图', () => {
    for (const format of [
      'heic', 'heif', 'tiff', 'tif',
      'cr2', 'cr3', 'nef', 'arw', 'dng', 'orf', 'rw2', 'raf',
    ]) {
      expect(supportsOriginalPreview(format)).toBe(false)
    }
  })

  it('格式未知时保持向后兼容（仍尝试原图）', () => {
    expect(supportsOriginalPreview(undefined)).toBe(true)
    expect(supportsOriginalPreview('unknown')).toBe(true)
  })

  it('旧数据的 format=unknown 可由扩展名兜底', () => {
    expect(supportsOriginalPreview('unknown', 'IMG_0001.HEIC')).toBe(false)
    expect(supportsOriginalPreview('unknown', 'DSC_0001.CR3')).toBe(false)
    expect(supportsOriginalPreview('unknown', 'photo.jpg')).toBe(true)
  })
})
