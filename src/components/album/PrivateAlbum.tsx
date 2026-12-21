/**
 * @file src/components/album/PrivateAlbum.tsx
 * @description 私密相册 — 密码锁屏 + 创建向导。
 *
 * v4：密码输入改为普通文本密码框，与后端 `album_create_private` 的
 *     「至少 8 位 ASCII 字母或数字」规则一致。旧的 6 格数字 PIN 只能
 *     输入数字，创建请求必然被 INVALID_PARAMS 拒绝，也无法解锁用
 *     字母数字密码创建的相册。
 *
 * 继承修复：
 *   - 遮罩点击不关闭向导（退出保护）
 *   - albumId 变化时重置 attempts / cooldown / 输入内容
 */

import {
  useState,
  useRef,
  useEffect,
  useCallback,
  memo,
} from 'react'
import { motion, AnimatePresence } from 'framer-motion'
import { createPortal } from 'react-dom'
import { useMutation, useQueryClient } from '@tanstack/react-query'
import { api } from '@/services/tauriIpc'
import { Icon } from '@/components/common/Icon'
import { PhotoGrid } from '@/components/grid/PhotoGrid'
import { AlbumContext } from '@/components/album/AlbumView'
import { validatePrivatePassword } from '@/components/album/privatePassword'
import { usePrivateSessionStore } from '@/stores/privateSessionStore'
import { usePreviewController } from '@/features/library/preview/PreviewController'
import { useUiStore, selectCurrentView } from '@/stores/uiStore'
import { toast } from '@/stores/uiStore'
import { isIpcError } from '@/types/ipc'
import { locale } from '@/locales'
import { getThumbnailScheduler } from '@/services/thumbnail/ThumbnailScheduler'
import { useFocusTrap } from '@/hooks/useFocusTrap'

// ─────────────────────────────────────────────────────────
//  PasswordField — 私密相册密码输入（替代旧的 6 位数字 PIN）
// ─────────────────────────────────────────────────────────
//
// 后端 `album_create_private` / `album_set_private` 要求至少 8 位
// ASCII 字母或数字；旧的 6 格 PIN 组件无法输入字母，导致创建/解锁
// 请求必然被 INVALID_PARAMS 拒绝。这里统一改为普通密码输入框。

interface PasswordFieldProps {
  value:        string
  onChange:     (value: string) => void
  onSubmit?:    () => void
  ariaLabel:    string
  placeholder?: string
  autoFocus?:   boolean
  autoComplete?: 'current-password' | 'new-password'
  disabled?:    boolean
  hasError?:    boolean
  inputRef?:    React.RefObject<HTMLInputElement | null>
}

function PasswordField({
  value, onChange, onSubmit, ariaLabel, placeholder,
  autoFocus, autoComplete = 'current-password', disabled, hasError, inputRef,
}: PasswordFieldProps) {
  return (
    <input
      ref={inputRef}
      type="password"
      value={value}
      onChange={(e) => onChange(e.target.value)}
      onKeyDown={(e) => {
        if (e.key === 'Enter') {
          e.preventDefault()
          onSubmit?.()
        }
      }}
      placeholder={placeholder}
      aria-label={ariaLabel}
      aria-invalid={hasError || undefined}
      autoFocus={autoFocus}
      autoComplete={autoComplete}
      disabled={disabled}
      style={{
        width: '100%',
        maxWidth: '320px',
        height: '46px',
        padding: '0 14px',
        borderRadius: 'var(--la-radius-md)',
        backgroundColor: 'var(--la-bg-overlay)',
        border: `1.5px solid ${hasError ? 'var(--la-danger)' : 'var(--la-border)'}`,
        color: 'var(--la-text-primary)',
        fontSize: 'var(--la-text-sm)',
        boxSizing: 'border-box',
        textAlign: 'center',
        letterSpacing: '0.08em',
        transition: 'border-color 150ms ease',
      }}
      onFocus={(e) => {
        if (!hasError) e.currentTarget.style.borderColor = 'var(--la-accent)'
      }}
      onBlur={(e) => {
        e.currentTarget.style.borderColor = hasError ? 'var(--la-danger)' : 'var(--la-border)'
      }}
    />
  )
}

// ─────────────────────────────────────────────────────────
//  PasswordLockScreen — 锁屏界面
// ─────────────────────────────────────────────────────────

interface PasswordLockScreenProps {
  albumId:   string
  albumName: string
  onUnlock:  (token: string) => void  // SEC-H3: carries HMAC token on success
  onBack:    () => void
}

