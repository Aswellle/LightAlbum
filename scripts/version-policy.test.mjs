/**
 * @file scripts/version-policy.test.mjs
 * @description 版本政策纯函数测试：解析、排序、前序版本、递增、授权、配置校验
 */

import { describe, it, expect } from 'vitest'
import {
  VersionPolicyError,
  assertAllowedVersionTransition,
  compareVersions,
  computeNextVersion,
  evaluateVersionTransition,
  getPreviousStableVersion,
  latestStableVersion,
  parseStableTag,
  parseStableVersion,
  sortStableTags,
  validatePolicyConfig,
} from './version-policy.mjs'
import { evaluateCandidateVersion } from './release-policy.mjs'

const MINOR_AUTH = {
  fromVersion: '0.7.1',
  toVersion: '0.8.0',
  kind: 'minor',
  milestone: 'Library milestone',
  rationale: 'The library pipeline reaches its planned capability baseline.',
  approvalRef: 'https://github.com/example/LightAlbum/pull/123',
  approvedBy: 'maintainer',
  approvedAt: '2026-12-09',
}

const STABLE_AUTH = {
  fromVersion: '0.8.6',
  toVersion: '1.0.0',
  kind: 'stable',
  milestone: '1.0.0 stable release',
  rationale: 'Core flows, migrations and upgrade paths meet the stability bar.',
  approvalRef: 'https://github.com/example/LightAlbum/pull/456',
  approvedBy: 'maintainer',
  approvedAt: '2026-12-09',
}

describe('版本解析', () => {
  it('接受规范稳定版本', () => {
    expect(parseStableVersion('0.7.1')).toEqual([0, 7, 1])
    expect(parseStableVersion('0.7.10')).toEqual([0, 7, 10])
    expect(parseStableVersion('1.0.0')).toEqual([1, 0, 0])
  })

  it('拒绝非规范输入', () => {
    for (const bad of ['v0.7.1', '01.2.3', '0.07.1', '0.7', '0.7.1-rc.1', '', ' 1.0.0', '1.0.0.0']) {
      expect(() => parseStableVersion(bad)).toThrow(VersionPolicyError)
    }
  })

  it('拒绝非字符串输入', () => {
    for (const bad of [undefined, null, 7, {}, ['1.0.0']]) {
      expect(() => parseStableVersion(bad)).toThrow(VersionPolicyError)
    }
  })

  it('Tag 解析去掉 v 前缀', () => {
    expect(parseStableTag('v0.7.1')).toBe('0.7.1')
    expect(() => parseStableTag('0.7.1')).toThrow(VersionPolicyError)
    expect(() => parseStableTag('v0.7.1-rc.1')).toThrow(VersionPolicyError)
  })
})

describe('版本比较与排序', () => {
  it('按整数比较，不受字符串字典序影响', () => {
    expect(compareVersions('0.7.10', '0.7.9')).toBeGreaterThan(0)
    expect(compareVersions('0.7.9', '0.7.10')).toBeLessThan(0)
    expect(compareVersions('1.0.0', '0.99.99')).toBeGreaterThan(0)
    expect(compareVersions('0.7.1', '0.7.1')).toBe(0)
  })

  it('排序结果按数值升序', () => {
    expect(sortStableTags(['v0.7.9', 'v0.7.10', 'v0.7.1', 'v0.8.0'])).toEqual([
      '0.7.1',
      '0.7.9',
      '0.7.10',
      '0.8.0',
    ])
  })

  it('忽略非规范 Tag，不会静默解释成别的版本', () => {
    expect(sortStableTags(['v0.7.1', 'v0.7', 'nightly', 'v0.7.1-rc.1', 'v0.7.10'])).toEqual([
      '0.7.1',
      '0.7.10',
    ])
  })

  it('没有可用 Tag 时 fail closed', () => {
    expect(() => latestStableVersion([])).toThrow(/No stable release tags/)
    expect(() => latestStableVersion(['nightly'])).toThrow(/No stable release tags/)
  })
})

