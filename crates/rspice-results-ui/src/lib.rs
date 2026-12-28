//! Result viewer sessions over explicit retained evidence.
//!
//! These sessions own derived display caches and viewer preferences. The host
//! selects their source, validates its currentness, and coordinates simulation,
//! persistence and navigation. Numerical operations retain their existing
//! owners in `rspice-results` and `rspice-core`.

pub mod bode;
pub mod box_violin;
pub mod chrome;
mod context_menu;
pub mod create_document;
pub mod derived;
pub mod document_dialogs;
pub mod events;
pub mod eye_diagram;
pub mod fft;
pub mod floquet;
pub mod harmonic_balance;
pub mod histogram;
pub mod network_matrix;
pub mod noise_contrib;
pub mod nyquist;
pub mod op_inspector;
pub mod operational;
pub mod optimization;
pub mod phase_noise;
pub mod polar;
pub mod pole_zero;
pub mod presentation;
pub mod printed;
pub mod qpnoise;
pub mod quantity_field;
pub mod requirement_lines;
pub mod s_parameters;
pub mod scatter;
pub mod selection;
pub mod sensitivity;
pub mod session;
pub mod sheet_view;
pub mod signal_index;
pub mod smith_chart;
pub mod strip;
pub mod sweep;
pub mod table;
pub mod transfer_function;
pub mod virtual_rows;
pub mod waveform;
pub mod waves;

#[cfg(all(test, not(target_arch = "wasm32")))]
mod source_guard;
