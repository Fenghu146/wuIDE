# Bundled agent runtimes

These files are redistributed inside the application bundle. Their licenses are
in `licenses/` and are copied next to them by the packaging scripts.

| File | Package | Version | License | Source |
| --- | --- | --- | --- | --- |
| `dsh-acp`, `dsh-acp-*.exe` | `@brokkai/dsh-acp` | 0.5.0 | MIT | https://github.com/BrokkAi/dsh-acp |
| `node`, `node.exe` | Node.js | 24.22.1 | MIT | https://nodejs.org |
| `node_modules/pi-acp` | `pi-acp` | 0.0.34 | MIT | https://github.com/svkozak/pi-acp |
| `node_modules/@earendil-works/pi-coding-agent` | `@earendil-works/pi-coding-agent` | 1.5.1 | MIT | https://github.com/earendil-works/pi |

`mcp/wu-repo-map/` is not a third-party package: it is Wu's own dependency-free
Node MCP server that lets Pi read the repository map, and it ships under this
repository's license.

## Machine-readable manifest

`RUNTIMES.json` in this directory is the single source of truth for versions,
download URLs and SHA-256 digests. This file is the human-readable companion.
The binary digests come from `nodejs.org`'s `SHASUMS256.txt` and from the
official `@brokkai/dsh-acp` npm tarball. `node_modules` is pinned by the
`integrity` entries in `package-lock.json`, whose own digest is recorded in the
manifest.

In the manifest, `sha256` is the digest of the installed file. For archives,
`archiveSha256` is the digest of the downloaded archive and `innerPath` is the
member to extract. Both are checked before a file is installed.

`script/bundle-mac`, `script/bundle-linux` and `script/bundle-windows.ps1` call
`script/fetch-agent-runtimes` by default: it downloads each runtime to a cache
outside the repository, verifies its digests, and only then installs it here.
They then call `script/verify-agent-runtimes`, which checks the installed tree
without network access. Offline builds that already have a complete local tree
can skip the fetch with `WU_USE_COMMITTED_RUNTIMES=1` (or
`WU_FETCH_RUNTIMES=0`); the bundle then fails if a required runtime is missing.
The cache defaults to the system temp directory and can be moved with
`WU_RUNTIME_CACHE_DIR`.

`node.exe`, `node`, the six `dsh-acp` platform binaries, and `node_modules/`
are not committed. On a fresh
checkout, `script/verify-agent-runtimes` therefore reports them missing for
every target until `script/fetch-agent-runtimes` has installed them. That is
expected, not a digest failure.

## Verifying the sources

`dsh-acp` binaries are byte-identical to the ones published in the npm tarball
for the version above. To confirm after an upgrade:

```sh
# macOS / Linux, arm64 shown; use x86_64-apple-darwin or *-unknown-linux-gnu
curl -sL https://registry.npmjs.org/@brokkai/dsh-acp/-/dsh-acp-0.5.0.tgz \
  | tar xzO package/native/aarch64-apple-darwin/dsh-acp \
  | shasum -a 256
shasum -a 256 dsh-acp-darwin-aarch64
```

`node.exe` / `node` is the official Node.js build for the target from
`nodejs.org/dist/v24.22.1`, verified against that release's `SHASUMS256.txt`.
Neither is checked in: `script/fetch-agent-runtimes` downloads the official
build for the target architecture at packaging time (`script/fetch-node` remains
for manually repairing a local tree). `RUNTIMES.json` records the exact URL and
digest for each target.

`node_modules` is installed from `package-lock.json`, which pins every one of
the 126 packages with an `integrity` hash. Reinstall it with:

```sh
npm ci
```

## Upgrading one of these

1. Bump the version in `package.json` and run `npm ci` to refresh
   `node_modules` and the lockfile.
2. Verify the matching `dsh-acp` npm tarball and record its digest and the
   digests of all platform members; do not commit the binaries.
3. Update the table above, including the new version numbers.
4. Update `RUNTIMES.json` with the new URLs and digests, then run
   `script/fetch-agent-runtimes --target <triple>` followed by
   `script/verify-agent-runtimes --target <triple>` for each target.
   `node --test script/agent-runtimes.test.js` checks the verifier itself.
5. Rebuild a bundle; `script/bundle-mac`, `script/bundle-linux` and
   `script/bundle-windows.ps1` all fail if a required runtime is missing.

## License notices

The DSH 0.5.0 npm archive's per-platform release metadata identifies source
commit [c69482df](https://github.com/BrokkAi/dsh-acp/tree/c69482dfb668ab6afaa50676d8e28414cad1b901).
Its Cargo.lock SHA-256 is
`0b36e107c531e33d430a008b9a7b1ee7530c1950ef6105be3b0a0c58b17a15b1`.
The dependency report was generated with cargo-about 0.8.2, fail-on-missing,
locked resolution, and the six GNU Linux, macOS and Windows target triples.
The supplemental file retains source-shipped notices not represented by the
grouped license report. On upgrade, refresh both files from the exact source
commit, retain original copyright and license texts, and verify all six target
graphs. The supplemental npm notice documents package roots with missing
license files in the 126-package locked install. Re-audit this set on upgrade.
