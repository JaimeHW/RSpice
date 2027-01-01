//! A person's projects in the cloud: the lists of them, and what can be done
//! with one. Their files are another matter.

use rspice_cloud_client::contract::{
    Project, ProjectVersion, RenameProjectRequest, RestoreProjectVersionRequest, StorageUse,
};
use rspice_cloud_client::{IdempotencyKey, PageRequest};
use rspice_cloud_live::Uuid;

use crate::services::server::{AT_A_WINDOW, Failure, Server};

/// The largest list the server gives at once.
const AT_ONCE: usize = 100;

impl Server {
    /// The person's projects, the one that was saved last first.
    pub(crate) async fn projects(&self) -> Result<Vec<Project>, Failure> {
        let mut projects = Vec::new();
        let mut cursor: Option<String> = None;
        loop {
            let request =
                PageRequest::new(AT_ONCE, cursor.as_deref()).map_err(|_| Failure::Server)?;
            let part = self
                .ask_patiently(AT_A_WINDOW, async |cloud, token| {
                    cloud.list_projects(token, request).await
                })
                .await?;
            projects.extend(part.items);
            match part.next_cursor {
                Some(next) => cursor = Some(next),
                None => return Ok(projects),
            }
        }
    }

    pub(crate) async fn project(&self, id: Uuid) -> Result<Project, Failure> {
        self.ask_patiently(AT_A_WINDOW, async |cloud, token| {
            cloud.get_project(token, id).await
        })
        .await
    }

    /// A project with all its versions, newest first.
    pub(crate) async fn versions(
        &self,
        id: Uuid,
    ) -> Result<(Project, Vec<ProjectVersion>), Failure> {
        let project = self.project(id).await?;
        let mut versions = Vec::new();
        let mut cursor: Option<String> = None;
        loop {
            let request =
                PageRequest::new(AT_ONCE, cursor.as_deref()).map_err(|_| Failure::Server)?;
            let part = self
                .ask_patiently(AT_A_WINDOW, async |cloud, token| {
                    cloud.list_project_versions(token, id, request).await
                })
                .await?;
            versions.extend(part.items);
            match part.next_cursor {
                Some(next) => cursor = Some(next),
                None => return Ok((project, versions)),
            }
        }
    }

    /// What the person's files take in the cloud.
    pub(crate) async fn storage(&self) -> Result<StorageUse, Failure> {
        self.ask_patiently(AT_A_WINDOW, async |cloud, token| {
            cloud.get_storage_use(token).await
        })
        .await
    }

    pub(crate) async fn rename_project(&self, id: Uuid, name: &str) -> Result<Project, Failure> {
        let request = RenameProjectRequest {
            name: name.to_owned(),
        };
        self.ask_patiently(AT_A_WINDOW, async |cloud, token| {
            cloud.rename_project(token, id, &request).await
        })
        .await
    }

    /// Delete a project with its versions. One that is gone already counts as
    /// deleted: the answer to an earlier try can be lost.
    pub(crate) async fn delete_project(&self, id: Uuid) -> Result<(), Failure> {
        let deleted = self
            .ask_patiently(AT_A_WINDOW, async |cloud, token| {
                cloud.delete_project(token, id).await
            })
            .await;
        is_gone(deleted)
    }

    /// Delete a version. One that is gone already counts as deleted.
    pub(crate) async fn delete_version(&self, id: Uuid, number: u32) -> Result<(), Failure> {
        let deleted = self
            .ask_patiently(AT_A_WINDOW, async |cloud, token| {
                cloud.delete_project_version(token, id, number).await
            })
            .await;
        is_gone(deleted)
    }

    /// Make the version `number` the newest once more, after the version
    /// `after`, which is the newest that `computer` knows.
    pub(crate) async fn restore_version(
        &self,
        id: Uuid,
        number: u32,
        after: u32,
        computer: &str,
    ) -> Result<ProjectVersion, Failure> {
        // The same key with each try, so that a lost answer makes no second
        // version.
        let key = Uuid::new_v4().to_string();
        let key = IdempotencyKey::new(&key).map_err(|_| Failure::Server)?;
        let request = RestoreProjectVersionRequest {
            after_version: after,
            computer: computer.to_owned(),
        };
        self.ask_patiently(AT_A_WINDOW, async |cloud, token| {
            cloud
                .restore_project_version(token, id, number, &key, &request)
                .await
        })
        .await
    }
}

fn is_gone(deleted: Result<(), Failure>) -> Result<(), Failure> {
    match deleted {
        Err(Failure::NotFound) => Ok(()),
        deleted => deleted,
    }
}