describe('前序版本', () => {
  it('选择严格低于候选的最高 Tag', () => {
    const tags = ['v0.7.1', 'v0.7.9', 'v0.7.10', 'v0.8.0']
    expect(getPreviousStableVersion('0.8.1', tags)).toBe('0.8.0')

    // 0.7.10 的基准是 0.7.9，而不是字符串排序里"更大"的 0.7.1
    expect(getPreviousStableVersion('0.7.10', ['v0.7.1', 'v0.7.9'])).toBe('0.7.9')
  })

  it('存在更高版本 Tag 时拒绝发行旧版本', () => {
    expect(() => getPreviousStableVersion('0.7.2', ['v0.7.1', 'v0.8.0'])).toThrow(
      /older than an already occupied tag/,
    )
  })

  it('没有更低版本时拒绝（无法确定基准）', () => {
    // 比所有已占用 Tag 都低：先按「不能补发旧版本」拒绝
    expect(() => getPreviousStableVersion('0.1.0', ['v0.7.1'])).toThrow(
      /older than an already occupied tag/,
    )

    // 完全没有可用 Tag：无法确定基准
    expect(() => getPreviousStableVersion('0.7.2', [])).toThrow(
      /No stable release tag exists before/,
    )
  })

  it('tagged 模式排除候选 Tag 自身，但不忽略其他更高 Tag', () => {
    const tags = ['v0.7.1', 'v0.7.2']
    expect(
      getPreviousStableVersion('0.7.2', tags, { excludeTag: 'v0.7.2' }),
    ).toBe('0.7.1')

    expect(() =>
      getPreviousStableVersion('0.7.2', ['v0.7.1', 'v0.7.2', 'v0.8.0'], {
        excludeTag: 'v0.7.2',
      }),
    ).toThrow(/older than an already occupied tag/)
  })
})

describe('0.x 默认 Patch', () => {
  it('patch +1 一律允许', () => {
    expect(evaluateVersionTransition({ fromVersion: '0.7.1', toVersion: '0.7.2' }).allowed).toBe(true)
    expect(evaluateVersionTransition({ fromVersion: '0.7.9', toVersion: '0.7.10' }).allowed).toBe(true)
    expect(evaluateVersionTransition({ fromVersion: '0.7.10', toVersion: '0.7.11' }).allowed).toBe(true)
  })

  it('跳过 patch 被拒绝', () => {
    const result = evaluateVersionTransition({ fromVersion: '0.7.1', toVersion: '0.7.3' })
    expect(result.allowed).toBe(false)
    expect(result.kind).toBe('jump')
  })

  it('无授权 minor 被拒绝', () => {
    const result = evaluateVersionTransition({ fromVersion: '0.7.1', toVersion: '0.8.0' })
    expect(result.allowed).toBe(false)
    expect(result.kind).toBe('minor')
    expect(result.reason).toMatch(/authorization/)
  })

  it('有精确 minor 授权时允许', () => {
    const result = evaluateVersionTransition({
      fromVersion: '0.7.1',
      toVersion: '0.8.0',
      approvedTransitions: [MINOR_AUTH],
    })
    expect(result.allowed).toBe(true)
    expect(result.kind).toBe('minor')
    expect(result.authorization).toBe(MINOR_AUTH)
  })

  it('授权 fromVersion 不匹配时拒绝', () => {
    const result = evaluateVersionTransition({
      fromVersion: '0.7.9',
      toVersion: '0.8.0',
      approvedTransitions: [MINOR_AUTH],
    })
    expect(result.allowed).toBe(false)
  })

  it('授权 toVersion 不匹配时拒绝', () => {
    const result = evaluateVersionTransition({
      fromVersion: '0.7.1',
      toVersion: '0.9.0',
      approvedTransitions: [MINOR_AUTH],
    })
    expect(result.allowed).toBe(false)
  })

  it('宽泛授权（没有精确版本范围）不能放行', () => {
    const broad = { minor: true, allowMinor: true }
    const result = evaluateVersionTransition({
      fromVersion: '0.7.1',
      toVersion: '0.8.0',
      approvedTransitions: [broad],
    })
    expect(result.allowed).toBe(false)
  })

  it('minor 必须从 .0 开始', () => {
    const result = evaluateVersionTransition({ fromVersion: '0.7.1', toVersion: '0.8.1' })
    expect(result.allowed).toBe(false)
  })
})

