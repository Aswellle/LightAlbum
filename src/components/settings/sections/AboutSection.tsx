/**
 * @file src/components/settings/sections/AboutSection.tsx
 * @description 关于页分区
 *
 * 包含：
 *   - App 图标 + 名称 + 版本号
 *   - 技术栈信息
 *   - 真实的应用内更新（检查 / 下载进度 / 安装 / 重启）
 *   - 数据安全说明
 *
 * 更新状态全部来自 src/services/updater.ts；本组件只负责展示与触发操作。
 * 下载进度是插件真实事件，不使用定时器模拟。
 */

import { memo, useEffect } from 'react'
import { SettingSection, SettingRow, ActionButton, SettingNote } from '../SettingsUI'
import { Icon } from '@/components/common/Icon'
import type { IconName } from '@/components/common/Icon'
import { zhCN as locale } from '@/locales/zh-CN'
import { useUpdaterState } from '@/hooks/useUpdater'
import {
  checkForUpdate,
  dismissUpdate,
  downloadAndInstall,
  formatBytes,
  getCurrentVersion,
  relaunchApp,
  type UpdaterState,
} from '@/services/updater'

// ─────────────────────────────────────────────────────────
//  状态 → 文案
// ─────────────────────────────────────────────────────────

function descriptionFor(state: UpdaterState): string {
  switch (state.status) {
    case 'checking':
      return locale.updater.checking
    case 'available':
      return state.info
        ? locale.updater.availableHint(state.info.version)
        : locale.updater.checkHint
    case 'downloading':
      return locale.updater.downloadingHint
    case 'installing':
      return locale.updater.installingHint
    case 'restart-required':
      return locale.updater.restartDesc
    case 'up-to-date':
      return locale.updater.upToDate
    case 'error':
      return locale.updater.errors[state.error?.kind ?? 'unknown']
    default:
      return locale.updater.checkHint
  }
}

const panelStyle: React.CSSProperties = {
  marginTop: '8px',
  padding: '14px 16px',
  backgroundColor: 'var(--la-bg-overlay)',
  border: '1px solid var(--la-border)',
  borderRadius: 'var(--la-radius-lg)',
}

// ─────────────────────────────────────────────────────────
//  AboutSection
// ─────────────────────────────────────────────────────────

