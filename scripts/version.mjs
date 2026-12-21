import fs from "node:fs";
import path from "node:path";
import process from "node:process";
import {
  rewriteReleaseNotes,
  checkReleaseNotes,
} from "./release-notes.mjs";
import { readPolicyConfig } from "./policy-config.mjs";
import {
  isShallowRepository,
  listLocalStableTags,
  tagExists,
} from "./git-tags.mjs";
import { evaluateCandidateVersion } from "./release-policy.mjs";
import {
  BUMP_KINDS,
  DEFAULT_BUMP,
  VersionPolicyError,
  computeNextVersion,
  latestStableVersion,
  parseStableVersion,
} from "./version-policy.mjs";

const ROOT = process.cwd();

const FILES = {
  packageJson: path.join(ROOT, "package.json"),
  tauriConfig: path.join(ROOT, "src-tauri", "tauri.conf.json"),
  cargoToml: path.join(ROOT, "src-tauri", "Cargo.toml"),
  cargoLock: path.join(ROOT, "src-tauri", "Cargo.lock"),
};

const POLICY_FILE = path.join(ROOT, "version-policy.json");

/** 发行说明（GitHub Release 正文的唯一来源） */
const NOTES_FILE = path.join(ROOT, "release_notes.md");

const FETCH_HINT =
  "Run `git fetch origin --tags --prune` so the release tag history is complete.";

function fail(message) {
  console.error(`\nERROR: ${message}\n`);
  process.exit(1);
}

function read(file) {
  return fs.readFileSync(file, "utf8");
}

function write(file, content) {
  fs.writeFileSync(file, content, "utf8");
}

function loadPackageVersion() {
  const data = JSON.parse(read(FILES.packageJson));
  return data.version;
}

/*
 * 下面三个函数只计算「更新后的文件内容」，不写盘。
 * 写盘统一在 setVersion 末尾进行：任何一处解析失败都不会留下
 * 四个文件只改了一半的状态。
 */

function renderJsonVersion(file, version) {
  const data = JSON.parse(read(file));

  data.version = version;

  return `${JSON.stringify(data, null, 2)}\n`;
}

function renderCargoTomlVersion(version) {
  const source = read(FILES.cargoToml);

  const updated = source.replace(
    /(\[package\][\s\S]*?^version\s*=\s*")[^"]+(")/m,
    `$1${version}$2`,
  );

  if (updated === source) {
    fail("Could not find [package].version in src-tauri/Cargo.toml");
  }

  return updated;
}

function renderCargoLockVersion(version) {
  const source = read(FILES.cargoLock);

  const updated = source.replace(
    /(\[\[package\]\]\nname = "light-album"\nversion = ")[^"]+(")/m,
    `$1${version}$2`,
  );

  if (updated === source) {
    fail(
      'Could not find package "light-album" in src-tauri/Cargo.lock',
    );
  }

  return updated;
}

function assertVersion(version) {
  try {
    parseStableVersion(version);
  } catch (error) {
    fail(error.message);
  }
}

/**
 * 只校验四处版本声明与发行说明的一致性。
 *
 * 不读取 Git Tag 历史：它同时承担普通 CI 的四文件一致性检查，
 * 而 PR checkout 不一定有完整 Tag。版本政策由 `policy-check`、
 * `release.mjs preflight` 与发行工作流负责。
 */
function checkVersions() {
  const packageVersion = loadPackageVersion();

  const tauriVersion =
    JSON.parse(read(FILES.tauriConfig)).version;

  const cargoSource = read(FILES.cargoToml);
  const cargoMatch = cargoSource.match(
    /\[package\][\s\S]*?^version\s*=\s*"([^"]+)"/m,
  );

  if (!cargoMatch) {
    fail("Could not read Cargo.toml package version.");
  }

  const cargoVersion = cargoMatch[1];

  const lockSource = read(FILES.cargoLock);
  const lockMatch = lockSource.match(
    /\[\[package\]\]\nname = "light-album"\nversion = "([^"]+)"/m,
  );

  if (!lockMatch) {
    fail("Could not read LightAlbum Cargo.lock version.");
  }

  const lockVersion = lockMatch[1];

  const versions = {
    "package.json": packageVersion,
    "tauri.conf.json": tauriVersion,
    "Cargo.toml": cargoVersion,
    "Cargo.lock": lockVersion,
  };

  for (const [name, version] of Object.entries(versions)) {
    assertVersion(version);
    console.log(`${name}: ${version}`);
  }

  const uniqueVersions = new Set(Object.values(versions));

  if (uniqueVersions.size !== 1) {
    fail(
      `Version mismatch detected:\n${JSON.stringify(
        versions,
        null,
        2,
      )}`,
    );
  }

  checkReleaseNotesVersion(packageVersion);

  console.log(`\nVersion check passed: ${packageVersion}`);

  return packageVersion;
}

