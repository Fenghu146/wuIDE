use anyhow::{Context as _, Result, anyhow, ensure};
use ring::signature::{ED25519, UnparsedPublicKey};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub const UPDATE_MANIFEST_ASSET_NAME: &str = "update-manifest.json";

const UPDATE_MANIFEST_FORMAT_VERSION: u32 = 1;
const PUBLIC_KEY_BYTES: usize = 32;
const SIGNATURE_BYTES: usize = 64;

/// Throwaway key used only by the tests in this module and in `auto_update`.
/// Its private half was never published, and it is not a production trust root.
#[cfg(test)]
pub(crate) const DEVELOPMENT_PUBLIC_KEY_HEX: &str =
    "39d2d5bc59c125f2fe30b12aac133d8fe09216708f47646cdc9a74459644a1a1";

#[cfg(test)]
pub(crate) const DEVELOPMENT_DIGEST: &str =
    "8db332cc94a1b4c638f6a6a30296ed6481ad6f0f187158e23127a27e7807e96c";

#[cfg(test)]
pub(crate) const DEVELOPMENT_VALID_MANIFEST_JSON: &str = r#"{"manifest":{"format_version":1,"version":"1.2.3","digests":{"IDE-aarch64.dmg":"8db332cc94a1b4c638f6a6a30296ed6481ad6f0f187158e23127a27e7807e96c","IDE-aarch64.exe":"8db332cc94a1b4c638f6a6a30296ed6481ad6f0f187158e23127a27e7807e96c","IDE-x86_64.dmg":"8db332cc94a1b4c638f6a6a30296ed6481ad6f0f187158e23127a27e7807e96c","IDE-x86_64.exe":"8db332cc94a1b4c638f6a6a30296ed6481ad6f0f187158e23127a27e7807e96c","ide-linux-aarch64.tar.gz":"8db332cc94a1b4c638f6a6a30296ed6481ad6f0f187158e23127a27e7807e96c","ide-linux-x86_64.tar.gz":"8db332cc94a1b4c638f6a6a30296ed6481ad6f0f187158e23127a27e7807e96c"},"release_url":"https://test.example/releases/tag/v1.2.3"},"signature":"d3ba229b639e0b345d69f3b2c9948b7fce509e93213e4cbc2c770dc6361cf4e6846bf7cad129b587df107f5032ef0365c026baf92543f838e6615f557339930f"}"#;

#[cfg(test)]
pub(crate) const DEVELOPMENT_OTHER_VERSION_MANIFEST_JSON: &str = r#"{"manifest":{"format_version":1,"version":"1.2.4","digests":{"IDE-aarch64.dmg":"8db332cc94a1b4c638f6a6a30296ed6481ad6f0f187158e23127a27e7807e96c","IDE-aarch64.exe":"8db332cc94a1b4c638f6a6a30296ed6481ad6f0f187158e23127a27e7807e96c","IDE-x86_64.dmg":"8db332cc94a1b4c638f6a6a30296ed6481ad6f0f187158e23127a27e7807e96c","IDE-x86_64.exe":"8db332cc94a1b4c638f6a6a30296ed6481ad6f0f187158e23127a27e7807e96c","ide-linux-aarch64.tar.gz":"8db332cc94a1b4c638f6a6a30296ed6481ad6f0f187158e23127a27e7807e96c","ide-linux-x86_64.tar.gz":"8db332cc94a1b4c638f6a6a30296ed6481ad6f0f187158e23127a27e7807e96c"},"release_url":"https://test.example/releases/tag/v1.2.4"},"signature":"84a8a918fd64322f0f2e24b3dc7fd6369ce1d137c6ec1d92a1a6919be4ba964a8d9d5448e7ee46f7973fe58546b9313c1aa8758f18b59ceb871425c2f84d2700"}"#;

#[cfg(test)]
const TRUSTED_PUBLIC_KEY_HEX: Option<&str> = Some(DEVELOPMENT_PUBLIC_KEY_HEX);

