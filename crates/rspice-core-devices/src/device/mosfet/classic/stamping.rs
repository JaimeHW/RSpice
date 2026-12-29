use super::*;

/// The linearized channel the direct operating-point stamp writes: the branch
/// voltages it was evaluated at, the three transconductances and the
/// equivalent current.
#[derive(Clone, Copy)]
struct ClassicMosDirectOperatingPoint {
    eval_vds: Value,
    eval_vbs: Value,
    gm: Value,
    gds: Value,
    gmb: Value,
    gss: Value,
    id_eq: Value,
}

/// The sum `a + b`, which `c + d` is too. Takes the smaller operands: the
/// other form may subtract a large control slope from a diagonal that has
/// already rounded away the remainder.
#[inline(always)]
pub(in crate::device::mosfet::classic) fn merged<T: Lanes>(a: T, b: T, c: T, d: T) -> T {
    let first = (a.abs().max(b.abs())).at_most(c.abs().max(d.abs()));
    T::select(first, a + b, c + d)
}

impl Mosfet {
    /// Currents entering individual D/G/S/B pins. Body charge currents use
    /// diode orientation; Meyer currents enter the gate. Only matrix stamping
    /// combines the individual currents when authored pins share a node.
    pub(in crate::device::mosfet::classic) fn report_branch_currents(
        &self,
        channel: Value,
        body_source: Value,
        body_drain: Value,
        [cqgs, cqgd, cqgb, cqbs, cqbd]: [Value; 5],
    ) -> [Value; 4] {
        let ibs = self.polarity() * (body_source + cqbs);
        let ibd = self.polarity() * (body_drain + cqbd);
        [
            channel - ibd - cqgd,
            cqgs + cqgd + cqgb,
            -channel - ibs - cqgs,
            ibs + ibd - cqgb,
        ]
    }

    #[doc(hidden)]
    pub fn reported_currents(&self, channel: Value) -> [Value; 4] {
        // MOS3/9's internal OP table folds channel current into model polarity;
        // terminal reports consistently use current entering the physical pin.
        let channel = if self.uses_mos3_core() {
            self.polarity() * channel
        } else {
            channel
        };
        self.report_branch_currents(channel, self.ibs, self.ibd, [0.0; 5])
    }

    #[doc(hidden)]
    pub fn reported_currents_at(
        &self,
        solution: &[Value],
        displacement: [Value; 5],
    ) -> Result<[Value; 4], String> {
        let voltage = |node: NodeId| {
            if node == 0 {
                Ok(0.0)
            } else {
                solution.get(node - 1).copied().ok_or_else(|| {
                    format!(
                        "MOSFET '{}' lead node {node} is outside solution length {}",
                        self.name,
                        solution.len()
                    )
                })
            }
        };
        let vd = voltage(self.node_drain)?;
        let vg = voltage(self.node_gate)?;
        let vs = voltage(self.node_source)?;
        let vb = voltage(self.node_bulk)?;
        let (op, cache_matches) = self.direct_operating_point_at(solution);
        // Reuse the stamp's cancellation-safe merging of tied controls while
        // retaining the separate D/S channel contributions in the report.
        let (gm, gds, gmb, gss, id_eq) = Self::channel_stamp_terms(
            [
                self.node_drain,
                self.node_gate,
                self.node_source,
                self.node_bulk,
            ],
            op.gm,
            op.gds,
            op.gmb,
            op.gss,
            op.id_eq,
        );
        let (_, _, gbs, ieq_bs) =
            self.body_source_junction_linearization_cached(op.eval_vbs, cache_matches);
        let (_, _, gbd, ieq_bd) =
            self.body_drain_junction_linearization_cached(op.eval_vds, op.eval_vbs, cache_matches);
        if let Some([vgs, vds, vbs]) = self.held_branch_voltages_at(solution) {
            let channel = if self.polarity() * op.eval_vds < 0.0 {
                id_eq + gm * (vgs - vds) + gss * vds + gmb * (vbs - vds)
            } else {
                id_eq + gm * vgs + gds * vds + gmb * vbs
            };
            return Ok(self.report_branch_currents(
                channel,
                ieq_bs + gbs * self.body_source_diode_voltage(vbs),
                ieq_bd + gbd * self.body_drain_diode_voltage(vds, vbs),
                displacement,
            ));
        }
        let currents = self.report_branch_currents(
            id_eq + gds * vd + gm * vg - gss * vs + gmb * vb,
            ieq_bs + gbs * self.body_source_diode_voltage(vb - vs),
            ieq_bd + gbd * self.body_drain_diode_voltage(vd - vs, vb - vs),
            displacement,
        );
        Ok(currents)
    }

