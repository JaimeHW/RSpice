//! Which routes the workbench can open.
//!
//! Every surface in the catalog opens on its own. A route that names a
//! product object does not: nothing resolves the object it names.

use crate::workbench::routing::surface_route::SurfaceRoute;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SurfaceExecutionAvailability {
    Available,
    Unavailable { reason: &'static str },
}

impl SurfaceExecutionAvailability {
    #[must_use]
    pub const fn can_open(self) -> bool {
        matches!(self, Self::Available)
    }

    #[must_use]
    #[cfg(any(test, target_arch = "wasm32"))]
    pub const fn reason(self) -> Option<&'static str> {
        match self {
            Self::Available => None,
            Self::Unavailable { reason } => Some(reason),
        }
    }
}

#[must_use]
pub const fn route_availability(route: SurfaceRoute) -> SurfaceExecutionAvailability {
    if route.object_ref().is_some() {
        return SurfaceExecutionAvailability::Unavailable {
            reason: "Object-aware routes remain unavailable until a runtime object resolver and consuming surface executor are registered.",
        };
    }
    SurfaceExecutionAvailability::Available
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("surface `{surface}` is unavailable: {reason}")]
pub struct SurfaceRouteUnavailable {
    pub surface: crate::workbench::routing::surface_catalog::SurfaceId,
    pub reason: &'static str,
}

pub fn require_available(route: SurfaceRoute) -> Result<(), SurfaceRouteUnavailable> {
    match route_availability(route) {
        SurfaceExecutionAvailability::Available => Ok(()),
        SurfaceExecutionAvailability::Unavailable { reason } => Err(SurfaceRouteUnavailable {
            surface: route.surface_id(),
            reason,
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::product::{ObjectRef, ProductObjectKind};
    use crate::workbench::routing::surface_catalog::SurfaceId;
    use uuid::Uuid;

    #[test]
    fn every_surface_in_the_catalog_opens() {
        for surface in SurfaceId::ALL {
            assert_eq!(require_available(SurfaceRoute::surface(surface)), Ok(()));
        }
    }

    #[test]
    fn every_object_aware_route_fails_closed_without_a_runtime_resolver() {
        let object_ref = ObjectRef::new(
            ProductObjectKind::Project,
            Uuid::parse_str("123e4567-e89b-12d3-a456-426614174000").expect("fixture UUID"),
        )
        .expect("non-nil object reference");

        for surface in SurfaceId::ALL {
            let availability = route_availability(SurfaceRoute::for_object(surface, object_ref));
            assert!(!availability.can_open(), "{surface} object route opened");
            assert!(
                availability
                    .reason()
                    .is_some_and(|reason| reason.contains("runtime object resolver")),
                "{surface} did not report the resolver boundary"
            );
        }
    }
}
