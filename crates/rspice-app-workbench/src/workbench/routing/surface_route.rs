//! Strict, canonical deep-link routes for workbench surfaces.
//!
//! The selector spelling comes from the surface registry. Parsing is
//! intentionally fail-closed: aliases, extra parameters and unknown values
//! are rejected.

use std::{fmt, str::FromStr};

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use super::surface_catalog::{SurfaceId, SurfaceIdParseError};

/// Stable route to one canonical GUI surface. Selection, scroll, and other
/// presentation state do not belong in this identity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SurfaceRoute {
    surface_id: SurfaceId,
}

impl SurfaceRoute {
    #[must_use]
    pub const fn surface(surface_id: SurfaceId) -> Self {
        Self { surface_id }
    }

    /// Canonical surface. Route identity is immutable after construction.
    #[must_use]
    pub const fn surface_id(self) -> SurfaceId {
        self.surface_id
    }
}

impl fmt::Display for SurfaceRoute {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.surface_id.deep_link())
    }
}

impl FromStr for SurfaceRoute {
    type Err = SurfaceRouteParseError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        let Some(query) = value.strip_prefix('?') else {
            return Err(SurfaceRouteParseError::MissingQueryPrefix);
        };
        if query.is_empty() || value.trim() != value || value.contains('#') {
            return Err(SurfaceRouteParseError::MalformedRoute(value.to_owned()));
        }

        if query.contains('&') {
            return Err(SurfaceRouteParseError::UnexpectedParameters(
                value.to_owned(),
            ));
        }

        let (selector, stable_id) = parse_parameter(query)?;
        if selector != "view" && selector != "surface" {
            return Err(SurfaceRouteParseError::UnknownSelector(selector.to_owned()));
        }
        let surface_id = stable_id
            .parse::<SurfaceId>()
            .map_err(SurfaceRouteParseError::UnknownSurface)?;
        if value != surface_id.deep_link() {
            return Err(SurfaceRouteParseError::NonCanonicalSelector {
                received: format!("?{selector}={stable_id}"),
                expected: surface_id.deep_link(),
            });
        }

        Ok(Self::surface(surface_id))
    }
}

fn parse_parameter(parameter: &str) -> Result<(&str, &str), SurfaceRouteParseError> {
    let Some((key, value)) = parameter.split_once('=') else {
        return Err(SurfaceRouteParseError::MalformedParameter(
            parameter.to_owned(),
        ));
    };
    if key.is_empty() || value.is_empty() || value.contains('=') {
        return Err(SurfaceRouteParseError::MalformedParameter(
            parameter.to_owned(),
        ));
    }
    Ok((key, value))
}

impl Serialize for SurfaceRoute {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_str(&self.to_string())
    }
}

impl<'de> Deserialize<'de> for SurfaceRoute {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let value = String::deserialize(deserializer)?;
        value.parse().map_err(serde::de::Error::custom)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SurfaceRouteParseError {
    #[error("surface route must start with `?`")]
    MissingQueryPrefix,
    #[error("malformed surface route `{0}`")]
    MalformedRoute(String),
    #[error("surface route `{0}` must name only its surface")]
    UnexpectedParameters(String),
    #[error("malformed surface-route parameter `{0}`")]
    MalformedParameter(String),
    #[error("unknown surface selector `{0}`; expected `view` or `surface`")]
    UnknownSelector(String),
    #[error(transparent)]
    UnknownSurface(#[from] SurfaceIdParseError),
    #[error("surface selector `{received}` must be written `{expected}`")]
    NonCanonicalSelector {
        received: String,
        expected: &'static str,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_base_route_uses_the_registry_spelling_and_roundtrips() {
        for surface_id in SurfaceId::ALL {
            let route = SurfaceRoute::surface(surface_id);
            assert_eq!(route.to_string(), surface_id.deep_link());
            assert_eq!(route.to_string().parse::<SurfaceRoute>(), Ok(route));

            let encoded = serde_json::to_string(&route).expect("route serializes");
            assert_eq!(
                serde_json::from_str::<SurfaceRoute>(&encoded).expect("route deserializes"),
                route
            );
        }
    }

    #[test]
    fn unknown_alias_and_malformed_routes_fail_closed() {
        let malformed = [
            "",
            "view=project",
            "?",
            "?view=",
            "?view=Project",
            "?view=unknown",
            "?surface=project",
            "?view=release-cockpit",
            "?foo=project",
            "?view=project#fragment",
            " ?view=project",
            "?view=project ",
            "?view=project&extra=value",
            "?view=project&object-kind=project&object-id=123e4567-e89b-12d3-a456-426614174000",
        ];

        for value in malformed {
            assert!(
                value.parse::<SurfaceRoute>().is_err(),
                "accepted malformed route `{value}`"
            );
            assert!(
                serde_json::from_str::<SurfaceRoute>(&format!("\"{value}\"")).is_err(),
                "deserialized malformed route `{value}`"
            );
        }
    }
}
