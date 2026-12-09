/**
 * @file scripts/policy-config.mjs
 * @description 读取并校验仓库根目录的 version-policy.json
 *
 * 读取失败、JSON 解析失败、schema 校验失败一律抛出 VersionPolicyError，
 * 由调用方决定如何退出。缺失文件不是「空配置」——它会阻断需要授权的操作。
 */

import fs from "node:fs";
import {
  VersionPolicyError,
  validatePolicyConfig,
} from "./version-policy.mjs";

/**
 * @param {string} filePath
 * @returns {{ schemaVersion: number, approvedTransitions: ReadonlyArray<object> }}
 */
export function readPolicyConfig(filePath) {
  let raw;

  try {
    raw = fs.readFileSync(filePath, "utf8");
  } catch (error) {
    if (error.code === "ENOENT") {
      throw new VersionPolicyError(
        `version-policy.json is missing at ${filePath}. ` +
          "It must exist at the repository root.",
      );
    }

    throw error;
  }

  let parsed;

  try {
    parsed = JSON.parse(raw);
  } catch (error) {
    throw new VersionPolicyError(
      `version-policy.json is not valid JSON: ${error.message}`,
    );
  }

  return validatePolicyConfig(parsed);
}
