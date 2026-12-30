//! What is in the cloud: the lists of it, a version on its way to this
//! computer, and the changes that are made there.

use egui::Context;

use super::Ask;
use crate::workbench::cloud::CloudFeature;
use crate::workbench::framework::feature::Cx;

/// What this part keeps between frames.
#[derive(Default)]
pub(super) struct FromCloud;

pub(super) fn carry_out(_cx: &mut Cx<'_, CloudFeature>, _ctx: &Context, _ask: Ask) {}

pub(super) fn poll(_cx: &mut Cx<'_, CloudFeature>, _ctx: &Context) {}
