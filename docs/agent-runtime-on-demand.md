# Node 运行时按需下载（设计说明）

这篇是 A3 的设计说明。本轮**不改实现**：打包脚本、客户端行为都保持原样，只把现状、可选方案和落地顺序写清楚。

## 现状

### 运行时清单

`crates/wu/resources/agents/RUNTIMES.json`（`schemaVersion: 1`）是运行时清单的唯一真源，`VERSIONS.md` 是它的人读版。它已经描述了按需下载需要的大部分东西：

- **node 24.22.1**：每个 target 一条记录，带下载 URL 和 SHA-256。Windows 是单独的二进制，其余平台是 `tar.gz`，额外记了压缩包的 `archiveSha256` 和内层二进制的 `sha256`（`innerPath` 指向 tar 包里的 `bin/node`）。
- **dsh-acp 0.5.0**：从 npm tarball 里按 target 取内层的原生二进制，每个 target 一个 `sha256`。
- **node_modules**：`npm ci` 按 `package-lock.json` 安装，记了 `lockfileSha256` 和顶层包版本（`pi-acp` 0.0.34、`@earendil-works/pi-coding-agent` 1.5.1）。

### 抓取与校验

`script/agent-runtimes.js` 有 `fetch` 和 `verify` 两个子命令，参数是 `--target`、`--agents-dir`、`--cache-dir`：

- `fetch` 下载到缓存目录（`WU_RUNTIME_CACHE_DIR`，没设时是临时目录下的 `wu-agent-runtimes`），缓存按 SHA-256 分目录，node_modules 按 lockfile 摘要分目录；
- `verify` 不联网，按同一份清单校验已经装好的运行时目录。

shell wrapper 是 `script/fetch-agent-runtimes` 和 `script/verify-agent-runtimes`，Windows 那边 `script/bundle-windows.ps1` 直接调 `node script/agent-runtimes.js`。

### 打包时

三个打包脚本都会在编译前 fetch + verify（离线可用 `WU_USE_COMMITTED_RUNTIMES=1` 或 `WU_FETCH_RUNTIMES=0` 跳过下载），然后把运行时拷进产物：

- `script/bundle-mac`：把运行时拷进 app bundle；
- `script/bundle-linux`：拷进 tar.gz；
- `script/bundle-windows.ps1`：把 `node.exe`、`dsh-acp.exe`、`node_modules` 拷进 Inno 安装目录，并剪掉 node_modules 里的 `.map` / `.ts` / `.tsbuildinfo` / `.md` / 类型声明和 `test` / `tests` / `__tests__` / `examples` / `docs` 目录。

### 体积现状

仓库里已经提交了 6 个平台的 dsh-acp 原生二进制：

| 文件                          |       字节 |
| ----------------------------- | ---------: |
| `dsh-acp-darwin-aarch64`      | 13,429,040 |
| `dsh-acp-darwin-x86_64`       | 14,755,096 |
| `dsh-acp-linux-aarch64`       | 13,604,800 |
| `dsh-acp-linux-x86_64`        | 16,021,784 |
| `dsh-acp-windows-aarch64.exe` | 14,538,752 |
| `dsh-acp.exe`                 | 16,805,888 |

六个平台合计 89,155,360 字节，每次发版只会带上其中一个。

node 和 node_modules 不在仓库里（打包时下载），所以仓库里**没有**它们的体积记录。这是 A3 要动体积预算之前的第一个缺口：预算文件现在只能约束整包产物，约束不到运行时占了多少。

## 目标

把 node 和 node_modules 从「每个安装包都带一份」改成「需要的时候再下载」，并且下载行为可验证、可离线、可回落。

## 候选方案

### A. 客户端按需下载（推荐）

安装包只带最小的引导（或者什么都不带），客户端在第一次真正需要 agent 运行时的时候下载：

- 下载源用 `RUNTIMES.json` 里的 URL，校验用同一份文件里的 SHA-256；
- 下载到 `WU_RUNTIME_CACHE_DIR` 语义的缓存目录，按摘要分目录，和现在的构建缓存一个思路；
- 运行时准备失败（断网、校验不过、被墙）时，回落到安装包里那份（如果还带着的话）。

