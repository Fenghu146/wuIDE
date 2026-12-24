# WuIDE 分叉：改动说明

本仓库是 [dstrml/wu](https://github.com/dstrml/wu) 的分叉，目标是让这个内存友好的原生编辑器用起来更顺手。仓库保持 public，因为自动更新要匿名读取 GitHub release 元数据。以下是相对上游的全部改动。

## 1. 新增两个内置智能体：DeepSeek 与 Pi

- 之前内置三种智能体（Claude Code / Codex / OpenCode）且无法在界面上选择开关；现在新增 **DeepSeek** 和 **Pi** 两种，并在设置页提供每个智能体的显示开关（`agent_chat.agents.*`，至少保留一个可见）。
- 新增通用 ACP（Agent Client Protocol）驱动：`crates/agent_harness/src/acp.rs`，复用仓库已有的换行分隔 JSON-RPC 层（`jsonrpc.rs`），把 ACP 的 `session/update` 翻译成 Wu 的 `AgentEvent` 流。
- 两种智能体通过 ACP 适配器运行：
  - **DeepSeek**：内置 `dsh-acp` 原生二进制（`@brokkai/dsh-acp`，无需 Node）。
  - **Pi**：内置 Node 运行时 + `pi-acp` + `@earendil-works/pi-coding-agent`（打包时按 `RUNTIMES.json` 下载并校验到 `crates/wu/resources/agents/node_modules`，不再入库）。
- 类型系统改动：`HarnessId::{Dsh,Pi}`、`AgentKind::{DeepSeek,Pi}`、`AgentChatAgent::{DeepSeek,Pi}`、设置项 `agent_chat.agents.{dsh,pi}`，所有穷举 match 已补齐。

## 2. 智能体按需启动、闲置即退出

- 每个智能体在发起一轮对话时才 spawn 子进程，一轮结束即等待/终止（`kill_on_drop` + `interrupt_grace` 2s / `kill_grace` 3s），不常驻，保持内存友好。

## 3. 插件 / 配置与本机隔离

- 智能体的插件、凭据、会话状态默认落在自己的数据目录，不碰本机全局安装的智能体：
  - Windows：`%LOCALAPPDATA%\Wu\agents\<agent>`
  - macOS：`~/Library/Application Support/Wu/agents/<agent>`
  - Linux：`$XDG_DATA_HOME/wu/agents/<agent>`（回退 `~/.local/share/wu/agents`）
  - 可用环境变量 `WU_AGENT_DATA_DIR` 覆盖。
- DeepSeek 通过 `--data-dir` 指向该目录。
- Pi 额外准备私有 `$HOME`（`pi-home/.pi/...`），首次启动时从用户已有的 `~/.pi/agent` 导入 `auth.json` / `models.json` / `models-store.json` 与去掉 `packages`、`enabledModels` 的 `settings.json`——保留模型与凭据，不装载需要 `npm` 的全局扩展。之后这四个副本以沙盒内为准：每个副本旁边的 `*.wu-mirror` 账本记下真实文件与副本摘要，只有副本仍是上次镜像写入的内容时才跟随全局变化；在 WuIDE 会话里改过的模型/设置不会再被下一次启动的全局默认值覆盖。cc-switch 用户主动改了全局配置时，在「设置 → 智能体」点「从全局配置重新同步 Pi」（`Re-sync Pi from global config`）强制重新导入；删掉对应副本也能达到同样效果（被跳过的镜像会在日志里留一条说明）。
- 真实的 `~/.gitconfig` 会在 Pi 私有 `$HOME` 里留一份副本（`HOME` 已被隔离，git 看不到外面的那份）。副本带账本（`~/.gitconfig.wu-mirror` 记下真实文件摘要、副本摘要，以及副本是否被标记为沙盒自有）：只有副本仍是上次镜像写入的内容时才会刷新。Pi 在会话里执行 `git config --global` 改过的副本不会被下次启动覆盖，真实 `~/.gitconfig` 的变化仍会在副本未被改动时同步进来；想让它重新跟随真实配置，删掉 `pi-home/.gitconfig` 即可（被跳过的镜像会在日志里留一条说明）。升级前就存在、还没有账本的旧副本按修改时间判断：比真实配置新说明是沙盒里改过的，保留并记为沙盒自有（此后即使真实配置变化也不再覆盖）；更旧或时间相同说明只是镜像过时了，刷新。账本损坏或不可读时按同样规则保守保留，并在日志里说明。
- 私有 `$HOME` 也会把从 `$HOME` 推导安装位置的工具带进沙盒：`go install` 的默认 `GOPATH` 变成 `pi-home/go`、二进制落在 `pi-home/go/bin`，不是系统 GOPATH；其他以 `$HOME` 为基址的编译工具同理。IDE 启动的 gopls 走系统环境，且安装时显式设置 `GOBIN`（`crates/languages/src/go.rs`），与这个沙盒路径互不影响。智能体如果要给用户装可长期使用的工具，应显式指定目标目录（如 `GOBIN`）或在结果里说明装到了沙盒里，避免用户之后在系统 PATH 里找不到；只在本次会话里用的工具装在沙盒里没有问题。
- Windows 上 `USERPROFILE` 同样被重定向到 `pi-home`（`APPDATA` / `LOCALAPPDATA` 未改）。`winget install` 的便携包按 `%USERPROFILE%\AppData\Local\Microsoft\WinGet` 解析，因此会装进 `pi-home\AppData\Local\Microsoft\WinGet\{Packages,Links}`，这份副本不在用户 PATH 上，和用户真实的 WinGet 目录互不可见。内置 Pi 的会话提示（`APPEND_SYSTEM.md`）会告知这一点，并要求它在装用户要长期使用的工具时显式给 `--location`（指向沙盒外）或说明落点；不会再把「winget 报成功」当成全局可用。需要真正的全局安装时，请在普通终端里运行 winget。
- 以沙盒 `HOME` 运行的构建会把可重建的下载留在 `pi-home`：`.rustup/toolchains`、`.cargo/registry`、`.npm` 等目录很容易累积数 GB。设置 → 智能体对话 → 智能体数据提供「查看占用」按钮显示这些缓存的大小，「清理缓存」按钮只删除白名单里的 cargo、rustup、npm 与 Go 缓存目录；`.pi/agent` 下的 Pi 会话与凭据、`.gitconfig` 和 WinGet 安装内容都不会被碰到，不点按钮不会删除任何内容。清理入口读的是 `paths::agents_data_dir()`，因此 `WU_AGENT_DATA_DIR` 指向自定义目录时也能看到并清理对应缓存（`crates/agent_harness/src/sandbox_cache.rs`）。

### 3.1 沙盒 HOME 路径判定表（唯一权威，与 `crates/agent_harness/src/acp.rs` 中的表保持一致）

| 路径 / 变量 | 判定 | 依据 |
| --- | --- | --- |
| `HOME` | private（私有） | Pi 子进程拿到 `<data-dir>/agents/pi-home`；下面的子路径各有自己的判定。 |
| `USERPROFILE` | private（私有） | 所有平台都指向同一个 `pi-home`；Windows 上以此推导安装路径的工具因此落在沙盒里。 |
| `PI_CODING_AGENT_DIR` | private（私有） | 指向 `pi-home/.pi/agent`，Pi 的配置、凭据与会话留在沙盒内。 |
| `pi-home/.gitconfig` | mirror on start, merge on write（启动时镜像、写入时合并） | `mirror_git_config` 从真实 `~/.gitconfig` 播种；`MirrorRecord.adopted` 保住在沙盒里做的修改，真实配置的变化只在副本未被改动时才跟随。 |
| `pi-home/.pi/agent/{auth.json,models.json,models-store.json,settings.json}` | mirror on start, merge on write（启动时镜像、写入时合并） | `mirror_pi_config` 从全局 `~/.pi/agent` 播种（`settings.json` 去掉 `packages` / `enabledModels`）；同一账本保护沙盒内的修改，`resync_pi_from_global` 可手动强制重新播种。 |
| `GIT_CONFIG_GLOBAL` | pass through（直通） | WuIDE 不设置它：显式设置的值原样继承（提交身份另由 `git_identity_env` 转发或从真实配置推导）；未设置时 Git 用沙盒里镜像的 `pi-home/.gitconfig`。 |
| `XDG_CONFIG_HOME` | pass through（直通） | 不重定向，使用它的工具仍然读写用户真实的配置目录。 |
| `LOCALAPPDATA` / `APPDATA` | pass through（直通） | 不重定向；只有下面由 `USERPROFILE` 推导的 WinGet 根目录进了沙盒。 |
| WinGet 便携包根目录（`%USERPROFILE%\AppData\Local\Microsoft\WinGet`） | private but visible（私有但可见） | 随 `pi-home` 隔离；`APPEND_SYSTEM.md` 要求 Pi 用沙盒外的显式 `--location`，否则要说明实际落点。设置页声明这些安装内容会被保留，但不展示路径。 |
| 构建缓存根目录（`.cargo/{git,registry,target}`、`.rustup/{downloads,toolchains}`、`.npm`、`.cache`、`go/pkg/mod`） | private but visible（私有但可见） | 可重建，随沙盒隔离；#23 加入的「设置 → 智能体对话 → 智能体数据」显示占用，并按 `sandbox_cache.rs` 的 `CACHE_DIRECTORIES` 白名单清理。 |

「私有但可见」指用户能在 IDE 里找到并清理这些路径：#23 加入的「设置 → 智能体对话 → 智能体数据」提供「查看占用」和「清理缓存」，只处理上表最后一行的白名单缓存，并说明 `.pi/agent`、`.gitconfig` 与 WinGet 安装内容不会被删除；WinGet 的落点靠内置 Pi 的会话提示（见上文）告知用户，设置页不展示该路径。

## 4. 图标

- Windows / macOS / Linux 的图标全部换成分叉作者提供的插画：
  - `crates/wu/resources/app-icon.png`、`app-icon@2x.png`、`app-icon-dev.png`、`app-icon-dev@2x.png`
  - `crates/wu/resources/windows/app-icon.ico`、`app-icon-dev.ico`
  - `crates/wu/resources/Document.icns`
- 欢迎页/引导页沿用的 `assets/images/wu_icon.png` 现在是 `app-icon.png` 的逐字节副本（`sha256` 相同），旧鹿头图已删除。仓库里以 Wu 命名的图形资源只剩 `assets/images/wu_icon.png`、`assets/images/wu_logo.svg`、`assets/icons/wu_mark.svg`、`assets/icons/wu.svg` 与 `assets/badge/v0.json` 内嵌的 `logoSvg`；后四个是同一份从新图标提炼的单色人物剪影，不再是鹿角 W。`assets/images/wu_logo.svg` 只被组件库预览（`crates/ui/src/components/image.rs` 的 `VectorName::WuLogo`）引用。
- **来源与授权**：这套图标（`app-icon*.png`、`windows/app-icon*.ico`、`Document.icns`、`assets/images/wu_icon.png`，以及上面那几个剪影图形）由项目作者使用 AI 图像生成工具制作，风格参考自公开发表的作品，再由作者选稿、裁切与定稿，作为本项目的一部分按 GPL-3.0 一并分发。作者不对"风格"主张排他权利，也不在此作超出本项目许可证的授权；若有第三方认为其中某张图与其权利相冲突，请通过仓库 issue 联系，核实后会替换或移除。
- `assets/badge/v0.json` 是 shields.io endpoint 格式的徽章定义（`label` / `message` / `logoSvg` / `logoWidth` 等），仓库内没有代码读取它，只在该文件被外部徽章链接指向时生效；其中的 `logoSvg` 同样换成了新剪影。

## 5. 自动更新指向本仓库的 release

- 自动更新查的是 `https://api.github.com/repos/Fenghu146/wuIDE/releases`，也就是本仓库自己发布的版本。常量直接写仓库现名 `wuIDE`，不再靠 GitHub 改名留下的 301 跳转。上游 `dstrml/wu` 的 release（资产名还是 `Wu-*`）不再被考虑——否则会把本地改动覆盖回上游版本。因为客户端是匿名 HTTP，没有 token 机制，**这个仓库必须保持 public**：私有仓库的 release 匿名拉不到（404）。
- **默认开启**（`assets/settings/default.json` 里 `auto_update` 为 `true`）；不想自动查就在设置里关掉。自动检查失败是静默的（只写日志、状态回 Idle），手动点「检查更新」失败才会在标题栏留下一个红色错误按钮。启动时查一次，之后每 12 小时一次，失败不退避。
- 自动检查只发通知、不直接装：状态进 `AutoUpdateStatus::Available`，标题栏出现“有可用更新”按钮，同时弹一张带“下载并安装” / “跳过这个版本”的通知卡。点了才下载（有 digest 时校验 SHA-256）、覆盖当前安装，下次启动提示已更新。菜单里的“检查更新”算手动检查，一路装到底。
- “跳过这个版本”写进 kvp 的 `auto-updater-skipped-version`，只有出现更高版本才会再提示；同一版本在一次会话里也不会重复弹卡。
- 资产名与打包脚本对齐：`IDE-{arch}.dmg`、`ide-linux-{arch}.tar.gz`、`IDE-{arch}.exe`（`github_asset_name`）。改名后对不上会让 `release_asset` 直接报 “has no asset named …”。资产是在版本比对**之后**才找的，所以一个不比当前版本新的 release 即使没有对应资产，也不会让检查失败。
- macOS 的挂载点改为解析 `hdiutil attach` 的输出，不再写死卷名：卷名取自 bundle 名，重命名成 WuIDE 之后写死的 `Wu` 会让 `rsync` 指向不存在的路径。Linux 同理，包内目录是 `ide.app` + `libexec/ide`。

## 6. 打包

- `script/bundle-windows.ps1`：把 `crates/wu/resources/agents/` 中对应架构的 `node.exe`、`dsh-acp`、`node_modules/` 与 `licenses/` 复制进安装包；`crates/wu/resources/windows/zed.iss` 增加 `agents\*`、`LICENSE.txt`、`NOTICE` 条目。
- `script/bundle-mac`：把对应架构的 `dsh-acp-darwin-*` 复制到 `Contents/Resources/agents/dsh-acp`。
- `script/bundle-linux`：把 `dsh-acp-linux-*` 复制到 `libexec/agents/dsh-acp`，并带上 `node` 与 `node_modules/`。
- `script/fetch-node`：手动下载固定版本（当前 `24.22.1`）的官方 Node 并按 `SHASUMS256.txt` 校验的工具，可用于修复本地运行时树；打包脚本现在默认由 `script/fetch-agent-runtimes` 统一获取 Node，不再调用它。
- `crates/wu/resources/agents/RUNTIMES.json` 是运行时版本、下载 URL 与 SHA-256 的机器可读唯一来源（`VERSIONS.md` 保留人读说明）：Node 各平台的摘要来自官方 `SHASUMS256.txt`，`dsh-acp` 六平台二进制来自官方 npm tarball，`node_modules` 由带 `integrity` 的 `package-lock.json` 固定。三个打包脚本**默认**调用 `script/fetch-agent-runtimes`：先下载到仓库外的缓存（默认系统临时目录，可用 `WU_RUNTIME_CACHE_DIR` 改），校验摘要后才安装到 `agents/`，再由 `script/verify-agent-runtimes` 离线校验。离线构建若本地已有完整运行时，可设 `WU_USE_COMMITTED_RUNTIMES=1`（或 `WU_FETCH_RUNTIMES=0`）跳过下载；此时缺少任何必需文件，打包会直接失败。可用 `node --test script/agent-runtimes.test.js` 离线测试校验器。
- 三个平台的打包脚本都会在缺少 `node`、`dsh-acp` 或 `node_modules/` 时直接失败，避免发出一个“设置里能看到智能体、点开却起不来”的包。
- 运行期在 exe 同级的 `agents/`、`resources/agents/`、macOS `Contents/Resources/agents/`、Linux `libexec/agents/` 中查找内置二进制。
- **单独拷 exe 使用时，必须把 `agents/` 一起拷到 exe 旁边（或设置 `WU_AGENT_BIN_DIR`）**，否则 DeepSeek 与 Pi 不可用。查找顺序：`WU_AGENT_BIN_DIR` → exe 旁的发版位置（同上）→ 从 exe 目录、进程 cwd 与当前会话的项目根目录向上找 `crates/wu/resources/agents` 或 `agents/` → `PATH`。成功解析一次后在同一进程内记住，后续轮次不再依赖 cwd；解析失败时错误信息会列出尝试过的目录。
- 许可证随包分发（GPL 要求）：三个平台的脚本都把 `LICENSE-GPL`、`LICENSE-APACHE`、`NOTICE` 放进包里（macOS `Contents/Resources/`、Linux `share/licenses/`、Windows 安装目录），Windows 安装器还用拼好的 `LICENSE.txt` 作为 `LicenseFile` 在安装前展示。内置运行时的许可证在 `crates/wu/resources/agents/licenses/`，版本与校验方式记在 `agents/VERSIONS.md`，缺文件时打包直接失败。

## 7. 产品名称统一为 WuIDE

- 显示名为 **WuIDE**（stable）/ **WuIDE Dev**（dev），来自 `ReleaseChannel::display_name()`：窗口标题、macOS 菜单栏与应用菜单、关于窗口、通知、设置页、命令面板、CLI 帮助、`--system-specs` 与扩展提示都用它。`Wu` 是更早一代显示名，`IDE` 是中间一代。
- 所有中英文界面字符串同步改过（`assets/locales/zh-CN` 里的键与译文都按新英文原文更新），`cargo test -p i18n` 校验“每个字符串都有中文、每个中文都有出处”。
- Windows：可执行文件仍叫 `IDE.exe`，`crates/wu/Cargo.toml` 的 `[[bin]] name` / `default-run` 仍是 `IDE`；改的是用户能看到的版本资源（`crates/windows_resources` 的 ProductName / FileDescription = WuIDE / WuIDE Dev）与安装器显示名（Add/Remove Programs、开始菜单与桌面快捷方式、右键菜单、向导里的 “Installing…”）。
- 安装目录仍是 `{autopf}\IDE`：`bundle-windows.ps1` 新增 `$appDirName`，`zed.iss` 的 `AppName` 用显示名、`DefaultDirName` 用 `{autopf}\{#AppDirName}`，所以安装器文案是 WuIDE，落盘路径不变，升级时继续沿用已有目录。
- macOS：bundle 目录仍是 `IDE.app`，`Contents/MacOS/IDE` 不变；`script/bundle-mac` 在 `cargo bundle` 之后用 `PlistBuddy` 把 `CFBundleDisplayName` / `CFBundleName` 写成 `WuIDE` / `WuIDE Dev`，Finder、Dock、菜单栏与“关于”面板显示新名字。
- Linux：`.desktop` 的 `Name=` 是 WuIDE / WuIDE Dev，`APP_ID`（`me.farshed.Wu` / `-Dev`，同时也是 .desktop 文件名）、`Icon=ide`、`Exec=ide` 与 `Categories=…;IDE;` 都不动——桌面环境靠它们记住固定项与默认应用。
- `paths::APP_NAME` 早已是 `WuIDE`，所以用户档案目录是 `%LOCALAPPDATA%\WuIDE`、`~/Library/Application Support/WuIDE`、`~/.config/wuide`；`migrate_legacy_data_dir` / `migrate_legacy_config_dir` 会把 `IDE` / `ide` / `Wu` / `wu` 旧目录**复制**过来（源目录保留）。
- 刻意不跟随显示名改的标识符：`IDE.exe` 与 macOS `Contents/MacOS/IDE`、发版资产名 `IDE-{arch}.dmg` / `IDE-{arch}.exe` / `ide-linux-{arch}.tar.gz`（`github_asset_name` 硬编码，老客户端靠它找资产）、安装目录 `{autopf}\IDE`、crate 名 `wu`、`wu`/`ide` CLI、`wu://` 与 `ide` URL scheme、bundle id / AppId（`me.farshed.Wu*`、Inno 的 AppId）、单实例互斥体、AppUserModelID、动作与设置 ID（`wu::*`）、`base_keymap` 的存储值 `Zed`、`user_agent` 与 ACP/DAP 的 client 标识。
- 主题名保留 `IDE Dark` / `IDE Light` / `IDE Dark Translucent`（图标主题 `IDE Classic`）：它们是写进用户 `settings.json` 的值，改名要再加一层别名迁移，收益只是措辞，故本轮不动。
- 界面标识统一：欢迎页/引导页 logo 用的是 `assets/images/wu_icon.png`，它与 `crates/wu/resources/app-icon.png` 是同一张图（逐字节相同），所以界面 logo 与安装包图标始终一致；欢迎页 tagline 统一为“不打扰你的编辑器”；DAP `client_name`、更新助手窗口标题、Appx COM surrogate 的 `DisplayName` 也改为 WuIDE。
- 智能体聊天里的思考动画用 `assets/icons/wu_mark.svg` 的单色遮罩（`crates/agent_chat/src/chat_style.rs` 的 `LOGO_PATH`，渐变扫光保留）；它和 `assets/icons/wu.svg` 内容一致，都是 `viewBox="0 0 24 24"` 的单个 `currentColor` 路径（所以 `LOGO_ASPECT` 是 1:1），只保留鲍伯短发、刘海转角、圆脸和肩线这些能认出人像的轮廓，眼睛高光、衬衫纽扣、小花等在遮罩里会糊成一团的细节都去掉了。`assets/icons/agent_pi.svg` 是 Pi 的方块像素图标。
- `README.md` / `README.zh-CN.md` / `docs/INSTALL.md` / `NOTICE` / `.github/release/body.md` 里的产品名与文案同步为 WuIDE；下载链接和资产名保持原样。

按上面的规则归类：

| 类别 | 是否改成 WuIDE | 例子 |
| --- | --- | --- |
| 用户可见的显示名 | 是 | 窗口标题、关于面板、菜单 |
| 持久化的设置/主题值 | 否（迁移成本） | 主题 `IDE Dark` |
| 二进制/资产/scheme 标识符 | 否（兼容性） | `IDE.exe`、`wu://`、`wu::*` |
| 翻译字符串 | 是（通过 locale 文件） | 条目数随版本变化，见 `assets/locales/zh-CN/` |

## 已知限制

- **内置运行时不再入库**：Node（`node.exe` / `node`，当前 24.22.1）、`dsh-acp` 六平台原生二进制与 `node_modules/` 都由打包脚本按 `RUNTIMES.json` 下载、校验后放入 `crates/wu/resources/agents/`，并在 `.gitignore` 中排除；打包机默认需要访问 `nodejs.org` 与 npm registry。离线构建只有在本地已有完整文件、且设置 `WU_USE_COMMITTED_RUNTIMES=1` 或 `WU_FETCH_RUNTIMES=0` 时才能跳过下载；缺少 `node`、`dsh-acp` 或 `node_modules` 时打包脚本仍直接失败，不会发出缺少智能体的包。
- **新克隆不再自带运行时**：`node_modules/` 与 `node.exe` 已从 git 删除（约 16,190 个文件、90MB）；六个 `dsh-acp` 预编译二进制也不再入库（额外减少 89,155,360 字节的检出文件）。源码检出首次使用内置智能体前，需先运行 `script/fetch-agent-runtimes`；直接跑打包脚本时它们默认会先抓取并校验，无须手动执行。离线跳过开关只在本地已有文件时有效。
- **不重写历史（本轮决定）**：现有克隆仍带着旧提交里的运行时，体积不会自动变小。刻意不改写历史，以免作废现有克隆和 `sync/*` 标签；若将来要清理旧对象，只能在各方协调好的独立操作中重写并重新打标签。
- **DeepSeek** 的 API 密钥可在「设置 → 智能体」里填入，保存到操作系统的钥匙串（macOS Keychain、Windows 凭据管理器、Linux Secret Service），条目地址为 `https://api.deepseek.com`，账户名为 `deepseek`，不再写进设置文件。设置文件里如果还有明文 `agent_chat.deepseek_api_key`（旧版本留下或手动编辑的），应用启动时把它迁移到钥匙串，写入成功后从文件删除；写入失败则保留明文并在日志里告警，密钥仍可继续使用。也继续支持 `DEEPSEEK_API_KEY` 环境变量与 `dsh-acp --api-key` 命令行参数。优先级为钥匙串 > 设置文件旧明文 > 环境变量 > 命令行参数；新对话菜单会在缺少密钥时标注 DeepSeek 未就绪。
- 若本机没有 Pi 配置，首次启动无法导入模型/凭据，需要在终端执行一次 `pi` 登录/配置，或用 cc-switch 写入一份。首次导入之后沙盒副本就是唯一来源：cc-switch 的后续切换不会自动生效，需要在「设置 → 智能体」点「从全局配置重新同步 Pi」手动拉取。
- Pi 的隔离 `$HOME`（`Wu/agents/pi-home`）里存着 API 凭据和完整会话记录，现在目录是 `0700`、文件是 `0600`（`acp.rs` 的 `restrict_to_owner`）。在修复之前它跟 umask 走，默认是 `0755`/`0644`，同机其他用户可读。
- **自动更新的信任边界（当前发行版仍未签名；本分支只提供基础设施）**：客户端仍比对 GitHub 为资产发布的 SHA-256 摘要，它只能证明下载的文件与 GitHub 上的发行包逐字节一致（完整性），不能证明是谁构建或上传的（发布者身份）。任何能向本仓库发 release 的人（token 泄露、CI 被投毒）仍能把代码推到所有安装上。`crates/auto_update/src/update_manifest.rs` 增加了可签名的 `update-manifest.json`：含清单格式版本、发布版本、按资产名索引的 SHA-256 摘要与可选发布页 URL；Ed25519 签名字节是清单 JSON 的十六进制编码（`digests` 用有序映射、字段顺序固定，保证签名字节稳定）。客户端在下载任何资产之前先取清单，验证签名、格式版本、清单版本与发布 tag 一致、目标资产有摘要；若 GitHub 也公布了摘要，两者必须一致。任一步失败就拒绝安装。下载后仍按原有逻辑再次计算 SHA-256，与来自已验证清单的摘要比对。
- **密钥生成、丢失与轮换**：私钥只能在维护者离线机器上生成并保管，绝不进入仓库或 CI；CI/发行只需在编译客户端时用 `WU_UPDATE_PUBLIC_KEY` 环境变量注入 32 字节公钥 hex，清单随发行包发布，不需要私钥。示例：`openssl genpkey -algorithm ed25519 -out update-signing.key` 生成密钥；`openssl pkey -in update-signing.key -pubout -outform DER | tail -c 32 | xxd -p -c 32` 导出公钥 hex；离线用 `openssl pkeyutl -sign -inkey update-signing.key -rawin -in manifest.json -out manifest.sig` 签名，再把签名字节转成 hex 填进清单的 `signature` 字段。未注入公钥时客户端拒绝所有清单（fail closed）；当前 CI 尚无签名步骤，所以**已发行的版本没有签名**，自动更新仍走 GitHub 摘要回退路径，发布者身份未被证明。单元测试里的一次性开发公钥和静态签名向量只用于测试，私钥不入仓库。私钥丢失后无法用旧公钥为新版本签发清单：需要生成新密钥、把新公钥编进新客户端、用新私钥重新签发清单，并在发行说明标注切换版本；仍运行旧客户端的用户只信任旧公钥，要继续更新必须保留旧私钥或用旧密钥签发一份指向新密钥的过渡清单。让 CI 在发行时自动签名并注入公钥是后续独立步骤，需要维护者离线密钥与仓库 secret，本分支不声称发行版已签名。

## 构建（Windows）

```powershell
# 需要 Rust 1.97.1、VS BuildTools 2022、Windows SDK
cd script
.\bundle-windows.ps1   # 打包安装器
# 或仅开发构建
cargo build -p wu --bin wu
```

> **重要：Windows 构建产物不能带 Low 完整性标签。**
> 如果构建目录在受限环境（例如 DSH 沙箱）里生成，`target\debug`、`wu.exe` 和 `agents\*` 会被打上
> `Mandatory Label\Low Mandatory Level`。以 Low IL 启动的 Wu 无法写入 `%LOCALAPPDATA%\Wu`
> 与 `%APPDATA%\Wu`，表现为启动提示“无法加载数据库文件”、设置开关全部失效、日志不落盘、
> Pi 初始化失败。打包或分发前执行：
>
> ```powershell
> icacls "$wu\target\debug\wu.exe" /setintegritylevel Medium
> icacls "$wu\target\debug\agents" /setintegritylevel "(OI)(CI)Medium" /T /C
> ```
>
> `target\debug\agents` 还必须同时具备 `node.exe` 与 `node_modules\`（Pi 的运行时）。