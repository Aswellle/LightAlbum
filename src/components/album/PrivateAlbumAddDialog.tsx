/**
 * @file src/components/album/PrivateAlbumAddDialog.tsx
 * @description 右键菜单向私密相册添加照片时的密码对话框。
 *
 * 流程：输入密码 → album_verify_password 换取绑定该相册的 token →
 * album_photos_add 携带 token 完成添加。验证失败时不关闭对话框，
 * 用户可以直接重试。
 */

import { useCallback, useEffect, useRef, useState } from 'react'
import { createPortal } from 'react-dom'
import { useFocusTrap } from '@/hooks/useFocusTrap'
import { AnimatePresence, motion } from 'framer-motion'
import { useQueryClient } from '@tanstack/react-query'
import { api } from '@/services/tauriIpc'
import { toast } from '@/stores/uiStore'
import { usePrivateAlbumAddStore } from '@/stores/privateAlbumAddStore'

export function PrivateAlbumAddDialog() {
  const request = usePrivateAlbumAddStore((s) => s.request)
  const close = usePrivateAlbumAddStore((s) => s.close)
  const queryClient = useQueryClient()

  const [password, setPassword] = useState('')
  const [error, setError] = useState<string | null>(null)
  const [verifying, setVerifying] = useState(false)
  const inputRef  = useRef<HTMLInputElement>(null)
  const dialogRef = useRef<HTMLDivElement>(null)

  // A-01：焦点陷阱。request 为空时不渲染对话框，open 传 Boolean(request)。
  useFocusTrap(request != null, dialogRef)

  // 每个请求都是独立的一次解锁；切换相册时清空上一次的输入与错误。
  useEffect(() => {
    setPassword('')
    setError(null)
    setVerifying(false)
    if (!request) return
    const timer = setTimeout(() => inputRef.current?.focus(), 50)
    return () => clearTimeout(timer)
  }, [request])

  useEffect(() => {
    if (!request) return
    const handler = (e: KeyboardEvent) => {
      if (e.key === 'Escape' && !verifying) close(request)
    }
    window.addEventListener('keydown', handler)
    return () => window.removeEventListener('keydown', handler)
  }, [request, verifying, close])

  const handleSubmit = useCallback(async () => {
    if (!request || verifying || password.length === 0) return
    setVerifying(true)
    setError(null)

    let token: string | null = null
    try {
      token = await api.albums.verifyPassword(request.albumId, password)
    } catch {
      setError('验证失败，请重试')
      setVerifying(false)
      return
    }
    if (!token) {
      setPassword('')
      setError('密码错误')
      setVerifying(false)
      inputRef.current?.focus()
      return
    }

    try {
      await api.albums.addPhotos(request.albumId, request.photoIds, token)
      toast.success(
        `已将 ${request.photoIds.length} 张照片加入私密相册「${request.albumName}」`,
      )
      queryClient.invalidateQueries({ queryKey: ['photos'] })
      queryClient.invalidateQueries({ queryKey: ['album', request.albumId] })
      queryClient.invalidateQueries({ queryKey: ['albums'] })
      queryClient.invalidateQueries({ queryKey: ['albums-all'] })
      queryClient.invalidateQueries({ queryKey: ['stats'] })
      queryClient.invalidateQueries({ queryKey: ['folders'] })
      queryClient.invalidateQueries({ queryKey: ['tag-photos'], refetchType: 'active' })
      // 照片加入私密相册后会从常规视图隐藏，必须整批重取。
      queryClient.resetQueries({ queryKey: ['photos'] })
      close(request)
    } catch {
      setPassword('')
      setError('会话已过期，请重新输入密码')
      inputRef.current?.focus()
    } finally {
      setVerifying(false)
    }
  }, [request, verifying, password, queryClient, close])

  if (typeof document === 'undefined') return null

  return createPortal(
    <AnimatePresence>
      {request && (
        <motion.div
          key="private-album-add"
          ref={dialogRef}
          className="fixed inset-0 flex items-center justify-center"
          role="dialog"
          aria-modal="true"
          aria-label={`解锁私密相册「${request.albumName}」`}
          initial={{ opacity: 0 }}
          animate={{ opacity: 1 }}
          exit={{ opacity: 0 }}
          transition={{ duration: 0.15 }}
          style={{
            zIndex: 'var(--la-z-modal)' as unknown as number,
            backgroundColor: 'rgba(0,0,0,0.55)',
          }}
        >
          <motion.div
            initial={{ opacity: 0, scale: 0.95, y: 8 }}
            animate={{ opacity: 1, scale: 1, y: 0 }}
            exit={{ opacity: 0, scale: 0.95, y: 8 }}
            transition={{ duration: 0.18, ease: [0.2, 0, 0, 1] }}
            style={{
              width: '320px',
              backgroundColor: 'var(--la-bg-raised)',
              borderRadius: 'var(--la-radius-lg)',
              border: '1px solid var(--la-border)',
              boxShadow: 'var(--la-shadow-overlay)',
              padding: '20px',
            }}
            onClick={(e) => e.stopPropagation()}
          >
            <h2
              style={{
                fontSize: 'var(--la-text-base)',
                fontWeight: 'var(--la-weight-semibold)',
                color: 'var(--la-text-primary)',
                marginBottom: '6px',
              }}
            >
              解锁私密相册
            </h2>
            <p
              style={{
                fontSize: 'var(--la-text-sm)',
                color: 'var(--la-text-secondary)',
                marginBottom: '14px',
              }}
            >
              将 {request.photoIds.length} 张照片加入「{request.albumName}」，请输入密码。
            </p>

            <input
              ref={inputRef}
              type="password"
              value={password}
              onChange={(e) => {
                setPassword(e.target.value)
                setError(null)
              }}
              onKeyDown={(e) => {
                if (e.key === 'Enter') {
                  e.preventDefault()
                  void handleSubmit()
                }
              }}
              placeholder="输入相册密码"
              aria-label="私密相册密码"
              aria-invalid={error ? true : undefined}
              autoComplete="current-password"
              disabled={verifying}
              style={{
                width: '100%',
                height: '36px',
                padding: '0 10px',
                fontSize: 'var(--la-text-sm)',
                backgroundColor: 'var(--la-bg-overlay)',
                border: `1px solid ${error ? 'var(--la-danger)' : 'var(--la-border)'}`,
                borderRadius: 'var(--la-radius-md)',
                color: 'var(--la-text-primary)',
                boxSizing: 'border-box',
              }}
            />

            {error && (
              <div
                role="alert"
                style={{
                  fontSize: 'var(--la-text-xs)',
                  color: 'var(--la-danger-text)',
                  marginTop: '8px',
                }}
              >
                {error}
              </div>
            )}

            <div
              style={{
                display: 'flex',
                justifyContent: 'flex-end',
                gap: '8px',
                marginTop: '16px',
              }}
            >
              <button
                type="button"
                onClick={() => close(request)}
                disabled={verifying}
                style={{
                  padding: '6px 14px',
                  borderRadius: 'var(--la-radius-md)',
                  fontSize: 'var(--la-text-sm)',
                  fontWeight: 'var(--la-weight-medium)',
                  color: 'var(--la-text-secondary)',
                  backgroundColor: 'transparent',
                  border: '1px solid var(--la-border)',
                  cursor: verifying ? 'not-allowed' : 'default',
                }}
              >
                取消
              </button>
              <button
                type="button"
                onClick={() => void handleSubmit()}
                disabled={verifying || password.length === 0}
                style={{
                  padding: '6px 14px',
                  borderRadius: 'var(--la-radius-md)',
                  fontSize: 'var(--la-text-sm)',
                  fontWeight: 'var(--la-weight-medium)',
                  border: 'none',
                  backgroundColor:
                    verifying || password.length === 0
                      ? 'var(--la-fill-disabled)'
                      : 'var(--la-accent-fill)',
                  color:
                    verifying || password.length === 0
                      ? 'var(--la-text-disabled)'
                      : 'var(--la-text-on-accent)',
                  cursor:
                    verifying || password.length === 0 ? 'not-allowed' : 'default',
                }}
              >
                {verifying ? '验证中…' : '解锁并加入'}
              </button>
            </div>
          </motion.div>
        </motion.div>
      )}
    </AnimatePresence>,
    document.body,
  )
}
