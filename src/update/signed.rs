//! The release workflow signs a manifest naming the version and every file's SHA-256, and Kaleido
//! installs only what that lists. So someone who can upload to a release, but doesn't hold the
//! signing key, can't put a program on anyone's computer. The version inside keeps an older signed
//! release from being passed off as a newer one.

use std::time::Duration;

use anyhow::{Context, Result};
use aws_lc_rs::signature::{ED25519, UnparsedPublicKey};
use semver::Version;

use super::{Asset, USER_AGENT, agent};

/// The release workflow's public key. `scripts/sign-update.sh` reads this line, and refuses to
/// sign with a key that doesn't match it.
const PUBLIC_KEY: &str = "04d493d17a180a310a035cc689c2a8b3ba8ea6866699361d6042e9d010499abe";

const MANIFEST: &str = "kaleido-update.txt";
const SIGNATURE: &str = "kaleido-update.txt.sig";

/// The SHA-256 that the signed manifest published beside `asset` gives it.
pub(super) fn sha256_of(asset: &Asset, version: &Version) -> Result<String> {
    let (folder, _) = asset.url.rsplit_once('/').context("the release file has no address")?;
    let manifest = fetch_small(&format!("{folder}/{MANIFEST}"))?;
    let signature = fetch_small(&format!("{folder}/{SIGNATURE}"))?;
    let key = hex::decode(PUBLIC_KEY).context("Kaleido's update key is unreadable")?;
    listed(&manifest, &signature, &key, version, &asset.name)
}

fn fetch_small(url: &str) -> Result<Vec<u8>> {
    #[cfg(not(test))]
    anyhow::ensure!(url.starts_with("https://"), "release download must use HTTPS");
    let response = agent(Duration::from_secs(60))
        .get(url)
        .header("User-Agent", USER_AGENT)
        .call();
    match response {
        Err(ureq::Error::StatusCode(404)) => {
            anyhow::bail!("This release isn't signed, so Kaleido won't install it.")
        }
        other => other.context("couldn't download the release's signature")?,
    }
    .body_mut()
    .with_config()
    .limit(64 * 1024)
    .read_to_vec()
    .context("couldn't read the release's signature")
}

/// The SHA-256 of `name`, from a manifest that `key` signed for `version`.
fn listed(manifest: &[u8], signature: &[u8], key: &[u8], version: &Version, name: &str) -> Result<String> {
    UnparsedPublicKey::new(&ED25519, key)
        .verify(manifest, signature)
        .map_err(|_| anyhow::anyhow!("The release's signature doesn't match, so Kaleido won't install it."))?;
    let mut lines = std::str::from_utf8(manifest)
        .context("the release's manifest isn't text")?
        .lines();
    anyhow::ensure!(
        lines.next() == Some(format!("kaleido {version}").as_str()),
        "The release's signature is for another version, so Kaleido won't install it."
    );
    lines
        .filter_map(|line| line.split_once("  "))
        .find(|(_, file)| *file == name)
        .map(|(sha256, _)| sha256.to_string())
        .with_context(|| format!("The release's signature doesn't cover {name}, so Kaleido won't install it."))
}

#[cfg(test)]
mod tests {
    use aws_lc_rs::signature::{Ed25519KeyPair, KeyPair};

    use super::*;

    const MANIFEST_TEXT: &str = "kaleido 1.2.3\naaaa  kaleido.tar.gz\nbbbb  Kaleido.dmg\n";

    #[test]
    fn only_a_manifest_signed_by_the_key_for_that_version_vouches_for_a_file() {
        let pair = Ed25519KeyPair::generate().unwrap();
        let other = Ed25519KeyPair::generate().unwrap();
        let signature = pair.sign(MANIFEST_TEXT.as_bytes());
        let check = |manifest: &str, key: &Ed25519KeyPair, version: &str, name: &str| {
            listed(
                manifest.as_bytes(),
                signature.as_ref(),
                key.public_key().as_ref(),
                &Version::parse(version).unwrap(),
                name,
            )
        };

        assert_eq!(check(MANIFEST_TEXT, &pair, "1.2.3", "Kaleido.dmg").unwrap(), "bbbb");
        let tampered = MANIFEST_TEXT.replace("bbbb", "cccc");
        assert!(check(&tampered, &pair, "1.2.3", "Kaleido.dmg").is_err());
        assert!(check(MANIFEST_TEXT, &other, "1.2.3", "Kaleido.dmg").is_err());
        assert!(check(MANIFEST_TEXT, &pair, "1.2.4", "Kaleido.dmg").is_err());
        assert!(check(MANIFEST_TEXT, &pair, "1.2.3", "Kaleido.msi").is_err());
    }

    #[test]
    fn the_built_in_key_is_a_public_key() {
        assert_eq!(hex::decode(PUBLIC_KEY).unwrap().len(), 32);
    }
}
