import { execFileSync } from "node:child_process";
import fs from "node:fs";
import path from "node:path";
import process from "node:process";
import {
  checkReleasePlatforms,
  PLATFORM_SUMMARY,
} from "./release-platforms.mjs";
import { checkReleaseNotesFormat } from "./release-notes.mjs";
import { readPolicyConfig } from "./policy-config.mjs";
import {
  isShallowRepository,
  listLocalStableTags,
  resolveTagCommit,
  tagExists,
} from "./git-tags.mjs";
import { evaluateCandidateVersion } from "./release-policy.mjs";
import { VersionPolicyError } from "./version-policy.mjs";

const NOTES_FILE = "release_notes.md";

const POLICY_FILE = path.join(process.cwd(), "version-policy.json");

const TAG_RE = /^v(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)$/;

const FETCH_HINT =
  "Run `git fetch origin --tags --prune` so the release tag history is complete.";

function run(command, args = []) {
  return execFileSync(command, args, {
    encoding: "utf8",
    stdio: ["inherit", "pipe", "pipe"],
  }).trim();
}

function fail(message) {
  console.error(`\nERROR: ${message}\n`);
  process.exit(1);
}

function currentBranch() {
  return run("git", ["branch", "--show-current"]);
}

function ensureCleanTree() {
  const status = run("git", ["status", "--porcelain"]);

  if (status) {
    fail(
      "Working tree is not clean. Commit all changes before creating a release tag.",
    );
  }
}

function ensureOnMain() {
  const branch = currentBranch();

  if (branch !== "main") {
    fail(`Release tags may only be created from main. Current branch: ${branch}`);
  }
}

function ensureMainIsPushed() {
  const localSha = run("git", ["rev-parse", "HEAD"]);
  const remoteSha = run("git", ["rev-parse", "origin/main"]);

  if (localSha !== remoteSha) {
    fail(
      "Local main does not match origin/main. Push/merge main before releasing.",
    );
  }
}

function ensureTagDoesNotExist(tag) {
  const localExists =
    run("git", ["tag", "--list", tag]) === tag;

  if (localExists) {
    fail(
      `Tag ${tag} already exists locally. Published versions are never reused.`,
    );
  }

  try {
    run("git", ["ls-remote", "--exit-code", "--refs", "origin", `refs/tags/${tag}`]);
    fail(
      `Tag ${tag} already exists on origin. Published versions are never reused.`,
    );
  } catch (error) {
    if (error.status !== 2) {
      throw error;
    }
  }
}

/**
 * 发行矩阵固定为三平台（见 scripts/release-platforms.mjs）：
 * Windows x64 / macOS Apple Silicon / Linux x64。
 * 缺少任一保留平台、或重新引入 macOS Intel，都让预检直接失败。
 */
function ensureReleasePlatforms() {
  const workflow = fs.readFileSync(".github/workflows/release.yml", "utf8");
  const { ok, missing, forbidden } = checkReleasePlatforms(workflow);

  if (!ok) {
    const reasons = [];
    if (missing.length > 0) reasons.push(`missing ${missing.join(", ")}`);
    if (forbidden.length > 0) reasons.push(`must not ship ${forbidden.join(", ")}`);
    fail(
      `release.yml platform set is wrong: ${reasons.join("; ")}.\n` +
        `Expected ${PLATFORM_SUMMARY}.`,
    );
  }

  console.log(`Platforms: ${PLATFORM_SUMMARY}`);
}

/**
 * 发行正文档式（长期约定）：下载表格置于末尾、不写指向 Releases 页面的链接。
 * 见 scripts/release-notes.mjs；文件缺失时跳过 —— 工作流会退回 `--generate-notes`。
 */
function ensureReleaseNotesFormat() {
  if (!fs.existsSync(NOTES_FILE)) return;

  const { ok, problems } = checkReleaseNotesFormat(
    fs.readFileSync(NOTES_FILE, "utf8"),
  );

  if (!ok) {
    fail(`release_notes.md format is off: ${problems.join("; ")}.`);
  }

  console.log("Release notes: download table last, no releases link");
}

/**
 * 远端是否已有该 Tag（pre-tag 模式必须排除的「版本号已被占用」）。
 *
 * `ls-remote` 退出码 2 表示「没有匹配」，是正常结果；其它非零退出
 * （无网络、无 origin、鉴权失败）无法区分「没有」与「读不到」，
 * 必须 fail closed，而不是当作未占用继续打 Tag。
 */
