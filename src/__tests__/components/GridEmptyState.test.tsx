/**
 * @file src/__tests__/components/GridEmptyState.test.tsx
 * @description 空态插画的几何回归：图案必须在外框与圆形底板中居中。
 */

import { afterEach, describe, expect, it } from 'vitest'
import { cleanup, render } from '@testing-library/react'
import { GridEmptyState } from '@/components/grid/GridEmptyState'

afterEach(cleanup)

describe('GridEmptyState', () => {
  it('keeps the photo motif centered in the 48×48 viewBox', () => {
    const { container } = render(<GridEmptyState />)
    const svg = container.querySelector('svg')
    expect(svg).not.toBeNull()
    expect(svg!.getAttribute('viewBox')).toBe('0 0 48 48')

    const frame = svg!.querySelector('rect')
    expect(frame).not.toBeNull()

    const x = Number(frame!.getAttribute('x'))
    const y = Number(frame!.getAttribute('y'))
    const width = Number(frame!.getAttribute('width'))
    const height = Number(frame!.getAttribute('height'))

    // 外框中心必须落在 viewBox 中心 (24, 24)，否则在圆形底板里会显得偏上/偏下。
    expect(x + width / 2).toBe(24)
    expect(y + height / 2).toBe(24)

    // 太阳与山峦都必须在外框内部。
    const sun = svg!.querySelector('circle')!
    const sunX = Number(sun.getAttribute('cx'))
    const sunY = Number(sun.getAttribute('cy'))
    expect(sunX).toBeGreaterThan(x)
    expect(sunX).toBeLessThan(x + width)
    expect(sunY).toBeGreaterThan(y)
    expect(sunY).toBeLessThan(y + height)
  })

  it('centers the illustration inside the circular backdrop', () => {
    const { container } = render(<GridEmptyState />)
    const svg = container.querySelector('svg')!
    const backdrop = svg.parentElement as HTMLElement

    expect(backdrop.style.display).toBe('flex')
    expect(backdrop.style.alignItems).toBe('center')
    expect(backdrop.style.justifyContent).toBe('center')
    expect(backdrop.style.borderRadius).toBe('50%')
  })
})
