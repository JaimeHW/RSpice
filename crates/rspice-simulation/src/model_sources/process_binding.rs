//! Which corner each source a run reads binds for a reference process.
//!
//! One decision, read by the run that binds the models and by the editor
//! that offers the reference process, so the editor never offers a process
//! the run refuses, nor hides one that changes what the run binds.

use rspice_model_library::{ModelLibrary, ProcessCorner};
use rspice_vocabulary::product::ProcessCorner as CornerProcess;

/// The five processes a reference names.
pub(super) const PROCESSES: [CornerProcess; 5] = [
    CornerProcess::TT,
    CornerProcess::SS,
    CornerProcess::FF,
    CornerProcess::SF,
    CornerProcess::FS,
];

/// Why a run binds no models for a process.
pub(super) enum ProcessRefusal<'c> {
    /// No library: only TT binds, and it binds nothing.
    NoProcessSource,
    /// The library at this index, in the order given, has no such corner.
    MissingCorner { library: usize, corner: &'c str },
}

/// Whether sealing keeps `corner`. A corner with no source and no section
/// materializes nothing, so a run never binds it.
pub(super) fn seals(corner: &ProcessCorner) -> bool {
    corner.file_path.is_some() || !corner.section_bindings.is_empty()
}

/// The corner each library binds for `process`, in library order; `None` is
/// a library's unsectioned root.
///
/// A library binds the corner its plan binding selects where
/// `honor_nominal_selection` holds, and the corner the process names
/// otherwise. Only TT, over a library with no corners and no selection,
/// binds the root.
pub(super) fn library_corners<'c, C>(
    libraries: impl IntoIterator<Item = (C, Option<&'c str>)>,
    process: CornerProcess,
    honor_nominal_selection: bool,
) -> Result<Vec<Option<&'c ProcessCorner>>, ProcessRefusal<'c>>
where
    C: IntoIterator<Item = &'c ProcessCorner>,
    C::IntoIter: Clone,
{
    let mut libraries = libraries.into_iter().peekable();
    if libraries.peek().is_none() {
        return if process == CornerProcess::TT {
            Ok(Vec::new())
        } else {
            Err(ProcessRefusal::NoProcessSource)
        };
    }
    let mut bound = Vec::new();
    for (index, (corners, selected)) in libraries.enumerate() {
        let mut corners = corners.into_iter();
        let requested = honor_nominal_selection
            .then_some(selected)
            .flatten()
            .unwrap_or(process.short_name());
        match corners
            .clone()
            .find(|corner| corner.name.eq_ignore_ascii_case(requested))
        {
            Some(corner) => bound.push(Some(corner)),
            None if selected.is_none()
                && process == CornerProcess::TT
                && corners.next().is_none() =>
            {
                bound.push(None);
            }
            None => {
                return Err(ProcessRefusal::MissingCorner {
                    library: index,
                    corner: requested,
                });
            }
        }
    }
    Ok(bound)
}

/// What the reference process decides in a run: whether any source the run
/// reads binds by it, and which processes the run binds at all.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReferenceProcessChoice {
    selects: bool,
    binds: Vec<CornerProcess>,
}

impl ReferenceProcessChoice {
    /// What the reference process decides in a reference run over
    /// `libraries`, each with the corner its plan binding selects.
    #[must_use]
    pub fn of(libraries: &[(&ModelLibrary, Option<&str>)]) -> Self {
        let selects = libraries
            .iter()
            .any(|(library, selected)| selected.is_none() && library.corners.values().any(seals));
        let binds = PROCESSES
            .into_iter()
            .filter(|process| {
                library_corners(
                    libraries.iter().map(|(library, selected)| {
                        (
                            library.corners.values().filter(|corner| seals(corner)),
                            *selected,
                        )
                    }),
                    *process,
                    true,
                )
                .is_ok()
            })
            .collect();
        Self { selects, binds }
    }

    /// Whether some source the run reads binds by the reference process: a
    /// library its plan binding leaves to the process, with corners to bind.
    #[must_use]
    pub fn selects(&self) -> bool {
        self.selects
    }

    /// Whether the run binds its models at `process`.
    #[must_use]
    pub fn binds(&self, process: CornerProcess) -> bool {
        self.binds.contains(&process)
    }
}
