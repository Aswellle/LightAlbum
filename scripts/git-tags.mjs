/**
 * @file scripts/git-tags.mjs
 * @description 读取稳定发行 Tag 的最小 Git 封装
 *
 * 只负责「把 Git 事实读出来」，不做任何政策判断。判断逻辑在
 * scripts/version-policy.mjs 与 scripts/release-policy.mjs，便于单元测试。
 */

import { execFileSync } from "node:child_process";

function git(args) {
  return execFileSync("git", args, {
    encoding: "utf8",
    stdio: ["ignore", "pipe", "pipe"],
  }).trim();
}

/** 仓库是否为浅克隆（浅克隆的 Tag 历史不完整） */
export function isShallowRepository() {
  try {
    return git(["rev-parse", "--is-shallow-repository"]) === "true";
  } catch {
    return false;
  }
}

/** 本地所有匹配 v*.*.* 的 Tag（未过滤格式，由政策模块过滤） */
export function listLocalStableTags() {
  const output = git(["tag", "--list", "v*.*.*"]);

  return output ? output.split("\n").filter(Boolean) : [];
}

/** Tag 是否存在于本地 */
export function tagExists(tag) {
  return git(["tag", "--list", tag]) === tag;
}

/** Tag 指向的 commit SHA；不存在时返回 null */
export function resolveTagCommit(tag) {
  try {
    return git(["rev-list", "-n", "1", tag]);
  } catch {
    return null;
  }
}
