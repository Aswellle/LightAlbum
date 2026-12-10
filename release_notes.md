# LightAlbum v0.7.3

> 这一版修复应用内更新下载反复失败的问题：更新包改为从发行页的稳定地址获取，网络中断时会自动重试。

## 修复

- **应用内更新下载失败** —— 更新包的下载地址不再经过会限流的接口，改为直接从发行页获取；此前连续重试后会被更新源拒绝，只能看到「更新包下载失败」。
- **下载中断后自动重试** —— 网络抖动导致下载中断时会自动重试两次（间隔 2 秒、5 秒），不必每次从头手动重试；更新源明确拒绝或签名校验失败时不会重试。

## 下载

| 平台 | 文件 |
|------|------|
| Windows (x64) | `LightAlbum_0.7.3_x64-setup.exe`（推荐，支持应用内更新）或 `LightAlbum_0.7.3_x64_en-US.msi` |
| macOS (Apple Silicon) | `LightAlbum_0.7.3_aarch64.dmg`（支持应用内更新） |
| Linux (x64) | `LightAlbum_0.7.3_amd64.AppImage`（支持应用内更新）或 `LightAlbum_0.7.3_amd64.deb` |
| Linux (Fedora/RHEL, x64) | `LightAlbum-0.7.3-1.x86_64.rpm` |

完整变更日志：[CHANGELOG.md](https://github.com/Aswellle/LightAlbum/blob/v0.7.3/CHANGELOG.md)
