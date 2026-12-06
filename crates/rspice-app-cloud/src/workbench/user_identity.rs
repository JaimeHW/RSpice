//! The one name the application knows its user by.
//!
//! The title bar's account button names the person at this application. It
//! reads the name here, in one order: the signed-in cloud account's display
//! name or email, then the license holder.

use crate::services::cloud_account::CloudSessionSnapshot;

/// Whom the account button names: the signed-in account's display name or
/// email, else `license_holder`, whom an offline installation's license
/// names; `None` when neither names anyone.
pub(crate) fn account_holder(
    cloud: &CloudSessionSnapshot,
    license_holder: Option<&str>,
) -> Option<String> {
    let cloud_identity = cloud.signed_in().then(|| {
        cloud.principal.as_ref().and_then(|principal| {
            principal
                .display_name
                .clone()
                .or_else(|| principal.email.clone())
        })
    });
    let license_identity = license_holder.map(|holder| holder.trim().to_owned());
    cloud_identity
        .flatten()
        .or(license_identity)
        .filter(|name| !name.is_empty())
}