/**
 * 计算同步版本号后的发行说明内容（标题 + 下载文件名），不写盘。
 * 文件缺失或无需改动时返回 null：release_notes.md 由人工维护正文，
 * 但其中的版本号不该手改。
 */
function renderReleaseNotes(version) {
  if (!fs.existsSync(NOTES_FILE)) return null;

  const source = read(NOTES_FILE);
  const updated = rewriteReleaseNotes(source, version);

  return updated === source ? null : updated;
}

/** 发行说明的版本号必须与四文件一致，否则发版会把上一版的文件名发出去 */
function checkReleaseNotesVersion(version) {
  if (!fs.existsSync(NOTES_FILE)) return;

  const result = checkReleaseNotes(read(NOTES_FILE), version);

  if (!result.ok) {
    fail(
      `release_notes.md references ${result.found.join(", ")}, expected ${version}.\n` +
        `Run: node scripts/version.mjs set ${version}`,
    );
  }
}

/**
 * 读取 Tag 历史与授权配置，并判定候选版本是否合法。
 *
 * 浅克隆、无 Tag、配置损坏、无法确定基准版本都会失败（fail closed），
 * 不会退回到「按 package.json 猜一个」。
 */
function evaluateCandidate(candidateVersion, mode = "pre-tag") {
  if (isShallowRepository()) {
    fail(
      "This repository is a shallow clone, so release tag history is incomplete.\n" +
        "Run `git fetch --unshallow --tags` before versioning.",
    );
  }

  let stableTags;
  let policy;

  try {
    stableTags = listLocalStableTags();
    policy = readPolicyConfig(POLICY_FILE);
  } catch (error) {
    fail(error.message);
  }

  try {
    return evaluateCandidateVersion({
      mode,
      candidateVersion,
      stableTags,
      candidateTagExists: tagExists(`v${candidateVersion}`),
      approvedTransitions: policy.approvedTransitions,
    });
  } catch (error) {
    if (error instanceof VersionPolicyError) {
      fail(`${error.message}\n\n${FETCH_HINT}`);
    }

    throw error;
  }
}

/**
 * 把四处版本声明与 release_notes.md 同步到指定版本。
 *
 * 所有读取、解析与政策校验都在第一次写入之前完成：政策不通过时
 * 不会留下部分文件已更新的状态。
 */
function setVersion(version, { checkPolicy = true } = {}) {
  assertVersion(version);

  const current = loadPackageVersion();

  if (checkPolicy && (version !== current || !tagExists(`v${version}`))) {
    // 即使 version 等于 package.json 当前值也要校验：package.json 可能被手工
    // 改成了非法候选版本。只有已经存在同名 tag 的已发布版本允许按当前值重同步。
    const decision = evaluateCandidate(version);

    console.log(
      `Policy: ${decision.fromVersion} -> ${version} (${decision.kind})`,
    );

    if (decision.authorization) {
      console.log(
        `Authorization: ${decision.authorization.milestone} ` +
          `(${decision.authorization.approvalRef})`,
      );
    }
  } else if (version === current) {
    console.log(`Policy: ${version} is already the current candidate version`);
  }

  const rendered = {
    [FILES.packageJson]: renderJsonVersion(FILES.packageJson, version),
    [FILES.tauriConfig]: renderJsonVersion(FILES.tauriConfig, version),
    [FILES.cargoToml]: renderCargoTomlVersion(version),
    [FILES.cargoLock]: renderCargoLockVersion(version),
  };

  const notes = renderReleaseNotes(version);

  for (const [file, content] of Object.entries(rendered)) {
    write(file, content);
  }

  if (notes !== null) {
    write(NOTES_FILE, notes);
    console.log(`release_notes.md: ${version}`);
  }

  checkVersions();

  console.log(`\nVersion set to ${version}`);
}