    /// Contract channel controls onto physical nodes before accumulating into
    /// an existing matrix or residual. Keep device operating-point derivatives
    /// unchanged; only the delivered stamp combines tied columns and rows.
    #[inline]
    #[doc(hidden)]
    pub fn channel_stamp_terms(
        [drain, gate, source, bulk]: [NodeId; 4],
        gm: Value,
        gds: Value,
        gmb: Value,
        gss: Value,
        id_eq: Value,
    ) -> (Value, Value, Value, Value, Value) {
        if drain == source {
            return (0.0, 0.0, 0.0, 0.0, 0.0);
        }
        if gate == drain && bulk == drain {
            return (0.0, gss, 0.0, gss, id_eq);
        }
        if gate == source && bulk == source {
            return (0.0, gds, 0.0, gds, id_eq);
        }
        if gate == drain {
            let dg = merged(gds, gm, gss, -gmb);
            if bulk == source {
                return (0.0, dg, 0.0, dg, id_eq);
            }
            return (0.0, dg, gmb, gss, id_eq);
        }
        if gate == source {
            let db = merged(gds, gmb, gss, -gm);
            if bulk == drain {
                return (0.0, db, 0.0, db, id_eq);
            }
            return (0.0, gds, gmb, db, id_eq);
        }
        if bulk == drain {
            return (gm, merged(gds, gmb, gss, -gm), 0.0, gss, id_eq);
        }
        if bulk == source {
            return (gm, gds, 0.0, merged(gds, gm, gss, -gmb), id_eq);
        }
        if bulk == gate {
            return (gm + gmb, gds, 0.0, gss, id_eq);
        }
        (gm, gds, gmb, gss, id_eq)
    }

    /// The static currents and slopes the last update left.
    #[inline]
    #[doc(hidden)]
    pub fn classic_currents(&self) -> ClassicMosCurrents {
        debug_assert!(self.has_branch_history);
        self.iterate().currents()
    }

    /// Link this device to a StaticMatrix for O(1) stamping
    pub fn link(&mut self, matrix: &StaticMatrix) {
        let d = self.node_drain;
        let g = self.node_gate;
        let s = self.node_source;
        let b = self.node_bulk;
        self.indices = MosfetIndices::default();

        // Drain row (4 columns)
        if d > 0 {
            self.indices.dd = matrix.get_index(d - 1, d - 1);
        }
        if d > 0 && g > 0 {
            self.indices.dg = matrix.get_index(d - 1, g - 1);
        }
        if d > 0 && s > 0 {
            self.indices.ds = matrix.get_index(d - 1, s - 1);
        }
        if d > 0 && b > 0 {
            self.indices.db = matrix.get_index(d - 1, b - 1);
        }
        // Source row (4 columns)
        if s > 0 && d > 0 {
            self.indices.sd = matrix.get_index(s - 1, d - 1);
        }
        if s > 0 && g > 0 {
            self.indices.sg = matrix.get_index(s - 1, g - 1);
        }
        if s > 0 {
            self.indices.ss = matrix.get_index(s - 1, s - 1);
        }
        if s > 0 && b > 0 {
            self.indices.sb = matrix.get_index(s - 1, b - 1);
        }
    }

    /// The channel is invariant to a shift of all terminals. Rounding the
    /// dependent slope once would inject the row sum times the common bias.
    /// Supply its low part as a separate stamp on the intrinsic source.
    pub(super) fn channel_balance(
        &self,
        vds: Value,
        [gm, gds, gmb, gss]: [Value; 4],
    ) -> (NodeId, Value) {
        if self
            .cold
            .as_deref()
            .is_none_or(|cold| cold.held_bias.is_none())
        {
            return (0, 0.);
        }
        let (mut sum, mut tail) = (gss, 0.);
        for slope in [-gds, -gm, -gmb] {
            crate::numerics::compensated_add(&mut sum, &mut tail, slope);
        }
        let column = if self.polarity() * vds < 0.0 {
            self.node_drain
        } else {
            self.node_source
        };
        (column, sum + tail)
    }

