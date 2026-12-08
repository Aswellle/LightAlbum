/**
 * @file src/hooks/useFocusTrap.ts
 * @description A-01：对话框焦点陷阱与焦点归还
 *
 * 解决的问题：
 *   1. 对话框打开后焦点仍留在背景界面，Tab 可以走到对话框外；
 *   2. 关闭后焦点丢失到 <body>，键盘用户需要重新从头 Tab；
 *   3. 嵌套弹窗（确认框叠在设置页上）焦点切换不正确。
 *
 * 实现要点：
 *   - 打开时把焦点移到容器内第一个可聚焦元素（或容器本身）；
 *   - Tab / Shift+Tab 在容器内循环；
 *   - 关闭时把焦点还给打开前的元素；原元素已从 DOM 移除时，
 *     退回到一个合理的备用目标（调用方可指定，默认 body 的前一个可用焦点）。
 *
 * 注意：这里只负责**焦点**。Escape 关闭、aria 属性由各对话框组件自己处理，
 * 因为它们对「按 Esc 该做什么」的语义（取消 / 关闭 / 关闭整层）不同。
 */

import { useEffect, useRef, type RefObject } from 'react'

const FOCUSABLE = [
  'a[href]',
  'button:not([disabled])',
  'input:not([disabled]):not([type="hidden"])',
  'select:not([disabled])',
  'textarea:not([disabled])',
  '[tabindex]:not([tabindex="-1"])',
].join(',')

/** 容器内当前可聚焦的元素（按 DOM 顺序）。 */
function focusableWithin(container: HTMLElement): HTMLElement[] {
  return Array.from(container.querySelectorAll<HTMLElement>(FOCUSABLE)).filter(
    (el) => el.offsetParent !== null || el === document.activeElement,
  )
}

/**
 * 把焦点限制在 `containerRef` 内，并在关闭时归还。
 *
 * @param open       对话框是否打开
 * @param containerRef 对话框根元素
 * @param options.fallbackFocus 关闭时若原触发元素已不存在，聚焦到这个选择器
 */
export function useFocusTrap(
  open: boolean,
  containerRef: RefObject<HTMLElement | null>,
  options?: { fallbackFocus?: string; initialFocus?: string },
): void {
  const previouslyFocused = useRef<HTMLElement | null>(null)

  useEffect(() => {
    if (!open) return
    const container = containerRef.current
    if (!container) return

    // 记录打开前的焦点，关闭时归还
    previouslyFocused.current =
      document.activeElement instanceof HTMLElement ? document.activeElement : null

    // 移入对话框：优先调用方指定的元素，其次第一个可聚焦元素，最后容器本身
    const initial = options?.initialFocus
      ? container.querySelector<HTMLElement>(options.initialFocus)
      : null
    const target = initial ?? focusableWithin(container)[0] ?? container
    if (target === container && !container.hasAttribute('tabindex')) {
      container.setAttribute('tabindex', '-1')
    }
    // 等一帧：framer-motion 的进入动画会给元素加 transform，过早聚焦
    // 在某些浏览器里会被滚动到错误位置。
    const raf = requestAnimationFrame(() => target.focus({ preventScroll: true }))

    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key !== 'Tab') return
      const items = focusableWithin(container)
      if (items.length === 0) {
        e.preventDefault()
        return
      }
      const first = items[0]
      const last = items[items.length - 1]
      const active = document.activeElement as HTMLElement | null

      // 焦点在容器外（例如刚打开还没聚焦）→ 拉回第一个
      if (!active || !container.contains(active)) {
        e.preventDefault()
        first.focus()
        return
      }
      if (e.shiftKey && active === first) {
        e.preventDefault()
        last.focus()
      } else if (!e.shiftKey && active === last) {
        e.preventDefault()
        first.focus()
      }
    }

    container.addEventListener('keydown', onKeyDown)
    return () => {
      cancelAnimationFrame(raf)
      container.removeEventListener('keydown', onKeyDown)

      // 归还焦点：原元素仍在 DOM 中才聚焦，否则用备用目标
      const prev = previouslyFocused.current
      if (prev && document.contains(prev)) {
        prev.focus({ preventScroll: true })
      } else if (options?.fallbackFocus) {
        document
          .querySelector<HTMLElement>(options.fallbackFocus)
          ?.focus({ preventScroll: true })
      }
      previouslyFocused.current = null
    }
  }, [open, containerRef, options?.fallbackFocus, options?.initialFocus])
}
