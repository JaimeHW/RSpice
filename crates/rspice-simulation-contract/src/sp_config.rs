//! S-parameter sweep configuration.

use crate::config::FrequencySweep;
use crate::field_refusal::Refusals;

/// Configuration for a single port
#[derive(Debug, Clone)]
pub struct SpPortConfig {
    /// Port number (1-indexed)
    pub number: u32,
    /// Positive node name
    pub node_pos: String,
    /// Negative/reference node name (0 for ground)
    pub node_neg: String,
    /// Port-specific reference impedance (overrides global Z0)
    pub z0: Option<f64>,
}

impl SpPortConfig {
    /// Create single-ended port referenced to ground
    pub fn single_ended(number: u32, node: &str) -> Self {
        Self {
            number,
            node_pos: node.to_uppercase(),
            node_neg: "0".to_string(),
            z0: None,
        }
    }

    /// Create differential port
    pub fn differential(number: u32, node_pos: &str, node_neg: &str) -> Self {
        Self {
            number,
            node_pos: node_pos.to_uppercase(),
            node_neg: node_neg.to_uppercase(),
            z0: None,
        }
    }

    /// Check if differential
    pub fn is_differential(&self) -> bool {
        self.node_neg != "0"
    }
}

impl Default for SpPortConfig {
    fn default() -> Self {
        Self::single_ended(1, "IN")
    }
}

/// S-parameter analysis configuration.
#[derive(Debug, Clone)]
pub struct SpConfig {
    /// Start frequency (Hz)
    pub start_freq: f64,
    /// Stop frequency (Hz)
    pub stop_freq: f64,
    /// Number of points (per decade/octave for log, total for linear)
    pub num_points: u32,
    /// Sweep type
    pub sweep_type: FrequencySweep,
    /// Reference impedance - default 50 Ohms
    pub z0: f64,
    /// Port definitions
    pub ports: Vec<SpPortConfig>,
    /// Include noise analysis
    pub do_noise: bool,
    /// Export Touchstone file
    pub touchstone_export: bool,
    /// Touchstone format version (1 or 2)
    pub touchstone_version: u32,
}

impl Default for SpConfig {
    fn default() -> Self {
        Self {
            start_freq: 1e6,
            stop_freq: 10e9,
            num_points: 10,
            sweep_type: FrequencySweep::Decade,
            z0: 50.0,
            ports: vec![
                SpPortConfig::single_ended(1, "IN"),
                SpPortConfig::single_ended(2, "OUT"),
            ],
            do_noise: false,
            touchstone_export: false,
            touchstone_version: 2,
        }
    }
}

impl SpConfig {
    /// The `.SP` directive this configuration writes into a deck.
    ///
    /// `.SP <LIN|OCT|DEC> <np> <fstart> <fstop> [<donoise>]` is the whole of
    /// the card — both in ngspice, which is where `.SP` comes from, and in
    /// this engine's parser (`parser::command_parsers::parse_sp_command`).
    ///
    /// Explicit ports retain each reference plane and its effective impedance.
    pub fn to_spice(&self) -> String {
        let mut cmd = format!(
            ".sp {} {} {} {}",
            self.sweep_type.runner_keyword(),
            self.num_points,
            self.start_freq,
            self.stop_freq
        );

        if self.do_noise {
            // The card's optional trailing flag is a value, not a key.
            cmd.push_str(" 1");
        }

        for (index, port) in self.ports.iter().enumerate() {
            cmd.push_str(&format!(
                " PORT{}=({},{},{})",
                index + 1,
                port.node_pos,
                port.node_neg,
                port.z0.unwrap_or(self.z0)
            ));
        }
        cmd
    }

    /// Validate configuration
    pub fn validate(&self) -> Result<(), String> {
        let mut refused = Refusals::default();
        self.refuse_into(&mut refused);
        refused.first(())
    }

    /// Keep every rule these settings break in `refused`, each at the
    /// row of the form that holds it where one does.
    pub(crate) fn refuse_into(&self, refused: &mut Refusals) {
        if !self.start_freq.is_finite()
            || self.start_freq < 0.0
            || (self.start_freq == 0.0
                && (self.sweep_type != FrequencySweep::Linear || self.do_noise))
        {
            refused.refuse("Start", "Start frequency must be nonnegative for LIN, and positive for logarithmic sweeps or noise");
        }
        if !self.stop_freq.is_finite()
            || (refused.reads(&["Start"]) && self.stop_freq < self.start_freq)
        {
            refused.refuse(
                "Stop",
                "Stop frequency must be finite and at least the start frequency",
            );
        }
        if self.num_points == 0 {
            refused.refuse(
                self.sweep_type.point_label(),
                "Number of points must be at least 1",
            );
        }
        if !self.z0.is_finite() || self.z0 <= 0.0 {
            refused.refuse("Z0", "Reference impedance Z0 must be positive");
        }
        // An empty table is legitimate: a design drawn with RF Port components
        // declares its ports in the deck, and typing them again here would be
        // a second place for them to disagree. One port measures reflection.

        for port in &self.ports {
            if port.node_pos.is_empty() {
                refused.refuse(
                    "Ports",
                    format!("Port {} positive node cannot be empty", port.number),
                );
            }
            if let Some(pz0) = port.z0
                && (!pz0.is_finite() || pz0 <= 0.0)
            {
                refused.refuse(
                    "Ports",
                    format!("Port {} impedance must be positive", port.number),
                );
            }
        }

        let mut port_nums: Vec<u32> = self.ports.iter().map(|p| p.number).collect();
        port_nums.sort();
        for i in 1..port_nums.len() {
            if port_nums[i] == port_nums[i - 1] {
                refused.refuse("Ports", format!("Duplicate port number: {}", port_nums[i]));
            }
        }
    }
}
