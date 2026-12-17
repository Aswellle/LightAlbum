/**
 * @file src/__tests__/components/searchBoxOcr.test.tsx
 * @description 搜索框的 OCR 相关行为：
 *   - 搜索范围按钮按 全部 → 文件信息 → 图片文字 循环，并写入 uiStore
 *   - 仅在范围包含「图片文字」且查询至少 2 个字符时才请求 OCR 建议
 *   - 只有 OCR 建议命中（文件名/相机/标签都为空）时下拉框仍要出现
 *   - 清除搜索会丢弃已加载的 OCR 建议
 */

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react'

const mocks = vi.hoisted(() => ({
  searchSuggestions: vi.fn(),
  ocrSuggestions: vi.fn(),
}))

vi.mock('@/services/tauriIpc', () => ({
  api: {
    search: { suggestions: mocks.searchSuggestions },
    ocr: { suggestions: mocks.ocrSuggestions },
  },
}))

import { SearchBox } from '@/components/common/SearchBox'
import { useUiStore } from '@/stores/uiStore'

const emptySearchSuggestions = {
  fileNames: [],
  cameras: [],
  folders: [],
  tags: [],
}

beforeEach(() => {
  mocks.searchSuggestions.mockReset().mockResolvedValue(emptySearchSuggestions)
  mocks.ocrSuggestions.mockReset().mockResolvedValue([])
  localStorage.clear()
  useUiStore.setState({
    currentView: { type: 'all_photos' },
    isSearchOpen: false,
    searchQuery: '',
    searchScope: 'all',
  })
})

afterEach(() => {
  cleanup()
})

function scopeButton() {
  return screen.getByRole('button', { name: /搜索范围/ })
}

describe('SearchBox OCR', () => {
  it('搜索范围按钮按 全部 → 文件信息 → 图片文字 循环', () => {
    render(<SearchBox />)
    expect(scopeButton()).toHaveAccessibleName('搜索范围：全部')

    fireEvent.click(scopeButton())
    expect(useUiStore.getState().searchScope).toBe('file')
    expect(scopeButton()).toHaveAccessibleName('搜索范围：文件信息')

    fireEvent.click(scopeButton())
    expect(useUiStore.getState().searchScope).toBe('image_text')
    expect(scopeButton()).toHaveAccessibleName('搜索范围：图片文字')

    fireEvent.click(scopeButton())
    expect(useUiStore.getState().searchScope).toBe('all')
  })

  it('文件信息范围不请求 OCR 建议', async () => {
    useUiStore.setState({ searchScope: 'file' })
    render(<SearchBox />)

    fireEvent.change(screen.getByLabelText('搜索照片'), { target: { value: '发票' } })

    // 等待超过建议请求的 300ms debounce
    await new Promise((r) => setTimeout(r, 450))
    expect(mocks.ocrSuggestions).not.toHaveBeenCalled()
  })

  it('图片文字范围、2 个字符以上才请求 OCR 建议', async () => {
    useUiStore.setState({ searchScope: 'image_text' })
    render(<SearchBox />)
    const input = screen.getByLabelText('搜索照片')

    fireEvent.change(input, { target: { value: '票' } })
    await new Promise((r) => setTimeout(r, 450))
    expect(mocks.ocrSuggestions).not.toHaveBeenCalled()

    fireEvent.change(input, { target: { value: '发票' } })
    await waitFor(() => expect(mocks.ocrSuggestions).toHaveBeenCalledWith('发票', 3))
  })

  it('只有 OCR 建议命中时下拉框仍然出现', async () => {
    useUiStore.setState({ searchScope: 'image_text' })
    mocks.ocrSuggestions.mockResolvedValue([
      { photoId: 'p-1', fileName: 'p-1.jpg', snippet: '发票 12345 元' },
    ])
    render(<SearchBox />)

    fireEvent.change(screen.getByLabelText('搜索照片'), { target: { value: '发票' } })

    await waitFor(() =>
      expect(screen.getByText('p-1.jpg — 发票 12345 元')).toBeInTheDocument(),
    )
    expect(screen.getByText('图片文字')).toBeInTheDocument()
  })

  it('清除搜索会丢弃已加载的 OCR 建议', async () => {
    useUiStore.setState({ searchScope: 'image_text' })
    mocks.ocrSuggestions.mockResolvedValue([
      { photoId: 'p-1', fileName: 'p-1.jpg', snippet: '发票 12345 元' },
    ])
    render(<SearchBox />)

    fireEvent.change(screen.getByLabelText('搜索照片'), { target: { value: '发票' } })
    await waitFor(() => expect(screen.getByText('p-1.jpg — 发票 12345 元')).toBeInTheDocument())

    fireEvent.click(screen.getByRole('button', { name: '清除搜索' }))

    await waitFor(() =>
      expect(screen.queryByText('p-1.jpg — 发票 12345 元')).not.toBeInTheDocument(),
    )
    expect(useUiStore.getState().currentView).toEqual({ type: 'all_photos' })
  })
})
