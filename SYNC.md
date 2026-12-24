# 跟进上游

本仓库是 [dstrml/wu](https://github.com/dstrml/wu) 的分叉。这份文档记录跟进方式、当前进度和冲突高发区。

## 当前状态

| 项目 | 值 |
| --- | --- |
| 上次合并的上游基线 | `41b71ce4`（2026-11-11，上游 `Bump to 1.2.2`） |
| 上游现状（2026-12-24 检查） | `main` 已到 `9749003`（`Fix input method reset on X11`，位于 1.8.1 之后）；尚未整体同步 |
| 本分叉版本 | 以 `crates/wu/Cargo.toml` 和发行 tag 为准 |
| 同步标记 | `sync/upstream-41b71ce4`（上一次是 `sync/upstream-12c1985`） |
| `upstream` remote | 已配置（2026-11-12） |

最近一次合并：2026-11-12，把上游 9 个 commit 合入，冲突 4 个文件。此后没有整体合并上游，但已选择性移植部分修复；下一次整体跟进跨度较大（上游 1.2.2 → 1.8.1 后），应单独排期，先跑 `script/sync-upstream --fetch` 看冲突面，不要顺手合并。

查看实时状态：

```sh
script/sync-upstream          # 汇总 + 上游缺失的 commit + 冲突高发文件
script/sync-upstream --fetch  # 先 fetch 再汇总
```

## 选择性移植（不改变同步基线）

- 2026-12-11：已移植 `0ff23c8d`、`f1a8f512`、`cb775634`、`4b202fe0`（Windows PATH、Node shim、安装路径及 sshfs-win 修复）；见 [#45 的评估记录](https://github.com/Fenghu146/wuIDE/issues/45#issuecomment-7625127974)。
- 2026-12-24：移植 [`b486619`](https://github.com/dstrml/wu/commit/b486619d738d69d5bb86739679a1d84940ebe679)（Wu/WuIDE 配置文件识别为 JSONC，保留 Zed 兼容路径）、[`cd394f3`](https://github.com/dstrml/wu/commit/cd394f32e7eabe906175f89e959b6256092ac359)（仅 Linux/Windows 终端上下文透传 Ctrl+S/Ctrl+T）、[`5e60888`](https://github.com/dstrml/wu/commit/5e60888f5b6fffed821ce3d2c152351c46240129)（文件夹大小后台扫描仅发布最终统计，保留取消和错误处理）。这不是完整同步，不更新 `sync/upstream-41b71ce4` 标记。

## 一次性配置

```sh
git remote add upstream https://github.com/dstrml/wu.git
git fetch upstream
```

## 每次跟进

```sh
script/sync-upstream --fetch   # 先看要合什么、可能冲突在哪
git merge upstream/main
git tag -a sync/upstream-$(git rev-parse --short upstream/main) -m 'Merged upstream'
```

用 `merge` 不要用 `rebase`：分叉已经有大量 commit，rebase 会重写历史，出事时看不出边界，也失去 `sync/*` 标记的对照意义。

## 冲突高发区

按改动密度排序，这些文件两边都动过，合并时最可能冲突：

| 区域 | 为什么冲突 |
| --- | --- |
| `crates/agent_harness/` | 本分叉在这里加了 ACP 驱动（`acp.rs`），上游同时在改 `claude.rs` / `codex.rs` |
| `crates/agent_chat/` | 本分叉加了 DeepSeek / Pi 两种智能体，上游在改会话与模型选择 |
| `crates/wu/Cargo.toml` | 本分叉改了 `[[bin]] name = "IDE"` 与 bundle 元数据 |
| `assets/locales/zh-CN/` | 本分叉补了大量中文翻译，上游也在加 |
| `crates/editor/src/mouse_context_menu.rs` | 本分叉加了「用智能体解释选中/修复诊断」两个菜单项（行级，好解） |
| `crates/editor/src/editor.rs` | 本分叉在 `fn tab` 加了编辑预测接受、在 `on_buffer_event` 加了 `refresh_edit_predictions` 钩子（行级） |
| `script/bundle-linux` | 两边都在改打包流程 |
| `Cargo.lock` | 必然冲突；冲突时删掉自己的那半，合并后跑 `cargo check` 让 Cargo 重算 |
| `.github/release/CHANGELOG.md` | 两边都在顶部加条目 |
| `crates/gpui/src/app/entity_map.rs` | 本分叉加了「首次租借位置」诊断（`EntityMap` 字段 + `lease`/`read`/`end_lease` 函数体 + panic 文案），上游同时在改这段；见下面「诊断手术单」 |

`Cargo.lock` 冲突的处理：

```sh
git checkout --theirs Cargo.lock   # 或手工删掉冲突标记
cargo check                        # 让 Cargo 重新解析
```

## 诊断手术单：让 `first leased at` 指到调用点（暂不做）

`fix/gpui-lease-diagnostics`（1.4.7）让双重租借的 panic 打印 `first leased at <file>:<line>`，
但这一行现在总是 gpui 内部：

| 调用 | 报出的位置 | 是什么 |
| --- | --- | --- |
| `entity.update(cx, ..)` | `crates/gpui/src/app.rs:2844` | `App::update_entity` 里的 `cx.entities.lease(handle)` |
| `entity.update_in(cx, ..)` | `crates/gpui/src/app.rs:2844` | 同上：`VisualContext::update_window_entity` 最终仍走 `view.update(app, ..)` |
| `entity.as_mut(cx)` | `crates/gpui/src/app.rs:3080` | `GpuiBorrow::new` 里的 `app.entities.lease(&inner)` |

行号以 1.4.6/1.4.7 为准，同步上游后会漂，改的时候按函数名找。

也就是说它能说明「是被 `update` / `as_mut` 借走的」，不能说明「是谁」。真正 abort 的那次（`stop_current_file`）
是「在 `update` 里又 `read` 同一个实体」，而 `read` 报的正是外层 lease 的位置，缺的这半条信息只能靠 backtrace 补。

**为什么停在内部行**：`#[track_caller]` 只在函数调用之间传播，**穿过闭包就断**
（闭包没有隐藏的 caller 参数，`closure_track_caller` 至今未稳定）。`App::update_entity` 的形态是
`self.update(|cx| { cx.entities.lease(handle) })`，所以 `Location::caller()` 取到的是闭包体那一行。
2026-11-24 用 rustc 1.97.1 实测：同一调用链直接调报调用方行号，放进闭包调就报闭包体行号；
只给 trait 方法声明加 `#[track_caller]`、impl 不加时，泛型转发也能拿到调用方行号。

**处方**（做完后 `first leased at` 指向用户写 `entity.update(cx, ..)` 的那一行）：

1. `crates/gpui/src/app/entity_map.rs`：给 `Entity::update`（:541）、`Entity::as_mut`（:551）、
   `WeakEntity::update`（:852）加 `#[track_caller]`（做第 4 条时再加上 `Entity::update_in`:572、
   `WeakEntity::update_in`:872）；给 `EntityMap` 加
   `lease_at(pointer, location: &'static Location<'static>)`，`lease` 改成
   `lease_at(pointer, Location::caller())`，`lease_locations` 存传进来的 location。
2. `crates/gpui/src/gpui.rs`：给 trait 声明 `AppContext::update_entity`（:194）、`AppContext::as_mut`（:203）
   加 `#[track_caller]`。impl 不用加（见上），除非 impl 里套了闭包。
3. `crates/gpui/src/app.rs`：`App::update_entity`（:2838）和 `GpuiBorrow::new`（:3078）在进闭包**之前**
   `let location = Location::caller();`，闭包内改用 `lease_at(handle, location)`。这是关键一步：
   闭包拿不到 caller，只能在进闭包前取下来。
4. `update_in` 要同样精确，得让每个 `VisualContext::update_window_entity` 的 impl 也照第 3 条办
   （它们都在 `with_window(|window, app| view.update(app, ..))` 的闭包里转发）：
   手写 impl 有 `async_context.rs:504`、`bench_context.rs:1078`、`test_context.rs:1112`；
   另有宏生成的 `derive_visual_context.rs:37`（`#[derive(VisualContext)]`）和
   `derive_app_context.rs:43`（`#[derive(AppContext)]`，当前只有 editor 的 `block_map.rs:320` 用）——改宏即可，不用改使用点。
   只做 1-3 条就能覆盖 `update`，而真正让我们 abort 的那次（`stop_current_file`）走的就是 `update`，
   所以 `update_in` 可以先不做。
5. `crates/gpui/src/app/test_app.rs:135` 的 `TestApp::update_entity` 也套了闭包，测试里会报 `test_app.rs:135`；
   测试辅助，不值得为它加管子，知道就行。

**改完多拿到什么**：`first leased at` 直接指向发起 `update` / `as_mut` 的源码行，
「`workspace.update` 里又 `read` workspace」这类 panic 一眼就能看出是谁先借走的，不必再符号化 backtrace。

**代价**：`gpui.rs`、`app.rs`、`entity_map.rs` 都是上游高频改动的文件，每次 `script/sync-upstream` 都要重解一遍。
只有第三次被「不知道是谁借走的」坑到、且 backtrace 不够用时再做。

## 上游的 Zed 同步 PR（不要合）

上游把「同步 Zed 上游版本」做成 PR，而不是直接推 `main`。截至 2026-11-12，有两个这样的 PR：

| PR | 标题 | 状态 |
| --- | --- | --- |
| [#42](https://github.com/dstrml/wu/pull/42) | Sync Zed v1.27.0 | closed，**未合并** |
| [#28](https://github.com/dstrml/wu/pull/28) | Sync Zed v1.26.2 | closed，**未合并** |

两个 PR 的作者都在描述里写了同一句话：

> Some files were committed with conflict markers. Check out this branch, resolve them, amend, and push.

也就是**它们带着未解决的冲突标记**，上游自己也没接受。实测合 PR#42 会产生 109 个冲突文件，
其中大量是 `crates/gpui/`、`crates/editor/` 这类上游同步过来的大改动，而本分叉只改了其中少数几处。

判断原则：

- **不要**把 `refs/pull/*/head` 合进本分叉。它们是上游内部的候选分支，上游还没接受。
- `script/sync-upstream` 只看 `upstream/main`，这是本分叉跟进上游的唯一来源。
- 想看上游有没有在准备 Zed 同步，看 PR 列表和 `script/UPSTREAM_VERSION` 的值变化即可。
  2026-11-12 双方都是 `v1.22.0`；PR#42 会把它提到 `v1.27.0`。

## 已知冲突的解法（2026-11-12 合并实测）

这 4 个文件每次合并大概率还会冲突，按下面的方式解：

### `crates/wu/Cargo.toml` 与 `Cargo.lock`

只冲突 `version` 那一行。**保留本分叉的版本号**（当前 `1.5.2`）。两条版本线互不对应（上游已到 `1.8.0`），取上游会让本分叉的版本跳变，`release.yml` 的 tag 校验也会对不上。

`Cargo.lock` 其余部分让 Cargo 重新解析：

```sh
# 解完冲突标记后
script/build-macos check -p wu --bin IDE
```

### `script/bundle-linux`

冲突在构建 IDE 二进制的那一行。两边都要保留：

- 本分叉的 `--bin IDE`（上游是 `--bin wu`）
- 上游的 aarch64 ICF 保护（`icf_args`），否则 ARM Linux 上会启动崩溃

```sh
icf_args=()
if [[ "$(uname -m)" != "aarch64" ]]; then
    icf_args=(-C llvm-args=-addrsig -C link-arg=-Wl,--icf=safe)
fi
cargo --config .cargo/bundle-config.toml rustc --release --target "${target_triple}" \
    --package wu --bin IDE -- -C linker="$CC" -C link-arg=-fuse-ld=lld ${icf_args[@]+"${icf_args[@]}"}
```

### `crates/agent_chat/src/agent_panel.rs`

上游把每个智能体的图标和色调抽成了 `agent_logo(kind)` / `agent_tint(kind)` 两个函数。**采用上游的函数化写法，但要把 DeepSeek 和 Pi 补进这两个函数**——上游版本不认识它们，直接取上游会编译失败（match 不穷尽）。

```rust
fn agent_logo(kind: AgentKind) -> IconName {
    match kind {
        AgentKind::Claude => IconName::AgentClaude,
        AgentKind::Codex => IconName::AgentCodex,
        AgentKind::Opencode | AgentKind::DeepSeek => IconName::AgentOpencode,
        AgentKind::Pi => IconName::AgentPi,
    }
}
```

同理，任何上游新抽出来的 `match AgentKind` 辅助函数，都要检查是否覆盖了 5 个变体。

### `.github/release/CHANGELOG.md`

上游会加一个 `## 1.2.x` 小节，但本分叉的版本线里没有这个号。把上游的条目放进 `## Unreleased`，并标注 `(from upstream)`，不要引入一个本分叉永远不会发布的版本号。

## 清理依赖时的陷阱（2026-11-19 实测）

`git_ui` 的 `remote_connection` 三行（普通依赖、dev-dependency、`test-support` feature 条目）看起来冗余但**是承重的**：`remote_connection` 里 match `RemoteConnectionOptions::Mock` 的臂随自身 `test-support` 门控，而 `Mock` 变体在 `remote` crate 里随 `remote/test-support` 门控。删掉这三行会让 `project_panel --tests` 等上下文里两边的 cfg 失配，炸出 E0004。cargo-shear / cargo-machete 会一直报它未使用——保留，并在 git_ui 的 `cargo-shear` ignore 清单里静默。同理要警惕的宏展开类“隐形承重”：`debug_panic!` 展开体引用 `log::`（`ui` / `outline_panel` 的 `log` 依赖），`RegisterComponent` derive 展开体引用 `component::`（五个 UI crate）。

## 已知的失败与平台差异（不要误认为是新问题）

- `cargo test -p editor --lib code_lens::tests::test_code_lens_resolve_only_visible` 在干净 HEAD 上也失败：`move_to_end` 后实际解析 `{60,70,80,90}`，期望 `{70,80,90}`。首个断言（顶部 5 行）精确通过，说明不是字体度量漂移；`code_lens.rs` 自 Zed 1.21 端口后只改过颜色。上游 CI 只有 linux-arm-crash-test / mac-dmg / release 三个工作流，不跑任何 `cargo test`，所以上游不会自己发现。
- `cli::InstallCliBinary` 刻意只在非 Windows 注册（处理器、菜单、onboarding 都已 `#[cfg]` 门控），zh-CN 翻译条目是静态 JSON 无法门控；已在 i18n 测试加了 `ACTIONS_MISSING_FROM_WINDOWS_BUILD` 白名单，Windows 上 `script/check-translations` 全绿。

## 合并后要检查的事

1. **`paths::APP_NAME`** 是否还是 `"WuIDE"`。上游不会动这一行，但如果合并时整块取了上游版本，改名会失效。
2. **`LEGACY_DATA_DIR_NAMES`** 是否还在 `crates/paths/src/paths.rs` 里，以及 `init_paths()` 里的两次 `migrate_legacy_*` 调用是否还在。
3. **`auto_update` 默认值**是否还是 `true`（`assets/settings/default.json`）。
4. **三个打包脚本**是否还带许可证复制逻辑（`LICENSE-GPL` / `LICENSE-APACHE` / `NOTICE` / `agents/licenses/`）。
5. **ACP 驱动**：`crates/agent_harness/src/acp.rs` 是否还在，`HarnessId::{Dsh, Pi}` 的穷举 match 是否还完整。
6. 跑一遍：

   ```sh
   cargo check -p agent_harness -p paths
   cargo test -p agent_harness -p paths
   cargo clippy -p agent_harness -p paths
   ```

   `cargo clippy` 要带 `--all-targets --all-features -- --deny warnings`，和 `script/clippy` 一致。
   不带这些参数时 `-p agent_harness` 的 lib target 不会被检查到。

   上游 `crates/agent_harness/src/usage.rs` 里的 `read_claude_credentials()` 在 Linux 上会触发
   `clippy::redundant_clone`（macOS 的 keychain 分支要用 `config_dir`，Linux 上不用）。
   本分叉已改成按 `as_deref()` 分支取值，两边都干净。

上游那些修复通常值得拿，比如 `Fix segfault on linux aarch64`、`Spawn console programs with CREATE_NO_WINDOW on windows`、`Fix model list order`。遇到与本分叉功能冲突时，优先保留上游的修复、把自己的改动挪到旁边。

## 版本号

本分叉的版本号见 `crates/wu/Cargo.toml`，上游最新发行标签为 `v1.8.1`（2026-12-24 检查）。两条线互不对应，所以**不要用版本号判断谁新**——用上面的 `script/sync-upstream` 和 `sync/*` 标记。

版本号也**不能**加 build metadata（`1.5.2+wu.1`）：Windows 安装器的 `VersionInfoVersion` 要求纯数字 `x.y.z.w`，加了会让打包失败。要区分分叉，用 git tag 而不是 crate 版本。

发版时用 `v<version>` 打 tag，`release.yml` 会校验 tag 与 `crates/wu/Cargo.toml` 一致，并检查 `.github/release/CHANGELOG.md` 里有对应条目。

## 上游远程现在指向哪里

`origin` 是本仓库（`Fenghu146/wuIDE`），`upstream` 是 `dstrml/wu`。`git push` 默认推 `origin`，不会误推到上游。

## 本机构建环境的一个坑（macOS 27 + rustc 1.97.1）

直接 `cargo build` 可能报：

```
error[E0463]: can't find crate for `sqlez_macros`
```

这不是代码问题，也不是 `Cargo.lock` 问题。原因是 rustc 1.97.1 在 macOS 27 上生成的 proc-macro dylib，一旦被 strip 掉 debug info，dyld 会拒绝加载，报 `mis-aligned LINKEDIT string pool`，于是所有用到该宏的 crate 都"找不到 crate"。

绕过方式是用 `script/build-macos` 代替 `cargo`：

```sh
script/build-macos check -p db --lib
script/build-macos test -p agent_harness
script/build-macos build -p wu --bin IDE
```

它只是额外传了 `-C strip=none`。打包脚本本来就会 strip 发布产物（`bundle-mac` 里的 `strip -x`、`bundle-linux` 里的 `llvm-objcopy`），所以这个绕过只影响本地 debug 构建，不会让发出去的二进制变大。

另外，`cargo build -p wu` 还需要完整 Xcode（Metal 工具链），只有 Command Line Tools 会在 `gpui_apple` 的 shader 编译处失败：`xcrun: error: unable to find utility "metal"`。`cargo check` 不受影响。
