# 分发体积预算与 remote server 独立 release

这篇说明本轮（`chore/release-size-budget`）对分发体积做的三件事：把 remote server 的产物从主 release 拆出来、给每个产物加一条体积预算、把 `[profile.release]` 的 strip 策略写清楚。

## 1. remote server 独立 release

### 做了什么

- `remote_server` job 产出的 5 个 `wu-remote-server-{os}-{arch}.gz` 不再进主 release 的 `files: artifacts/**`，而是由新 job `release_remote_server` 发成独立 release。
- 独立 release 的 tag 是 `remote-server-v<version>`（例如 `remote-server-v1.6.0`）。
- 独立 release 用 `make_latest: false` 发布，仓库的 latest release 永远是 IDE release。
- release notes 用 `.github/release/remote-server-body.md`，说明这批产物是什么、和主 release 的关系。

### 为什么 tag 不叫 `v<version>-remote-server`

`.github/workflows/release.yml` 的触发条件是 `on: push: tags: - v*`。tag 以 `v` 开头的话，发这个 release 会再触发一次 release workflow，形成自激的构建循环。`remote-server-v<version>` 不以 `v` 开头，落在触发条件之外。

### 客户端为什么不会下不到 remote server

客户端一直是从**同一个 release** 里按名字找资产的：

- `crates/auto_update/src/auto_update.rs` 的 `github_asset_name` 把 `wu-remote-server` 映射成 `wu-remote-server-{os}-{arch}.gz`；
- `release_asset` 在 `fetch_release` 拿到的那个 release 的 assets 里按名字找；
- `crates/remote/src/transport/ssh.rs` 的 `ensure_server_binary` 走 `get_download_url`（远端机器直接下载 URL）或 `download_server_binary_locally`（本地下载再上传），两条路最终都落到上面这个查找。

所以本轮在 `get_release_asset` 里加了一条查找链：

1. **remote server 的独立 release**：tag 是 `remote-server-v<version>`。
2. **IDE release**：1.6.0 之前发布的版本，remote server 资产本来就躺在主 release 里。

`tag_version` 也一并认识 `remote-server-v` 前缀，版本号仍然解析成 `1.6.0` 而不是 `remote-server-v1.6.0`。

### 客户端不知道自己的版本时（version = None）

客户端并不总是知道版本号：`crates/remote/src/transport/wsl.rs` 的 `ensure_server_binary` 在 Dev channel 下传的就是 `version: None`（Stable 传 `Some(AppVersion::global(cx))`）。如果只按已知版本去查独立 release，这条路径就会退回 `/releases/latest` 去找 `wu-remote-server-*.gz`——而拆分之后主 release 已经不带这个资产，必然失败。

所以查找链的第一步是：**先读客户端本来就会读的那个 IDE release（`/releases/latest`），用它的 tag 拼出 `remote-server-<tag>`**（例如 IDE release 是 `v1.6.0`，就查 `remote-server-v1.6.0`）。这样「知道版本」和「不知道版本」两条路径落到同一对 release 上。

两条路径都找不到时，错误信息会列出查过的 release（`no release carries the asset wu-remote-server-linux-x86_64.gz; searched: remote-server-v1.6.0, v1.6.0`），不再是笼统的「has no asset named」。

### 两个 release 是串联发布的

主 release 的 `needs` 仍然包含 `remote_server`，且仍然要求 `needs.remote_server.result == 'success'`：remote server 构建失败时，IDE release 一样不发。

拆分之后又多了一层：`release` job 现在也 `needs` 了 `release_remote_server`，也就是 **remote server release 先发，IDE release 后发**。如果 remote server release 没发出来，`release` job 的第一个步骤会直接失败，IDE release 也就不会被发出去。

理由：拆分之后，两个 release 是配套的。客户端下载 remote server 用的是「和 IDE 同版本的那个 release」，如果 IDE release 发出来了、remote server release 没发出来，客户端就彻底没有可下载的对象（回落到同版本 IDE release 也没用——那份已经不含 `.gz`）。串联之后，只有 remote server release 存在而 IDE release 不存在这种「孤儿」状态会出现（remote server 构建好、IDE 发布失败），而此时还没有客户端会去下载那个版本，问题面小得多。