export const PasswordLockScreen = memo(function PasswordLockScreen({
  albumId, albumName, onUnlock, onBack,
}: PasswordLockScreenProps) {
  const [password, setPassword] = useState('')
  const [shake, setShake]       = useState(false)
  const [hasError, setHasError] = useState(false)
  const [errorMsg, setErrorMsg] = useState<string | null>(null)
  const [attempts, setAttempts] = useState(0)
  const [cooldown, setCooldown] = useState(0)
  const [verifying, setVerifying] = useState(false)
  const inputRef = useRef<HTMLInputElement>(null)

  useEffect(() => {
    if (cooldown <= 0) return
    const id = setInterval(() => {
      setCooldown((c) => {
        if (c <= 1) { clearInterval(id); setAttempts(0); return 0 }
        return c - 1
      })
    }, 1000)
    return () => clearInterval(id)
  }, [cooldown])

  // albumId 变化时（React 复用组件实例切换相册），重置所有状态，
  // 防止 A 相册的 attempts/cooldown 残留影响 B 相册的解锁流程。
  useEffect(() => {
    setPassword('')
    setHasError(false)
    setShake(false)
    setErrorMsg(null)
    setAttempts(0)
    setCooldown(0)
    setVerifying(false)
    const id = window.setTimeout(() => inputRef.current?.focus(), 80)
    return () => window.clearTimeout(id)
  }, [albumId])

  const handleSubmit = useCallback(async () => {
    if (verifying || cooldown > 0 || password.length === 0) return
    const candidate = password
    setVerifying(true)
    setErrorMsg(null)
    try {
      // SEC-H3: verifyPassword returns an HMAC token string on success, null on failure
      const token = await api.albums.verifyPassword(albumId, candidate)
      if (token) {
        setPassword('')
        onUnlock(token)
      } else {
        const newAttempts = attempts + 1
        setAttempts(newAttempts)
        setHasError(true)
        setShake(true)
        setPassword('')
        if (newAttempts >= 3) {
          setCooldown(10)
          setErrorMsg('连续错误次数过多，请等待冷却')
        } else {
          setErrorMsg(`密码错误，还剩 ${3 - newAttempts} 次机会`)
        }
        window.setTimeout(() => {
          setHasError(false)
          setShake(false)
          inputRef.current?.focus()
        }, 500)
      }
    } catch (err) {
      if (isIpcError(err) && err.code === 'TOO_MANY_ATTEMPTS') {
        setErrorMsg(locale.errors.TOO_MANY_ATTEMPTS)
        setCooldown(10)
      } else {
        setErrorMsg('验证失败，请重试')
      }
      inputRef.current?.focus()
    } finally {
      setVerifying(false)
    }
  }, [albumId, attempts, cooldown, onUnlock, password, verifying])

  const isCooling = cooldown > 0

  return (
    <div style={{
      height:          '100%',
      display:         'flex',
      flexDirection:   'column',
      alignItems:      'center',
      justifyContent:  'center',
      backgroundColor: 'var(--la-bg-app)',
      position:        'relative',
      userSelect:      'none',
      overflow:        'hidden',
    }}>
      <button
        onClick={onBack}
        style={{
          position: 'absolute', top: '20px', left: '20px',
          display: 'flex', alignItems: 'center', gap: '4px',
          padding: '6px 12px 6px 8px', borderRadius: 'var(--la-radius-md)',
          backgroundColor: 'transparent', border: 'none',
          color: 'var(--la-accent-text)', fontSize: 'var(--la-text-sm)',
          fontWeight: 'var(--la-weight-medium)',
          cursor: 'default', transition: 'background-color 100ms ease',
        }}
        onMouseEnter={(e) => { e.currentTarget.style.backgroundColor = 'var(--la-bg-hover)' }}
        onMouseLeave={(e) => { e.currentTarget.style.backgroundColor = 'transparent' }}
      >
        <Icon name="chevron-left" size={16} strokeWidth={2} />
        <span>返回</span>
      </button>

      <motion.div
        initial={{ scale: 0.8, opacity: 0 }}
        animate={{ scale: 1, opacity: 1 }}
        transition={{ type: 'spring', stiffness: 400, damping: 28, delay: 0.05 }}
        style={{
          width: '80px', height: '80px', borderRadius: '22px',
          background: isCooling ? 'var(--la-bg-overlay)' : 'linear-gradient(145deg, var(--la-accent-fill) 0%, var(--la-accent-fill-pressed) 100%)',
          display: 'flex', alignItems: 'center', justifyContent: 'center',
          marginBottom: '28px',
          boxShadow: isCooling ? 'none' : '0 12px 32px rgba(10,132,255,0.35)',
          transition: 'all 300ms ease',
        }}
      >
        <Icon
          name={isCooling ? 'x-circle' : 'lock'}
          size={36}
          color={isCooling ? 'var(--la-text-secondary)' : 'var(--la-text-on-accent)'}
        />
      </motion.div>

      <h1 style={{
        fontSize: 'var(--la-text-xl)', fontWeight: 'var(--la-weight-semibold)',
        color: 'var(--la-text-primary)', margin: '0 0 8px', textAlign: 'center',
        maxWidth: '300px', overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap',
      }}>
        {albumName}
      </h1>

      <p style={{
        fontSize: 'var(--la-text-sm)', color: 'var(--la-text-secondary)',
        margin: '0 0 24px', textAlign: 'center', lineHeight: '1.4',
      }}>
        {isCooling ? `尝试次数过多，请等待 ${cooldown} 秒` : verifying ? '验证中…' : '输入相册密码'}
      </p>

      <form
        onSubmit={(e) => { e.preventDefault(); void handleSubmit() }}
        style={{ width: '100%', maxWidth: '320px', display: 'flex', flexDirection: 'column', alignItems: 'center', gap: '12px' }}
      >
        <motion.div
          animate={shake ? { x: [-8, 8, -6, 6, -4, 4, 0] } : { x: 0 }}
          transition={{ duration: 0.4, ease: 'easeOut' }}
          style={{ width: '100%' }}
        >
          <PasswordField
            value={password}
            onChange={setPassword}
            onSubmit={() => { void handleSubmit() }}
            ariaLabel="相册密码"
            placeholder="请输入密码"
            autoFocus
            autoComplete="current-password"
            disabled={verifying || isCooling}
            hasError={hasError}
            inputRef={inputRef}
          />
        </motion.div>

        <button
          type="submit"
          disabled={verifying || isCooling || password.length === 0}
          style={{
            width: '100%', height: '42px', borderRadius: 'var(--la-radius-md)',
            border: 'none',
            backgroundColor: verifying || isCooling || password.length === 0
              ? 'var(--la-fill-disabled)'
              : 'var(--la-accent-fill)',
            color: verifying || isCooling || password.length === 0
              ? 'var(--la-text-disabled)'
              : 'var(--la-text-on-accent)',
            fontSize: 'var(--la-text-sm)', fontWeight: 'var(--la-weight-medium)',
            cursor: verifying || isCooling || password.length === 0 ? 'not-allowed' : 'default',
            transition: 'background-color 120ms ease',
          }}
        >
          {verifying ? '验证中…' : '解锁'}
        </button>
      </form>

      <div style={{ height: '32px', marginTop: '16px', display: 'flex', alignItems: 'center' }}>
        <AnimatePresence mode="wait">
          {errorMsg && (
            <motion.p
              key={errorMsg}
              initial={{ opacity: 0, y: 4 }} animate={{ opacity: 1, y: 0 }} exit={{ opacity: 0 }}
              transition={{ duration: 0.2 }}
              style={{
                fontSize: 'var(--la-text-sm)',
                color: isCooling ? 'var(--la-text-secondary)' : 'var(--la-danger-text)',
                textAlign: 'center', margin: 0,
              }}
            >
              {errorMsg}
            </motion.p>
          )}
        </AnimatePresence>
      </div>

      <AnimatePresence>
        {verifying && (
          <motion.div
            initial={{ opacity: 0 }} animate={{ opacity: 1 }} exit={{ opacity: 0 }}
            style={{
              marginTop: '12px', display: 'flex', alignItems: 'center',
              gap: '8px', color: 'var(--la-text-secondary)', fontSize: 'var(--la-text-xs)',
            }}
          >
            <div style={{
              width: 12, height: 12,
              border: '1.5px solid var(--la-text-secondary)',
              borderTopColor: 'var(--la-text-primary)', borderRadius: '50%',
              animation: 'la-spin 0.7s linear infinite',
            }} />
            正在验证
          </motion.div>
        )}
      </AnimatePresence>
    </div>
  )
})

