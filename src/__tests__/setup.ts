// src/__tests__/setup.ts
/// <reference types="vitest/globals" />
import '@testing-library/jest-dom'
// Mock Tauri IPC — 测试环境中无 Tauri 运行时
vi.mock('@/services/tauriIpc', () => ({
  api: {
    photos: {
      list: vi.fn().mockResolvedValue({ items: [], nextCursor: null, total: 0 }),
      // P-02：library:changed 的路径解析；默认返回空映射（无匹配路径）
      resolvePaths: vi.fn().mockResolvedValue([]),
    },
    folders: {
      pick: vi.fn().mockResolvedValue(null),
      add: vi.fn().mockResolvedValue(undefined),
    },
  },
  ipc: vi.fn(),
}))
vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn() }))
vi.mock('@tauri-apps/api/event', () => ({ listen: vi.fn().mockResolvedValue(() => {}) }))