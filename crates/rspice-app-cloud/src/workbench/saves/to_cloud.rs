//! What was saved on this computer, on its way to the cloud.

use egui::Context;

use super::Ask;
use crate::workbench::cloud::CloudFeature;
use crate::workbench::framework::feature::Cx;

/// What the sending keeps between frames.
#[derive(Default)]
pub(super) struct ToCloud;

pub(super) fn carry_out(_cx: &mut Cx<'_, CloudFeature>, _ctx: &Context, _ask: Ask) {}

pub(super) fn poll(_cx: &mut Cx<'_, CloudFeature>, _ctx: &Context) {}