describe('0.x -> 1.0.0 稳定阶段转换', () => {
  it('无 stable 授权时拒绝', () => {
    const result = evaluateVersionTransition({ fromVersion: '0.7.1', toVersion: '1.0.0' })
    expect(result.allowed).toBe(false)
    expect(result.kind).toBe('stable')
  })

  it('有精确 stable 授权时允许', () => {
    const result = evaluateVersionTransition({
      fromVersion: '0.8.6',
      toVersion: '1.0.0',
      approvedTransitions: [STABLE_AUTH],
    })
    expect(result.allowed).toBe(true)
    expect(result.kind).toBe('stable')
  })

  it('不能用 minor 授权放行 1.0.0', () => {
    const result = evaluateVersionTransition({
      fromVersion: '0.7.1',
      toVersion: '1.0.0',
      approvedTransitions: [MINOR_AUTH],
    })
    expect(result.allowed).toBe(false)
  })

  it('0.x 不能跳到 1.1.0', () => {
    const result = evaluateVersionTransition({ fromVersion: '0.7.1', toVersion: '1.1.0' })
    expect(result.allowed).toBe(false)
    expect(result.kind).toBe('major')
  })
})

describe('1.x 严格 SemVer', () => {
  it('patch / minor / major 各一档允许', () => {
    expect(evaluateVersionTransition({ fromVersion: '1.0.0', toVersion: '1.0.1' }).kind).toBe('patch')
    expect(evaluateVersionTransition({ fromVersion: '1.0.1', toVersion: '1.1.0' }).kind).toBe('minor')
    expect(evaluateVersionTransition({ fromVersion: '1.9.4', toVersion: '2.0.0' }).kind).toBe('major')
    expect(evaluateVersionTransition({ fromVersion: '1.0.1', toVersion: '2.0.0' }).kind).toBe('major')
  })

  it('跳号被拒绝', () => {
    expect(evaluateVersionTransition({ fromVersion: '1.0.1', toVersion: '1.0.3' }).allowed).toBe(false)
    expect(evaluateVersionTransition({ fromVersion: '1.0.1', toVersion: '1.2.0' }).allowed).toBe(false)
    expect(evaluateVersionTransition({ fromVersion: '1.0.1', toVersion: '2.1.0' }).allowed).toBe(false)
  })

  it('1.x 不再套用 0.x 的「功能都走 patch」策略', () => {
    // 兼容新增在 1.x 是 minor；在 0.x 是 patch。规则由 fromMajor 决定。
    expect(evaluateVersionTransition({ fromVersion: '0.7.1', toVersion: '0.7.2' }).kind).toBe('patch')
    expect(evaluateVersionTransition({ fromVersion: '1.0.1', toVersion: '1.1.0' }).kind).toBe('minor')
  })
})

describe('回退与相同版本', () => {
  it('相同版本不算前进', () => {
    const result = evaluateVersionTransition({ fromVersion: '0.7.1', toVersion: '0.7.1' })
    expect(result.allowed).toBe(false)
    expect(result.kind).toBe('none')
  })

  it('回退被拒绝', () => {
    const result = evaluateVersionTransition({ fromVersion: '0.7.2', toVersion: '0.7.1' })
    expect(result.allowed).toBe(false)
    expect(result.kind).toBe('rollback')
  })

  it('assert 版本在失败时抛错', () => {
    expect(() =>
      assertAllowedVersionTransition({ fromVersion: '0.7.1', toVersion: '0.8.0' }),
    ).toThrow(VersionPolicyError)
  })
})

