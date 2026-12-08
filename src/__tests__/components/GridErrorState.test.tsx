/**
 * @file src/__tests__/components/GridErrorState.test.tsx
 * @description 网格错误态：说明失败原因并提供重试入口。
 */

import { describe, expect, it, vi } from 'vitest'
import { fireEvent, render, screen } from '@testing-library/react'
import { GridErrorState } from '@/components/grid/GridErrorState'
import { locale } from '@/locales'

describe('GridErrorState', () => {
  it('renders the failure copy instead of an empty-state message', () => {
    render(<GridErrorState />)
    expect(screen.getByText(locale.grid.loadFailed)).toBeInTheDocument()
    expect(screen.getByText(locale.grid.loadFailedHint)).toBeInTheDocument()
  })

  it('calls onRetry when the retry button is pressed', () => {
    const onRetry = vi.fn()
    render(<GridErrorState onRetry={onRetry} />)
    fireEvent.click(screen.getByRole('button', { name: locale.grid.retry }))
    expect(onRetry).toHaveBeenCalledTimes(1)
  })

  it('does not render a retry button without a handler', () => {
    render(<GridErrorState />)
    expect(screen.queryByRole('button', { name: locale.grid.retry })).toBeNull()
  })
})
