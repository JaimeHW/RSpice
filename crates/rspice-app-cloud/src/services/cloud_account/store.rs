//! Protected at-rest storage for the cloud session (native).
//!
//! One JSON record holds the refresh token and the account it signs in,
//! everything a start with no network needs. On Windows the whole record is DPAPI-wrapped
//! for the signed-in OS user; on Unix it is a `0o600` file published through
//! the owner-only durable-file path. The record never reaches eframe's
//! general app-state persistence, and it exists only while someone is signed
//! in.

use super::{EntitlementSummary, PrincipalSummary};

/// The persisted session record.
#[derive(Clone, Debug, Default, Eq, PartialEq, serde::Deserialize, serde::Serialize)]
pub(super) struct CloudSessionRecord {
    /// OIDC refresh token.
    pub refresh_token: String,
    /// The account as the server last stated it, for a start with no network.
    pub principal: PrincipalSummary,
    pub entitlements: Vec<EntitlementSummary>,
}

/// Where the record lives: `<config>/rspice/cloud-session.dat`.
pub(super) fn record_path() -> Option<std::path::PathBuf> {
    Some(dirs::config_dir()?.join("rspice").join("cloud-session.dat"))
}

pub(super) fn load(path: &std::path::Path) -> Option<CloudSessionRecord> {
    #[cfg(unix)]
    {
        tighten_permissions(path).ok()?;
        crate::io::durable_file::reconcile_publication(path).ok()?;
    }
    let stored = std::fs::read(path).ok()?;
    let plaintext = decode_record_bytes(&stored).ok()?;
    serde_json::from_slice(&plaintext).ok()
}

/// Forget the record: nobody is signed in on this device any more.
pub(super) fn clear(path: &std::path::Path) -> std::io::Result<()> {
    match std::fs::remove_file(path) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

pub(super) fn save(path: &std::path::Path, record: &CloudSessionRecord) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    #[cfg(unix)]
    tighten_permissions(path)?;
    let expected = crate::io::durable_file::observe_expected_content(path)
        .map_err(|error| std::io::Error::other(error.to_string()))?;
    let plaintext =
        serde_json::to_vec(record).map_err(|error| std::io::Error::other(error.to_string()))?;
    let encoded = encode_record_bytes(&plaintext)?;
    #[cfg(unix)]
    {
        crate::io::durable_file::compare_exchange_bytes_owner_only(path, expected, &encoded)
            .map_err(|error| std::io::Error::other(error.to_string()))
    }
    #[cfg(not(unix))]
    {
        // DPAPI ciphertext is safe in the generic durable staging machinery;
        // plaintext never reaches those files.
        crate::io::durable_file::compare_exchange_bytes(path, expected, &encoded)
            .map_err(|error| std::io::Error::other(error.to_string()))
    }
}

#[cfg(windows)]
const WINDOWS_DPAPI_PREFIX: &[u8] = b"RSPICE-CLOUD-DPAPI\0\x01";

#[cfg(windows)]
fn encode_record_bytes(plaintext: &[u8]) -> std::io::Result<Vec<u8>> {
    let ciphertext = crate::services::dpapi::protect(plaintext)?;
    let mut encoded = Vec::with_capacity(WINDOWS_DPAPI_PREFIX.len() + ciphertext.len());
    encoded.extend_from_slice(WINDOWS_DPAPI_PREFIX);
    encoded.extend_from_slice(&ciphertext);
    Ok(encoded)
}

#[cfg(windows)]
fn decode_record_bytes(stored: &[u8]) -> std::io::Result<Vec<u8>> {
    let Some(ciphertext) = stored.strip_prefix(WINDOWS_DPAPI_PREFIX) else {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "cloud session record is not DPAPI-wrapped",
        ));
    };
    crate::services::dpapi::unprotect(ciphertext)
}

#[cfg(not(windows))]
fn encode_record_bytes(plaintext: &[u8]) -> std::io::Result<Vec<u8>> {
    Ok(plaintext.to_vec())
}

#[cfg(not(windows))]
fn decode_record_bytes(stored: &[u8]) -> std::io::Result<Vec<u8>> {
    Ok(stored.to_vec())
}

#[cfg(unix)]
fn tighten_permissions(path: &std::path::Path) -> std::io::Result<()> {
    use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};

    let named = match std::fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    if !named.file_type().is_file() || named.nlink() != 1 {
        return Err(std::io::Error::other(format!(
            "cloud session path '{}' is not one private regular file",
            path.display()
        )));
    }
    let file = std::fs::File::open(path)?;
    let opened = file.metadata()?;
    if opened.dev() != named.dev() || opened.ino() != named.ino() || opened.nlink() != 1 {
        return Err(std::io::Error::other(format!(
            "cloud session path '{}' changed while permissions were checked",
            path.display()
        )));
    }
    file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    file.sync_all()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn record_roundtrips_through_protected_storage() {
        let directory =
            std::env::temp_dir().join(format!("rspice-cloud-store-{}", uuid::Uuid::new_v4()));
        let path = directory.join("cloud-session.dat");
        let record = CloudSessionRecord {
            refresh_token: "refresh-secret".to_owned(),
            principal: PrincipalSummary {
                email: Some("engineer@example.com".to_owned()),
                display_name: Some("Example Engineer".to_owned()),
            },
            entitlements: vec![EntitlementSummary {
                status: "active".to_owned(),
                granted_features: vec!["cloud_publishing".to_owned()],
                valid_until: None,
            }],
        };
        save(&path, &record).expect("save");
        assert_eq!(load(&path), Some(record));

        #[cfg(windows)]
        {
            let raw = std::fs::read(&path).expect("raw bytes");
            assert!(raw.starts_with(WINDOWS_DPAPI_PREFIX));
            assert!(
                !raw.windows(b"refresh-secret".len())
                    .any(|w| w == b"refresh-secret"),
                "the refresh token must never reach disk as plaintext"
            );
        }
        clear(&path).expect("clear");
        assert_eq!(load(&path), None);
        clear(&path).expect("clearing twice is no failure");
        let _ = std::fs::remove_dir_all(&directory);
    }
}