export const AboutSection = memo(function AboutSection() {
  const updater = useUpdaterState()
  const version = updater.currentVersion ?? '—'

  useEffect(() => {
    void getCurrentVersion()
  }, [])

  // 右侧主操作随状态切换：检查 / 立即更新 / 立即重启 / 重试。
  let buttonLabel: string = locale.updater.check
  let buttonIcon: IconName | undefined = 'refresh-cw'
  let buttonAction = () => {
    void checkForUpdate()
  }
  let buttonLoading = false
  let buttonDisabled = false

  switch (updater.status) {
    case 'checking':
      buttonLabel = locale.updater.checking
      buttonLoading = true
      break
    case 'available':
      buttonLabel = locale.updater.installNow
      buttonIcon = 'download-cloud'
      buttonAction = () => {
        void downloadAndInstall()
      }
      break
    case 'downloading':
      buttonLabel = locale.updater.downloadingHint
      buttonDisabled = true
      break
    case 'installing':
      buttonLabel = locale.updater.installingHint
      buttonDisabled = true
      break
    case 'restart-required':
      buttonLabel = locale.updater.restartNow
      buttonIcon = 'rotate-cw'
      buttonAction = () => {
        void relaunchApp()
      }
      break
    case 'error':
      buttonLabel = locale.updater.retry
      break
    default:
      // idle / up-to-date：保留再次检查的能力
      break
  }

  return (
    <div>
      {/* ── App 信息 ── */}
      <div style={{
        display:        'flex',
        alignItems:     'center',
        gap:            '16px',
        padding:        '20px',
        backgroundColor: 'var(--la-bg-overlay)',
        borderRadius:   'var(--la-radius-lg)',
        border:         '1px solid var(--la-border)',
        marginBottom:   '24px',
      }}>
        {/* App 图标 */}
        <div style={{
          width:           56,
          height:          56,
          borderRadius:    'var(--la-radius-lg)',
          overflow:        'hidden',
          flexShrink:      0,
          backgroundColor: 'var(--la-bg-raised)',
          border:          '1px solid var(--la-border)',
          display:         'flex',
          alignItems:      'center',
          justifyContent:  'center',
        }}>
          <img
            src="/icon.png"
            alt="LightAlbum"
            draggable={false}
            style={{ width: '80%', height: '80%', objectFit: 'contain' }}
            onError={(e) => {
              // 图标加载失败时显示替代图标
              e.currentTarget.style.display = 'none'
            }}
          />
          <Icon name="images" size={28} color="var(--la-accent-text)" style={{ display: 'none' }} />
        </div>

        {/* 名称 + 版本 */}
        <div>
          <h2 style={{
            fontSize:   'var(--la-text-lg)',
            fontWeight: 'var(--la-weight-semibold)' as unknown as number,
            color:      'var(--la-text-primary)',
            margin:     '0 0 4px',
          }}>
            LightAlbum
          </h2>
          <p style={{
            fontSize: 'var(--la-text-sm)',
            color:    'var(--la-text-secondary)',
            margin:   0,
          }}>
            版本 {version}
          </p>
          <p style={{
            fontSize:  'var(--la-text-xs)',
            color:     'var(--la-text-secondary)',
            margin:    '4px 0 0',
          }}>
            本地优先的照片管理器
          </p>
        </div>
      </div>

      {/* ── 版本 & 更新 ── */}
      <SettingSection title="版本信息" icon="about">
        <SettingRow label="应用版本">
          <span style={{
            fontSize:        'var(--la-text-sm)',
            color:           'var(--la-text-primary)',
            fontFamily:      'var(--la-font-mono)',
            backgroundColor: 'var(--la-bg-overlay)',
            border:          '1px solid var(--la-border)',
            borderRadius:    'var(--la-radius-sm)',
            padding:         '3px 10px',
          }}>
            {version}
          </span>
        </SettingRow>

        <SettingRow label="数据库 Schema">
          <span style={{
            fontSize:   'var(--la-text-sm)',
            color:      'var(--la-text-secondary)',
            fontFamily: 'var(--la-font-mono)',
          }}>
            V2
          </span>
        </SettingRow>

        <SettingRow
          label="检查更新"
          description={descriptionFor(updater)}
        >
          <ActionButton
            onClick={buttonAction}
            label={buttonLabel}
            icon={buttonIcon}
            loading={buttonLoading}
            disabled={buttonDisabled}
          />
        </SettingRow>

        {/* 发现新版本：版本对比 + Release Notes + 稍后提醒 */}
        {updater.status === 'available' && updater.info && (
          <div style={panelStyle} data-testid="updater-available">
            <div style={{
              display:        'flex',
              alignItems:     'center',
              justifyContent: 'space-between',
              gap:            '12px',
            }}>
              <span style={{
                fontSize:   'var(--la-text-sm)',
                fontWeight: 'var(--la-weight-medium)' as unknown as number,
                color:      'var(--la-text-primary)',
              }}>
                {locale.updater.availableTitle(updater.info.version)}
              </span>
              <ActionButton
                onClick={() => { void dismissUpdate() }}
                label={locale.updater.remindLater}
              />
            </div>

            <div style={{
              fontSize:  'var(--la-text-xs)',
              color:     'var(--la-text-secondary)',
              marginTop: '6px',
            }}>
              {locale.updater.versionCompare(
                updater.info.currentVersion,
                updater.info.version,
              )}
            </div>

            <div style={{
              marginTop:  '12px',
              fontSize:   'var(--la-text-xs)',
              fontWeight: 'var(--la-weight-medium)' as unknown as number,
              color:      'var(--la-text-primary)',
            }}>
              {locale.updater.notesTitle}
            </div>
            <div style={{
              marginTop:       '6px',
              maxHeight:       180,
              overflowY:       'auto',
              padding:         '10px 12px',
              backgroundColor: 'var(--la-bg-raised)',
              border:          '1px solid var(--la-border)',
              borderRadius:    'var(--la-radius-md)',
              fontSize:        'var(--la-text-xs)',
              lineHeight:      'var(--la-leading-normal)',
              color:           'var(--la-text-secondary)',
              whiteSpace:      'pre-wrap',
              wordBreak:       'break-word',
              userSelect:      'text',
            }}>
              {updater.info.body ?? locale.updater.noNotes}
            </div>
          </div>
        )}

        {/* 下载 / 安装：真实进度（无 Content-Length 时显示不确定进度） */}
        {(updater.status === 'downloading' || updater.status === 'installing') && (
          <div style={panelStyle} data-testid="updater-progress">
            <div style={{
              display:        'flex',
              alignItems:     'center',
              justifyContent: 'space-between',
              fontSize:       'var(--la-text-sm)',
              color:          'var(--la-text-primary)',
            }}>
              <span>
                {updater.status === 'downloading'
                  ? locale.updater.downloadingTitle
                  : locale.updater.installingTitle}
              </span>
              {updater.progress?.percent != null && (
                <span style={{
                  fontFamily: 'var(--la-font-mono)',
                  color:      'var(--la-accent-text)',
                }}>
                  {updater.progress.percent}%
                </span>
              )}
            </div>

            <div
              role="progressbar"
              aria-label={
                updater.status === 'downloading'
                  ? locale.updater.downloadingTitle
                  : locale.updater.installingTitle
              }
              aria-valuemin={0}
              aria-valuemax={100}
              aria-valuenow={updater.progress?.percent ?? undefined}
              style={{
                marginTop:       '10px',
                height:          6,
                borderRadius:    3,
                overflow:        'hidden',
                backgroundColor: 'var(--la-bg-raised)',
              }}
            >
              <div style={{
                width:           updater.progress?.percent != null
                  ? `${updater.progress.percent}%`
                  : '35%',
                height:          '100%',
                borderRadius:    3,
                backgroundColor: 'var(--la-accent)',
                transition:      'width 150ms ease',
                ...(updater.progress?.percent == null
                  ? { animation: 'la-progress-indeterminate 1.2s ease-in-out infinite' }
                  : null),
              }} />
            </div>

            <div style={{
              marginTop: '8px',
              fontSize:  'var(--la-text-xs)',
              color:     'var(--la-text-secondary)',
            }}>
              {updater.status === 'downloading'
                ? locale.updater.progressDetail(
                    formatBytes(updater.progress?.downloaded ?? 0),
                    updater.progress?.total != null
                      ? formatBytes(updater.progress.total)
                      : null,
                  )
                : locale.updater.installingHint}
            </div>
          </div>
        )}
      </SettingSection>

      {/* ── 技术栈 ── */}
      <SettingSection title="技术栈" icon="cpu">
        <div style={{
          display:      'grid',
          gridTemplateColumns: '1fr 1fr',
          gap:          '8px',
        }}>
          {[
            { name: 'Tauri',         version: '2.0',  desc: '跨平台框架'       },
            { name: 'React',         version: '19',   desc: 'UI 框架'          },
            { name: 'Rust',          version: '—',    desc: '后端逻辑'         },
            { name: 'SQLite',        version: 'WAL',  desc: '本地数据库'       },
            { name: 'TanStack Query',version: '5',    desc: '数据缓存'         },
            { name: 'Zustand',       version: '—',    desc: '状态管理'         },
          ].map(({ name, version: ver, desc }) => (
            <div
              key={name}
              style={{
                padding:         '10px 12px',
                backgroundColor: 'var(--la-bg-overlay)',
                borderRadius:    'var(--la-radius-md)',
                border:          '1px solid var(--la-border)',
              }}
            >
              <div style={{
                display:    'flex',
                alignItems: 'baseline',
                gap:        '6px',
              }}>
                <span style={{
                  fontSize:   'var(--la-text-sm)',
                  fontWeight: 'var(--la-weight-medium)' as unknown as number,
                  color:      'var(--la-text-primary)',
                }}>
                  {name}
                </span>
                <span style={{
                  fontSize:   'var(--la-text-xs)',
                  color:      'var(--la-accent-text)',
                  fontFamily: 'var(--la-font-mono)',
                }}>
                  {ver}
                </span>
              </div>
              <div style={{
                fontSize: 'var(--la-text-xs)',
                color:    'var(--la-text-secondary)',
                marginTop: '2px',
              }}>
                {desc}
              </div>
            </div>
          ))}
        </div>
      </SettingSection>

      {/* ── 数据安全 ── */}
      <SettingNote>
        {locale.updater.privacyNote}
      </SettingNote>
    </div>
  )
})