/**
 * 从最近的已占用稳定 Tag 推导下一个版本。
 *
 * 不使用 `package.json` 当前值作基准：如果 package.json 已经是尚未打
 * Tag 的候选版本，再 bump 一次不应该把它推成下一个号。
 */
function bumpVersion(kind = DEFAULT_BUMP) {
  if (!BUMP_KINDS.includes(kind)) {
    fail(`Unknown bump type "${kind}". Use ${BUMP_KINDS.join(", ")}.`);
  }

  let latest;

  try {
    if (isShallowRepository()) {
      fail(
        "This repository is a shallow clone, so release tag history is incomplete.\n" +
          "Run `git fetch --unshallow --tags` before versioning.",
      );
    }

    latest = latestStableVersion(listLocalStableTags());
  } catch (error) {
    if (error instanceof VersionPolicyError) {
      fail(`${error.message}\n\n${FETCH_HINT}`);
    }

    throw error;
  }

  const target = computeNextVersion(latest, kind);
  const current = loadPackageVersion();

  if (current === target) {
    console.log(`v${latest} -> ${target} (${kind}) is already the current candidate.`);
    console.log("Nothing to do; run `pnpm version:check` to verify the four files.");
    return;
  }

  console.log(`v${latest} -> ${target} (${kind})`);
  console.log(`  Baseline: the highest occupied stable tag (v${latest})`);
  console.log(`  Current package.json version: ${current}`);

  setVersion(target);
}

/**
 * 只校验 version-policy.json 的结构，不读取 Tag 历史。
 *
 * 供普通 CI 使用：PR 的浅克隆没有完整 Tag，但仍应确保授权账本格式正确。
 */
function policyConfigCheck() {
  let policy;

  try {
    policy = readPolicyConfig(POLICY_FILE);
  } catch (error) {
    fail(error.message);
  }

  console.log(
    `version-policy.json: schemaVersion ${policy.schemaVersion}, ` +
      `${policy.approvedTransitions.length} approved transition(s)`,
  );
}

/** 独立检查当前候选版本（package.json）是否符合版本政策 */
function policyCheck() {
  const candidate = loadPackageVersion();

  assertVersion(candidate);

  // package.json 等于一个已占用的 Tag，说明还没开始下一次发行：
  // 没有候选版本，也就没有可违反的规则。这不是放行，而是「无事可做」。
  if (tagExists(`v${candidate}`)) {
    console.log(
      `No pending candidate: v${candidate} is already a released tag.\n` +
        "Run `pnpm version:bump` to derive the next version before releasing.",
    );
    return;
  }

  const decision = evaluateCandidate(candidate);

  console.log(
    `Policy check passed: ${decision.fromVersion} -> ${candidate} (${decision.kind})`,
  );

  if (decision.authorization) {
    console.log(
      `Authorization: ${decision.authorization.milestone} ` +
        `(${decision.authorization.approvalRef}, approved by ` +
        `${decision.authorization.approvedBy} on ${decision.authorization.approvedAt})`,
    );
  }
}

function printUsage() {
  console.log(`
LightAlbum version manager

Usage:
  node scripts/version.mjs check                 # 四处版本 + 发行说明一致性
  node scripts/version.mjs policy-check          # 当前候选版本的递增政策
  node scripts/version.mjs policy-config-check   # 仅校验 version-policy.json 结构
  node scripts/version.mjs bump [kind]           # 从最近的 Tag 推导下一个版本
  node scripts/version.mjs set X.Y.Z             # 同步到指定候选版本（同样受政策约束）

Bump policy:
  patch  0.x 的常规发行：新功能、修复、体验、性能、安全、重构、依赖升级。
  minor  仅用于 version-policy.json 中精确授权的产品里程碑。
  major  0.x -> 1.0.0 需要 kind: "stable" 的精确授权；1.x 起按严格 SemVer。

所有会写入版本文件的命令都要求完整 Tag 历史：
  git fetch origin --tags --prune
`);
}

const [command, argument] = process.argv.slice(2);

switch (command) {
  case "check":
    checkVersions();
    break;

  case "policy-check":
    policyCheck();
    break;

  case "policy-config-check":
    policyConfigCheck();
    break;

  case "set":
    if (!argument) {
      fail("Usage: node scripts/version.mjs set X.Y.Z");
    }

    setVersion(argument);
    break;

  case "bump":
    bumpVersion(argument ?? DEFAULT_BUMP);
    break;

  default:
    printUsage();
    process.exit(command ? 1 : 0);
}
