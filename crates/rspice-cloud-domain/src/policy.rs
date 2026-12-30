use serde::{Deserialize, Serialize};

/// A paid cloud capability granted to one account.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum CloudFeature {
    Publishing,
    Saves,
    LiveCollaboration,
}

impl CloudFeature {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Publishing => "cloud_publishing",
            Self::Saves => "cloud_saves",
            Self::LiveCollaboration => "live_collaboration",
        }
    }
}

/// Whether search engines may list a published page. Both kinds are readable by
/// anyone who has the address.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PublicationVisibility {
    #[default]
    Unlisted,
    Public,
}

impl PublicationVisibility {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Unlisted => "unlisted",
            Self::Public => "public",
        }
    }

    #[must_use]
    pub fn from_db(value: &str) -> Option<Self> {
        match value {
            "unlisted" => Some(Self::Unlisted),
            "public" => Some(Self::Public),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wire_names_are_stable_snake_case_values() {
        for visibility in [
            PublicationVisibility::Unlisted,
            PublicationVisibility::Public,
        ] {
            assert_eq!(
                serde_json::to_value(visibility).expect("serialize"),
                visibility.as_str()
            );
            assert_eq!(
                PublicationVisibility::from_db(visibility.as_str()),
                Some(visibility)
            );
        }
        assert!(PublicationVisibility::from_db("private").is_none());
    }
}