describe('下一个版本计算', () => {
  it('按类型递增', () => {
    expect(computeNextVersion('0.7.1')).toBe('0.7.2')
    expect(computeNextVersion('0.7.9', 'patch')).toBe('0.7.10')
    expect(computeNextVersion('0.7.11', 'minor')).toBe('0.8.0')
    expect(computeNextVersion('0.8.6', 'major')).toBe('1.0.0')
    expect(computeNextVersion('1.9.4', 'major')).toBe('2.0.0')
  })

  it('未知类型报错', () => {
    expect(() => computeNextVersion('0.7.1', 'feature')).toThrow(VersionPolicyError)
  })
})

describe('候选版本判定', () => {
  const tags = ['v0.7.1']

  it('pre-tag 模式允许合法 patch', () => {
    const result = evaluateCandidateVersion({
      mode: 'pre-tag',
      candidateVersion: '0.7.2',
      stableTags: tags,
      candidateTagExists: false,
    })
    expect(result.fromVersion).toBe('0.7.1')
    expect(result.kind).toBe('patch')
  })

  it('pre-tag 模式拒绝已占用的 Tag', () => {
    expect(() =>
      evaluateCandidateVersion({
        mode: 'pre-tag',
        candidateVersion: '0.7.2',
        stableTags: ['v0.7.1', 'v0.7.2'],
        candidateTagExists: true,
      }),
    ).toThrow(/already exists/)
  })

  it('tagged 模式要求 Tag 存在并指向当前 commit', () => {
    expect(() =>
      evaluateCandidateVersion({
        mode: 'tagged',
        candidateVersion: '0.7.2',
        stableTags: ['v0.7.1'],
        candidateTagExists: false,
      }),
    ).toThrow(/does not exist/)

    expect(() =>
      evaluateCandidateVersion({
        mode: 'tagged',
        candidateVersion: '0.7.2',
        stableTags: ['v0.7.1', 'v0.7.2'],
        candidateTagExists: true,
        tagPointsAtHead: false,
      }),
    ).toThrow(/does not point at the workflow commit/)
  })

  it('tagged 模式把候选 Tag 排除在前序之外', () => {
    const result = evaluateCandidateVersion({
      mode: 'tagged',
      candidateVersion: '0.7.2',
      stableTags: ['v0.7.1', 'v0.7.2'],
      candidateTagExists: true,
      tagPointsAtHead: true,
    })
    expect(result.fromVersion).toBe('0.7.1')
  })

  it('tagged 模式仍拒绝更高版本 Tag', () => {
    expect(() =>
      evaluateCandidateVersion({
        mode: 'tagged',
        candidateVersion: '0.7.2',
        stableTags: ['v0.7.1', 'v0.7.2', 'v0.8.0'],
        candidateTagExists: true,
        tagPointsAtHead: true,
      }),
    ).toThrow(/older than an already occupied tag/)
  })

  it('未知模式失败', () => {
    expect(() =>
      evaluateCandidateVersion({
        mode: 'guessing',
        candidateVersion: '0.7.2',
        stableTags: tags,
        candidateTagExists: false,
      }),
    ).toThrow(/Unknown candidate mode/)
  })
})