// ─────────────────────────────────────────────────────────
//  PrivateAlbumView — 带密码保护的相册容器
// ─────────────────────────────────────────────────────────

interface PrivateAlbumViewProps {
  albumId:     string
  albumName:   string
  hasPassword: boolean
}

export function PrivateAlbumView({ albumId, albumName, hasPassword }: PrivateAlbumViewProps) {
  const queryClient                     = useQueryClient()
  const [unlocked, setUnlocked]        = useState(!hasPassword)
  // SEC-H3: hold the HMAC token obtained from album_verify_password
  const [sessionToken, setSessionToken] = useState<string | null>(null)
  const setView                         = useUiStore((s) => s.setView)
  const currentView                     = useUiStore(selectCurrentView)
  // Fix: sync unlock state so StatusBar knows whether to show photo count
  const setPrivateAlbumUnlocked         = useUiStore((s) => s.setPrivateAlbumUnlocked)

  // Fix: removeFromAlbum for private album context
  const removeFromPrivateAlbumMutation = useMutation({
    mutationFn: (photoIds: string[]) => api.albums.removePhotos(albumId, photoIds),
    onSuccess: (_, photoIds) => {
      queryClient.invalidateQueries({ queryKey: ['photos'] })
      queryClient.invalidateQueries({ queryKey: ['album', albumId] })
      queryClient.invalidateQueries({ queryKey: ['albums'] })
      queryClient.invalidateQueries({ queryKey: ['albums-all'] })
      queryClient.invalidateQueries({ queryKey: ['stats'] })
      queryClient.invalidateQueries({ queryKey: ['folders'] })
      queryClient.invalidateQueries({ queryKey: ['tag-photos'], refetchType: 'active' })
      toast.success(`已从私密相册移出 ${photoIds.length} 张照片`)
    },
    onError: () => toast.error('移出失败'),
  })
  const handleRemoveFromPrivate = useCallback(
    (photoIds: string[]) => removeFromPrivateAlbumMutation.mutate(photoIds),
    [removeFromPrivateAlbumMutation],
  )

  const dropPrivateAssetCaches = useCallback(() => {
    // 离开/上锁后后端会作废已签发的能力 URL；前端缓存的旧 URL 不能继续复用。
    getThumbnailScheduler().clear()
    queryClient.removeQueries({
      predicate: (q) => {
        const key = q.queryKey
        return Array.isArray(key) && (key[0] === 'thumb' || key[0] === 'photo-asset')
      },
    })
  }, [queryClient])

  // SEC-H3: re-lock when backend rejects the session token (called from usePhotoCollection)
  const handleTokenExpired = useCallback(() => {
    // 令牌过期时预览层可能仍打开着私密照片；先关闭再上锁。
    usePreviewController.getState().close()
    setSessionToken(null)
    usePrivateSessionStore.getState().clearSession(albumId)
    void api.albums.lockSession(albumId).catch(() => {})
    dropPrivateAssetCaches()
    setUnlocked(false)
    setPrivateAlbumUnlocked(false)
    queryClient.invalidateQueries({ queryKey: ['album', albumId] })
    queryClient.invalidateQueries({ queryKey: ['tags'] })
  }, [albumId, queryClient, setPrivateAlbumUnlocked, dropPrivateAssetCaches])

  // 令牌 1 小时后过期：客户端也按时上锁，不依赖下一次请求失败。
  useEffect(() => {
    if (!unlocked || !sessionToken) return
    const timer = window.setTimeout(() => handleTokenExpired(), 60 * 60 * 1000)
    return () => window.clearTimeout(timer)
  }, [unlocked, sessionToken, handleTokenExpired])

  // 组件卸载（导航到非相册视图等）时同样丢弃会话 token。
  useEffect(() => {
    return () => {
      usePrivateSessionStore.getState().clearSession(albumId)
      void api.albums.lockSession(albumId).catch(() => {})
      dropPrivateAssetCaches()
      setPrivateAlbumUnlocked(false)
    }
  }, [albumId, dropPrivateAssetCaches, setPrivateAlbumUnlocked])

  // 离开该相册时立即上锁：只要当前视图不再是本相册，重置 unlocked 为 false
  // 修复：解锁 A 相册后导航到其他视图（或其他私密相册），再回来需重新验证
  useEffect(() => {
    const isHere = currentView.type === 'album' && currentView.albumId === albumId
    if (!isHere) {
      // 离开相册时如果预览还开着，先关闭，避免私密照片残留在遮罩层。
      usePreviewController.getState().close()
      setUnlocked(false)
      setSessionToken(null)  // SEC-H3: discard token when leaving the album
      usePrivateSessionStore.getState().clearSession(albumId)
      void api.albums.lockSession(albumId).catch(() => {})
      dropPrivateAssetCaches()
      setPrivateAlbumUnlocked(false)
      queryClient.invalidateQueries({ queryKey: ['album', albumId] })
    }
  }, [currentView, albumId, queryClient, setPrivateAlbumUnlocked, dropPrivateAssetCaches])

  // Fix: sync initial unlock state to uiStore (e.g. album has no password)
  useEffect(() => {
    setPrivateAlbumUnlocked(unlocked)
  }, [unlocked, setPrivateAlbumUnlocked])

  if (!unlocked) {
    return (
      <PasswordLockScreen
        albumId={albumId} albumName={albumName}
        onUnlock={(token) => {
          setSessionToken(token)  // SEC-H3: store HMAC token
          // 按 ID 读取照片的 IPC（详情、批量、相册列表）也从全局会话取 token。
          usePrivateSessionStore.getState().setSession(albumId, token)
          setUnlocked(true)
          setPrivateAlbumUnlocked(true)
          // 解锁后重新取相册详情，拿到未脱敏的封面/数量。
          queryClient.invalidateQueries({ queryKey: ['album', albumId] })
          queryClient.invalidateQueries({ queryKey: ['tags'] })
        }}
        onBack={() => setView({ type: 'all_photos' })}
      />
    )
  }
  return (
    <AlbumContext.Provider value={{
      albumId,
      isPrivateAlbum:  true,
      removeFromAlbum: handleRemoveFromPrivate,
      sessionToken,                       // SEC-H3: forwarded into usePhotoQuery filter
      onTokenExpired:  handleTokenExpired, // SEC-H3: re-lock when backend rejects token
    }}>
      <PhotoGrid />
    </AlbumContext.Provider>
  )
}

