/**
 * @file scripts/version-policy.mjs
 * @description 版本政策纯逻辑：解析、排序、前序版本、递增判定、授权校验
 *
 * 本模块不读写文件、不调用 git、不读取 argv。Git Tag 历史与授权配置都由
 * 调用方注入，保证规则可以在单元测试中完整覆盖（scripts/version-policy.test.mjs），
 * 也保证本地脚本、发行预检与 GitHub Actions 共用同一套判断。
 *
 * 政策摘要（详见 docs/RELEASE.md）：
 *   - 0.x：默认 Patch。新功能、性能、体验、安全、修复、重构都走 Patch。
 *   - 0.x：Minor 只用于 version-policy.json 中精确授权的产品里程碑。
 *   - 0.x -> 1.0.0：需要 kind: "stable" 的精确授权。
 *   - 1.x 及以后：严格 SemVer（修复 Patch / 兼容新增 Minor / 破坏变更 Major）。
 *   - 任何阶段：候选版本必须是最近已占用稳定 Tag 的合法直接后继，禁止跳号。
 */

/** 规范稳定版本：X.Y.Z，三段整数，无前导零、无预发布后缀 */
export const STABLE_VERSION_RE = /^(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)$/;

/** 稳定发行 Tag：v + 规范版本 */
export const STABLE_TAG_RE = /^v(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)$/;

/** 支持的 bump 类型 */
export const BUMP_KINDS = ["patch", "minor", "major"];

/** 不带参数时的默认动作：0.x 阶段的常规发行一律 patch */
export const DEFAULT_BUMP = "patch";

/** 当前支持的 version-policy.json schema 版本 */
export const POLICY_SCHEMA_VERSION = 1;

/** 允许出现在 version-policy.json 中的授权类型 */
export const AUTHORIZATION_KINDS = ["minor", "stable"];

export class VersionPolicyError extends Error {
  constructor(message) {
    super(message);
    this.name = "VersionPolicyError";
  }
}

function policyError(message) {
  return new VersionPolicyError(message);
}

/**
 * 解析规范稳定版本，非法时抛错。
 * @param {string} version
 * @returns {[number, number, number]}
 */
export function parseStableVersion(version) {
  if (typeof version !== "string" || !STABLE_VERSION_RE.test(version)) {
    throw policyError(
      `Invalid version "${String(version)}". Expected stable SemVer X.Y.Z.`,
    );
  }

  return version.split(".").map(Number);
}

/**
 * 解析稳定发行 Tag（vX.Y.Z），返回去掉 v 的版本号。
 * @param {string} tag
 * @returns {string}
 */
export function parseStableTag(tag) {
  if (typeof tag !== "string" || !STABLE_TAG_RE.test(tag)) {
    throw policyError(
      `Invalid stable tag "${String(tag)}". Expected vX.Y.Z.`,
    );
  }

  return tag.slice(1);
}

/**
 * 按 SemVer 优先级比较两个版本号，供 `Array#sort` 使用。
 * 逐段按整数比较，绝不使用字符串排序（0.7.10 > 0.7.9）。
 * @param {string} a
 * @param {string} b
 * @returns {number} a<b 为负，a>b 为正，相等为 0
 */
export function compareVersions(a, b) {
  const left = parseStableVersion(a);
  const right = parseStableVersion(b);

  for (let index = 0; index < 3; index += 1) {
    if (left[index] !== right[index]) return left[index] - right[index];
  }

  return 0;
}

/**
 * 过滤并按数值升序排列稳定 Tag，返回去掉 v 的版本号。
 * 不符合 vX.Y.Z 的标签会被忽略，不会被解释成另一个版本。
 * @param {string[]} tags
 * @returns {string[]}
 */
export function sortStableTags(tags) {
  return tags
    .filter((tag) => typeof tag === "string" && STABLE_TAG_RE.test(tag))
    .map((tag) => tag.slice(1))
    .sort(compareVersions);
}

/**
 * 返回最高的稳定发行版本；没有可用 Tag 时抛错（fail closed）。
 * @param {string[]} tags
 * @returns {string}
 */
