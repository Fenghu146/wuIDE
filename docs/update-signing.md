# Offline release signing

Existing public WuIDE releases use the checksum from GitHub, which detects
corruption but does not establish publisher identity. Do not claim a release is
authenticated until the maintainer has provisioned an offline key, signed the
actual artifacts and completed the steps below.

## Bootstrap the trust root

On a trusted offline maintainer machine, create and securely back up an Ed25519
private key. For example, using OpenSSL:

```bash
umask 077
openssl genpkey -algorithm ed25519 -out update-signing.key
openssl pkey -in update-signing.key -pubout -outform DER | tail -c 32 | xxd -p -c 32
```

Never copy the private key to the repository, GitHub variables/secrets, or CI
machines. Set the resulting **public** 64-character hex string as the repository
Actions variable `WU_UPDATE_PUBLIC_KEY`. The release workflow embeds it in
the client at compile time; a non-empty value also makes both generated
releases drafts. A build with that trust root refuses absent, incorrect,
wrong-version or wrong-asset signatures, and verifies downloaded bytes against
the signed digest. Unkeyed builds continue to support legacy unsigned
releases without authenticating them.

The first trusted client must be installed manually from a separately verified
source; an old client without the public key cannot authenticate the new
manifest. Distribute the public key independently and tell users how to verify
that first installation. Do not treat an unsigned, auto-updated bootstrap as
proof of trust.

## Sign and publish one version

1. Build the version through the release workflow. When the variable is set,
   two draft releases are produced, `v<version>` and
   `remote-server-v<version>`. Check both jobs and the release artifacts.
2. Transfer the five IDE installers and five remote server archives to a
   trusted offline machine. Check their provenance; verify the built files
   before signing, rather than blindly signing a checksum from CI. Keep all
   ten archives in one directory without renaming them.
3. On the offline machine, run the repository's reviewed signer against those
   exact bytes (Node.js and the offline Ed25519 key are required):

   ```bash
   node script/sign-update-manifest.js <version-without-v> <asset-directory> \
     <offline-private-key.pem> <public-key-hex> update-manifest.json
   ```

   The signer reads every required archive, hashes it, serializes the compact
   JSON payload with sorted filenames, and signs it using Ed25519. It will not
   sign an incomplete artifact set or a key different from the intended root.
4. Transfer only `update-manifest.json` back to a connected machine. Upload
   the *same* file to both draft releases. Recheck the asset digests before
   publication and do not replace any signed artifact.
5. Publish the remote server release first with “latest release” disabled,
   then publish the IDE release as latest. During the interval the old IDE
   stays latest. Do not let a CI rerun silently replace a published version:
   fix any errors in a new version and sign it again.

The SSH path of a trusted client fetches and checks the archive locally before
uploading it. WSL uses the same local verified download. Existing cached
archives with an expected digest are rehashed before reuse. An already
installed remote binary is outside the download/cache verification boundary.

## Lost or rotated keys

Keep a securely stored offline backup. This format pins exactly one public
key and does not implement an automatic rotation protocol. To rotate, install
a replacement build carrying a new public key and authenticate it through a
separately verified distribution path. If the old private key still exists,
use it to sign an out-of-band notice of the new key fingerprint; old clients
cannot automatically trust manifests signed by the new key. If the old private
key is lost or compromised, treat the old trust root as retired and use the
same manual bootstrap with a separately verified new key and installer.
Never disable verification or fall back to unsigned downloads as a recovery
mechanism.

Platform code signing and notarization are separate protections, as are
reproducible builds and secure offline key handling.
