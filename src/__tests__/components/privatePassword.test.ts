import { describe, expect, it } from 'vitest'
import {
  PRIVATE_PASSWORD_MIN_LENGTH,
  validatePrivatePassword,
} from '@/components/album/privatePassword'

describe('validatePrivatePassword', () => {
  it('rejects passwords shorter than 8 characters', () => {
    expect(validatePrivatePassword('')).toBe(`密码至少需要 ${PRIVATE_PASSWORD_MIN_LENGTH} 位`)
    expect(validatePrivatePassword('Abc1234')).toBe(`密码至少需要 ${PRIVATE_PASSWORD_MIN_LENGTH} 位`)
  })

  it('rejects non-alphanumeric characters', () => {
    expect(validatePrivatePassword('bad-pass')).toBe('密码只能包含字母和数字')
    expect(validatePrivatePassword('pass word')).toBe('密码只能包含字母和数字')
  })

  it('accepts 8+ ASCII alphanumeric characters', () => {
    expect(validatePrivatePassword('Abcd1234')).toBeNull()
    expect(validatePrivatePassword('Str0ngPass')).toBeNull()
    expect(validatePrivatePassword('abcdefgh')).toBeNull()
  })
})
