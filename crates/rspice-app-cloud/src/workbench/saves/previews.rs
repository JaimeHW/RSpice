//! The previews of the versions that are looked at. One comes at a time: the
//! one of the version that was selected last.

use std::collections::HashMap;
use std::sync::Arc;

use egui::{Context, TextureHandle, TextureOptions};
use rspice_app_publish::preview::Preview;
use rspice_cloud_client::contract::StoredProjectFilePart;

use crate::services::saves::preview::Fetched;
use crate::services::server::{Answer, Failure, Server};
use crate::services::uploads::Flag;

#[derive(Default)]
pub(super) struct Previews {
    /// The files that came since RSpice was started, by what they hold.
    files: HashMap<String, Arc<Vec<u8>>>,
    /// What the window shows.
    wanted: Option<StoredProjectFilePart>,
    coming: Option<Coming>,
    /// The last one that came, by what its file holds, or `None` in its place
    /// when it did not come.
    last: Option<(String, Option<Shown>)>,
}

/// A preview as a window draws it.
pub(super) struct Shown {
    pub preview: Preview,
    /// The picture of a sheet, and the same in smaller sizes.
    pub pictures: Vec<TextureHandle>,
}

/// What there is to draw of a preview.
pub(super) enum Look<'a> {
    IsComing,
    DidNotCome,
    Is(&'a Shown),
}

struct Coming {
    sha256: String,
    /// Gone with this, which ends the work.
    stop: Arc<Flag>,
    answer: Answer<Option<Result<Option<Fetched>, Failure>>>,
}

impl Drop for Coming {
    fn drop(&mut self) {
        self.stop.set();
    }
}

impl Coming {
    fn start(server: &Server, part: StoredProjectFilePart, file: Option<Arc<Vec<u8>>>) -> Self {
        let stop = Arc::<Flag>::default();
        let stopped = Arc::clone(&stop);
        Self {
            sha256: part.sha256.clone(),
            stop,
            answer: server.beside(async move |server| {
                tokio::select! {
                    biased;
                    () = stopped.wait() => None,
                    fetched = server.preview(&part, file) => Some(fetched),
                }
            }),
        }
    }
}

