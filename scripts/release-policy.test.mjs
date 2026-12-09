/**
 * @file scripts/release-policy.test.mjs
 * @description 发行入口候选版本判定：pre-tag / tagged 两种模式的拒绝路径
 *
 * 只测试纯逻辑；Git 交互由 version-cli.test.mjs 与真实预检覆盖。
 */

import { describe, it, expect } from 'vitest'
import { VersionPolicyError } from './version-policy.mjs'
import { evaluateCandidateVersion } from './release-policy.mjs'

const MINOR_AUTH = {
  fromVersion: '0.7.9',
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

const base = {
  mode: 'pre-tag',
  candidateTagExists: false,
}

describe('pre-tag 候选校验', () => {
  it('patch 允许', () => {
    const result = evaluateCandidateVersion({
      ...base,
      candidateVersion: '0.7.2',
      stableTags: ['v0.7.1'],
    })
    expect(result).toMatchObject({ fromVersion: '0.7.1', kind: 'patch' })
  })

  it('0.7.9 -> 0.7.10 允许', () => {
    const result = evaluateCandidateVersion({
      ...base,
      candidateVersion: '0.7.10',
      stableTags: ['v0.7.1', 'v0.7.9'],
    })
    expect(result.fromVersion).toBe('0.7.9')
  })

  it('跳号被拒绝', () => {
    expect(() =>
      evaluateCandidateVersion({
        ...base,
        candidateVersion: '0.7.3',
        stableTags: ['v0.7.1'],
      }),
    ).toThrow(/not a legal successor/)
  })

  it('无授权 minor 被拒绝', () => {
    expect(() =>
      evaluateCandidateVersion({
        ...base,
        candidateVersion: '0.8.0',
        stableTags: ['v0.7.9'],
      }),
    ).toThrow(/authorization/)
  })

  it('有授权 minor 允许', () => {
    const result = evaluateCandidateVersion({
      ...base,
      candidateVersion: '0.8.0',
      stableTags: ['v0.7.9'],
      approvedTransitions: [MINOR_AUTH],
    })
    expect(result.kind).toBe('minor')
    expect(result.authorization).toBe(MINOR_AUTH)
  })

  it('无授权 1.0.0 被拒绝', () => {
    expect(() =>
      evaluateCandidateVersion({
        ...base,
        candidateVersion: '1.0.0',
        stableTags: ['v0.8.6'],
      }),
    ).toThrow(/authorization/)
  })

  it('有授权 1.0.0 允许', () => {
    const result = evaluateCandidateVersion({
      ...base,
      candidateVersion: '1.0.0',
      stableTags: ['v0.8.6'],
      approvedTransitions: [STABLE_AUTH],
    })
    expect(result.kind).toBe('stable')
  })

  it('Tag 已被占用时拒绝', () => {
    expect(() =>
      evaluateCandidateVersion({
        ...base,
        candidateVersion: '0.7.2',
        stableTags: ['v0.7.1', 'v0.7.2'],
        candidateTagExists: true,
      }),
    ).toThrow(/already exists/)
  })

  it('存在更高版本 Tag 时拒绝补发旧版本', () => {
    expect(() =>
      evaluateCandidateVersion({
        ...base,
        candidateVersion: '0.7.2',
        stableTags: ['v0.7.1', 'v0.8.0'],
      }),
    ).toThrow(/older than an already occupied tag/)
  })
})

describe('tagged 候选校验', () => {
  const tagged = {
    mode: 'tagged',
    candidateTagExists: true,
    tagPointsAtHead: true,
  }

  it('Tag 指向当前 commit 时允许', () => {
    const result = evaluateCandidateVersion({
      ...tagged,
      candidateVersion: '0.7.2',
      stableTags: ['v0.7.1', 'v0.7.2'],
    })
    expect(result.fromVersion).toBe('0.7.1')
  })

  it('Tag 不存在时拒绝', () => {
    expect(() =>
      evaluateCandidateVersion({
        ...tagged,
        candidateTagExists: false,
        candidateVersion: '0.7.2',
        stableTags: ['v0.7.1'],
      }),
    ).toThrow(/does not exist/)
  })

  it('Tag 不指向当前 commit 时拒绝', () => {
    expect(() =>
      evaluateCandidateVersion({
        ...tagged,
        tagPointsAtHead: false,
        candidateVersion: '0.7.2',
        stableTags: ['v0.7.1', 'v0.7.2'],
      }),
    ).toThrow(/does not point at the workflow commit/)
  })

  it('tagged 模式不会把候选 Tag 当自己的前序版本', () => {
    // 若实现错误地把候选 Tag 纳入前序，0.7.2 -> 0.7.2 会变成 none 并报错；
    // 正确行为是回落到 0.7.1 并判定为 patch。
    const result = evaluateCandidateVersion({
      ...tagged,
      candidateVersion: '0.7.2',
      stableTags: ['v0.7.1', 'v0.7.2'],
    })
    expect(result.fromVersion).not.toBe('0.7.2')
    expect(result.kind).toBe('patch')
  })

  it('tagged 模式仍拒绝更高版本 Tag', () => {
    expect(() =>
      evaluateCandidateVersion({
        ...tagged,
        candidateVersion: '0.7.2',
        stableTags: ['v0.7.1', 'v0.7.2', 'v0.8.0'],
      }),
    ).toThrow(/older than an already occupied tag/)
  })
})

describe('失败类型', () => {
  it('所有拒绝都抛 VersionPolicyError', () => {
    expect(() =>
      evaluateCandidateVersion({
        ...base,
        candidateVersion: '0.7.3',
        stableTags: ['v0.7.1'],
      }),
    ).toThrow(VersionPolicyError)
  })
})
