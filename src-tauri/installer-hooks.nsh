; src-tauri/installer-hooks.nsh
;
; Tauri v2 NSIS installer hooks (bundle.windows.nsis.installerHooks in tauri.conf.json).
;
; BUGFIX: the uninstaller previously only removed the installed program files —
; it never touched %APPDATA%\LightAlbum\ (library.db + thumbnails\), so every
; uninstall left the full photo library metadata and the (potentially multi-GB)
; thumbnail cache behind on disk with no way to reclaim it short of manually
; finding and deleting the AppData folder.
;
; This hook asks the user at uninstall time and only deletes app data if they
; opt in — deleting it unconditionally would be wrong for users who are just
; upgrading/reinstalling rather than actually leaving.

!macro NSIS_HOOK_POSTUNINSTALL
  ; /SD IDNO：静默卸载（uninstall.exe /S）默认保留数据，不弹窗。
  ; 应用内更新的 NSIS 安装流程（/P 或 /S）只覆盖程序文件，不执行卸载段，
  ; 因此不会触发本钩子；这里的默认值只影响用户主动的静默卸载。
  MessageBox MB_YESNO|MB_ICONQUESTION "是否同时删除 LightAlbum 的照片库数据？$\r$\n$\r$\n\
包括：相册分类、标签、收藏记录、缩略图缓存（不包括你的原始照片文件，原图从不会被删除）。$\r$\n$\r$\n\
数据位置：$APPDATA\LightAlbum" /SD IDNO \
    IDYES la_delete_data IDNO la_keep_data

  la_delete_data:
    RMDir /r "$APPDATA\LightAlbum"
    Goto la_uninstall_data_done
  la_keep_data:
  la_uninstall_data_done:
!macroend