export function latestStableVersion(tags) {
  const versions = sortStableTags(tags);

  if (versions.length === 0) {
    throw policyError(
      "No stable release tags found. Run: git fetch origin --tags --prune",
    );
  }

  return versions[versions.length - 1];
}

/**
 * 计算候选版本的前序稳定版本。
 *
 * - 存在高于候选版本的 Tag 时拒绝（不能发行比已发布版本更旧的版本）。
 * - 没有更低的 Tag 时拒绝（无法确定基准版本）。
 * - `options.excludeTag` 只排除指定的候选 Tag 自身（tagged 模式），
 *   不会忽略其他更高版本。
 *
 * @param {string} candidateVersion
 * @param {string[]} stableTags
 * @param {{ excludeTag?: string }} [options]
 * @returns {string}
 */
export function getPreviousStableVersion(candidateVersion, stableTags, options = {}) {
  parseStableVersion(candidateVersion);

  const { excludeTag } = options;
  const versions = [];

  for (const tag of stableTags) {
    if (excludeTag && tag === excludeTag) continue;
    if (typeof tag !== "string" || !STABLE_TAG_RE.test(tag)) continue;
    versions.push(tag.slice(1));
  }

  const higher = versions.filter(
    (version) => compareVersions(version, candidateVersion) > 0,
  );

  if (higher.length > 0) {
    higher.sort(compareVersions);
    throw policyError(
      `Candidate ${candidateVersion} is older than an already occupied tag ` +
        `(${higher.join(", ")}). Older versions cannot be released after newer ones.`,
    );
  }

  const lower = versions.filter(
    (version) => compareVersions(version, candidateVersion) < 0,
  );

  if (lower.length === 0) {
    throw policyError(
      `No stable release tag exists before ${candidateVersion}. ` +
        "A previous release is required to compute the baseline.",
    );
  }

  lower.sort(compareVersions);
  return lower[lower.length - 1];
}

/**
 * 按 bump 类型计算下一个版本号。0.x 的 major 就是 1.0.0。
 * @param {string} fromVersion
 * @param {"patch"|"minor"|"major"} [kind]
 * @returns {string}
 */
export function computeNextVersion(fromVersion, kind = DEFAULT_BUMP) {
  const [major, minor, patch] = parseStableVersion(fromVersion);

  switch (kind) {
    case "patch":
      return `${major}.${minor}.${patch + 1}`;

    case "minor":
      return `${major}.${minor + 1}.0`;

    case "major":
      return `${major + 1}.0.0`;

    default:
      throw policyError(
        `Unknown bump type "${kind}". Use ${BUMP_KINDS.join(", ")}.`,
      );
  }
}

/**
 * 在授权列表中查找精确匹配的记录。不做范围或通配匹配。
 * @param {Array<object>} approvedTransitions
 * @param {string} fromVersion
 * @param {string} toVersion
 * @param {"minor"|"stable"} kind
 * @returns {object|undefined}
 */
export function findAuthorization(approvedTransitions, fromVersion, toVersion, kind) {
  return approvedTransitions.find(
    (transition) =>
      transition.fromVersion === fromVersion &&
      transition.toVersion === toVersion &&
      transition.kind === kind,
  );
}

/**
 * 判断一次版本递增是否合法。
 *
 * @param {object} input
 * @param {string} input.fromVersion
 * @param {string} input.toVersion
 * @param {Array<object>} [input.approvedTransitions]
 * @returns {{ allowed: boolean, kind: string, reason?: string, authorization?: object }}
 */