### `/releases/latest` 为什么仍然指向 IDE release

客户端的 IDE 自动更新走 `/releases/latest`（`fetch_release(None)`）。这里有两重保证，不是一重：

1. **发布顺序**：remote server release 先发，IDE release 后发，GitHub 的 latest 是最近发布的非预发布 release，所以 latest 是 IDE release。
2. **显式设置**：remote server release 用 `make_latest: false` 发布，即使顺序被改、或者以后有人再发别的 release，这个 release 也不会被当成 latest。

残余风险是 GitHub 语义本身：「latest」永远是「最近发布的非预发布 release」。以后如果有人手工发一个不设 `make_latest: false` 的 release，latest 就会漂移——这与本次拆分无关，但值得在发版 checklist 里记住。

## 2. 体积预算门禁

### 基线

基线是 v1.5.2（2026-12-11 发布）各产物在 GitHub release 上的实测字节数。

主 release（IDE）：

| 资产                       |    基线（字节） |    预算（字节） |      余量 |
| -------------------------- | --------------: | --------------: | --------: |
| `IDE-aarch64.dmg`          |     247,832,677 |     261,000,000 |     +5.3% |
| `IDE-x86_64.dmg`           |     253,293,359 |     266,000,000 |     +5.0% |
| `ide-linux-aarch64.tar.gz` |     142,443,193 |     150,000,000 |     +5.3% |
| `ide-linux-x86_64.tar.gz`  |     142,807,795 |     150,000,000 |     +5.0% |
| `IDE-x86_64.exe`           |      73,476,770 |      78,000,000 |     +6.2% |
| **合计**                   | **859,853,794** | **905,000,000** | **+5.2%** |

remote server release：

| 资产                                 |    基线（字节） |    预算（字节） |      余量 |
| ------------------------------------ | --------------: | --------------: | --------: |
| `wu-remote-server-macos-aarch64.gz`  |      26,500,369 |      28,000,000 |     +5.7% |
| `wu-remote-server-macos-x86_64.gz`   |      28,210,786 |      30,000,000 |     +6.3% |
| `wu-remote-server-linux-aarch64.gz`  |      27,945,493 |      30,000,000 |     +7.4% |
| `wu-remote-server-linux-x86_64.gz`   |      31,072,055 |      33,000,000 |     +6.2% |
| `wu-remote-server-windows-x86_64.gz` |      29,403,031 |      31,000,000 |     +5.4% |
| **合计**                             | **143,131,734** | **152,000,000** | **+6.2%** |

两个 release 加起来是 1,002,985,528 字节（约 956.6 MiB），预算是 1,057,000,000 字节（约 1007.9 MiB）。

预算取「基线 + 5%」再向上取整到整兆。5% 覆盖的是同一份源码在不同机器、不同 Rust 小版本上产生的正常波动；再高的余量会让预算失去意义。

### 判定逻辑

- `script/size-budget.json`：阈值文件，上面两张表就是它的内容，另加一段基线来源说明。
- `script/check-size-budget.js`：判定脚本，用法 `node script/check-size-budget.js <scope> <目录>`。它把目录里的文件按名字和大小读出来，和阈值文件比。
- 三种违规：某个资产超过预算、预算里的资产在目录里找不到、目录里有预算没覆盖的文件。

挂载点有两处，都在产物齐了、发布之前：

- `release` job：下载完 artifacts、删掉 dSYM 和 remote server 资产之后，跑 `node script/check-size-budget.js main artifacts`；
- `release_remote_server` job：跑 `node script/check-size-budget.js remote-server artifacts-remote-server`。

### 为什么第一版是 advisory

阈值来自一次实测，而产物大小受 Rust 小版本、依赖升级、目标机器的链接器版本影响。第一版如果直接 required，第一次依赖升级把某个资产顶过预算就会卡住整条发版流水线，而那时候没有人来得及看一眼「这是不是真的该拦」。advisory 模式会把实测值和预算打进 run log，两次发版之后再把模式切成 required，预算才真的拦得住该拦的东西。

切换方式（三选一，优先级从高到低）：

