<p align="center">
  <img src="app-icon.png" width="96" height="96" alt="MiSide Wallpaper Engine 图标">
</p>

<h1 align="center">MiSide Wallpaper Engine</h1>

<p align="center">
  把 Unity 场景变成 Windows 动态壁纸，让米塔跟着你的音乐点头。
</p>

<p align="center">
  <a href="https://github.com/TouMingQAQ/MisideWallaperEngine/releases/latest"><img alt="最新版本" src="https://img.shields.io/github/v/release/TouMingQAQ/MisideWallaperEngine?label=Release&amp;color=4c8dff"></a>
  <a href="https://github.com/TouMingQAQ/MisideWallaperEngine/releases"><img alt="发布附件总下载量" src="https://img.shields.io/github/downloads/TouMingQAQ/MisideWallaperEngine/total?label=Downloads&amp;color=6755dc"></a>
</p>

<p align="center">
  <a href="https://github.com/TouMingQAQ/MisideWallaperEngine/releases/latest"><strong>下载 Windows 版</strong></a> ·
  <a href="#快速上手">快速上手</a> ·
  <a href="docs/unity-integration.md">制作壁纸</a> ·
  <a href="#常见问题">常见问题</a> ·
  <a href="https://github.com/TouMingQAQ/MisideWallaperEngine/issues">反馈问题</a>
</p>

![主界面左侧显示实时频谱、波形和音频源，右侧预览并控制当前壁纸](docs/screenshots/main.png)

<sub>截图使用当前前端和示例数据。山湖画面用于演示预览区，实际画面取决于你导入的壁纸。</sub>

## 快速上手

首次使用需要下载 **一个主程序和一个壁纸包**。已有兼容的 Unity 壁纸时，只需下载主程序。