function remoteTagExists(tag) {
  try {
    run("git", ["ls-remote", "--exit-code", "--refs", "origin", `refs/tags/${tag}`]);
    return true;
  } catch (error) {
    if (error.status === 2) return false;

    fail(
      `Could not read tags from origin to confirm ${tag} is unused.\n` +
        `${error.stderr?.trim() || error.message}\n\n${FETCH_HINT}`,
    );
  }
}

/**
 * 版本政策关口：候选版本必须是最近已占用稳定 Tag 的合法直接后继。
 *
 * 浅克隆、无 Tag、配置损坏、无法确定基准版本都会失败（fail closed）。
 * 在 pre-tag 模式下还要确认目标版本未被任何本地或远端 Tag 占用。
 */
function ensureVersionPolicy(candidateVersion, mode, options = {}) {
  if (isShallowRepository()) {
    fail(
      "This repository is a shallow clone, so release tag history is incomplete.\n" +
        "Run `git fetch --unshallow --tags` (or check out with fetch-depth: 0).",
    );
  }

  let stableTags;
  let policy;

  try {
    stableTags = listLocalStableTags();
    policy = readPolicyConfig(POLICY_FILE);
  } catch (error) {
    if (error instanceof VersionPolicyError) {
      fail(`${error.message}\n\n${FETCH_HINT}`);
    }

    throw error;
  }

  const tag = `v${candidateVersion}`;

  let decision;

  try {
    decision = evaluateCandidateVersion({
      mode,
      candidateVersion,
      stableTags,
      candidateTagExists:
        mode === "tagged" ? tagExists(tag) : tagExists(tag) || remoteTagExists(tag),
      tagPointsAtHead: options.tagPointsAtHead ?? false,
      approvedTransitions: policy.approvedTransitions,
    });
  } catch (error) {
    if (error instanceof VersionPolicyError) {
      fail(`${error.message}\n\n${FETCH_HINT}`);
    }

    throw error;
  }

  console.log(
    `Version policy: v${decision.fromVersion} -> ${tag} (${decision.kind})`,
  );

  if (decision.authorization) {
    console.log(
      `Authorization: ${decision.authorization.milestone} ` +
        `(${decision.authorization.approvalRef}, approved by ` +
        `${decision.authorization.approvedBy} on ${decision.authorization.approvedAt})`,
    );
  }

  return decision;
}

function preflight(tag) {
  if (!TAG_RE.test(tag)) {
    fail(
      `Invalid tag "${tag}". Expected vX.Y.Z.`,
    );
  }

  const expectedVersion = tag.slice(1);

  run("node", ["scripts/version.mjs", "check"]);

  const packageJson = run("node", [
    "-e",
    "console.log(JSON.parse(require('fs').readFileSync('package.json','utf8')).version)"
  ]);

  if (packageJson !== expectedVersion) {
    fail(
      `Tag ${tag} does not match package.json version ${packageJson}.`,
    );
  }

  ensureReleasePlatforms();
  ensureReleaseNotesFormat();
  ensureCleanTree();
  ensureOnMain();

  run("git", ["fetch", "origin", "main", "--tags", "--prune"]);

  ensureMainIsPushed();
  ensureTagDoesNotExist(tag);

  // 版本政策放在最后、Tag 创建之前：前面的检查便宜且能给出更具体的报错。
  ensureVersionPolicy(expectedVersion, "pre-tag");
}

function createTag(tag) {
  preflight(tag);

  run("git", [
    "tag",
    "-a",
    tag,
    "-m",
    `LightAlbum ${tag}`,
  ]);

  console.log(`Created annotated tag ${tag}`);

  run("git", [
    "push",
    "origin",
    `refs/tags/${tag}`,
  ]);

  console.log(`Pushed tag ${tag}`);
}

/** 四处应用版本与 Tag 必须完全一致 */
function ensureTagMatchesApplicationVersion(tag) {
  const expectedVersion = tag.slice(1);

  // version.mjs check 会同时校验四个文件的版本一致性，并检查发行说明
  run("node", ["scripts/version.mjs", "check"]);

  const packageJson = run("node", [
    "-e",
    "console.log(JSON.parse(require('fs').readFileSync('package.json','utf8')).version)",
  ]);

  if (packageJson !== expectedVersion) {
    fail(
      `Tag ${tag} does not match the application version ${packageJson}.`,
    );
  }

  return expectedVersion;
}

