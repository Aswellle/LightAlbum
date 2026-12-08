/**
 * @file src/__tests__/styles/contrast.test.ts
 * @description A-04：文字令牌的 WCAG 对比度回归测试
 *
 * 直接从 tokens.css 读取颜色值，避免测试里另抄一份色值——否则改了令牌
 * 而测试仍断言旧值，两边一起漂移。
 *
 * 只断言「普通尺寸文字」的令牌（primary / secondary / tertiary /
 * placeholder）。disabled 明确允许低于 4.5:1（禁用态需要看起来不可用），
 * 单独断言一个可辨识下限。
 */

import { describe, expect, it } from 'vitest'

// vitest 会把 .css 导入替换成空字符串（即使加 ?raw），因此这里在运行时
// 直接读文件。用计算出来的模块名是为了避开 src 的 tsconfig（面向浏览器，
// 没有 @types/node）对 'node:fs' 的解析。
const fsModule = (await import(/* @vite-ignore */ 'node' + ':fs')) as {
  readFileSync: (path: string, encoding: 'utf-8') => string
}
const css = fsModule.readFileSync('src/styles/tokens.css', 'utf-8')

/** 取出某个主题块里某个变量的值。 */
function token(selector: string, name: string): string {
  // 找到选择器块：`selector {` 之后到第一个未缩进的 `}`
  const start = css.indexOf(`${selector} {`)
  if (start < 0) throw new Error(`selector not found: ${selector}`)
  const end = css.indexOf('\n}', start)
  const block = css.slice(start, end)
  const match = block.match(new RegExp(`${name}:\\s*(#[0-9A-Fa-f]{6})`))
  if (!match) throw new Error(`${name} not found in ${selector}`)
  return match[1]
}

function channel(c: number): number {
  const s = c / 255
  return s <= 0.03928 ? s / 12.92 : ((s + 0.055) / 1.055) ** 2.4
}

function luminance(hex: string): number {
  const r = Number.parseInt(hex.slice(1, 3), 16)
  const g = Number.parseInt(hex.slice(3, 5), 16)
  const b = Number.parseInt(hex.slice(5, 7), 16)
  return 0.2126 * channel(r) + 0.7152 * channel(g) + 0.0722 * channel(b)
}

function contrast(fg: string, bg: string): number {
  const a = luminance(fg)
  const b = luminance(bg)
  const hi = Math.max(a, b)
  const lo = Math.min(a, b)
  return (hi + 0.05) / (lo + 0.05)
}

describe('dark theme text contrast', () => {
  // 文字可能落在最亮的输入面（--la-bg-overlay）上，那是最不利的背景。
  const surfaces = ['--la-bg-sidebar', '--la-bg-raised', '--la-bg-overlay']
  const readable = ['--la-text-primary', '--la-text-secondary', '--la-text-tertiary']

  it('primary / secondary / tertiary meet WCAG AA on every surface', () => {
    for (const text of readable) {
      const fg = token(':root.dark', text)
      for (const surface of surfaces) {
        const bg = token(':root.dark', surface)
        const ratio = contrast(fg, bg)
        expect(
          ratio,
          `${text} (${fg}) on ${surface} (${bg}) = ${ratio.toFixed(2)}:1`,
        ).toBeGreaterThanOrEqual(4.5)
      }
    }
  })

  it('placeholder text stays readable', () => {
    const fg = token(':root.dark', '--la-text-placeholder')
    const bg = token(':root.dark', '--la-bg-overlay')
    expect(contrast(fg, bg)).toBeGreaterThanOrEqual(4.5)
  })

  it('disabled text is intentionally weaker but still distinguishable', () => {
    const fg = token(':root.dark', '--la-text-disabled')
    const bg = token(':root.dark', '--la-bg-raised')
    const ratio = contrast(fg, bg)
    // 禁用态不要求 4.5:1，但 2:1 以下就完全看不见了。
    expect(ratio).toBeGreaterThanOrEqual(2)
  })
})

describe('light theme text contrast', () => {
  const surfaces = ['--la-bg-raised', '--la-bg-overlay']
  const readable = ['--la-text-primary', '--la-text-secondary', '--la-text-tertiary']

  it('primary / secondary / tertiary meet WCAG AA on every surface', () => {
    for (const text of readable) {
      const fg = token(':root.light', text)
      for (const surface of surfaces) {
        const bg = token(':root.light', surface)
        const ratio = contrast(fg, bg)
        expect(
          ratio,
          `${text} (${fg}) on ${surface} (${bg}) = ${ratio.toFixed(2)}:1`,
        ).toBeGreaterThanOrEqual(4.5)
      }
    }
  })
})
