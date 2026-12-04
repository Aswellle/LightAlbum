import { beforeEach, describe, expect, it } from 'vitest'
import {
  notePhotoMutation,
  resetScanNotificationState,
  shouldNotifyScanComplete,
} from '@/services/scanNotifications'

describe('scanNotifications', () => {
  beforeEach(() => {
    resetScanNotificationState()
  })

  it('allows scan completion toasts during normal browsing', () => {
    expect(shouldNotifyScanComplete(1_000)).toBe(true)
  })

  it('suppresses scan completion right after a photo mutation', () => {
    notePhotoMutation(1_000)
    expect(shouldNotifyScanComplete(2_000)).toBe(false)
    expect(shouldNotifyScanComplete(10_999)).toBe(false)
  })

  it('allows scan completion again after the quiet window', () => {
    notePhotoMutation(1_000)
    expect(shouldNotifyScanComplete(11_000)).toBe(true)
  })
})