describe('策略配置校验', () => {
  it('空授权列表通过', () => {
    const config = validatePolicyConfig({ schemaVersion: 1, approvedTransitions: [] })
    expect(config.approvedTransitions).toEqual([])
  })

  it('合法授权通过并冻结', () => {
    const config = validatePolicyConfig({
      schemaVersion: 1,
      approvedTransitions: [MINOR_AUTH, STABLE_AUTH],
    })
    expect(config.approvedTransitions).toHaveLength(2)
    expect(Object.isFrozen(config.approvedTransitions[0])).toBe(true)
  })

  it('未知 schemaVersion 失败', () => {
    expect(() => validatePolicyConfig({ schemaVersion: 2, approvedTransitions: [] })).toThrow(
      /schemaVersion/,
    )
    expect(() => validatePolicyConfig({ approvedTransitions: [] })).toThrow(/schemaVersion/)
  })

  it('approvedTransitions 类型错误失败', () => {
    expect(() => validatePolicyConfig({ schemaVersion: 1, approvedTransitions: {} })).toThrow(
      /must be an array/,
    )
  })

  it('顶层不是对象失败', () => {
    for (const bad of [null, [], 'x', 1]) {
      expect(() => validatePolicyConfig(bad)).toThrow(VersionPolicyError)
    }
  })

  it('缺字段、空字段失败', () => {
    for (const field of ['milestone', 'rationale', 'approvalRef', 'approvedBy', 'approvedAt']) {
      const entry = { ...MINOR_AUTH }
      delete entry[field]
      expect(() => validatePolicyConfig({ schemaVersion: 1, approvedTransitions: [entry] })).toThrow(
        VersionPolicyError,
      )
    }
  })

  it('占位文本失败', () => {
    for (const placeholder of ['TBD', '待审批', '以后补充', 'xxx']) {
      expect(() =>
        validatePolicyConfig({
          schemaVersion: 1,
          approvedTransitions: [{ ...MINOR_AUTH, milestone: placeholder }],
        }),
      ).toThrow(/placeholder/)
    }
  })

  it('非法日期失败', () => {
    for (const bad of ['2026-13-01', '2026-02-30', '09/12/2026', '2026-9-1']) {
      expect(() =>
        validatePolicyConfig({
          schemaVersion: 1,
          approvedTransitions: [{ ...MINOR_AUTH, approvedAt: bad }],
        }),
      ).toThrow(VersionPolicyError)
    }
  })

  it('非法版本与 v 前缀失败', () => {
    expect(() =>
      validatePolicyConfig({
        schemaVersion: 1,
        approvedTransitions: [{ ...MINOR_AUTH, fromVersion: 'v0.7.1' }],
      }),
    ).toThrow(VersionPolicyError)
  })

  it('不允许的 kind 失败', () => {
    expect(() =>
      validatePolicyConfig({
        schemaVersion: 1,
        approvedTransitions: [{ ...MINOR_AUTH, kind: 'major' }],
      }),
    ).toThrow(/kind must be/)
  })

  it('minor 授权必须指向 0.(x+1).0', () => {
    expect(() =>
      validatePolicyConfig({
        schemaVersion: 1,
        approvedTransitions: [{ ...MINOR_AUTH, toVersion: '0.8.1' }],
      }),
    ).toThrow(/must be 0\.7\.x -> 0\.8\.0/)
  })

  it('stable 授权必须指向 1.0.0', () => {
    expect(() =>
      validatePolicyConfig({
        schemaVersion: 1,
        approvedTransitions: [{ ...STABLE_AUTH, toVersion: '1.1.0' }],
      }),
    ).toThrow(/must target 1\.0\.0/)
  })

  it('重复授权失败', () => {
    expect(() =>
      validatePolicyConfig({
        schemaVersion: 1,
        approvedTransitions: [MINOR_AUTH, { ...MINOR_AUTH, milestone: 'Another name' }],
      }),
    ).toThrow(/duplicate authorization/)
  })

  it('approvalRef 必须是可审计链接', () => {
    expect(() =>
      validatePolicyConfig({
        schemaVersion: 1,
        approvedTransitions: [{ ...MINOR_AUTH, approvalRef: 'later' }],
      }),
    ).toThrow(/auditable link/)
  })

  it('不匹配当前候选的授权不影响结果', () => {
    const config = validatePolicyConfig({
      schemaVersion: 1,
      approvedTransitions: [STABLE_AUTH],
    })
    const result = evaluateVersionTransition({
      fromVersion: '0.7.1',
      toVersion: '0.7.2',
      approvedTransitions: config.approvedTransitions,
    })
    expect(result.allowed).toBe(true)
    expect(result.kind).toBe('patch')
  })
})
