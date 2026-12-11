//! Authored `.PSTB` runs.
//!
//! A `.PSTB` is Spectre's pstb: the loop gain at a 0 V source around a
//! retained shooting `.PSS`, with its crossover and margins. It measures what
//! `.STB FROM=PSS` measures, so
//! [`run_pstb_card_from_pss_with_abort`](Engine::run_pstb_card_from_pss_with_abort)
//! runs it as that card. The orbit's Floquet multipliers travel on every PSS
//! result.

use crate::SimulationError;
use crate::abort_signal::AbortSignal;
use crate::analysis::stb::StbConfig;
use crate::netlist::{Netlist, PstbCard};

use super::{Engine, PssOperatingPoint, StbAnalysisResult};

impl Engine {
    /// Run one authored `.PSTB` card against a retained shooting-`.PSS`
    /// carrier: the loop gain at its probe, with its crossover and margins,
    /// measured as `.STB FROM=PSS` measures it.
    pub fn run_pstb_card_from_pss_with_abort(
        &self,
        netlist: &Netlist,
        card: &PstbCard,
        operating_point: &PssOperatingPoint,
        abort: &dyn AbortSignal,
    ) -> Result<StbAnalysisResult, SimulationError> {
        let config = StbConfig::try_from(&card.as_stb())
            .map_err(|error| SimulationError::Circuit(format!("invalid .PSTB card: {error}")))?;
        self.run_stb_from_pss_with_abort(netlist, config, operating_point, abort)
    }
}
