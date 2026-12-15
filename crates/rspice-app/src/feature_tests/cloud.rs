//! The cloud feature observed through a whole application: the account
//! console, the license dialog and publish to web, each over the session
//! the shell builds.

mod account_organization;
mod license;
mod publish_web;

// Keep rendering fixtures independent of the signing policy. The cloud
// crate tests the development sample and its rejection in production.
fn display_license() -> rspice_app_cloud::services::license::LicenseInfo {
    rspice_app_cloud::services::license::LicenseInfo {
        licensed_to: "Example Engineer".into(),
        tier: "PRO".into(),
        updates_until: "2027-06-10".into(),
        license_id: "example".into(),
        features: vec!["Web publishing".into()],
        updates_expired: false,
    }
}
