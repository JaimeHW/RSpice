//! A bounded, owned source for operations that publish exactly what they validated.
use super::*;
use std::path::PathBuf;

enum Source {
    Bytes(Vec<u8>),
    // The reader owns the bytes, so even HDF5 needs only one source buffer.
    Hdf5(Box<rustyhdf5::File>),
}

pub(crate) struct ResultSnapshot {
    path: PathBuf,
    limits: rspice_core::ResourceLimits,
    source: Source,
}

impl ResultSnapshot {
    pub(crate) fn read(path: &Path, limits: rspice_core::ResourceLimits) -> Result<Self, CliError> {
        let bytes = read_input_bytes_limited(path, limits.max_external_data_bytes)?;
        let source = if detect_format(path) == InputFormat::Hdf5 {
            Source::Hdf5(Box::new(
                rustyhdf5::File::from_bytes(bytes)
                    .map_err(|error| conversion_error(path, error))?,
            ))
        } else {
            Source::Bytes(bytes)
        };
        Ok(Self {
            path: path.to_owned(),
            limits,
            source,
        })
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    pub(crate) fn bytes(&self) -> &[u8] {
        match &self.source {
            Source::Bytes(bytes) => bytes,
            Source::Hdf5(file) => file.as_bytes(),
        }
    }

    /// Touchstone filenames can supply the port count. Validate the same bytes
    /// under the proposed destination name before copying them there.
    pub(crate) fn touchstone_at(&self, path: &Path) -> Result<ImportedSections, CliError> {
        let sections = touchstone::sections(
            path,
            self.bytes(),
            self.limits,
            SectionRequest::Compare(None),
        )?;
        self.validate(path, sections)
    }

    fn validate(
        &self,
        path: &Path,
        mut sections: ImportedSections,
    ) -> Result<ImportedSections, CliError> {
        sections.included = sections
            .included
            .into_iter()
            .map(|(name, value)| Ok((name, validate_result(path, value, self.limits)?)))
            .collect::<Result<_, CliError>>()?;
        Ok(sections)
    }

    pub(crate) fn load(&self, section: Option<&str>) -> Result<ImportedSections, CliError> {
        let path = self.path();
        let limits = self.limits;
        let format = detect_format(path);
        let request = SectionRequest::Compare(section);
        let text = || {
            std::str::from_utf8(self.bytes()).map_err(|error| CliError::InputReadError {
                path: path.to_owned(),
                source: std::io::Error::new(std::io::ErrorKind::InvalidData, error),
            })
        };
        let result = match &self.source {
            Source::Hdf5(file) => {
                let readback = crate::hdf5::read_hdf5_sections_from_file_with_limits(file, limits)
                    .map_err(|error| hdf5_read_error(path, error))?;
                hdf5_sections(path, readback, request)?
            }
            Source::Bytes(bytes) => match format {
                InputFormat::Raw | InputFormat::RawAscii => {
                    let file = rspice_core::io::ltspice_raw::parse_raw_plots_bytes_with_limits(
                        bytes, limits,
                    )
                    .map_err(|error| raw_read_error(path, error))?;
                    let steps = StepLog::read(path, &file, limits)?;
                    let file = stepped_runs_as_sections(file, steps.as_ref());
                    let mut sections = raw_sections(path, file, request, limits)?;
                    sections.steps = steps;
                    sections
                }
                InputFormat::Csv => {
                    ImportedSections::single(parse_delimited(path, text()?, ',', limits)?)
                }
                InputFormat::Tsv => {
                    ImportedSections::single(parse_delimited(path, text()?, '\t', limits)?)
                }
                InputFormat::Json => ImportedSections::single(parse_json(path, text()?, limits)?),
                InputFormat::Vcd => {
                    let document = rspice_core::io::vcd::parse_vcd_bytes_with_limits(bytes, limits)
                        .map_err(|error| crate::commands::vcd_io::read_error(path, error))?;
                    ImportedSections::single(
                        crate::commands::vcd_io::vcd_table(path, document, limits)?.into(),
                    )
                }
                InputFormat::Touchstone => touchstone::sections(path, bytes, limits, request)?,
                InputFormat::Hdf5 => unreachable!("HDF5 snapshots own their reader"),
                InputFormat::Rsr => {
                    return Err(conversion_error(
                        path,
                        "a results store is a directory of segments, not one result file; \
                         convert it to a result file first",
                    ));
                }
            },
        };
        self.validate(path, result)
    }
}