// ─────────────────────────────────────────────────────────
//  StepIndicator
// ─────────────────────────────────────────────────────────

function StepIndicator({ currentStep, labels }: { currentStep: number; labels: string[] }) {
  return (
    <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'center', gap: '4px' }}>
      {labels.map((label, i) => {
        const done = i < currentStep, active = i === currentStep
        return (
          <div key={i} style={{ display: 'flex', alignItems: 'center', gap: '4px' }}>
            <div style={{
              width: '24px', height: '24px', borderRadius: '50%', flexShrink: 0,
              backgroundColor: done || active ? 'var(--la-accent-fill)' : 'var(--la-bg-overlay)',
              border: `1.5px solid ${done || active ? 'var(--la-accent-fill)' : 'var(--la-border)'}`,
              display: 'flex', alignItems: 'center', justifyContent: 'center',
              transition: 'all 200ms ease',
            }}>
              {done
                ? <Icon name="check" size={12} color="var(--la-text-on-accent)" strokeWidth={2.5} />
                : <span style={{ fontSize: 'var(--la-text-xs)', fontWeight: 'var(--la-weight-semibold)', color: active ? 'var(--la-text-on-accent)' : 'var(--la-text-secondary)' }}>{i + 1}</span>
              }
            </div>
            <span style={{
              fontSize: 'var(--la-text-xs)',
              color: active ? 'var(--la-text-primary)' : 'var(--la-text-secondary)',
              fontWeight: active ? 'var(--la-weight-medium)' : 'var(--la-weight-regular)',
              transition: 'color 200ms ease', whiteSpace: 'nowrap',
            }}>
              {label}
            </span>
            {i < labels.length - 1 && (
              <div style={{
                width: '20px', height: '1.5px',
                backgroundColor: i < currentStep ? 'var(--la-accent)' : 'var(--la-border)',
                transition: 'background-color 200ms ease', marginLeft: '4px', flexShrink: 0,
              }} />
            )}
          </div>
        )
      })}
    </div>
  )
}