impl Previews {
    /// What a window draws of the preview `part`, which is fetched when it is
    /// not here.
    pub fn look(&mut self, ctx: &Context, part: &StoredProjectFilePart) -> Look<'_> {
        if self.wanted.as_ref() != Some(part) {
            self.wanted = Some(part.clone());
            // One that did not come is tried again when it is selected again.
            self.last.take_if(|(_, shown)| shown.is_none());
            ctx.request_repaint();
        }
        match &self.last {
            Some((sha256, shown)) if *sha256 == part.sha256 => {
                shown.as_ref().map_or(Look::DidNotCome, Look::Is)
            }
            _ => Look::IsComing,
        }
    }

    /// Take what came, and have fetched what is wanted now. Once no window
    /// `is_shown`, only the files stay.
    pub fn poll(&mut self, ctx: &Context, server: Option<&Server>, is_shown: bool) {
        if !is_shown {
            self.wanted = None;
            self.coming = None;
            self.last = None;
            return;
        }
        let came = self.coming.as_ref().and_then(|coming| coming.answer.take());
        if let Some((coming, Some(came))) = came.and_then(|came| Some((self.coming.take()?, came)))
        {
            let shown = match came {
                Ok(Some(fetched)) => {
                    (self.files).insert(coming.sha256.clone(), fetched.file);
                    Some(Shown {
                        preview: fetched.preview,
                        pictures: (fetched.pictures.into_iter())
                            .map(|picture| {
                                ctx.load_texture("rspice.preview", picture, TextureOptions::LINEAR)
                            })
                            .collect(),
                    })
                }
                Ok(None) => None,
                Err(why) => {
                    log::info!("a preview did not come: {why:?}");
                    None
                }
            };
            self.last = Some((coming.sha256.clone(), shown));
        }
        let Some(wanted) = &self.wanted else {
            return;
        };
        let is_here = (self.last.as_ref()).is_some_and(|(sha256, _)| *sha256 == wanted.sha256);
        let comes = (self.coming.as_ref()).is_some_and(|coming| coming.sha256 == wanted.sha256);
        if is_here {
            self.coming = None;
        } else if !comes {
            let file = self.files.get(&wanted.sha256).cloned();
            self.coming = server.map(|server| Coming::start(server, wanted.clone(), file));
        }
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use std::time::{Duration, Instant};

    use rspice_app_publish::preview::{Preview, Shows, TextLanguage};
    use rspice_cloud_client::contract::{PREVIEW_NAME, ProjectFileRole};
    use rspice_cloud_live::Uuid;

    use super::*;
    use crate::services::saves::test_cloud::TestCloud;

    /// A cloud with projects, and what a window does with their previews.
    struct Bench {
        ctx: Context,
        cloud: TestCloud,
        server: Server,
        previews: Previews,
    }

    impl Bench {
        fn new() -> Self {
            let cloud = TestCloud::start();
            let server = Server::at(&cloud.url(), &cloud.url());
            server.sign_in_as(Some(Uuid::from_u128(7)));
            Self {
                ctx: Context::default(),
                cloud,
                server,
                previews: Previews::default(),
            }
        }

        fn save(&self, number: u128, file: Vec<u8>) -> StoredProjectFilePart {
            let files = [(ProjectFileRole::Preview, PREVIEW_NAME.to_owned(), file)];
            let project = Uuid::from_u128(number);
            let time = "2026-12-30T11:00:00Z";
            (self.cloud).save(project, "Buck", "Laptop", time, &files);
            self.cloud.preview(project).unwrap()
        }

        /// What a window shows of `part` in the next frame.
        fn look(&mut self, part: &StoredProjectFilePart) -> &str {
            (self.previews).poll(&self.ctx, Some(&self.server), true);
            match self.previews.look(&self.ctx, part) {
                Look::IsComing => "is coming",
                Look::DidNotCome => "did not come",
                Look::Is(shown) => match &shown.preview.shows {
                    Shows::Text { start, .. } => start,
                    Shows::Sheet { .. } => "a sheet",
                },
            }
        }

        fn wait(&mut self, part: &StoredProjectFilePart) -> String {
            let since = Instant::now();
            loop {
                let seen = self.look(part);
                if seen != "is coming" {
                    return seen.to_owned();
                }
                assert!(since.elapsed() < Duration::from_secs(60), "it never comes");
                std::thread::sleep(Duration::from_millis(5));
            }
        }
    }

    fn preview(words: &str) -> Vec<u8> {
        let shows = Shows::Text {
            language: TextLanguage::Netlist,
            files: 1,
            start: words.to_owned(),
        };
        let results = Vec::new();
        Preview { shows, results }.to_bytes().unwrap()
    }

    /// Whoever goes through a list fetches the one they stop at, and none a
    /// second time. One that did not come is asked for again.
    #[test]
    fn only_the_last_selected_preview_is_fetched() {
        let mut bench = Bench::new();
        let parts: Vec<_> = (1..=9)
            .map(|number| bench.save(number, preview(&format!("* Project {number}"))))
            .collect();
        for part in &parts {
            assert_eq!(bench.look(part), "is coming");
            bench.look(part);
        }
        assert_eq!(bench.wait(&parts[8]), "* Project 9");
        assert_eq!(bench.cloud.take_downloaded(), [parts[8].sha256.clone()]);

        assert_eq!(bench.wait(&parts[0]), "* Project 1");
        assert_eq!(bench.wait(&parts[8]), "* Project 9");
        assert_eq!(bench.cloud.take_downloaded(), [parts[0].sha256.clone()]);

        let damaged = preview("* Project 2");
        bench.cloud.damage(&damaged, true);
        assert_eq!(bench.wait(&parts[1]), "did not come");
        bench.cloud.damage(&damaged, false);
        assert_eq!(bench.wait(&parts[0]), "* Project 1");
        assert_eq!(bench.wait(&parts[1]), "* Project 2");
        let unknown = bench.save(10, b"of another version of RSpice".to_vec());
        assert_eq!(bench.wait(&unknown), "did not come");
    }
}