export function evaluateVersionTransition({
  fromVersion,
  toVersion,
  approvedTransitions = [],
}) {
  const from = parseStableVersion(fromVersion);
  const to = parseStableVersion(toVersion);
  const [fromMajor, fromMinor, fromPatch] = from;
  const [toMajor, toMinor, toPatch] = to;

  const comparison = compareVersions(toVersion, fromVersion);

  if (comparison === 0) {
    return { allowed: false, kind: "none", reason: "the version is unchanged" };
  }

  if (comparison < 0) {
    return { allowed: false, kind: "rollback", reason: "the version moves backwards" };
  }

  if (fromMajor === 0) {
    // 0.x -> 1.0.0：独立的稳定阶段转换
    if (toMajor === 1 && toMinor === 0 && toPatch === 0) {
      const authorization = findAuthorization(
        approvedTransitions,
        fromVersion,
        toVersion,
        "stable",
      );

      if (!authorization) {
        return {
          allowed: false,
          kind: "stable",
          reason:
            `0.x -> 1.0.0 requires an exact "stable" authorization in version-policy.json ` +
            `for ${fromVersion} -> ${toVersion}`,
        };
      }

      return { allowed: true, kind: "stable", authorization };
    }

    if (toMajor !== 0) {
      return {
        allowed: false,
        kind: "major",
        reason: "the only legal major transition from 0.x is to 1.0.0 with stable authorization",
      };
    }

    // 0.x 的常规发行：patch +1
    if (toMinor === fromMinor && toPatch === fromPatch + 1) {
      return { allowed: true, kind: "patch" };
    }

    // 0.x 的里程碑：minor +1，patch 归零，必须有精确授权
    if (toMinor === fromMinor + 1 && toPatch === 0) {
      const authorization = findAuthorization(
        approvedTransitions,
        fromVersion,
        toVersion,
        "minor",
      );

      if (!authorization) {
        return {
          allowed: false,
          kind: "minor",
          reason:
            `0.x minor transitions require an exact "minor" authorization in version-policy.json ` +
            `for ${fromVersion} -> ${toVersion}`,
        };
      }

      return { allowed: true, kind: "minor", authorization };
    }

    return {
      allowed: false,
      kind: "jump",
      reason:
        "not a direct successor: 0.x releases increment patch by one, " +
        "or move to the next 0.(y+1).0 with authorization",
    };
  }

  // 1.x 及以后：严格 SemVer
  if (toMajor === fromMajor && toMinor === fromMinor && toPatch === fromPatch + 1) {
    return { allowed: true, kind: "patch" };
  }

  if (toMajor === fromMajor && toMinor === fromMinor + 1 && toPatch === 0) {
    return { allowed: true, kind: "minor" };
  }

  if (toMajor === fromMajor + 1 && toMinor === 0 && toPatch === 0) {
    return { allowed: true, kind: "major" };
  }

  return {
    allowed: false,
    kind: "jump",
    reason:
      "not a legal SemVer increment: patch +1, minor +1 with patch 0, " +
      "or major +1 with minor and patch 0",
  };
}

/**
 * 与 `evaluateVersionTransition` 相同，但不合法时抛出 VersionPolicyError。
 * @param {object} input
 * @returns {{ allowed: true, kind: string, authorization?: object }}
 */
export function assertAllowedVersionTransition(input) {
  const result = evaluateVersionTransition(input);

  if (!result.allowed) {
    throw policyError(`${input.fromVersion} -> ${input.toVersion}: ${result.reason}`);
  }

  return result;
}

const PLACEHOLDER_VALUES = new Set([
  "tbd",
  "todo",
  "待定",
  "待审批",
  "待补充",
  "以后补充",
  "稍后补充",
  "placeholder",
  "n/a",
  "na",
  "none",
  "xxx",
]);

const PLACEHOLDER_INLINE_RE = /待审批|待补充|以后补充|稍后补充/;

function isPlaceholder(value) {
  const normalized = value.trim().toLowerCase();

  if (PLACEHOLDER_VALUES.has(normalized)) return true;
  if (/^x+$/.test(normalized)) return true;

  return PLACEHOLDER_INLINE_RE.test(normalized);
}

function requireText(value, field, minLength = 1) {
  if (typeof value !== "string") {
    throw policyError(`${field} must be a string`);
  }

  const trimmed = value.trim();

  if (trimmed.length < minLength) {
    throw policyError(`${field} must be at least ${minLength} characters`);
  }

  if (isPlaceholder(trimmed)) {
    throw policyError(`${field} must not be a placeholder`);
  }

  return trimmed;
}

function requireVersion(value, field) {
  if (typeof value !== "string" || !STABLE_VERSION_RE.test(value)) {
    throw policyError(`${field} must be a stable X.Y.Z version without a v prefix`);
  }

  return value;
}