// ─────────────────────────────────────────────────────────
//  CreatePrivateAlbumDialog — 三步创建向导（v3）
// ─────────────────────────────────────────────────────────

interface CreatePrivateAlbumDialogProps {
  onClose:   () => void
  onCreated: (albumId: string) => void
}

type WizardStep = 'name' | 'password' | 'confirm'

export const CreatePrivateAlbumDialog = memo(function CreatePrivateAlbumDialog({
  onClose, onCreated,
}: CreatePrivateAlbumDialogProps) {
  const [step, setStep]                   = useState<WizardStep>('name')
  const [albumName, setAlbumName]         = useState('私密相册')
  const [password, setPassword]           = useState('')
  const [confirmPassword, setConfirmPassword] = useState('')
  const [nameError, setNameError]         = useState<string | null>(null)
  const [passwordError, setPasswordError] = useState<string | null>(null)
  const [confirmError, setConfirmError]   = useState<string | null>(null)
  const [pwShake, setPwShake]             = useState(false)
  const [cfShake, setCfShake]             = useState(false)
  const [creating, setCreating]           = useState(false)
  const nameInputRef                      = useRef<HTMLInputElement>(null)
  const passwordInputRef                  = useRef<HTMLInputElement>(null)
  const confirmInputRef                   = useRef<HTMLInputElement>(null)
  const dialogRef                         = useRef<HTMLDivElement>(null)
  useFocusTrap(true, dialogRef)

  useEffect(() => {
    const onKey = (e: KeyboardEvent) => { if (e.key === 'Escape') onClose() }
    window.addEventListener('keydown', onKey)
    return () => window.removeEventListener('keydown', onKey)
  }, [onClose])

  useEffect(() => {
    const id = window.setTimeout(() => {
      if (step === 'name') nameInputRef.current?.focus()
      else if (step === 'password') passwordInputRef.current?.focus()
      else confirmInputRef.current?.focus()
    }, 80)
    return () => window.clearTimeout(id)
  }, [step])

  const handlePasswordNext = useCallback(() => {
    const ruleError = validatePrivatePassword(password)
    if (ruleError) {
      setPasswordError(ruleError)
      setPwShake(true)
      window.setTimeout(() => setPwShake(false), 600)
      passwordInputRef.current?.focus()
      return
    }
    setPasswordError(null)
    setConfirmPassword('')
    setConfirmError(null)
    setStep('confirm')
  }, [password])

  const handleCreate = useCallback(async () => {
    const name = albumName.trim()
    if (!name) { setNameError('请输入相册名称'); setStep('name'); return }
    const ruleError = validatePrivatePassword(password)
    if (ruleError) { setPasswordError(ruleError); setStep('password'); return }
    if (password !== confirmPassword) {
      setConfirmError('两次密码不一致，请重试')
      setCfShake(true)
      window.setTimeout(() => setCfShake(false), 600)
      return
    }
    setCreating(true)
    try {
      const album = await api.albums.createPrivate(name, password)
      onCreated(album.id)
      onClose()
    } catch {
      setConfirmError('创建失败，请重试')
    } finally {
      setCreating(false)
    }
  }, [albumName, password, confirmPassword, onCreated, onClose])

  const passwordRuleError = validatePrivatePassword(password)
  const confirmMismatch   = confirmPassword.length > 0 && confirmPassword !== password
  const canCreate         = password.length > 0
    && passwordRuleError == null
    && confirmPassword.length > 0
    && !confirmMismatch

  const stepLabels = ['相册名称', '设置密码', '确认密码']
  const stepIndex  = step === 'name' ? 0 : step === 'password' ? 1 : 2

  return createPortal(
    <AnimatePresence>
      <motion.div
        key="create-private-overlay"
        role="dialog"
        aria-modal="true"
        aria-label="新建私密相册"
        initial={{ opacity: 0 }}
        animate={{ opacity: 1 }}
        exit={{ opacity: 0 }}
        transition={{ duration: 0.15 }}
        // v2 保留：遮罩点击不关闭向导
        style={{
          position: 'fixed', inset: 0,
          zIndex: 'var(--la-z-modal)' as unknown as number,
          backgroundColor: 'rgba(0,0,0,0.6)',
          display: 'flex', alignItems: 'center', justifyContent: 'center',
          backdropFilter: 'blur(4px)',
          WebkitBackdropFilter: 'blur(4px)',
        }}
      >
        <motion.div
          ref={dialogRef}
          key="create-private-dialog"
          initial={{ opacity: 0, scale: 0.94, y: 12 }}
          animate={{ opacity: 1, scale: 1,    y: 0  }}
          exit={{   opacity: 0, scale: 0.94, y: 12  }}
          transition={{ duration: 0.2, ease: [0.2, 0, 0, 1] }}
          style={{
            width: '400px',
            backgroundColor: 'var(--la-bg-raised)',
            borderRadius: 'var(--la-radius-xl)',
            border: '1px solid var(--la-border)',
            boxShadow: 'var(--la-shadow-overlay)',
            overflow: 'hidden',
          }}
        >
          {/* 顶部蓝色 Header */}
          <div style={{
            background: 'linear-gradient(160deg, var(--la-accent-fill) 0%, var(--la-accent-fill-pressed) 100%)',
            padding: '28px 28px 24px', textAlign: 'center',
          }}>
            <div style={{
              width: '60px', height: '60px', borderRadius: '17px',
              backgroundColor: 'rgba(255,255,255,0.18)',
              border: '1px solid rgba(255,255,255,0.2)',
              display: 'flex', alignItems: 'center', justifyContent: 'center',
              margin: '0 auto 14px',
            }}>
              <Icon name="shield" size={28} color="var(--la-text-on-accent)" strokeWidth={1.4} />
            </div>
            <h2 style={{
              fontSize: 'var(--la-text-lg)', fontWeight: 'var(--la-weight-semibold)',
              color: 'var(--la-text-on-accent)', margin: '0 0 6px',
            }}>
              新建私密相册
            </h2>
            <p style={{ fontSize: 'var(--la-text-xs)', color: 'var(--la-text-on-accent)', margin: 0 }}>
              需要密码才能查看其中的照片
            </p>
          </div>

          {/* 内容区 */}
          <div style={{ padding: '24px 28px 28px' }}>

            {/* 步骤指示器 */}
            <div style={{ marginBottom: '24px' }}>
              <StepIndicator currentStep={stepIndex} labels={stepLabels} />
            </div>

            {/* 步骤内容 */}
            <div style={{ minHeight: '140px', position: 'relative' }}>
              <AnimatePresence mode="wait">

                {/* 步骤1：相册名称 */}
                {step === 'name' && (
                  <motion.div
                    key="step-name"
                    initial={{ opacity: 0, x: 20 }} animate={{ opacity: 1, x: 0 }}
                    exit={{ opacity: 0, x: -20 }} transition={{ duration: 0.2 }}
                  >
                    <label style={{
                      display: 'block', fontSize: 'var(--la-text-xs)',
                      color: 'var(--la-text-secondary)', marginBottom: '8px',
                      letterSpacing: '0.04em', textTransform: 'uppercase',
                    }}>
                      相册名称
                    </label>
                    <input
                      ref={nameInputRef}
                      type="text"
                      value={albumName}
                      onChange={(e) => { setAlbumName(e.target.value); setNameError(null) }}
                      onKeyDown={(e) => {
                        if (e.key === 'Enter' && albumName.trim()) {
                          e.preventDefault(); setStep('password')
                        }
                      }}
                      maxLength={32}
                      placeholder="为私密相册取一个名字"
                      style={{
                        width: '100%', height: '44px', padding: '0 14px',
                        borderRadius: 'var(--la-radius-md)',
                        backgroundColor: 'var(--la-bg-overlay)',
                        border: `1.5px solid ${nameError ? 'var(--la-danger)' : 'var(--la-border)'}`,
                        color: 'var(--la-text-primary)', fontSize: 'var(--la-text-sm)',
                        userSelect: 'text',
                        transition: 'border-color 150ms ease', boxSizing: 'border-box',
                      }}
                      onFocus={(e) => { if (!nameError) e.currentTarget.style.borderColor = 'var(--la-accent)' }}
                      onBlur={(e)  => { e.currentTarget.style.borderColor = nameError ? 'var(--la-danger)' : 'var(--la-border)' }}
                    />
                    {nameError && (
                      <p style={{ fontSize: 'var(--la-text-xs)', color: 'var(--la-danger-text)', margin: '6px 0 0' }}>
                        {nameError}
                      </p>
                    )}
                    <div style={{
                      display: 'flex', alignItems: 'flex-start', gap: '8px', marginTop: '16px',
                      padding: '10px 12px', borderRadius: 'var(--la-radius-md)',
                      backgroundColor: 'var(--la-accent-subtle)',
                      border: '1px solid rgba(10,132,255,0.2)',
                    }}>
                      <Icon name="info" size={14} color="var(--la-accent-text)" style={{ marginTop: '1px', flexShrink: 0 }} />
                      <p style={{
                        fontSize: 'var(--la-text-sm)', color: 'var(--la-text-secondary)',
                        margin: 0, lineHeight: '1.5',
                      }}>
                        私密相册中的照片不会出现在「所有照片」等其他视图中，只有输入正确密码才能查看。
                      </p>
                    </div>
                  </motion.div>
                )}

                {/* 步骤2：设置密码 */}
                {step === 'password' && (
                  <motion.div
                    key="step-password"
                    initial={{ opacity: 0, x: 20 }} animate={{ opacity: 1, x: 0 }}
                    exit={{ opacity: 0, x: -20 }} transition={{ duration: 0.2 }}
                    style={{ display: 'flex', flexDirection: 'column', alignItems: 'center' }}
                  >
                    <p style={{
                      fontSize: 'var(--la-text-sm)', color: 'var(--la-text-secondary)',
                      textAlign: 'center', margin: '0 0 20px',
                    }}>
                      设置相册密码
                    </p>
                    <motion.div
                      animate={pwShake ? { x: [-8, 8, -6, 6, -4, 4, 0] } : { x: 0 }}
                      transition={{ duration: 0.4, ease: 'easeOut' }}
                      style={{ width: '100%', display: 'flex', justifyContent: 'center' }}
                    >
                      <PasswordField
                        value={password}
                        onChange={(value) => { setPassword(value); setPasswordError(null) }}
                        onSubmit={handlePasswordNext}
                        ariaLabel="设置私密相册密码"
                        placeholder="至少 8 位字母或数字"
                        autoFocus
                        autoComplete="new-password"
                        hasError={!!passwordError}
                        inputRef={passwordInputRef}
                      />
                    </motion.div>
                    <div style={{ minHeight: '22px', marginTop: '8px', display: 'flex', alignItems: 'center' }}>
                      <AnimatePresence mode="wait">
                        {passwordError && (
                          <motion.p
                            key={passwordError}
                            initial={{ opacity: 0, y: 4 }} animate={{ opacity: 1, y: 0 }}
                            exit={{ opacity: 0 }} transition={{ duration: 0.15 }}
                            style={{ fontSize: 'var(--la-text-xs)', color: 'var(--la-danger-text)', margin: 0, textAlign: 'center' }}
                          >
                            {passwordError}
                          </motion.p>
                        )}
                      </AnimatePresence>
                    </div>
                    <p style={{
                      fontSize: 'var(--la-text-xs)', color: 'var(--la-text-secondary)',
                      textAlign: 'center', margin: '4px 0 0',
                    }}>
                      至少 8 位，只能使用英文字母和数字
                    </p>
                    <p style={{
                      fontSize: 'var(--la-text-xs)', color: 'var(--la-text-secondary)',
                      textAlign: 'center', margin: '8px 0 0',
                    }}>
                      请记住您的密码，忘记后将无法恢复
                    </p>
                  </motion.div>
                )}

                {/* 步骤3：确认密码 */}
                {step === 'confirm' && (
                  <motion.div
                    key="step-confirm"
                    initial={{ opacity: 0, x: 20 }} animate={{ opacity: 1, x: 0 }}
                    exit={{ opacity: 0, x: -20 }} transition={{ duration: 0.2 }}
                    style={{ display: 'flex', flexDirection: 'column', alignItems: 'center' }}
                  >
                    <p style={{
                      fontSize: 'var(--la-text-sm)', color: 'var(--la-text-secondary)',
                      textAlign: 'center', margin: '0 0 20px',
                    }}>
                      再次输入密码确认
                    </p>
                    <motion.div
                      animate={cfShake ? { x: [-8, 8, -6, 6, -4, 4, 0] } : { x: 0 }}
                      transition={{ duration: 0.4, ease: 'easeOut' }}
                      style={{ width: '100%', display: 'flex', justifyContent: 'center' }}
                    >
                      <PasswordField
                        value={confirmPassword}
                        onChange={(value) => { setConfirmPassword(value); setConfirmError(null) }}
                        onSubmit={() => { void handleCreate() }}
                        ariaLabel="确认私密相册密码"
                        placeholder="再次输入密码"
                        autoFocus
                        autoComplete="new-password"
                        disabled={creating}
                        hasError={!!confirmError || confirmMismatch}
                        inputRef={confirmInputRef}
                      />
                    </motion.div>
                    <div style={{ minHeight: '28px', marginTop: '12px', display: 'flex', alignItems: 'center' }}>
                      <AnimatePresence mode="wait">
                        {(confirmError || confirmMismatch) && (
                          <motion.p
                            key={confirmError ?? 'mismatch'}
                            initial={{ opacity: 0, y: 4 }} animate={{ opacity: 1, y: 0 }}
                            exit={{ opacity: 0 }} transition={{ duration: 0.15 }}
                            style={{
                              fontSize: 'var(--la-text-xs)', color: 'var(--la-danger-text)',
                              margin: 0, textAlign: 'center',
                            }}
                          >
                            {confirmError ?? '两次密码不一致'}
                          </motion.p>
                        )}
                      </AnimatePresence>
                    </div>
                    {!confirmError && !confirmMismatch && (
                      <p style={{
                        fontSize: 'var(--la-text-xs)', color: 'var(--la-accent-text)',
                        textAlign: 'center', margin: '4px 0 0',
                      }}>
                        输入完成后点击「创建私密相册」
                      </p>
                    )}
                  </motion.div>
                )}

              </AnimatePresence>
            </div>

            {/* 操作按钮 */}
            <div style={{ display: 'flex', gap: '10px', marginTop: '24px' }}>
              {/* 取消 / 上一步 */}
              <button
                onClick={() => {
                  if (step === 'name') { onClose() }
                  if (step === 'password') { setStep('name') }
                  if (step === 'confirm') {
                    setConfirmPassword('')
                    setConfirmError(null)
                    setStep('password')
                  }
                }}
                style={{
                  flex: 1, height: '40px', borderRadius: 'var(--la-radius-md)',
                  backgroundColor: 'var(--la-bg-overlay)',
                  border: '1px solid var(--la-border)',
                  color: 'var(--la-text-secondary)', fontSize: 'var(--la-text-sm)',
                  fontWeight: 'var(--la-weight-medium)',
                  cursor: 'default', transition: 'all 100ms ease',
                }}
                onMouseEnter={(e) => { e.currentTarget.style.backgroundColor = 'var(--la-bg-hover)'; e.currentTarget.style.color = 'var(--la-text-primary)' }}
                onMouseLeave={(e) => { e.currentTarget.style.backgroundColor = 'var(--la-bg-overlay)'; e.currentTarget.style.color = 'var(--la-text-secondary)' }}
              >
                {step === 'name' ? '取消' : '上一步'}
              </button>

              {/* 步骤1 → 下一步 */}
              {step === 'name' && (
                <button
                  onClick={() => { if (!albumName.trim()) { setNameError('请输入相册名称'); return } setStep('password') }}
                  style={{
                    flex: 1, height: '40px', borderRadius: 'var(--la-radius-md)',
                    backgroundColor: albumName.trim() ? 'var(--la-accent-fill)' : 'var(--la-fill-disabled)',
                    border: albumName.trim() ? 'none' : '1px solid var(--la-border)',
                    color: albumName.trim() ? 'var(--la-text-on-accent)' : 'var(--la-text-disabled)',
                    fontSize: 'var(--la-text-sm)', fontWeight: 'var(--la-weight-medium)',
                    cursor: albumName.trim() ? 'default' : 'not-allowed',
                    transition: 'background-color 100ms ease',
                  }}
                  onMouseEnter={(e) => { if (albumName.trim()) e.currentTarget.style.backgroundColor = 'var(--la-accent-fill-hover)' }}
                  onMouseLeave={(e) => { if (albumName.trim()) e.currentTarget.style.backgroundColor = 'var(--la-accent-fill)' }}
                >
                  下一步
                </button>
              )}

              {/* 步骤2 → 下一步 */}
              {step === 'password' && (
                <button
                  onClick={handlePasswordNext}
                  disabled={password.length === 0}
                  style={{
                    flex: 1, height: '40px', borderRadius: 'var(--la-radius-md)',
                    backgroundColor: password.length > 0 ? 'var(--la-accent-fill)' : 'var(--la-fill-disabled)',
                    border: password.length > 0 ? 'none' : '1px solid var(--la-border)',
                    color: password.length > 0 ? 'var(--la-text-on-accent)' : 'var(--la-text-disabled)',
                    fontSize: 'var(--la-text-sm)', fontWeight: 'var(--la-weight-medium)',
                    cursor: password.length > 0 ? 'default' : 'not-allowed',
                    transition: 'background-color 100ms ease',
                  }}
                  onMouseEnter={(e) => { if (password.length > 0) e.currentTarget.style.backgroundColor = 'var(--la-accent-fill-hover)' }}
                  onMouseLeave={(e) => { if (password.length > 0) e.currentTarget.style.backgroundColor = 'var(--la-accent-fill)' }}
                >
                  下一步
                </button>
              )}

              {/* 步骤3 → 创建 */}
              {step === 'confirm' && (
                <button
                  onClick={handleCreate}
                  disabled={!canCreate || creating}
                  style={{
                    flex: 1, height: '40px', borderRadius: 'var(--la-radius-md)',
                    backgroundColor: canCreate ? 'var(--la-accent-fill)' : 'var(--la-fill-disabled)',
                    border: canCreate ? 'none' : '1px solid var(--la-border)',
                    color: canCreate ? 'var(--la-text-on-accent)' : 'var(--la-text-disabled)',
                    fontSize: 'var(--la-text-sm)', fontWeight: 'var(--la-weight-medium)',
                    cursor: canCreate && !creating ? 'default' : 'not-allowed',
                    opacity: creating ? 0.7 : 1, transition: 'background-color 100ms ease',
                    display: 'flex', alignItems: 'center', justifyContent: 'center', gap: '7px',
                  }}
                  onMouseEnter={(e) => { if (canCreate && !creating) e.currentTarget.style.backgroundColor = 'var(--la-accent-fill-hover)' }}
                  onMouseLeave={(e) => { if (canCreate && !creating) e.currentTarget.style.backgroundColor = 'var(--la-accent-fill)' }}
                >
                  {creating ? (
                    <>
                      <div style={{
                        width: 13, height: 13,
                        border: '2px solid rgba(255,255,255,0.5)',
                        borderTopColor: 'var(--la-text-on-accent)', borderRadius: '50%',
                        animation: 'la-spin 0.7s linear infinite',
                      }} />
                      创建中…
                    </>
                  ) : (
                    <>
                      <Icon name="lock" size={14} color="var(--la-text-on-accent)" />
                      创建私密相册
                    </>
                  )}
                </button>
              )}
            </div>

          </div>
        </motion.div>
      </motion.div>
    </AnimatePresence>,
    document.body,
  )
})
