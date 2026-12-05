/**
 * @file src/components/album/privatePassword.ts
 * @description 私密相册密码规则（与 Rust `album_create_private` 保持一致）。
 *
 * 后端要求：至少 8 位，且只允许 ASCII 字母或数字。前端在创建向导中
 * 先做同样的校验，避免用户输完两次密码才收到 INVALID_PARAMS。
 */

export const PRIVATE_PASSWORD_MIN_LENGTH = 8

/** 返回面向用户的错误文案；合法时返回 null。 */
export function validatePrivatePassword(password: string): string | null {
  if (password.length < PRIVATE_PASSWORD_MIN_LENGTH) {
    return `密码至少需要 ${PRIVATE_PASSWORD_MIN_LENGTH} 位`
  }
  if (!/^[A-Za-z0-9]+$/.test(password)) {
    return '密码只能包含字母和数字'
  }
  return null
}
