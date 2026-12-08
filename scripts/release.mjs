import { execFileSync } from "node:child_process";
import fs from "node:fs";
import process from "node:process";
import {
  checkReleasePlatforms,
  PLATFORM_SUMMARY,
} from "./release-platforms.mjs";
import { checkReleaseNotesFormat } from "./release-notes.mjs";

const NOTES_FILE = "release_notes.md";

const TAG_RE = /^v(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)$/;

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

function version() {
  return run("node", ["scripts/version.mjs", "check"]);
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

/**
 * E-01：CI 演练用的候选 Tag 校验。
 *
 * `preflight` 面向**本地**打 tag：它要求干净工作区、在 main 上、main 已推送、
 * tag 尚不存在。这些前提在 GitHub Actions 的 detached HEAD 里都不成立
 * （工作区有构建产物、没有本地分支、tag 可能已存在），所以不能直接复用。
 *
 * `verify-candidate` 只做真正与「这个 tag 指向的提交能不能发版」相关的检查：
 *   1. tag 格式合法；
 *   2. tag 版本号 == package.json / tauri.conf.json / Cargo.toml / Cargo.lock
 *      四者一致的版本（由 version.mjs check 保证四者一致）；
 *   3. release_notes.md 中的版本号与之一致；
 *   4. release.yml 的平台矩阵仍然是 Windows x64 / macOS ARM64 / Linux x64。
 *
 * 这样错误 Tag 会在三平台构建**之前**失败，而不是等三个平台都编译完
 * 才发现版本不匹配。
 */
function verifyCandidate(tag) {
  if (!TAG_RE.test(tag)) {
    fail(`Invalid tag "${tag}". Expected vX.Y.Z.`);
  }

  const expectedVersion = tag.slice(1);

  // version.mjs check 会同时校验四个文件的版本一致性，并检查发行说明
  run("node", ["scripts/version.mjs", "check"]);

  const packageJson = run("node", [
    "-e",
    "console.log(JSON.parse(require('fs').readFileSync('package.json','utf8')).version)",
  ]);

  if (packageJson !== expectedVersion) {
    fail(
      `Candidate tag ${tag} does not match the application version ${packageJson}.`,
    );
  }

  ensureReleasePlatforms();

  console.log(
    `Candidate ${tag} matches the application version and release platform matrix.`,
  );
}

const [command, argument] = process.argv.slice(2);

switch (command) {
  case "verify-candidate":
    if (!argument) {
      fail("Usage: node scripts/release.mjs verify-candidate vX.Y.Z");
    }

    verifyCandidate(argument);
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
  node scripts/release.mjs verify-candidate vX.Y.Z   (CI 演练用)
  node scripts/release.mjs preflight vX.Y.Z
  node scripts/release.mjs tag vX.Y.Z
`);
    process.exit(command ? 1 : 0);
}
