//! A person's published pages: the list, and what can be done with a page.

use rspice_cloud_client::contract::{
    AnswerPublicationRemovalRequest, Publication, PublicationVisibility, UpdatePublicationRequest,
};
use rspice_cloud_client::{PageRequest, PublicationSlug};
use rspice_project::publication::PendingVersion;

use super::sending::{ask_for, visibility};
use super::{Failure, Sent, Server};
use crate::services::server::AT_A_WINDOW;

/// The largest list the server gives at once.
const AT_ONCE: usize = 100;

/// A published page, as its author sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Page {
    pub slug: String,
    pub url: String,
    /// Whether search engines may list it.
    pub listed: bool,
    pub unpublished: bool,
    pub removal: Option<Removal>,
    /// Newest first, the removed ones left out.
    pub versions: Vec<Version>,
}

/// Why RSpice took a page down.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Removal {
    pub removed_at: String,
    pub reason: String,
    pub answered: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Version {
    pub number: u32,
    pub title: String,
    pub author: String,
    pub what_changed: Option<String>,
    pub published_at: String,
}

impl Page {
    /// The version that the address shows. A page that is down shows none.
    pub fn newest(&self) -> Option<&Version> {
        self.versions.first()
    }

    /// The number of the newest version, or 0 where there is none.
    pub fn newest_number(&self) -> u32 {
        self.newest().map_or(0, |version| version.number)
    }

    pub fn is_open(&self) -> bool {
        !self.unpublished && self.removal.is_none()
    }

    pub fn title(&self) -> &str {
        self.newest().map_or("", |version| version.title.as_str())
    }

    /// The address of one version.
    pub fn version_url(&self, number: u32) -> String {
        format!("{}/v{number}", self.url)
    }
}

impl From<Publication> for Page {
    fn from(page: Publication) -> Self {
        Self {
            slug: page.slug,
            url: page.url,
            listed: page.visibility == PublicationVisibility::Public,
            unpublished: page.unpublished_at.is_some(),
            removal: page.removal.map(|removal| Removal {
                removed_at: removal.removed_at,
                reason: removal.reason,
                answered: removal.answered_at.is_some(),
            }),
            versions: (page.versions.into_iter())
                .filter(|version| version.removed_at.is_none())
                .map(|version| Version {
                    number: version.number,
                    title: version.title,
                    author: version.author,
                    what_changed: version.what_changed,
                    published_at: version.published_at,
                })
                .collect(),
        }
    }
}

/// What became of a page that the project knows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Found {
    Open(Page),
    /// Its author unpublished it.
    Unpublished,
    /// The account has no such page.
    Unknown,
    /// RSpice removed it.
    Removed(Page),
}

fn slug(text: &str) -> Result<PublicationSlug<'_>, Failure> {
    PublicationSlug::new(text).map_err(|_| Failure::NotFound)
}

impl Server {
    /// The person's pages that are open or that RSpice removed, newest first.
    pub(crate) async fn pages(&self) -> Result<Vec<Page>, Failure> {
        let mut pages = Vec::new();
        let mut cursor: Option<String> = None;
        loop {
            let request =
                PageRequest::new(AT_ONCE, cursor.as_deref()).map_err(|_| Failure::Server)?;
            let part = self
                .ask_patiently(AT_A_WINDOW, async |cloud, token| {
                    cloud.list_publications(token, request).await
                })
                .await?;
            pages.extend(
                (part.items.into_iter())
                    .map(Page::from)
                    .filter(|page| !page.unpublished),
            );
            match part.next_cursor {
                Some(next) => cursor = Some(next),
                None => return Ok(pages),
            }
        }
    }

    pub(crate) async fn find(&self, address: &str) -> Result<Found, Failure> {
        let slug = slug(address)?;
        let answer = self
            .ask_patiently(AT_A_WINDOW, async |cloud, token| {
                cloud.get_publication(token, slug).await
            })
            .await;
        match answer.map(Page::from) {
            Ok(page) if page.unpublished => Ok(Found::Unpublished),
            Ok(page) if page.removal.is_some() => Ok(Found::Removed(page)),
            Ok(page) => Ok(Found::Open(page)),
            Err(Failure::NotFound) => Ok(Found::Unknown),
            Err(failure) => Err(failure),
        }
    }

    /// What became of a version whose answer was lost. `None` when it was not
    /// published.
    ///
    /// The request is only repeated when the page has a version that the
    /// author does not know: then the answer says whether it is this one, and
    /// the question itself never publishes anything.
    pub(crate) async fn outcome_of(
        &self,
        address: &str,
        pending: &PendingVersion,
    ) -> Result<Option<Sent>, Failure> {
        let page = match self.find(address).await? {
            Found::Open(page) | Found::Removed(page) => page,
            Found::Unpublished | Found::Unknown => return Ok(None),
        };
        if page.newest_number() <= pending.after.unwrap_or(0) {
            return Ok(None);
        }
        match ask_for(self, address, pending).await {
            Ok(sent) => Ok(Some(sent)),
            Err(failure @ (Failure::NoConnection | Failure::SignedOut | Failure::Server)) => {
                Err(failure)
            }
            Err(_) => Ok(None),
        }
    }

    /// Change who can find a page.
    pub(crate) async fn list_page(&self, address: &str, listed: bool) -> Result<Page, Failure> {
        let slug = slug(address)?;
        let request = UpdatePublicationRequest {
            visibility: visibility(listed),
        };
        self.ask_patiently(AT_A_WINDOW, async |cloud, token| {
            cloud.update_publication(token, slug, &request).await
        })
        .await
        .map(Page::from)
    }

    pub(crate) async fn unpublish(&self, address: &str) -> Result<(), Failure> {
        let slug = slug(address)?;
        self.ask_patiently(AT_A_WINDOW, async |cloud, token| {
            cloud.unpublish(token, slug).await
        })
        .await
    }

    pub(crate) async fn remove_version(&self, address: &str, version: u32) -> Result<(), Failure> {
        let slug = slug(address)?;
        self.ask_patiently(AT_A_WINDOW, async |cloud, token| {
            cloud.remove_publication_version(token, slug, version).await
        })
        .await
    }

    /// Answer the removal of a page by RSpice.
    pub(crate) async fn answer(&self, address: &str, text: &str) -> Result<Page, Failure> {
        let slug = slug(address)?;
        let request = AnswerPublicationRemovalRequest {
            text: text.to_owned(),
        };
        self.ask_patiently(AT_A_WINDOW, async |cloud, token| {
            cloud
                .answer_publication_removal(token, slug, &request)
                .await
        })
        .await
        .map(Page::from)
    }
}
