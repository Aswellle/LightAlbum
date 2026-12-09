/**
 * @file scripts/release-policy.mjs
 * @description 候选版本判定：把 Tag 历史 + 授权配置组合成一次可测试的决策
 *
 * 本地预检、发行演练和 Tag 触发的 CI 都调用这里，避免三处各写一套规则。
 * 纯逻辑，不调用 git；Git 事实由调用方注入。
 */

import {
  VersionPolicyError,
  evaluateVersionTransition,
  getPreviousStableVersion,
  parseStableVersion,
} from "./version-policy.mjs";

/**
 * 判断候选版本是否可以作为发行版本。
 *
 * @param {object} input
 * @param {"pre-tag"|"tagged"} input.mode
 *   pre-tag：Tag 尚未创建（本地预检 / 发行演练）
 *   tagged：Tag 事件已触发，Tag 已存在
 * @param {string} input.candidateVersion 不带 v 的候选版本
 * @param {string[]} input.stableTags 仓库中的 vX.Y.Z Tag（tagged 模式可含候选 Tag 自身）
 * @param {boolean} input.candidateTagExists
 * @param {boolean} [input.tagPointsAtHead] tagged 模式下 Tag 是否指向当前 commit
 * @param {Array<object>} [input.approvedTransitions]
 * @returns {{ fromVersion: string, kind: string, authorization?: object }}
 */
export function evaluateCandidateVersion({
  mode,
  candidateVersion,
  stableTags,
  candidateTagExists,
  tagPointsAtHead = false,
  approvedTransitions = [],
}) {
  parseStableVersion(candidateVersion);

  const candidateTag = `v${candidateVersion}`;

  if (mode === "pre-tag") {
    if (candidateTagExists) {
      throw new VersionPolicyError(
        `Tag ${candidateTag} already exists; that version is already occupied and cannot be reused.`,
      );
    }
  } else if (mode === "tagged") {
    if (!candidateTagExists) {
      throw new VersionPolicyError(
        `Tag ${candidateTag} does not exist in the repository.`,
      );
    }

    if (!tagPointsAtHead) {
      throw new VersionPolicyError(
        `Tag ${candidateTag} does not point at the workflow commit.`,
      );
    }
  } else {
    throw new VersionPolicyError(`Unknown candidate mode "${mode}".`);
  }

  const fromVersion = getPreviousStableVersion(candidateVersion, stableTags, {
    excludeTag: mode === "tagged" ? candidateTag : undefined,
  });

  const transition = evaluateVersionTransition({
    fromVersion,
    toVersion: candidateVersion,
    approvedTransitions,
  });

  if (!transition.allowed) {
    throw new VersionPolicyError(
      `Candidate ${candidateVersion} is not a legal successor of ${fromVersion}: ` +
        transition.reason,
    );
  }

  const result = { fromVersion, kind: transition.kind };

  if (transition.authorization) {
    result.authorization = transition.authorization;
  }

  return result;
}
