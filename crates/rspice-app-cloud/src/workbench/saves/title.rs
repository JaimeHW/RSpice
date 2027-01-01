//! What is said of the last Save: beside the project's name in the title bar,
//! and in its row in the list of versions.

use super::{InCloud, NotSent, Sending};
use crate::workbench::publish::words;

/// How long the title bar says only that a Save is on its way. Most have
/// arrived by then.
const FEW_SECONDS: std::time::Duration = std::time::Duration::from_secs(3);

/// What became of a Save, in a few words.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Said {
    pub words: String,
    /// The Save is not in the cloud, and stays out until the person does
    /// something.
    pub warns: bool,
    /// When there is more to say, although nothing happened by then.
    pub says_more_in: Option<std::time::Duration>,
}

/// What became of a Save. Nothing while there is nothing to say.
pub(crate) fn said(sending: &Sending) -> Option<Said> {
    let calm = |words: String| Said {
        words,
        warns: false,
        says_more_in: None,
    };
    Some(match sending {
        Sending::Quiet => return None,
        Sending::Done { saved_at } => {
            calm(format!("In the cloud, {}", words::short_when(saved_at)))
        }
        Sending::UnderWay { bytes, since, .. } => {
            let bytes = bytes.filter(|(_, all)| *all > 0);
            let left = FEW_SECONDS.saturating_sub(since.elapsed());
            match bytes.filter(|_| left.is_zero()) {
                Some((sent, all)) => calm(format!("Sending, {}", words::part_of(sent, all))),
                None => Said {
                    says_more_in: bytes.map(|_| left),
                    ..calm("Sending…".to_owned())
                },
            }
        }
        Sending::Waits { .. } => calm("Not sent yet, no connection".to_owned()),
        Sending::NotSent { why, .. } => Said {
            warns: true,
            ..calm(match why {
                NotSent::SavedElsewhere(newer) => {
                    format!("Not sent, {} saved it too", newer.computer)
                }
                NotSent::StorageFull { .. } => "Not sent, storage full".to_owned(),
                NotSent::NoPlan => "Not sent, your plan ended".to_owned(),
                NotSent::SignedOut => "Not sent, sign in again".to_owned(),
                NotSent::Deleted => "Not sent, deleted from the cloud".to_owned(),
                NotSent::Failed(_) => "Not sent to the cloud".to_owned(),
            })
        },
    })
}

/// What is said of the project in front.
pub(super) fn said_of_project(cloud: &InCloud) -> Option<Said> {
    if !went_without(cloud) {
        return said(&cloud.sending);
    }
    let without = match cloud.without.as_slice() {
        [one] => one.clone(),
        several => format!("{} files", several.len()),
    };
    Some(Said {
        words: format!("In the cloud without {without}"),
        warns: true,
        says_more_in: None,
    })
}

/// Whether the last Save is in the cloud without files that the person was not
/// asked about, or that could not be copied.
pub(super) fn went_without(cloud: &InCloud) -> bool {
    matches!(cloud.sending, Sending::Done { .. }) && !cloud.without.is_empty()
}

/// Whether RSpice asks the person what to do about it.
pub(super) fn is_a_question(sending: &Sending) -> bool {
    matches!(
        sending,
        Sending::NotSent {
            why: NotSent::SavedElsewhere(_) | NotSent::Deleted,
            ..
        }
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::time_compat::Instant;

    #[test]
    fn a_save_says_how_far_it_is_only_after_a_few_seconds() {
        let sending = |seconds, bytes| {
            let ago = std::time::Duration::from_secs(seconds);
            said(&Sending::UnderWay {
                bytes,
                since: Instant::now().checked_sub(ago).expect("a moment ago"),
                size: 1_900_000_000,
                saved_at: "2026-12-29T20:02:00Z".to_owned(),
            })
            .expect("it says something")
        };
        let bytes = Some((1_200_000_000, 1_900_000_000));
        let first = sending(1, bytes);
        assert_eq!(first.words, "Sending…");
        assert!(first.says_more_in.is_some());
        let later = sending(4, bytes);
        assert_eq!(later.words, "Sending, 1.2 GB of 1.9 GB");
        // Nothing asks for a new picture while nothing changes.
        assert_eq!(later.says_more_in, None);
        assert_eq!(sending(4, None).says_more_in, None);
    }
}
