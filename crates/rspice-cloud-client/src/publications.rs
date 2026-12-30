use std::{collections::HashSet, error::Error, fmt};

use rspice_cloud_contract::{
    API_VERSION, CreatePublicationRequest, Publication, PublicationVersion, is_publication_slug,
};
use url::Url;

use crate::{EndpointMode, validation::parse_timestamp_text};

/// The part of a page's address after the host.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PublicationSlug<'a>(&'a str);

impl<'a> PublicationSlug<'a> {
    /// Accepts twelve characters of the address alphabet.
    pub fn new(value: &'a str) -> Result<Self, PublicationSlugError> {
        is_publication_slug(value)
            .then_some(Self(value))
            .ok_or(PublicationSlugError)
    }

    /// Returns the address part.
    pub const fn as_str(self) -> &'a str {
        self.0
    }
}

/// The text cannot be the address of a page.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PublicationSlugError;

impl fmt::Display for PublicationSlugError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a page address has twelve letters and digits after its host")
    }
}

impl Error for PublicationSlugError {}

/// What a publish request made, returned by [`crate::CloudClient::publish`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Published {
    /// The version this request made. When the request is a repetition, newer
    /// ones can exist.
    pub version: u32,
    /// The page as it is now.
    pub publication: Publication,
}

pub(crate) fn published(
    publication: Publication,
    location: Option<&str>,
    replayed: bool,
    request: &CreatePublicationRequest,
    mode: EndpointMode,
) -> Option<Published> {
    let version = version_from_location(location?, &publication.slug)?;
    let expected = valid_publication(&publication, mode)
        && request.slug == publication.slug
        && publication
            .versions
            .iter()
            .any(|entry| entry.number == version)
        && (replayed
            || publication.is_open()
                && publication.visibility == request.visibility
                && publication.versions[0].number == version);
    expected.then_some(Published {
        version,
        publication,
    })
}

fn version_from_location(location: &str, slug: &str) -> Option<u32> {
    let number =
        location.strip_prefix(&format!("/api/{API_VERSION}/publications/{slug}/versions/"))?;
    let version = number.parse::<u32>().ok()?;
    (version > 0 && version.to_string() == number).then_some(version)
}

pub(crate) fn valid_publication(publication: &Publication, mode: EndpointMode) -> bool {
    let times = [
        publication.unpublished_at.as_deref(),
        publication
            .removal
            .as_ref()
            .map(|removal| removal.removed_at.as_str()),
        publication
            .removal
            .as_ref()
            .and_then(|removal| removal.answered_at.as_deref()),
    ];
    is_publication_slug(&publication.slug)
        && valid_page_address(&publication.url, &publication.slug, mode)
        && parse_timestamp_text(&publication.created_at).is_some()
        && times
            .into_iter()
            .flatten()
            .all(|time| parse_timestamp_text(time).is_some())
        && !publication.versions.is_empty()
        && publication.versions.iter().all(valid_version)
        && publication
            .versions
            .windows(2)
            .all(|pair| pair[0].number > pair[1].number)
}

fn valid_version(version: &PublicationVersion) -> bool {
    version.number > 0
        && !version.title.is_empty()
        && !version.author.is_empty()
        && version.size_bytes > 0
        && parse_timestamp_text(&version.published_at).is_some()
        && version
            .removed_at
            .as_deref()
            .is_none_or(|time| parse_timestamp_text(time).is_some())
}

/// The app opens and copies this address, so it must be a page and nothing
/// else.
fn valid_page_address(address: &str, slug: &str, mode: EndpointMode) -> bool {
    Url::parse(address).is_ok_and(|url| {
        (url.scheme() == "https"
            || mode == EndpointMode::LoopbackDevelopment && url.scheme() == "http")
            && url.has_host()
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none()
            && url.path() == format!("/{slug}")
    })
}

pub(crate) fn valid_publication_list(publications: &[Publication], mode: EndpointMode) -> bool {
    let mut slugs = HashSet::with_capacity(publications.len());
    publications.iter().all(|publication| {
        valid_publication(publication, mode) && slugs.insert(publication.slug.as_str())
    })
}

#[cfg(test)]
mod tests {
    use rspice_cloud_contract::{PublicationVisibility, Uuid};

    use super::*;

    const SLUG: &str = "k7q2m9xdab3c";

    fn publication() -> Publication {
        let version = |number: u32| PublicationVersion {
            number,
            title: "Divider".to_owned(),
            author: "Ada Moreau".to_owned(),
            summary: None,
            what_changed: None,
            size_bytes: 128,
            published_at: "2026-07-19T00:00:00Z".to_owned(),
            removed_at: None,
        };
        Publication {
            slug: SLUG.to_owned(),
            url: format!("https://share.rspice.test/{SLUG}"),
            visibility: PublicationVisibility::Unlisted,
            created_at: "2026-07-19T00:00:00Z".to_owned(),
            unpublished_at: None,
            removal: None,
            versions: vec![version(2), version(1)],
        }
    }

    #[test]
    fn a_page_address_leads_to_that_page_only() {
        assert!(valid_publication(&publication(), EndpointMode::Production));
        for url in [
            format!("http://share.rspice.test/{SLUG}"),
            format!("https://share.rspice.test/{SLUG}/"),
            format!("https://share.rspice.test/{SLUG}?next=elsewhere"),
            "https://share.rspice.test/k7q2m9xdab3d".to_owned(),
            format!("javascript:/{SLUG}"),
        ] {
            let page = Publication {
                url,
                ..publication()
            };
            assert!(
                !valid_publication(&page, EndpointMode::Production),
                "{}",
                page.url
            );
        }
    }

    #[test]
    fn a_receipt_names_the_version_of_this_request() {
        let mut request = CreatePublicationRequest {
            slug: SLUG.to_owned(),
            after_version: Some(1),
            visibility: PublicationVisibility::Unlisted,
            what_changed: None,
            description: Uuid::from_u128(1),
            parts: vec![],
        };
        let location = |version: &str| format!("/api/v1/publications/{SLUG}/versions/{version}");
        let check = |request: &CreatePublicationRequest, location: &str, replayed| {
            published(
                publication(),
                Some(location),
                replayed,
                request,
                EndpointMode::Production,
            )
            .map(|published| published.version)
        };
        assert_eq!(check(&request, &location("2"), false), Some(2));
        // A repetition can find a newer version than its own, a first request
        // cannot.
        assert_eq!(check(&request, &location("1"), true), Some(1));
        assert_eq!(check(&request, &location("1"), false), None);
        for version in ["3", "02", "0", "2/x", ""] {
            assert_eq!(check(&request, &location(version), true), None, "{version}");
        }
        request.slug = "k7q2m9xdab3d".to_owned();
        assert_eq!(check(&request, &location("2"), false), None);
    }
}
