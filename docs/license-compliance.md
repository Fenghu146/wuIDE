# Distribution license checks

WuIDE is a modified fork of [Wu](https://github.com/dstrml/wu), itself a
fork of [Zed](https://github.com/zed-industries/zed). Preserve the GPL-3.0-or-later
and marked Apache-2.0 components, their notices, and the modification history.
See Zed's [software overview](https://zed.dev/software-overview) and the
[GPLv3 text](https://www.gnu.org/licenses/gpl-3.0.html), especially sections
5–6, as well as [Apache-2.0](https://www.apache.org/licenses/LICENSE-2.0).
This checklist is not a legal opinion or clearance certification.

## Release checklist

- Publish license and source links for **each** binary artifact, including
  standalone remote-server archives. Keep the matching tagged checkout,
  `Cargo.lock`, agent runtime `package-lock.json`, `RUNTIMES.json`, and the
  build scripts. Retain or provide covered dependency source, modifications,
  build/install material and other Corresponding Source as required; exact
  commit links alone do not prove the full legal obligation has been met.
- Generate `licenses.md` in strict mode from the locked Rust dependency
  graph for the union of desktop and remote-server targets. Do not set
  `ALLOW_MISSING_LICENSES` for distribution. Preserve theme, icon, sound,
  font and manually vendored source notices. The Linux remote server uses
  static musl; its [musl 1.2.2 copyright notice](https://git.musl-libc.org/cgit/musl/tree/COPYRIGHT?h=v1.2.2)
  accompanies the report. Confirm the toolchain and system musl versions
  and refresh this notice when the shipped native libraries change. Attach `release-licenses.txt`
  with GPL/Apache texts and the fresh report to the release.
- Retain the Node.js and npm package notices and DSH exact-version dependency
  and supplemental reports under `crates/wu/resources/agents/licenses/`.
  See the adjacent `VERSIONS.md`. Windows bundles also contain original
  Microsoft Terminal ConPTY/OpenConsole and AMD AGS notices under
  `third-party-licenses`. Check the actual archives/installers.
- The pinned `proxy-agent-negotiate@1.1.0` npm metadata declares MIT, but
  the package and corresponding upstream revision contain no separate license
  file. The supplemental notice records this and the sibling package's MIT
  text (not as invented copyright attribution). Obtain exact licensing/notice
  confirmation from the upstream rightsholder if needed before distribution,
  or select a verified compatible dependency.

## Artwork, names and website

The app icon's recorded provenance in FORK.md describes AI-assisted artwork
using reference imagery, without identifying a license for that reference.
Public availability does not establish permission. Record the reference and
rights, or replace with independently created artwork whose provenance is
recorded; the existing notice is not a claim of clearance or infringement.

Provider names and logos identify integrations, not endorsement. Separate
brand and artwork permissions may apply even when the code is GPL/Apache;
see the [Zed brand guidelines](https://zed.dev/brand) and
[OpenAI brand guidelines](https://openai.com/brand/). Do not assume that
the upstream software license grants trademark rights.

The inherited website and Flatpak metadata still refer to upstream identity
and infrastructure. Do not deploy them unchanged as official WuIDE services;
audit branding, screenshots and domains first. Website font and UI-icon
notices are placed alongside the assets in `website/public/`; IBM Plex font
terms are from the [IBM Plex project](https://github.com/IBM/plex/blob/master/LICENSE.txt).
