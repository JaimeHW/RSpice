//! What an expression reads of a part that gets another name.

use rspice_vocabulary::hierarchy_path::InstancePath;
use rspice_vocabulary::raw_probe::device_trace_probe;

use super::PathMappings;
use super::probe_rewrite::{ProbeCall, probe_calls};

/// What is read of a part.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PartRead {
    /// The part's current, `I(R1)`.
    Current,
    /// A value the part reports, `@m1[id]`.
    Report,
    /// Something inside the part, `V(X1.mid)`.
    Inside,
}

/// What `expression` reads of the parts `mappings` renames, each by the
/// part's new path.
#[must_use]
pub fn renamed_parts_read<'a>(
    expression: &str,
    mappings: &'a PathMappings,
) -> Vec<(&'a InstancePath, PartRead)> {
    let read = |name: &str, itself: Option<PartRead>| {
        let (part, inside) = mappings.renamed_part(name)?;
        let read = if inside {
            Some(PartRead::Inside)
        } else {
            itself
        };
        Some((part, read?))
    };
    if let Some((device, _)) = device_trace_probe(expression) {
        return read(device, Some(PartRead::Report)).into_iter().collect();
    }
    (probe_calls(expression).arguments.into_iter())
        .filter_map(|(call, range)| {
            // A net may have the name of a part.
            let itself = (call == ProbeCall::Current).then_some(PartRead::Current);
            read(&expression[range], itself)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_expression_says_what_it_reads_of_a_renamed_part() {
        let path = |text: &str| InstancePath::parse(text).expect("a path");
        let mappings =
            PathMappings::from(vec![(path("/R1"), path("/D1")), (path("/X1"), path("/R2"))]);
        let read = |expression: &str| {
            renamed_parts_read(expression, &mappings)
                .into_iter()
                .map(|(part, read)| (part.to_string(), read))
                .collect::<Vec<_>>()
        };
        let one = |part: &str, read| vec![(part.to_owned(), read)];
        assert_eq!(read("2*I(r1)*V(R1)"), one("/D1", PartRead::Current));
        assert_eq!(read("@r1[i]"), one("/D1", PartRead::Report));
        assert_eq!(read("V(/X1/mid)"), one("/R2", PartRead::Inside));
        assert_eq!(read("I(x1.r1)"), one("/R2", PartRead::Inside));
        assert_eq!(read("V(out)*I(R3)"), Vec::new());
    }
}