/**
 * E-01：发行演练用的 pre-tag 候选校验。
 *
 * `preflight` 面向**本地**打 tag：它要求干净工作区、在 main 上、main 已推送。
 * 这些前提在 GitHub Actions 的 detached HEAD 里都不成立，所以不能直接复用。
 *
 * `verify-candidate` 在 Tag 尚未创建时验证「如果现在发版会用的那个版本」：
 *   1. tag 格式合法；
 *   2. 四处应用版本与 release_notes.md 一致；
 *   3. 候选版本是最近已占用稳定 Tag 的合法直接后继（含 Minor / Stable 授权）；
 *   4. 目标 Tag 尚未被占用；
 *   5. release.yml 的平台矩阵仍是 Windows x64 / macOS ARM64 / Linux x64。
 *
 * 这样非法版本会在三平台构建**之前**失败。
 */
function verifyCandidate(tag) {
  if (!TAG_RE.test(tag)) {
    fail(`Invalid tag "${tag}". Expected vX.Y.Z.`);
  }

  const expectedVersion = ensureTagMatchesApplicationVersion(tag);

  ensureReleasePlatforms();
  ensureVersionPolicy(expectedVersion, "pre-tag");

  console.log(
    `Candidate ${tag} matches the application version, the version policy ` +
      `and the release platform matrix.`,
  );
}

/**
 * Tag 事件已触发时的候选校验（release.yml 的 preflight）。
 *
 * 与 `verify-candidate` 的区别只在「候选 Tag 已存在」这一事实：
 *   - 必须确认 Tag 存在，且指向 workflow 的当前 commit；
 *   - 计算前序版本时排除候选 Tag 自身，否则它会成为自己的基准；
 *   - 仍然拒绝比候选更高的已占用 Tag（不能补发旧版本）。
 *
 * @param {string} tag 例如 v0.7.2
 * @param {string} commit workflow 当前 commit SHA
 */
function verifyTaggedCandidate(tag, commit) {
  if (!TAG_RE.test(tag)) {
    fail(`Invalid tag "${tag}". Expected vX.Y.Z.`);
  }

  if (!commit) {
    fail("Missing workflow commit SHA; cannot confirm the tag points at this build.");
  }

  const expectedVersion = ensureTagMatchesApplicationVersion(tag);

  let tagCommit;

  try {
    tagCommit = resolveTagCommit(tag);
  } catch (error) {
    fail(`Could not resolve tag ${tag}: ${error.message}`);
  }

  if (!tagCommit) {
    fail(`Tag ${tag} does not exist in the repository.`);
  }

  if (tagCommit !== commit) {
    fail(
      `Tag ${tag} points at ${tagCommit}, but this workflow runs for ${commit}.`,
    );
  }

  console.log(`Tag ${tag} points at the workflow commit ${commit}`);

  ensureReleasePlatforms();
  ensureVersionPolicy(expectedVersion, "tagged", { tagPointsAtHead: true });

  console.log(
    `Tagged candidate ${tag} matches the application version, the version policy ` +
      `and the release platform matrix.`,
  );
}

const [command, argument, ...rest] = process.argv.slice(2);

switch (command) {
  case "verify-candidate":
    if (!argument) {
      fail("Usage: node scripts/release.mjs verify-candidate vX.Y.Z");
    }

    verifyCandidate(argument);
    break;

  case "verify-tagged-candidate":
    if (!argument || !rest[0]) {
      fail(
        "Usage: node scripts/release.mjs verify-tagged-candidate vX.Y.Z <commit-sha>",
      );
    }

    verifyTaggedCandidate(argument, rest[0]);
    break;

  case "preflight":
    if (!argument) {
      fail(
        "Usage: node scripts/release.mjs preflight vX.Y.Z",
      );
    }

    preflight(argument);
    console.log(`Release preflight passed for ${argument}`);
    break;

  case "tag":
    if (!argument) {
      fail(
        "Usage: node scripts/release.mjs tag vX.Y.Z",
      );
    }

    createTag(argument);
    break;

  default:
    console.log(`
LightAlbum release manager

Usage:
  node scripts/release.mjs verify-candidate vX.Y.Z            (Tag 尚未创建：本地 / 演练)
  node scripts/release.mjs verify-tagged-candidate vX.Y.Z SHA (Tag 事件已触发)
  node scripts/release.mjs preflight vX.Y.Z
  node scripts/release.mjs tag vX.Y.Z
`);
    process.exit(command ? 1 : 0);
}
