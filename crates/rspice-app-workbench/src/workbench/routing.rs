//! Where the application can be.
//!
//! `surface_catalog` names every canonical surface and its metadata,
//! `surface_route` is the stable address of one. `navigation` performs a
//! transition and reports what the browser history should do about it.

pub mod navigation;
pub mod surface_catalog;
pub mod surface_route;