    fn stamp_direct_operating_point(
        &self,
        matrix: &mut StaticMatrix,
        rhs: &mut [Value],
        operating_point: ClassicMosDirectOperatingPoint,
        cache_matches: bool,
    ) {
        let ClassicMosDirectOperatingPoint {
            eval_vds,
            eval_vbs,
            gm,
            gds,
            gmb,
            gss,
            id_eq,
        } = operating_point;
        let (gm, gds, gmb, gss, id_eq) = Self::channel_stamp_terms(
            [
                self.node_drain,
                self.node_gate,
                self.node_source,
                self.node_bulk,
            ],
            gm,
            gds,
            gmb,
            gss,
            id_eq,
        );
        // Stamp matrix using direct indexing
        // Drain row
        if let Some(idx) = self.indices.dd {
            matrix.stamp_direct(idx, gds);
        }
        if let Some(idx) = self.indices.dg {
            matrix.stamp_direct(idx, gm);
        }
        if let Some(idx) = self.indices.ds {
            matrix.stamp_direct(idx, -gss);
        }
        if let Some(idx) = self.indices.db {
            matrix.stamp_direct(idx, gmb);
        }
        // Source row
        if let Some(idx) = self.indices.sd {
            matrix.stamp_direct(idx, -gds);
        }
        if let Some(idx) = self.indices.sg {
            matrix.stamp_direct(idx, -gm);
        }
        if let Some(idx) = self.indices.ss {
            matrix.stamp_direct(idx, gss);
        }
        if let Some(idx) = self.indices.sb {
            matrix.stamp_direct(idx, -gmb);
        }
        if self.cold.is_some() {
            let (column, correction) = self.channel_balance(eval_vds, [gm, gds, gmb, gss]);
            if correction != 0. {
                let (dd, sd) = if column == self.node_drain {
                    (self.indices.dd, self.indices.sd)
                } else {
                    (self.indices.ds, self.indices.ss)
                };
                if let Some(idx) = dd {
                    matrix.stamp_direct(idx, correction);
                }
                if let Some(idx) = sd {
                    matrix.stamp_direct(idx, -correction);
                }
            }
        }

        // Stamp RHS
        if self.node_drain > 0 {
            rhs[self.node_drain - 1] -= id_eq;
        }
        if self.node_source > 0 {
            rhs[self.node_source - 1] += id_eq;
        }

        let (bs_anode, bs_cathode, gbs, ieq_bs) =
            self.body_source_junction_linearization_cached(eval_vbs, cache_matches);
        self.stamp_body_source_linearization_direct(matrix, rhs, bs_anode, bs_cathode, gbs, ieq_bs);

        let (bd_anode, bd_cathode, gbd, ieq_bd) =
            self.body_drain_junction_linearization_cached(eval_vds, eval_vbs, cache_matches);
        self.stamp_body_drain_linearization_direct(matrix, rhs, bd_anode, bd_cathode, gbd, ieq_bd);
    }

    /// Correct only the converged DC tangent. Newton and AC retain the
    /// classic MOS2/3/9 channel slopes. Body junctions and GMIN are unchanged.
    /// Emit zero-based entries for either the real or the adjoint matrix.
    #[doc(hidden)]
    pub fn stamp_dc_channel_correction(
        &self,
        voltages: &[Value],
        mut add: impl FnMut(usize, usize, Value),
    ) -> Result<(), String> {
        if !(self.level == 2 || self.uses_mos3_core()) || self.legacy_bsim_model.is_some() {
            return Ok(());
        }
        let (vgs, vds, vbs) = self.branch_voltages(voltages);
        let [gm, gds, gmb] = if self.level == 2 {
            self.level2_dc_channel_correction(vgs, vds, vbs)
        } else {
            self.mos3_dc_channel_correction(vgs, vds, vbs)
        };
        let (gm, gds, gmb, gss) =
            Self::terminal_channel_derivatives(self.polarity() * vds < 0., gm, gds, gmb);
        let (gm, gds, gmb, gss, _) = Self::channel_stamp_terms(
            [
                self.node_drain,
                self.node_gate,
                self.node_source,
                self.node_bulk,
            ],
            gm,
            gds,
            gmb,
            gss,
            0.,
        );
        if ![gm, gds, gmb, gss].iter().all(|d| d.is_finite()) {
            return Err(format!(
                "MOSFET '{}' has a non-finite DC channel slope",
                self.name
            ));
        }
        for (column, value) in [
            (self.node_drain, gds),
            (self.node_gate, gm),
            (self.node_source, -gss),
            (self.node_bulk, gmb),
            self.channel_balance(vds, [gm, gds, gmb, gss]),
        ] {
            if column == 0 || value == 0. {
                continue;
            }
            if self.node_drain != 0 {
                add(self.node_drain - 1, column - 1, value);
            }
            if self.node_source != 0 {
                add(self.node_source - 1, column - 1, -value);
            }
        }
        Ok(())
    }

    /// Stamp using O(1) direct indexing (call after link).
    #[doc(hidden)]
    pub fn stamp_direct(&self, matrix: &mut StaticMatrix, rhs: &mut [Value], voltages: &[Value]) {
        let (op, cache_matches) = self.direct_operating_point_at(voltages);
        self.stamp_direct_operating_point(matrix, rhs, op, cache_matches);
    }

