use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use ring::signature::{ED25519, UnparsedPublicKey};

pub const SIGNATURE_SUFFIX: &str = ".sig";
/// Signs the release tag together with the binary's hash, so an older signed build cannot be offered as newer.
pub const TAG_SIGNATURE_SUFFIX: &str = ".tag.sig";
const PUBLIC_KEY_BYTES: usize = 32;

static PUBLIC_KEYS: OnceLock<Vec<[u8; PUBLIC_KEY_BYTES]>> = OnceLock::new();

/// Takes comma-separated keys so a reserve key can sign when the main key is lost.
/// A malformed key still makes signatures required, so every update is refused instead of accepted.
pub fn set_public_keys(encoded: &str) -> Result<(), String> {
    let decoded = decode_public_keys(encoded);
    let _ = PUBLIC_KEYS.set(
        decoded
            .clone()
            .unwrap_or_else(|_| vec![[0; PUBLIC_KEY_BYTES]]),
    );
    decoded.map(|_| ())
}

pub fn required() -> bool {
    PUBLIC_KEYS.get().is_some()
}

fn decode_public_keys(encoded: &str) -> Result<Vec<[u8; PUBLIC_KEY_BYTES]>, String> {
    encoded.split(',').map(decode_public_key).collect()
}

fn decode_public_key(encoded: &str) -> Result<[u8; PUBLIC_KEY_BYTES], String> {
    STANDARD
        .decode(encoded.trim())
        .map_err(|error| error.to_string())?
        .try_into()
        .map_err(|_| "release public key is not 32 bytes".to_owned())
}

pub fn signature_path(file: &Path) -> PathBuf {
    let mut name = file.file_name().unwrap_or_default().to_owned();
    name.push(SIGNATURE_SUFFIX);
    file.with_file_name(name)
}

pub fn verify(bytes: &[u8], signature: &str) -> Result<(), String> {
    match PUBLIC_KEYS.get() {
        Some(keys) => verify_with_any(keys, bytes, signature),
        None => Err("this build has no release verification key; use the release page".to_owned()),
    }
}

fn verify_with_any(
    keys: &[[u8; PUBLIC_KEY_BYTES]],
    bytes: &[u8],
    signature: &str,
) -> Result<(), String> {
    keys.iter()
        .map(|key| verify_with(key, bytes, signature))
        .find(Result::is_ok)
        .unwrap_or_else(|| Err("update signature does not match".to_owned()))
}

fn verify_with(key: &[u8], bytes: &[u8], signature: &str) -> Result<(), String> {
    let signature = STANDARD
        .decode(signature.trim())
        .map_err(|_| "update signature is not base64".to_owned())?;
    UnparsedPublicKey::new(&ED25519, key)
        .verify(bytes, &signature)
        .map_err(|_| "update signature does not match".to_owned())
}

/// The bytes the release job signs into `<asset>.tag.sig`; `.github/workflows/build.yml` builds the same line.
pub fn tag_message(tag: &str, bytes: &[u8]) -> Vec<u8> {
    use sha2::{Digest as _, Sha256};
    let digest: String = Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    format!("rusty-teams update {tag} sha256:{digest}\n").into_bytes()
}

pub fn verify_tag(tag: &str, bytes: &[u8], signature: &str) -> Result<(), String> {
    verify(&tag_message(tag, bytes), signature)
        .map_err(|_| "update signature does not match its version".to_owned())
}

/// Checks a staged update when keys are configured. Keyless development builds trust
/// local staging: anyone who can write the update folder can also replace the executable.
pub fn verify_file(file: &Path) -> Result<(), String> {
    match PUBLIC_KEYS.get() {
        Some(keys) => verify_file_with_keys(file, keys),
        None => Ok(()),
    }
}

/// Ring needs a contiguous message. Map the file rather than allocating a second copy.
pub(crate) fn map_binary(file: &std::fs::File) -> Result<memmap2::Mmap, String> {
    // SAFETY: the updater finishes writing before verification and replaces staged
    // binaries by rename, never by modifying a mapped binary in place.
    unsafe { memmap2::Mmap::map(file) }.map_err(|error| error.to_string())
}

pub(crate) fn verify_file_with_keys(
    file: &Path,
    keys: &[[u8; PUBLIC_KEY_BYTES]],
) -> Result<(), String> {
    let signature = std::fs::read_to_string(signature_path(file))
        .map_err(|_| "staged update has no signature".to_owned())?;
    let file = std::fs::File::open(file).map_err(|error| error.to_string())?;
    let bytes = map_binary(&file)?;
    verify_with_any(keys, &bytes, &signature)
}

