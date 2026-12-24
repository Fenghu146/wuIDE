<p align="center"><a href="README.md">English</a> | 中文</p>

<div align="center">
  <img src="crates/wu/resources/app-icon.png" alt="WuIDE" width="128">
  <h1>WuIDE</h1>
  <p>快速的原生代码编辑器，内置编程智能体。</p>
  <p>免费、开源、原生轻量化；无需 WuIDE 账号，接入自己的智能体与 API 密钥。</p>
  <p><a href="#下载"><strong>下载</strong></a> · <a href="./FORK.md">相对上游改了什么</a></p>
</div>

---

> **这是个人分叉。** 基于 [dstrml/wu](https://github.com/dstrml/wu) 构建，而后者又是 [Zed](https://github.com/zed-industries/zed) 的分叉。本仓库做了修改：产品改名为 **WuIDE**，内置智能体列表有增减，并自带打包好的智能体运行时。完整改动见 [FORK.md](./FORK.md)。这里的发行版由本仓库 CI 从打了 tag 的提交构建，对应源码就是本仓库。

WuIDE 将 Rust 原生编辑器与五种编程智能体集成于同一个工作区，不要求额外注册编辑器账号或订阅。你可以使用自己的 API 密钥或已有 CLI 账号配置智能体；供应商仍可能收取使用费用。

## 功能

- ⚡ **原生编辑。** 不用 Electron，也没有网页视图；基于 Rust 和 GPUI，面向流畅的编辑体验。
- 🍃 **低内存设计。** 以降低原生编辑器和智能体开销为目标。查看[历史上游对比数据与 WuIDE CI 测量](./docs/memory-benchmark.md)，这些并非当前版本的跨编辑器对比结果。
- 📈 **CI 持续跟踪。** 按需及每周测量峰值 RSS 与冷启动时间；出现回归只告警，不阻塞合并。见[非阻塞回归检查](./docs/memory-benchmark.md#ci-advisory-regression)。
- 👾 **内置编程智能体。** 直接支持 Claude Code、Codex、OpenCode、DeepSeek 和 Pi，每种都能在设置里单独开关。
- 🆚 **多智能体对比。** 用其他已配置的智能体重新运行同一个提示词，并排查看响应。
- 🎛️ **上下文管理。** 支持手动压缩或启用自动压缩，在快照中记录保留的 IDE 上下文。
- 🔎 **为 Pi 提供项目上下文。** 内置 Pi 智能体可通过 MCP 工具读取仓库地图和诊断信息，并搜索工作区（包括未跟踪的文件）。
- 🧠 **智能体按需启动。** 每个智能体进程只在一轮对话期间存在，一轮结束就释放，不常驻后台。
- ✨ **默认就好看。** 外观简洁现代，用起来也顺手。
- 🤫 **无需编辑器账号。** WuIDE 本身无需登录，没有内置统计或崩溃上报；具体智能体仍可能需要供应商账号或密钥。

## 下载

发行版在本仓库的 [releases 页面](https://github.com/Fenghu146/wuIDE/releases/latest)。

- [macOS（Apple 芯片）](https://github.com/Fenghu146/wuIDE/releases/latest/download/IDE-aarch64.dmg)
- [macOS（Intel 芯片）](https://github.com/Fenghu146/wuIDE/releases/latest/download/IDE-x86_64.dmg)
- [Windows x86-64](https://github.com/Fenghu146/wuIDE/releases/latest/download/IDE-x86_64.exe)
- [Linux x86-64](https://github.com/Fenghu146/wuIDE/releases/latest/download/ide-linux-x86_64.tar.gz)
- [Linux AArch64](https://github.com/Fenghu146/wuIDE/releases/latest/download/ide-linux-aarch64.tar.gz)

在 macOS 和 Linux 上也可以直接运行：

```sh
curl -fsSL https://raw.githubusercontent.com/Fenghu146/wuIDE/main/script/install.sh | sh
```

### macOS 安装三步走

这些发行版没有 Apple 开发者证书，所以 macOS Gatekeeper 会在首次打开时拦截。

1. **下载。** 从 [releases 页面](https://github.com/Fenghu146/wuIDE/releases/latest)下载适合你 Mac 的磁盘镜像，打开后把 WuIDE 拖进 `/Applications`。

2. **清除隔离属性，或用“仍要打开”放行。** Finder 里显示为「WuIDE」，但安装包文件名是 `IDE.app`（保留此名以便更新找到同一路径）。在终端运行下面的命令，然后正常打开：

   ```sh
   xattr -dr com.apple.quarantine /Applications/IDE.app
   ```

   不用终端也可以：先打开一次 WuIDE（会提示“无法打开”或“Apple 无法验证”），然后到 **系统设置 → 隐私与安全性 → 仍要打开**，确认即可。

3. **核对 SHA-256。** 每个发行资产在 release 页面上都有 digest，请在本地比对。如果想先校验再打开，可以在第 1 步和第 2 步之间做这一步：

   ```sh
   shasum -a 256 IDE-aarch64.dmg
   ```

Windows 发行版同样没有签名：首次启动会弹 SmartScreen，点 **更多信息**，再点 **仍要运行**。

各平台的细节见 [docs/INSTALL.md](./docs/INSTALL.md)。

## 更新

自动更新**默认开启**，查的是本仓库自己的 release，不是上游的。启动时查一次，之后每 12 小时一次。它只负责通知：标题栏出现**有可用更新**，同时弹一张带**下载并安装** / **跳过这个版本**的通知卡。不点就不会装。

有两点需要知道：

- 下载会用 GitHub 给该资产发布的 SHA-256 digest 校验。这能发现传输损坏，但**不能证明文件是谁构建的**。如果你不想信任一次下载来的更新，就在设置里关掉 `auto_update`，手动核对 digest 后自己装。
- 这个仓库必须保持 **public**，更新才能用：客户端是匿名拉 release 元数据的，私有仓库的 release 不带 token 会 404。

## 网络访问

WuIDE 不做统计上报、不发崩溃报告、不采集使用遥测。它确实会发起下面这些出站请求，都可以在源码里查证：

| 用途 | 目标 | 时机 |
| --- | --- | --- |
| 检查更新用的 release 元数据 | `api.github.com/repos/Fenghu146/wuIDE/releases` | 启动时一次，之后每 12 小时 |
| 扩展索引与扩展下载 | `api.zed.dev`（经 `server_url` 设置，目前仍是 `https://zed.dev`） | 打开扩展视图，或某种语言需要扩展时 |
| 下载 Node 运行时 | `nodejs.org`，只在打包时，运行期不会 | 构建过程中 |
| 智能体自己的 API 请求 | 你自己配置的供应商 | 你给智能体发消息时 |

如果不想让编辑器访问扩展仓库，可以把设置里的 `server_url` 指向你自己控制的服务，或者干脆不打开扩展视图。

## 构建

WuIDE 的构建方式和 Zed 一样。请看 [Zed 开发文档](https://zed.dev/docs/development)、[FORK.md](./FORK.md) 里分叉相关的打包说明（内置智能体运行时、图标与打包脚本），以及 [SYNC.md](./SYNC.md) 里跟进上游的方式。

## 许可证与源码获取

WuIDE 以 **GPL-3.0-or-later** 分发，标注的部分采用 Apache-2.0。根目录的 [LICENSE](./LICENSE) 明确列出这两者；全文见 [LICENSE-GPL](./LICENSE-GPL) 与 [LICENSE-APACHE](./LICENSE-APACHE)，[NOTICE](./NOTICE) 记录本分叉保留的上游署名。仓库中的 [THIRD-PARTY-NOTICES.txt](./THIRD-PARTY-NOTICES.txt) 是历史报告；发行版会重新生成依赖与资源许可证，并附带运行时的独立许可声明。

随包分发的第三方运行时各有自己的许可证，会一起附带：

- Node.js —— MIT，外加它自身依赖的许可证
- `@brokkai/dsh-acp` —— MIT
- `pi-acp` —— MIT
- `@earendil-works/pi-coding-agent` —— MIT

这是个人分叉，不是上游发行版。由于代码采用 GPL，拿到你构建产物的人有权获得对应源码。分享构建产物时，请同时提供精确发行 tag、许可证文件和适用的对应源码。发行 tag 包含项目源代码、构建脚本及锁定依赖清单；若源码归档不足以满足义务，还需保留并提供其他必需的对应源码。详见[分发合规检查](docs/license-compliance.md)。

## 致谢

感谢 [Zed](https://github.com/zed-industries/zed) 团队打造了这样出色的编辑器并把它开源，也感谢 [dstrml](https://github.com/dstrml/wu) 做出这个以内存为目标的、本仓库所基于的分叉。两个项目都不为本分叉背书。
