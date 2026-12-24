<p align="center">English | <a href="README.zh-CN.md">中文</a></p>

<div align="center">
  <img src="crates/wu/resources/app-icon.png" alt="WuIDE" width="128">
  <h1>WuIDE</h1>
  <p>A fast, native code editor with built-in coding agents.</p>
  <p>Free, open source, and native. No WuIDE account; bring your own agents and API keys.</p>
  <p><a href="#download"><strong>Download</strong></a> · <a href="./FORK.md">What changed from upstream</a></p>
</div>

---

> **This is a personal fork.** It is built from [dstrml/wu](https://github.com/dstrml/wu), which is itself a fork of [Zed](https://github.com/zed-industries/zed). It has been modified: the product is renamed to **WuIDE**, the built-in agent list changed, and it ships its own bundled agent runtimes. See [FORK.md](./FORK.md) for the full list of changes. Releases here are built by this repository's CI from a tagged commit, with source and license links in each release.

WuIDE brings a native Rust editor and five coding-agent integrations into one workspace without requiring a separate editor account or subscription. Configure each agent with your own credentials or existing CLI account; provider usage may still incur charges.

## Features

- ⚡ **Native editing.** No Electron or webviews; built for responsive editing in Rust and GPUI.
- 🍃 **Memory-focused.** Designed to keep native editor and agent overhead low. See [historical upstream comparisons and WuIDE CI measurements](./docs/memory-benchmark.md); these are not current-version cross-editor results.
- 📈 **Tracked in CI.** Peak RSS and cold start are measured on demand and weekly; regressions warn without blocking merges. See the [advisory regression](./docs/memory-benchmark.md#ci-advisory-regression).
- 👾 **Coding agents included.** Built-in support for Claude Code, Codex, OpenCode, DeepSeek, and Pi, each switchable in settings.
- 🆚 **Compare agents.** Re-run a prompt with other configured agents and review their responses side by side.
- 🎛️ **Context controls.** Compact a conversation manually or enable automatic compaction, with retained IDE context recorded in snapshots.
- 🔎 **Project context for Pi.** The built-in Pi agent can read the repository map and diagnostics, and search the working tree including untracked files, through MCP tools.
- 🧠 **Agents start on demand.** Each agent process is spawned for a turn and released when the turn ends, instead of staying resident.
- ✨ **Beautiful by default.** Clean, modern look with a delightful UX.
- 🤫 **No editor account.** WuIDE itself does not require sign-in or include analytics or crash reporting. Individual agents may require provider sign-in or credentials.

## Download

Releases are on this repository's [releases page](https://github.com/Fenghu146/wuIDE/releases/latest).

- [macOS (Apple Silicon)](https://github.com/Fenghu146/wuIDE/releases/latest/download/IDE-aarch64.dmg)
- [macOS (Intel)](https://github.com/Fenghu146/wuIDE/releases/latest/download/IDE-x86_64.dmg)
- [Windows x86-64](https://github.com/Fenghu146/wuIDE/releases/latest/download/IDE-x86_64.exe)
- [Linux x86-64](https://github.com/Fenghu146/wuIDE/releases/latest/download/ide-linux-x86_64.tar.gz)
- [Linux AArch64](https://github.com/Fenghu146/wuIDE/releases/latest/download/ide-linux-aarch64.tar.gz)

On macOS and Linux you can also run:

```sh
curl -fsSL https://raw.githubusercontent.com/Fenghu146/wuIDE/main/script/install.sh | sh
```

### Install on macOS in three steps

These releases have no Apple Developer certificate, so macOS Gatekeeper blocks the first open.

1. **Download.** Get the disk image for your Mac from the [releases page](https://github.com/Fenghu146/wuIDE/releases/latest), open it, and drag WuIDE into `/Applications`.

2. **Clear the quarantine attribute or use Open Anyway.** Finder shows the app as "WuIDE", but the bundle file is `IDE.app` (kept so updates find the same path). Run this command in Terminal, then open it normally:

   ```sh
   xattr -dr com.apple.quarantine /Applications/IDE.app
   ```

   Without Terminal: open WuIDE once (you will see a "can't be opened" or "Apple could not verify" message), then go to **System Settings → Privacy & Security → Open Anyway** and confirm.

3. **Verify SHA-256.** Every release asset carries a digest on the release page; compare it locally. Do this between steps 1 and 2 if you want to check the file before opening it:

   ```sh
   shasum -a 256 IDE-aarch64.dmg
   ```

Windows releases are unsigned too: SmartScreen shows a warning on first launch. Click **More info**, then **Run anyway**.

See [docs/INSTALL.md](./docs/INSTALL.md) for the per-platform details.

## Updates

Automatic updates are **on by default** and point at this repository's own releases, not upstream's. A check runs once at startup and then every 12 hours. It only notifies: the title bar shows **Update Available**, and a notification card offers **Download and Install** or **Skip This Version**. Nothing is installed until you click.

Two things worth knowing:

- The download is verified against the SHA-256 digest GitHub publishes for the asset. That catches a corrupted transfer, but it does **not** prove who built the file. If you would rather not trust a downloaded update, turn `auto_update` off in settings and install releases by hand after checking the digest.
- This repository has to stay **public** for updates to work: the client fetches release metadata anonymously, and a private repository's releases return 404 without a token.

## Network access

WuIDE sends no analytics, no crash reports, and no usage telemetry. It does make these outbound requests, which you can audit in the source:

| What | Where | When |
| --- | --- | --- |
| Release metadata for updates | `api.github.com/repos/Fenghu146/wuIDE/releases` | at startup, then every 12 hours |
| Extension index and extension downloads | `api.zed.dev` (via the `server_url` setting, still `https://zed.dev`) | when you open the extensions view or a language needs an extension |
| Node runtime download | `nodejs.org`, only while packaging, never at runtime | during a build |
| Your coding agents' own API calls | whatever provider you configured | when you send a message to an agent |

If you want the editor to stop talking to the extension registry, set `"server_url"` in your settings to an endpoint you control, or leave the extensions view alone.

## Building

WuIDE builds the same way Zed does. See the [Zed development docs](https://zed.dev/docs/development), [FORK.md](./FORK.md) for the fork-specific packaging notes (bundled agent runtimes, icon and bundle scripts), and [SYNC.md](./SYNC.md) for how this fork tracks upstream.

## License and source availability

WuIDE is distributed under **GPL-3.0-or-later**, with Apache-2.0 components where marked. The top-level [LICENSE](./LICENSE) names both; the full texts are [LICENSE-GPL](./LICENSE-GPL) and [LICENSE-APACHE](./LICENSE-APACHE), and [NOTICE](./NOTICE) records the upstream attribution this fork carries. The checked-in [THIRD-PARTY-NOTICES.txt](./THIRD-PARTY-NOTICES.txt) is a historical report; current releases generate fresh dependency and asset notices and include separate runtime notices.

Bundled third-party runtimes have their own licenses, shipped alongside them:

- Node.js — MIT, plus the licenses of its own dependencies
- `@brokkai/dsh-acp` — MIT
- `pi-acp` — MIT
- `@earendil-works/pi-coding-agent` — MIT

This is a personal fork, not an upstream release. Because the code is GPL, anyone you give a build to is entitled to the corresponding source. Share the exact release tag, license asset, and applicable corresponding source. The tagged repository contains the project source, build scripts and pinned dependency manifests; preserve and provide other required corresponding source if the archive alone is insufficient. See [distribution compliance checks](docs/license-compliance.md).

## Acknowledgements

Thanks to the [Zed](https://github.com/zed-industries/zed) team for building an excellent editor and releasing it as open source, and to [dstrml](https://github.com/dstrml/wu) for the memory-focused fork this one is based on. Neither project endorses this fork.