在 [最新版本的 Assets](https://github.com/TouMingQAQ/MisideWallaperEngine/releases/latest) 中选择对应文件。

| 文件 | 用途 | 如何使用 |
| --- | --- | --- |
| `*_x64-setup.exe` | 主程序安装版，推荐 | 运行安装程序。缺少 WebView2 时会引导安装。 |
| [`miside-wallpaper-engine-portable.zip`](https://github.com/TouMingQAQ/MisideWallaperEngine/releases/latest/download/miside-wallpaper-engine-portable.zip) | 主程序免安装版 | 完整解压，保留 `binaries/ProcessAudioCapture.dll`，再运行 `miside-wallpaper-engine.exe`。 |
| [米塔壁纸包 `Windows.x64._0.9.6_Beta_9.zip`](https://github.com/TouMingQAQ/MisideWallaperEngine/releases/download/v0.0.10/Windows.x64._0.9.6_Beta_9.zip) | 随 v0.0.10 发布的独立壁纸 | 保持 ZIP 格式，直接拖进主程序。也可以导入自己的壁纸包。 |

**运行环境**　Windows 10 / 11 x64，需安装 WebView2 运行时。按进程采集音频建议使用 Windows 11 或已更新的 Windows 10（2004 及以上）。

1. **导入壁纸**　把壁纸 ZIP 拖进主窗口，或打开「设置 → 壁纸库 → 导入压缩包」。只导入可信来源的壁纸，预览和应用时会运行包内的程序。
2. **应用到桌面**　在壁纸库中点击「预览」。确认画面正常后，点击「应用到桌面」。壁纸会显示在桌面图标下方。
3. **播放音乐**　在「当前监听进程」中打开「启用音频节奏」。默认跟随当前声音最响的进程，也可以固定选择播放器或浏览器。
4. **调整米塔的动作**　打开「设置 → 米塔」，开启「跟随鼓点」。可以分别调节低头和抬头速度，也可以开启「节拍预测」，让动作最低点对准鼓点。

> [!TIP]
> 默认情况下，关闭主窗口会收进系统托盘，壁纸和音频采集继续运行。要结束程序，请右键点击托盘图标，选择「退出」。

## 功能与界面

| 你想做什么 | 在哪里操作 |
| --- | --- |
| 只听音乐播放器，忽略其他应用的声音 | 在主界面选中播放器进程，查看 128 段频谱、波形、电平和 BPM。 |
| 换装、切换节日背景或调整点头幅度 | 在「设置 → 米塔」选择服装和背景，调整鼓点灵敏度、动态适配和跟拍速度。需要壁纸支持这些参数。 |
| 单独调整壁纸音量 | 用顶栏滑块或静音按钮控制壁纸进程，系统音量和播放器音量保持不变。 |
| 玩游戏时减少资源占用 | 在「设置 → 通用 → 暂停条件」启用遮挡检测，也可在电池供电或节能模式下暂停。 |
| 选择显示器或启用桌面交互 | 在「设置 → 通用」选择目标屏幕，按需开启鼠标键盘转发。锁定输入后，壁纸只显示画面。 |

<details>
<summary><strong>查看设置页截图</strong> · 壁纸库、米塔、音频、通用和关于</summary>

| 壁纸库 · 导入与管理 | 米塔 · 外观与跟拍 |
| :---: | :---: |
| [![壁纸库](docs/screenshots/settings-library.png)](docs/screenshots/settings-library.png) | [![米塔设置](docs/screenshots/settings-mita.png)](docs/screenshots/settings-mita.png) |
| **音频 · 采集与传输** | **通用 · 显示与性能** |
| [![音频设置](docs/screenshots/settings-audio.png)](docs/screenshots/settings-audio.png) | [![通用设置](docs/screenshots/settings-general.png)](docs/screenshots/settings-general.png) |

[查看关于页和诊断日志入口](docs/screenshots/settings-about.png)

</details>

## 常见问题

<details>
<summary><strong>频谱在动，壁纸为什么没有跟着音乐动？</strong></summary>

频谱在动说明主程序已收到声音。壁纸还需要接收并使用节奏数据。检查「设置 → 音频」里的 UDP 目标地址和端口，默认是 `127.0.0.1:47810`。米塔壁纸还要开启「跟随鼓点」，低头和抬头速度都应大于 0。

如果频谱也没有变化，先确认播放器正在出声，手动选中对应进程，再检查「设置 → 音频」里的采集内核状态。受保护的内容和独占模式音频可能无法采集。

</details>

<details>
<summary><strong>为什么导入失败，或者预览区是黑的？</strong></summary>

检查 ZIP 中是否包含完整的 Unity Windows 构建目录，包括主程序、同名的 `_Data` 目录、`UnityPlayer.dll` 及其余依赖。请勿把主程序免安装包或 GitHub 的 `Source code` 压缩包当作壁纸导入。

如果桌面显示正常，只有缩略图是黑的，请点击「预览」打开独立窗口。部分 DirectX 窗口不支持抓取缩略图，暂停期间也会停止抓图。若独立窗口正常但无法挂到桌面，检查壁纸是否要求管理员权限，建议让两个程序都以普通用户权限运行。

</details>

<details>
<summary><strong>可以给每块屏幕设置不同壁纸吗？</strong></summary>

当前同时运行一个壁纸实例，默认显示在主屏。可以指定另一块屏幕，或选「全部显示器」让同一张壁纸铺满整个虚拟桌面。屏幕高度或排列不一致时，跨屏显示可能出现黑边。

</details>

<details>
<summary><strong>目标帧率或渲染倍率为什么没有生效？</strong></summary>

这两项由 Unity 壁纸读取配置后执行。垂直同步可能覆盖目标帧率。Windows 上的动态分辨率需要 Direct3D 12 和壁纸工程配合，切换图形 API 会重启壁纸。具体配置见 [Unity 接入指南](docs/unity-integration.md)。

</details>

<details>
<summary><strong>如何排查崩溃或卡死？</strong></summary>

复现后打开「设置 → 关于 → 导出诊断日志」。在 [Issues](https://github.com/TouMingQAQ/MisideWallaperEngine/issues) 中写明应用版本、Windows 版本、复现步骤和发生时间。公开分享前请检查日志中的本机路径、进程信息和转储文件。

默认日志目录为 `%LOCALAPPDATA%\com.toumingqaq.miside-wallpaper-engine\logs`。也可以从「关于」页直接打开。

| 文件 | 适合排查的问题 |
| --- | --- |
| `host.log`、`host.log.1` | 启动、加载、自动暂停与恢复 |
| `crash.log`、`crash.log.1` | Rust panic、原生异常、界面或后台线程卡死 |
| `crash-*.txt` | 壁纸退出码、Windows 事件摘要、Unity 日志末尾与操作记录 |
| `crash-*.dmp` | 宿主原生崩溃，可用 WinDbg 或 Visual Studio 分析 |

</details>

## 制作自己的 Unity 壁纸

1. 把 [MisideAudioLink.cs](unity/MisideAudioLink.cs) 放入 `Assets/`，在场景中的空物体上挂载 `MisideAudioLink`。可以同时挂载 [AudioLinkDemo.cs](unity/AudioLinkDemo.cs) 验证收包和频谱效果。
2. 用 `Level` 控制亮度、`Spectrum` 驱动频谱柱，或在 `BeatThisFrame` 为真时触发动画。普通 Unity 程序需要实现这些响应逻辑才会跟随音乐。
3. 在 Player Settings 里开启 `Run In Background`，把 `Fullscreen Mode` 设为 `Windowed`。构建 Windows x64 版本，将完整输出目录压缩成 ZIP 后导入。

| 文档 | 内容 |
| --- | --- |
| [Unity 接入指南](docs/unity-integration.md) | 场景配置、输入系统、构建打包与故障排查 |
| [UDP 协议](docs/protocol.md) | 440 字节音频基础帧、可选的 24 字节 `NOD1` 扩展、配置包和输入包 |
| [接口契约](docs/api-contract.md) | 设置、运行状态、Tauri 命令与事件 |

## 从源码运行

在 Windows 上准备好 Node.js 和 npm、Rust stable（`x86_64-pc-windows-msvc`）、Visual Studio C++ 桌面开发工具、Windows SDK 和 WebView2。仓库已包含音频采集 DLL。

```powershell
git clone https://github.com/TouMingQAQ/MisideWallaperEngine.git MiSideWallpaperEngine
Set-Location MiSideWallpaperEngine
npm ci
npm run app:dev
```

`npm run app:dev` 同时启动前端和 Tauri 宿主。单独运行 `npm run dev` 只启动网页，桌面挂载和音频采集需要 Rust 后端。

<details>
<summary><strong>项目结构与运行原理</strong></summary>

| 模块 | 职责 |
| --- | --- |
| [前端](src/) | TypeScript + Vite，负责仪表盘、壁纸库、设置、波形和频谱绘制 |
| [Tauri 命令](src-tauri/src/commands.rs) · [壁纸库](src-tauri/src/library.rs) | 管理应用状态、后台扫描、ZIP 解压、索引和文件名编码 |
| [进程管理](src-tauri/src/unity.rs) · [Windows 桌面](src-tauri/src/win/) | 启动 Unity、挂载到 WorkerW、选择显示器、管理音量、暂停和输入转发 |
| [音频传输](src-tauri/src/audio_link.rs) · [节拍检测](src-tauri/src/beat.rs) · [点头分析](src-tauri/src/nod.rs) | 从进程音频提取频谱与节拍，估计 BPM，通过 UDP 向壁纸发送数据 |
| [故障诊断](src-tauri/src/crash.rs) | 监测心跳，记录异常退出、崩溃现场和转储文件 |

宿主通过 Windows Job Object 管理壁纸子进程，并在 `running.json` 中记录进程 ID 和可执行文件路径。若上次异常退出，下一次启动会核对两者再清理残留进程。

壁纸暂停时，宿主会跳过跨进程窗口操作。正常运行时，缩略图通过独立线程调用 `PrintWindow`，超时后跳过该帧。桌面处于前台时才会转发输入。使用新版 Unity Input System 的工程可直接读取 `PointerNormalized` 和 `PointerLeft`。

</details>

<details>
<summary><strong>检查、测试与发布</strong></summary>

```powershell
npm run check       # TypeScript 类型检查和 Rust 编译检查
npm run test:rust   # Rust 单元测试，部分采集用例需要音频设备
npm run app:build   # 构建 Windows 应用及 NSIS 安装包
```

构建产物位于 `src-tauri/target/release/`。安装包在 `bundle/nsis/`，分发免安装版时需保留主程序与 `binaries/ProcessAudioCapture.dll` 的相对位置。

发布前运行 `node scripts/set-version.mjs <版本号>` 同步五处清单。提交版本变更后，推送匹配的 `vX.Y.Z` 标签即可触发 [Release 工作流](.github/workflows/release.yml)。工作流会校验版本、构建前端、运行不依赖音频设备的 Rust 单测并发布安装包与免安装 ZIP。也可在 Actions 中手动运行并选择草稿发布。壁纸包需单独添加。

</details>

## 致谢

按进程采集 WASAPI 回环音频所用的 `ProcessAudioCapture.dll` 及采集与数字信号处理桥接代码来自 [TouMingQAQ/ProcessAudioCaptureUI](https://github.com/TouMingQAQ/ProcessAudioCaptureUI)。