function requireApprovalRef(value, field) {
  const trimmed = requireText(value, field, 1);

  if (!/^(https?:\/\/\S+|#\d+)$/.test(trimmed)) {
    throw policyError(`${field} must be an auditable link (http(s)://... or #123)`);
  }

  return trimmed;
}

const DATE_RE = /^\d{4}-\d{2}-\d{2}$/;

function requireDate(value, field) {
  if (typeof value !== "string" || !DATE_RE.test(value)) {
    throw policyError(`${field} must be a YYYY-MM-DD date`);
  }

  const parsed = new Date(`${value}T00:00:00Z`);

  if (Number.isNaN(parsed.getTime()) || parsed.toISOString().slice(0, 10) !== value) {
    throw policyError(`${field} is not a real calendar date: ${value}`);
  }

  return value;
}

/**
 * 校验并规范化 version-policy.json。
 *
 * 任何格式错误、字段缺失、占位文本、非法版本、重复授权都会抛错（fail closed）。
 * 返回的授权记录只包含经过校验的字段，且冻结不可变。
 *
 * @param {unknown} config
 * @returns {{ schemaVersion: number, approvedTransitions: ReadonlyArray<object> }}
 */
export function validatePolicyConfig(config) {
  if (config === null || typeof config !== "object" || Array.isArray(config)) {
    throw policyError("version-policy.json must be a JSON object");
  }

  if (config.schemaVersion !== POLICY_SCHEMA_VERSION) {
    throw policyError(
      `Unsupported version-policy schemaVersion ${JSON.stringify(config.schemaVersion)}; ` +
        `expected ${POLICY_SCHEMA_VERSION}`,
    );
  }

  if (!Array.isArray(config.approvedTransitions)) {
    throw policyError("version-policy.json approvedTransitions must be an array");
  }

  const seen = new Set();

  const approvedTransitions = config.approvedTransitions.map((entry, index) => {
    const field = `approvedTransitions[${index}]`;

    if (entry === null || typeof entry !== "object" || Array.isArray(entry)) {
      throw policyError(`${field} must be an object`);
    }

    const fromVersion = requireVersion(entry.fromVersion, `${field}.fromVersion`);
    const toVersion = requireVersion(entry.toVersion, `${field}.toVersion`);

    if (!AUTHORIZATION_KINDS.includes(entry.kind)) {
      throw policyError(`${field}.kind must be "minor" or "stable"`);
    }

    const milestone = requireText(entry.milestone, `${field}.milestone`, 2);
    const rationale = requireText(entry.rationale, `${field}.rationale`, 10);
    const approvalRef = requireApprovalRef(entry.approvalRef, `${field}.approvalRef`);
    const approvedBy = requireText(entry.approvedBy, `${field}.approvedBy`, 1);
    const approvedAt = requireDate(entry.approvedAt, `${field}.approvedAt`);

    const [fromMajor, fromMinor] = parseStableVersion(fromVersion);
    const [toMajor, toMinor, toPatch] = parseStableVersion(toVersion);

    if (entry.kind === "minor") {
      if (fromMajor !== 0) {
        throw policyError(`${field}: minor authorizations only apply to 0.x`);
      }

      if (toMajor !== 0 || toMinor !== fromMinor + 1 || toPatch !== 0) {
        throw policyError(
          `${field}: a minor authorization must be ` +
            `0.${fromMinor}.x -> 0.${fromMinor + 1}.0`,
        );
      }
    } else {
      if (fromMajor !== 0) {
        throw policyError(`${field}: stable authorizations only apply to 0.x`);
      }

      if (toVersion !== "1.0.0") {
        throw policyError(`${field}: a stable authorization must target 1.0.0`);
      }
    }

    const key = `${fromVersion}->${toVersion}`;

    if (seen.has(key)) {
      throw policyError(`${field}: duplicate authorization for ${key}`);
    }

    seen.add(key);

    return Object.freeze({
      fromVersion,
      toVersion,
      kind: entry.kind,
      milestone,
      rationale,
      approvalRef,
      approvedBy,
      approvedAt,
    });
  });

  return Object.freeze({
    schemaVersion: POLICY_SCHEMA_VERSION,
    approvedTransitions: Object.freeze(approvedTransitions),
  });
}