/// The maintainer's offline public key is injected when the client is built.
/// Without it, no manifest can be authenticated, so verification fails closed.
#[cfg(not(test))]
const TRUSTED_PUBLIC_KEY_HEX: Option<&str> = option_env!("WU_UPDATE_PUBLIC_KEY");

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct UpdateManifest {
    pub format_version: u32,
    pub version: String,
    pub digests: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub release_url: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct SignedUpdateManifest {
    pub manifest: UpdateManifest,
    /// Lowercase hex Ed25519 signature over the JSON encoding of `manifest`.
    pub signature: String,
}

impl SignedUpdateManifest {
    pub fn parse(bytes: &[u8]) -> Result<Self> {
        serde_json::from_slice(bytes).context("parsing update manifest")
    }

    fn signed_bytes(&self) -> Result<Vec<u8>> {
        serde_json::to_vec(&self.manifest).context("encoding signed update manifest payload")
    }
}

/// Setting a build-time trust root commits this client to signed releases.
pub fn signature_required() -> bool {
    option_env!("WU_UPDATE_PUBLIC_KEY").is_some_and(|key| !key.is_empty())
}

pub fn trusted_public_key() -> Result<Vec<u8>> {
    let key_hex = TRUSTED_PUBLIC_KEY_HEX.context(
        "no update signing public key was embedded at build time; refusing to trust a manifest",
    )?;
    let key = hex::decode(key_hex).context("embedded update signing public key is not valid hex")?;
    ensure!(
        key.len() == PUBLIC_KEY_BYTES,
        "embedded update signing public key has {} bytes, expected {PUBLIC_KEY_BYTES}",
        key.len()
    );
    Ok(key)
}

pub fn verify_manifest(signed: &SignedUpdateManifest, expected_version: &str) -> Result<()> {
    verify_manifest_with_key(signed, expected_version, &trusted_public_key()?)
}

fn verify_manifest_with_key(
    signed: &SignedUpdateManifest,
    expected_version: &str,
    public_key: &[u8],
) -> Result<()> {
    ensure!(
        signed.manifest.format_version == UPDATE_MANIFEST_FORMAT_VERSION,
        "unsupported update manifest format version {}",
        signed.manifest.format_version
    );
    ensure!(
        signed.manifest.version == expected_version,
        "update manifest is for version {}, expected {expected_version}",
        signed.manifest.version
    );
    ensure!(
        !signed.signature.is_empty(),
        "update manifest has no signature"
    );
    ensure!(
        public_key.len() == PUBLIC_KEY_BYTES,
        "update signing public key has {} bytes, expected {PUBLIC_KEY_BYTES}",
        public_key.len()
    );

    let signature =
        hex::decode(&signed.signature).context("update manifest signature is not valid hex")?;
    ensure!(
        signature.len() == SIGNATURE_BYTES,
        "update manifest signature has {} bytes, expected {SIGNATURE_BYTES}",
        signature.len()
    );

    UnparsedPublicKey::new(&ED25519, public_key)
        .verify(&signed.signed_bytes()?, &signature)
        .map_err(|_| anyhow!("update manifest signature does not verify against the trusted key"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::bail;

    const TEST_ASSET_NAME: &str = "IDE-x86_64.exe";
    const VALID_MANIFEST_JSON: &str = DEVELOPMENT_VALID_MANIFEST_JSON;
    const OTHER_VERSION_MANIFEST_JSON: &str = DEVELOPMENT_OTHER_VERSION_MANIFEST_JSON;

    #[test]
    fn valid_signature_is_accepted() -> Result<()> {
        let signed = SignedUpdateManifest::parse(VALID_MANIFEST_JSON.as_bytes())?;
        verify_manifest(&signed, "1.2.3")?;

        let digest = signed
            .manifest
            .digests
            .get(TEST_ASSET_NAME)
            .context("test manifest has no digest for the test asset")?;
        assert_eq!(digest, DEVELOPMENT_DIGEST);
        Ok(())
    }

    #[test]
    fn tampered_digest_is_rejected() -> Result<()> {
        let mut signed = SignedUpdateManifest::parse(VALID_MANIFEST_JSON.as_bytes())?;
        match signed.manifest.digests.get_mut(TEST_ASSET_NAME) {
            Some(digest) => *digest = "0".repeat(64),
            None => bail!("test manifest has no digest for the test asset"),
        }

        match verify_manifest(&signed, "1.2.3") {
            Ok(()) => bail!("a changed digest must invalidate the signature"),
            Err(error) => assert!(error.to_string().contains("signature")),
        }
        Ok(())
    }

    #[test]
    fn missing_signature_is_rejected() -> Result<()> {
        let mut unsigned: serde_json::Value = serde_json::from_str(VALID_MANIFEST_JSON)?;
        match unsigned
            .as_object_mut()
            .and_then(|object| object.remove("signature"))
        {
            Some(signature) => assert!(!signature.as_str().unwrap_or_default().is_empty()),
            None => bail!("test vector has no signature field"),
        }
        assert!(serde_json::from_value::<SignedUpdateManifest>(unsigned).is_err());

        let mut signed = SignedUpdateManifest::parse(VALID_MANIFEST_JSON.as_bytes())?;
        signed.signature.clear();
        assert!(verify_manifest(&signed, "1.2.3").is_err());
        Ok(())
    }

    #[test]
    fn manifest_version_mismatch_is_rejected() -> Result<()> {
        let signed = SignedUpdateManifest::parse(OTHER_VERSION_MANIFEST_JSON.as_bytes())?;
        verify_manifest(&signed, "1.2.4")?;
        assert!(verify_manifest(&signed, "1.2.3").is_err());
        Ok(())
    }

    #[test]
    fn signed_bytes_ignore_json_field_order() -> Result<()> {
        let from_document = SignedUpdateManifest::parse(VALID_MANIFEST_JSON.as_bytes())?;
        let reordered_json = r#"{"signature":"d3ba229b639e0b345d69f3b2c9948b7fce509e93213e4cbc2c770dc6361cf4e6846bf7cad129b587df107f5032ef0365c026baf92543f838e6615f557339930f","manifest":{"release_url":"https://test.example/releases/tag/v1.2.3","digests":{"IDE-x86_64.exe":"8db332cc94a1b4c638f6a6a30296ed6481ad6f0f187158e23127a27e7807e96c","IDE-aarch64.exe":"8db332cc94a1b4c638f6a6a30296ed6481ad6f0f187158e23127a27e7807e96c","IDE-x86_64.dmg":"8db332cc94a1b4c638f6a6a30296ed6481ad6f0f187158e23127a27e7807e96c","IDE-aarch64.dmg":"8db332cc94a1b4c638f6a6a30296ed6481ad6f0f187158e23127a27e7807e96c","ide-linux-x86_64.tar.gz":"8db332cc94a1b4c638f6a6a30296ed6481ad6f0f187158e23127a27e7807e96c","ide-linux-aarch64.tar.gz":"8db332cc94a1b4c638f6a6a30296ed6481ad6f0f187158e23127a27e7807e96c"},"version":"1.2.3","format_version":1}}"#;
        let reordered = SignedUpdateManifest::parse(reordered_json.as_bytes())?;

        assert_eq!(from_document.signed_bytes()?, reordered.signed_bytes()?);
        Ok(())
    }
}
