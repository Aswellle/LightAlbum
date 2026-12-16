# OCR 模型与运行时：第三方组件、许可与来源

LightAlbum 的图片文字搜索使用以下第三方组件。所有组件均在本机运行，
不向任何服务器发送图片、像素、路径或识别结果；模型只在用户首次启用
OCR 时从固定地址下载。

## 1. PP-OCRv6 small（检测 + 识别）

| 项目 | 内容 |
|---|---|
| 上游项目 | PaddleOCR（PaddlePaddle） |
| 模型仓库 | `PaddlePaddle/PP-OCRv6_small_det_onnx`、`PaddlePaddle/PP-OCRv6_small_rec_onnx` |
| 固定 revision | det `28fe5895c24fd108c19eb3e8479f4ab385fbfc62`；rec `b8f84f0b80c529de40b4fbb3544b84fa7233a513` |
| 许可 | Apache License 2.0 |
| 技术报告 | arXiv:2606.13108 |
| 官方页面 | https://huggingface.co/PaddlePaddle/PP-OCRv6_small_det 、https://huggingface.co/PaddlePaddle/PP-OCRv6_small_rec |

下载文件与校验值（应用内置，不信任任何运行时输入）：

| 文件 | 字节数 | SHA-256 |
|---|---|---|
| det `inference.onnx` | 9,880,512 | `d73e0058b7a8086bbd57f3d10b8bcd4ff95363f67e06e2762b5e814fe9c9410e` |
| rec `inference.onnx` | 21,159,378 | `5435fd747c9e0efe15a96d0b378d5bd157e9492ed8fd80edf08f30d02fa24634` |
| rec `inference.yml`（仅用于提取识别字典，150,579 字节） | 150,579 | `ab078671bb49f06228eadccd34f1bb501e157f7a047095ffb943ba81512c77d1` |

说明：

- 模型资产归 PaddlePaddle / PaddleOCR 项目所有，LightAlbum 不主张对其拥有
  任何权利，也不暗示 PaddleOCR 或 PaddlePaddle 对 LightAlbum 的背书。
- 模型文件不随安装包分发，首次启用 OCR 时由应用下载并做 SHA-256 校验；
  校验失败不会安装，旧版本保持可用。
- 识别字典来自模型仓库的 `inference.yml`，安装时转存为本地 `rec_dict.json`。

## 2. ONNX Runtime

| 项目 | 内容 |
|---|---|
| 组件 | ONNX Runtime 1.31.0（CPU Execution Provider） |
| 许可 | MIT License |
| 版权 | Copyright (c) Microsoft Corporation |
| 上游 | https://github.com/microsoft/onnxruntime |

`ort` 2.0.0-rc.15（Rust 绑定，MIT/Apache-2.0 双许可，https://github.com/pykeio/ort）
在构建时获取预编译的 ONNX Runtime 并静态链接进应用。Windows 上预编译包会
动态使用系统提供的 `DirectML.dll`，但 LightAlbum 只使用 CPU EP，不要求
DirectML 可用。

## 3. 其他相关依赖

| 组件 | 用途 | 许可 |
|---|---|---|
| `ureq` 3 | 模型下载（HTTPS） | MIT/Apache-2.0 |
| `serde_yaml_ng` 0.10 | 解析模型仓库的 `inference.yml` | MIT/Apache-2.0 |
| `sha2` 0.11 | 模型文件 SHA-256 校验 | MIT/Apache-2.0 |

## 4. 分发与合规检查清单

- [ ] 发布包内保留本文件与 Apache-2.0 许可全文（`docs/implementation/LICENSE-APACHE-2.0.txt`，模型下载页面同时提供）。
- [ ] 模型下载地址固定为 Hugging Face 官方仓库的固定 revision；不得改为
      镜像或用户可配置地址。
- [ ] 不把 PaddleOCR/PaddlePaddle 商标用作 LightAlbum 的名称、图标或背书暗示。
- [ ] 若未来更换模型版本，必须同时更新内置 SHA-256、revision、识别字典与
      本文档，并提高 `OCR_ENGINE_ID` 使旧索引按新引擎重建。
