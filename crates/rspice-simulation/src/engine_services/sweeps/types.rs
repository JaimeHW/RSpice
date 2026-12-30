//! Intermediate sweep results.

use crate::sweeps::SweptSeries;
use rspice_core::Value;

/// A stepped parameter's points: what each that solved gave, and what each of
/// the others failed on, by the point's name.
#[derive(Debug, Clone)]
pub struct ParametricData {
    pub target: String,
    pub sweep_values: Vec<Value>,
    pub series: Vec<SweptSeries>,
    pub failed_points: Vec<String>,
}
