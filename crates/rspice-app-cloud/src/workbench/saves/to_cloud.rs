//! What was saved on this computer, on its way to the cloud.

use egui::Context;

use super::Ask;
use crate::workbench::cloud::CloudFeature;
use crate::workbench::framework::feature::Cx;

/// What the sending keeps between frames.
#[derive(Default)]
pub(super) struct ToCloud;

pub(super) fn carry_out(_cx: &mut Cx<'_, CloudFeature>, _ctx: &Context, _ask: Ask) {}

/// Send the last Save now, whatever a Save does otherwise, if the cloud does not
/// have it.
pub(super) fn send_now(_cx: &mut Cx<'_, CloudFeature>, _ctx: &Context) {}

pub(super) fn poll(_cx: &mut Cx<'_, CloudFeature>, _ctx: &Context) {}