#[cfg(test)]
mod tests {
    use ring::rand::SystemRandom;
    use ring::signature::{Ed25519KeyPair, KeyPair};

    use super::*;

    fn key_pair() -> Ed25519KeyPair {
        let document = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new()).unwrap();
        Ed25519KeyPair::from_pkcs8(document.as_ref()).unwrap()
    }

    #[test]
    fn a_tag_signature_binds_the_version_to_the_bytes() {
        let pair = key_pair();
        let key: [u8; PUBLIC_KEY_BYTES] = pair.public_key().as_ref().try_into().unwrap();
        let signature = STANDARD.encode(pair.sign(&tag_message("v0.9.0", b"MZ old")).as_ref());
        let message = |tag, bytes| tag_message(tag, bytes);
        assert!(verify_with_any(&[key], &message("v0.9.0", b"MZ old"), &signature).is_ok());
        assert!(verify_with_any(&[key], &message("v1.0.0", b"MZ old"), &signature).is_err());
        assert!(verify_with_any(&[key], &message("v0.9.0", b"MZ new"), &signature).is_err());
        assert_eq!(
            tag_message("v1.2.3", b""),
            b"rusty-teams update v1.2.3 sha256:e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855\n"
        );
    }

    #[test]
    fn a_build_without_keys_refuses_downloads_but_accepts_local_staging() {
        assert!(!required());
        assert!(verify(b"MZ release", "").is_err());
        let directory = tempfile::tempdir().unwrap();
        let file = directory.path().join("teams");
        std::fs::write(&file, b"MZ release").unwrap();
        std::fs::write(signature_path(&file), "").unwrap();
        assert!(verify_file(&file).is_ok());
        assert!(verify_file_with_keys(&file, &[[1; 32]]).is_err());
        std::fs::remove_file(signature_path(&file)).unwrap();
        assert!(verify_file_with_keys(&file, &[[1; 32]]).is_err());
        assert!(!crate::updater::self_update_allowed());
    }

    #[test]
    fn only_the_signed_bytes_pass() {
        let pair = key_pair();
        let signature = STANDARD.encode(pair.sign(b"MZ release").as_ref());
        let key = pair.public_key().as_ref();
        assert!(verify_with(key, b"MZ release", &signature).is_ok());
        assert!(verify_with(key, b"MZ tampered", &signature).is_err());
        assert!(verify_with(key, b"MZ release", "not base64!").is_err());
        let other = key_pair();
        assert!(verify_with(other.public_key().as_ref(), b"MZ release", &signature).is_err());
    }

    #[test]
    fn a_signature_made_like_the_release_workflow_verifies() {
        let key = decode_public_key("yalY2CAZWdF0tWpAnyX4vGRTjbZpXZSUDMzGVNQz8fc=").unwrap();
        let signature = "uoIDo7LK8GE9BI8Wi76aAOMlaB65W9OLhwLgVAsxloOpzCWkpNmRKc3gX1RdFVpwNaH+s+Da4fK5jyzpUNzJAQ==";
        assert!(verify_with(&key, b"MZ release", signature).is_ok());
        assert!(verify_with(&key, b"MZ release!", signature).is_err());
    }

    #[test]
    fn a_public_key_must_be_32_bytes() {
        let pair = key_pair();
        assert!(decode_public_key(&STANDARD.encode(pair.public_key().as_ref())).is_ok());
        assert!(decode_public_key(&STANDARD.encode([1_u8; 31])).is_err());
        assert!(decode_public_key("%%%").is_err());
    }

    #[test]
    fn the_reserve_key_signs_when_the_main_key_is_lost() {
        let main = key_pair();
        let reserve = key_pair();
        let encoded = format!(
            "{}, {}",
            STANDARD.encode(main.public_key().as_ref()),
            STANDARD.encode(reserve.public_key().as_ref())
        );
        let keys = decode_public_keys(&encoded).unwrap();
        let by_reserve = STANDARD.encode(reserve.sign(b"MZ release").as_ref());
        assert!(verify_with_any(&keys, b"MZ release", &by_reserve).is_ok());
        let stranger = STANDARD.encode(key_pair().sign(b"MZ release").as_ref());
        assert!(verify_with_any(&keys, b"MZ release", &stranger).is_err());
        assert!(decode_public_keys(&format!("{encoded},%%%")).is_err());
    }

    #[test]
    fn the_signature_sits_beside_the_file() {
        assert_eq!(
            signature_path(Path::new("update/teams.exe")),
            PathBuf::from("update/teams.exe.sig")
        );
    }
}