收益：安装包、Docker 镜像、CI 缓存都能瘦一大截。代价：首次使用要联网，离线用户第一次会失败；需要给用户看得懂的错误提示。

### B. 分渠道

保留「安装即用」的渠道（full：带全部运行时），再加一个 lite 渠道（不带运行时，按需下载）。

收益：默认渠道的用户完全不受影响，lite 渠道给愿意折腾的用户。代价：要维护两套安装包、两套更新逻辑、体积预算要按渠道分两套基线。

### C. 只搬 node_modules

node 本体和 dsh-acp 继续随包发（它们小而且是启动必需），只把 node_modules 改成按需下载。

收益：改动面最小，回落路径清楚（node_modules 是纯数据，坏了重新下就行）。代价：省下来的体积比 A 少。

推荐路径是 A 起步、B 作为过渡：C 的收益不足以单独做一轮。

## 能复用什么

这套机制不需要从零搭，仓库里已经有大半：

- `RUNTIMES.json` 已经是「target → URL + 摘要」的完整清单，客户端只要照着它下载和校验就行；
- `script/agent-runtimes.js` 的 `verify` 已经实现了校验逻辑（逐文件 SHA-256、lockfile 摘要、顶层包版本），客户端侧要么复用（把它抽成能嵌入的模块），要么照着实现一份 Rust 版本；
- `WU_RUNTIME_CACHE_DIR` 已经定义了缓存目录的语义，客户端沿用即可；
- `WU_USE_COMMITTED_RUNTIMES` / `WU_FETCH_RUNTIMES` 这两个开关证明了「离线时用本地那份」这个模式是仓库已经接受的做法，客户端的回落逻辑可以和它对齐。

真正缺的是：Rust 侧的下载与校验、缓存目录管理、用户可见的失败提示，以及一个随版本发布的、带摘要的运行时清单（现在的清单在仓库里，客户端要能拿到它，得考虑从 release 资产里取，或者在安装包里留一份）。

## 落地顺序

1. 在 `RUNTIMES.json` 里补上 node / node_modules 的体积字段（构建时记录），让体积预算能覆盖到运行时占用的份额；
2. 把 `script/agent-runtimes.js` 的校验逻辑抽成 Rust 侧的等价实现，并用同一份 `RUNTIMES.json` 驱动；
3. 客户端加一个「运行时准备」步骤：命中缓存就校验后直接用，未命中就下载到缓存目录再校验；
4. 加设置项决定是「随包带」还是「按需下载」，默认保持随包带（行为不变）；
5. 量出按需下载能省多少，再决定要不要把运行时从安装包里移除，以及要不要做渠道。

## 为什么这轮不动

- **基线还不稳。** 体积门禁刚落地，需要 1–2 次 release 的实测数据才有意义。在基线没站稳之前改运行时分发方式，量出来的是「两个都没稳的数」的差，结论不可信。
- **影响面比看起来大。** 运行时分发从「装完就有」变成「首次使用要联网」，离线用户、只装不用 agent 的用户、企业内网用户都是受影响面。
- **缺一个稳定的下载源。** 现在的清单指向 `nodejs.org` 和 `registry.npmjs.org`，没有自己的镜像和随版本发布的校验清单；直接让客户端依赖这两个站点，等于把发版可用性交给第三方。
- **这轮的主线是可观测和约束。** 本轮先让体积「看得见、卡得住」（预算文件 + 判定脚本 + 独立 release），A3 是这套基线稳定之后的下一轮。

## 失败模式

| 场景                          | 处理                                                     |
| ----------------------------- | -------------------------------------------------------- |
| 下载中断                      | 保留已下载的临时文件，下次重试；不写进正式缓存目录       |
| 摘要对不上                    | 删掉缓存里的文件，提示用户重试；不回落到用旧版本冒充     |
| 首次使用没有网络              | 明确报错并指向「设置里切换到随包带」或「离线包」         |
| 平台/架构不匹配               | 用 target 三元组映射，找不到就报错，不猜                 |
| node 与 node_modules 版本错配 | 用 `lockfileSha256` 把两者绑定，锁文件摘要对不上就重新装 |