    fn direct_operating_point_at(
        &self,
        voltages: &[Value],
    ) -> (ClassicMosDirectOperatingPoint, bool) {
        let (vgs, vds, vbs) = self.branch_voltages(voltages);
        let (eval_vgs, eval_vds, eval_vbs) = self.limited_branch_voltages_for_eval(vgs, vds, vbs);
        let cache_matches = self.cached_linearization_matches_eval(eval_vgs, eval_vds, eval_vbs);
        let (gm, gds, gmb, gss, id_eq) = if cache_matches {
            (self.gm, self.gds, self.gmb, self.gss, self.id_eq)
        } else {
            let (_, _, gm, gds, gmb, gss, id_eq) =
                self.linearized_operating_point(eval_vgs, eval_vds, eval_vbs);
            (gm, gds, gmb, gss, id_eq)
        };

        (
            ClassicMosDirectOperatingPoint {
                eval_vds,
                eval_vbs,
                gm,
                gds,
                gmb,
                gss,
                id_eq,
            },
            cache_matches,
        )
    }

    /// Stamp the physical equations directly at a static candidate.
    ///
    /// Newton voltage limiting is iteration history, not part of the device
    /// equations. Residual and line-search probes must therefore bypass it or
    /// an otherwise valid operating point can be rejected based on the path
    /// taken to reach it.
    #[doc(hidden)]
    pub fn stamp_static_probe_direct(
        &self,
        matrix: &mut StaticMatrix,
        rhs: &mut [Value],
        voltages: &[Value],
    ) {
        let (vgs, vds, vbs) = self.branch_voltages(voltages);
        let cache_matches = self.cached_linearization_matches_eval(vgs, vds, vbs);
        let (gm, gds, gmb, gss, id_eq) = if cache_matches {
            (self.gm, self.gds, self.gmb, self.gss, self.id_eq)
        } else {
            let (_, _, gm, gds, gmb, gss, id_eq) = self.linearized_operating_point(vgs, vds, vbs);
            (gm, gds, gmb, gss, id_eq)
        };
        self.stamp_direct_operating_point(
            matrix,
            rhs,
            ClassicMosDirectOperatingPoint {
                eval_vds: vds,
                eval_vbs: vbs,
                gm,
                gds,
                gmb,
                gss,
                id_eq,
            },
            cache_matches,
        );
    }