1. 把 `release.yml` 里两个 job 的 `WU_SIZE_BUDGET_MODE` 改成 `required`（改动最小，回滚也最容易）；
2. 把 `script/size-budget.json` 的 `"mode"` 改成 `"required"`；
3. 临时验证：`WU_SIZE_BUDGET_MODE=required node script/check-size-budget.js main artifacts`。

命令行 `--mode` 的优先级最高，其次是环境变量 `WU_SIZE_BUDGET_MODE`，最后是阈值文件里的 `mode`。

## 3. `[profile.release]` 的 strip

`Cargo.toml` 的 `[profile.release]` 之前完全没有 strip 设置，现在显式写成 `strip = "none"`。这不是「没做」，而是刻意的选择：

- **发布出去的二进制已经被脚本 strip 过了。** `script/bundle-mac` 对 app bundle 里的 IDE 和 cli 副本跑 `strip -x`，`script/bundle-linux` 对 IDE 跑 `llvm-objcopy --strip-unneeded`、对 cli 跑 `--strip-debug --discard-all`，两个脚本对 remote server 也各自 strip 了一次。在 profile 层再 strip 一次，是把同一批产物 strip 两遍。
- **profile 层的 strip 会先砸掉 macOS 的 dSYM。** `script/bundle-mac` 用 `dsymutil` 从 `target/<triple>/release/IDE` 生成 `IDE.dSYM.zip`，它需要目标二进制里的调试信息。profile 层的 strip 在链接阶段就把调试信息拿掉，dSYM 会变成空壳。
- **profile 层的 strip 会波及 proc-macro crate。** 这正是 `script/build-macos` 用 `-C strip=none` 绕开的问题：rustc 1.97.1 在 macOS 27 上生成的 proc-macro dylib，一旦调试信息被 strip，dyld 就会拒绝加载（`mis-aligned LINKEDIT string pool`）。实测 profile 的 `strip` 会出现在 proc-macro crate 的 rustc 命令行上，而 `RUSTFLAGS` 里的 `-C strip=none` 只是靠「后写的覆盖先写的」压过它——这种靠参数顺序生效的覆盖关系，正是本轮要消除的东西。

写成 `strip = "none"` 之后，这三处不再互相覆盖：脚本是唯一 strip 发布产物的地方，profile 只是把这件事写明。

### 之后想真的瘦身，可以走哪条路

当前唯一没被 strip 的发布产物是 Windows 安装包里的 `IDE.exe` 和 `cli.exe`（`script/bundle-windows.ps1` 里没有任何 strip 调用），这也是 `IDE-x86_64.exe` 有 73,476,770 字节的原因之一。两个可选方向：

- **在 `script/bundle-windows.ps1` 里 strip。** 和 macOS/Linux 的做法一致，不动 dSYM，不动 proc-macro。代价是 Windows 安装包变小，但符号就没了，崩溃栈会难读一些。
- **用 per-package 的 profile 覆盖**（例如只给 `cli` 加 `[profile.release.package.cli] strip = "symbols"`）。同样不碰 IDE 的 dSYM，但会和 `script/bundle-linux` 对 cli 的 strip 重复。

两条路都还没做：它们都要先量一次实际省下多少字节，本轮先把基线和门禁立起来。

## 4. 风险与回滚

- **客户端回退逻辑**：`get_release_asset` 先查新 release、失败再回落旧 release。两边都拿不到时错误信息和以前一样（找不到资产）。回滚只需把 workflow 里的改动撤掉，客户端的回落分支会自然接住旧布局。
- **remote server 的下载路径**：SSH 走远端直接下载 URL，WSL 走本地下载再上传，两条都经过同一个查找函数，所以改动对两条路径同时生效。
- **发版顺序**：remote server job 先创建 release，IDE job 依赖其成功。配置更新签名公钥时，两者均创建 draft，由维护者离线签名后按相同顺序人工发布（见 [签名发行流程](update-signing.md)）。`make_latest: false` 保证 remote server release 不会成为 IDE 更新的 latest。
- **门禁**：`WU_SIZE_BUDGET_MODE=advisory` 时判定脚本永远返回 0，最坏情况是 run log 里多几行 warning。
- **回滚方式**：这个 PR 整体 revert 即可；`Cargo.toml` 的 `strip = "none"` 单独 revert 也不影响任何发布产物（发布产物的 strip 一直在脚本里）。
