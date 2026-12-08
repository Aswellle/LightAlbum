// src/locales/zh-CN.ts
// 所有中文字符串的单一来源（按模块分组）
// 修改字符串时只改此文件，调用方通过 t() 或 locale.* 引用，不受影响

export const zhCN = {
  nav: {
    allPhotos:      '所有照片',
    favorites:      '收藏',
    recentImports:  '最近导入',
    trash:          '回收站',
    settings:       '设置',
  },

  errors: {
    SCAN_IN_PROGRESS:       '正在扫描中，请稍候',
    UNDO_EMPTY:             '没有可撤销的操作',
    PHOTO_NOT_FOUND:        '找不到该照片，可能已被移动或删除',
    ALBUM_NOT_FOUND:        '找不到该相册',
    FOLDER_NOT_FOUND:       '文件夹不存在',
    NOT_FOUND:              '找不到该资源',
    INVALID_PARAMS:         '参数无效',
    LIMIT_EXCEEDED:         '操作数量超出限制（最多 1000 项）',
    FOLDER_ALREADY_WATCHED: '该文件夹已在监听列表中',
    FOLDER_NESTED:          '文件夹不能包含已有监听文件夹',
    DB_ERROR:               '数据库操作失败',
    IO_ERROR:               '文件读写失败',
    THUMBNAIL_ERROR:        '缩略图生成失败',
    SIDECAR_ERROR:          '图片处理服务异常，请重试',
    EXIF_ERROR:             'EXIF 元数据解析失败',
    SERDE_ERROR:            '数据序列化失败',
    TOKEN_REQUIRED:         '请先验证私密相册密码',
    TOO_MANY_ATTEMPTS:      '尝试次数过多，请稍后再试',
    UNKNOWN:                '操作失败，请重试',
  },

  toast: {
    scanComplete: (newCount: number, updatedCount: number, sec: string) =>
      `扫描完成：新增 ${newCount} 张，更新 ${updatedCount} 张（用时 ${sec}s）`,
    deleteSuccess:  (count: number) => `已删除 ${count} 张照片`,
    restoreSuccess: (count: number) => `已恢复 ${count} 张照片`,
  },

  album: {
    create:          '新建相册',
    delete:          '删除相册',
    private:         '私密相册',
    enterPassword:   '请输入密码',
    wrongPassword:   '密码错误',
    noPhotos:        '相册为空',
  },

  preview: {
    exifInfo:   'EXIF 信息',
    close:      '关闭',
    noExif:     '暂无 EXIF 信息',
  },

  settings: {
    title:       '设置',
    theme:       '主题',
    gridDensity: '网格密度',
    appearance:  '外观',
    general:     '通用',
    storage:     '存储',
    performance: '性能',
    about:       '关于',
    import:      '导入',
  },

  updater: {
    check:          '检查更新',
    checking:       '正在检查…',
    checkHint:      '检查是否有新版本可用',
    upToDate:       '✓ 当前已是最新版本',
    availableHint:  (version: string) => `发现新版本 v${version}`,
    availableTitle: (version: string) => `发现新版本 v${version}`,
    versionCompare: (current: string, latest: string) =>
      `当前版本：v${current}　最新版本：v${latest}`,
    notesTitle:     '更新内容',
    noNotes:        '该版本未提供更新说明。',
    installNow:     '立即更新',
    remindLater:    '稍后提醒',
    downloadingTitle: '正在下载更新',
    downloadingHint:  '正在下载更新…',
    progressDetail: (downloaded: string, total: string | null) =>
      total ? `已下载 ${downloaded} / ${total}` : `已下载 ${downloaded}`,
    installingTitle: '正在安装更新',
    installingHint:  '正在安装更新，请稍候…',
    restartTitle:    '更新已准备完成',
    restartHint:     '更新已准备完成，需要重新启动',
    restartDesc:     '需要重新启动 LightAlbum 以完成版本更新。',
    restartNow:      '立即重启',
    errorTitle:      '更新失败',
    retry:           '重试',
    privacyNote:
      'LightAlbum 的照片、相册与缩略图始终保存在本机，不会上传任何照片。' +
      '仅当您主动检查或安装更新时，应用才会访问 GitHub Releases 获取版本清单与更新包。',
    errors: {
      network:   '网络连接失败，请检查网络后重试。',
      source:    '无法访问更新源，请稍后重试。',
      manifest:  '更新清单无效，请稍后重试。',
      signature: '更新包签名验证失败，已拒绝安装。',
      download:  '更新包下载中断，请重试。',
      install:   '更新安装失败，当前版本不受影响。',
      unknown:   '更新过程中发生未知错误，请重试。',
    },
  },

  grid: {
    empty:       '没有找到照片',
    loadMore:    '加载更多',
    selectAll:   '全选',
    deselectAll: '取消全选',
    loadFailed:  '照片加载失败',
    loadFailedHint: '请检查图库文件夹是否可访问，然后重试',
    retry:       '重试',
  },

  common: {
    confirm:  '确定',
    cancel:   '取消',
    delete:   '删除',
    restore:  '恢复',
    close:    '关闭',
    save:     '保存',
  },
} as const