    /// Get polarity multiplier (+1 for NMOS, -1 for PMOS)
    #[inline]
    #[doc(hidden)]
    pub fn polarity(&self) -> Value {
        match self.mos_type {
            MosType::Nmos => 1.0,
            MosType::Pmos => -1.0,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn full_matrix(size: usize) -> StaticMatrix {
        let triplets: Vec<_> = (0..size)
            .flat_map(|row| (0..size).map(move |col| (row, col, 0.0)))
            .collect();
        StaticMatrix::from_triplets(size, size, &triplets).expect("full test matrix")
    }

    #[test]
    fn tied_channel_controls_preserve_existing_matrix_and_residual_terms() {
        // Each case has a modest surviving channel and arbitrarily large
        // controls whose incidence vanishes, or whose columns cancel.
        for (nodes, raw, projected) in [
            ([1, 1, 1, 1], [1e20, 1e20, 1e20, 1e20], [0.0; 4]),
            ([1, 2, 1, 3], [1e20, 1e20, 1e20, 1e20], [0.0; 4]),
            ([1, 2, 2, 2], [1e20, 3.0, 1e20, 2.0], [0.0, 3.0, 0.0, 2.0]),
            ([1, 1, 2, 2], [1e20, -1e20, 1e20, 2.0], [0.0, 0.0, 0.0, 2.0]),
            ([1, 2, 3, 2], [1e20, 3.0, -1e20, 2.0], [0.0, 3.0, 0.0, 2.0]),
            ([1, 2, 3, 1], [3.0, 1e20, -1e20, 2.0], [3.0, 0.0, 0.0, 2.0]),
            ([1, 1, 2, 1], [3.0, 1e20, -1e20, 2.0], [0.0, 3.0, 0.0, 2.0]),
            ([1, 0, 0, 0], [1e20, 3.0, 1e20, 2.0], [0.0, 3.0, 0.0, 2.0]),
            ([0, 0, 0, 0], [1e20, 1e20, 1e20, 1e20], [0.0; 4]),
        ] {
            let [d, g, s, b] = nodes;
            let mut mos = Mosfet::new_nmos("m".into(), d, g, s, b);
            let mut seed = full_matrix(3);
            seed.values_mut().fill(1.0);
            mos.link(&seed);
            mos.update(&[0.0; 3]);
            [mos.gm, mos.gds, mos.gmb, mos.id_eq] = raw;
            let mut sum = 0.0;
            let mut correction = 0.0;
            for value in &raw[..3] {
                crate::numerics::compensated_add(&mut sum, &mut correction, *value);
            }
            mos.gss = sum + correction;
            // A tied body diode also has zero incidence; its terms must
            // not disturb the independent body branch or another device.
            mos.gbs = if b == s { 1e20 } else { 3.0 };
            mos.gbd = if b == d { 1e20 } else { 5.0 };
            mos.ibs = if b == s { 1e20 } else { 7.0 };
            mos.ibd = if b == d { 1e20 } else { 11.0 };
            let [gm, gds, gmb, id_eq] = projected;
            let gss = gm + gds + gmb;
            let mut expected = seed.clone_structure();
            expected.values_mut().fill(1.0);
            let mut expected_rhs = [1.0; 3];
            for (row, sign) in [(d, 1.0), (s, -1.0)] {
                if row != 0 {
                    for (col, value) in [(d, gds), (g, gm), (s, -gss), (b, gmb)] {
                        if col != 0 {
                            expected.add(row - 1, col - 1, sign * value);
                        }
                    }
                    expected_rhs[row - 1] -= sign * id_eq;
                }
            }
            for (cathode, gd, ieq) in [(s, mos.gbs, mos.ibs), (d, mos.gbd, mos.ibd)] {
                if b != cathode {
                    for (row, sign) in [(b, 1.0), (cathode, -1.0)] {
                        if row != 0 {
                            for (col, value) in [(b, gd), (cathode, -gd)] {
                                if col != 0 {
                                    expected.add(row - 1, col - 1, sign * value);
                                }
                            }
                            expected_rhs[row - 1] -= sign * ieq;
                        }
                    }
                }
            }
            let mut matrix = seed.clone_structure();
            matrix.values_mut().fill(1.0);
            let mut rhs = [1.0; 3];
            mos.stamp_direct(&mut matrix, &mut rhs, &[0.0; 3]);
            assert_eq!(matrix.values_mut(), expected.values_mut(), "{nodes:?}");
            assert_eq!(rhs, expected_rhs, "{nodes:?}");
        }
    }

    #[test]
    fn relinking_to_ground_clears_cached_channel_and_body_locations() {
        let mut matrix = full_matrix(4);
        matrix.values_mut().fill(1.0);
        let mut mos = Mosfet::new_nmos("m".into(), 1, 2, 3, 4);
        mos.link(&matrix);
        mos.node_drain = 0;
        mos.node_gate = 0;
        mos.node_source = 0;
        mos.node_bulk = 0;
        mos.link(&matrix);
        mos.update(&[0.0; 4]);
        let mut rhs = [1.0; 4];
        mos.stamp_direct(&mut matrix, &mut rhs, &[0.0; 4]);
        assert_eq!(matrix.values_mut(), &[1.0; 16]);
        assert_eq!(rhs, [1.0; 4]);
    }

    #[test]
    fn static_probe_bypasses_classic_mos_limiter_history() {
        let initial = [0.0, 0.0, 0.0, 0.0];
        let candidate = [0.0, 0.0, 5.0, 5.0];
        let mut history_mos = Mosfet::new_pmos("mp".to_string(), 1, 2, 3, 4);
        history_mos.update(&initial);
        history_mos.update(&candidate);

        let mut limited_matrix = full_matrix(4);
        history_mos.link(&limited_matrix);
        let mut limited_rhs = vec![0.0; 4];
        history_mos.stamp_direct(&mut limited_matrix, &mut limited_rhs, &candidate);

        let mut static_matrix = full_matrix(4);
        history_mos.link(&static_matrix);
        let mut static_rhs = vec![0.0; 4];
        history_mos.stamp_static_probe_direct(&mut static_matrix, &mut static_rhs, &candidate);

        let mut fresh_mos = Mosfet::new_pmos("mp".to_string(), 1, 2, 3, 4);
        let mut expected_matrix = full_matrix(4);
        fresh_mos.link(&expected_matrix);
        let mut expected_rhs = vec![0.0; 4];
        fresh_mos.stamp_direct(&mut expected_matrix, &mut expected_rhs, &candidate);

        assert_ne!(limited_rhs, static_rhs, "test bias must exercise limiting");
        assert_eq!(static_rhs, expected_rhs);
        assert_eq!(static_matrix.values_mut(), expected_matrix.values_mut());
    }
}
