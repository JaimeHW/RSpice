//! The compiled and generated routes use the same state-space realization.
pub use rspice_veriloga_runtime::laplace::*;

#[cfg(test)]
mod tests {
    use rspice_veriloga_runtime::GeneratedDdtCoefficients as IntegrationCoefficients;

    fn compile_filter(expression: &str) -> crate::CompileResult<crate::CompiledModel> {
        let source = format!(
            r#"
`include "disciplines.vams"
module laplace_validation(p, n);
    inout p, n;
    electrical p, n;
    analog I(p, n) <+ {expression};
endmodule
"#
        );
        crate::VerilogACompiler::new(crate::CompilerOptions::default()).compile(&source)
    }

    #[test]
    fn all_laplace_forms_resolve_epsilon_without_changing_the_transfer() {
        for expression in [
            "laplace_nd(V(p,n), '{1}, '{1,1}, 1u)",
            "laplace_np(V(p,n), '{1}, '{-1,0}, Voltage)",
            "laplace_zd(V(p,n),, '{1,1}, V)",
            "laplace_zp(V(p,n),, '{-1,0}, 2e-6 / 2)",
        ] {
            let model = compile_filter(expression).unwrap();
            let filter = &model.laplace_filters[0];
            assert_eq!(filter.output_abstol(), Some(1e-6), "{expression}");
            let (real, imag) = filter.transfer_at(1.0).unwrap();
            assert!((real - 0.5).abs() < 1e-14 && (imag + 0.5).abs() < 1e-14);
        }
        for expression in [
            "laplace_nd(V(p,n), '{1}, '{1,1})",
            "laplace_nd(V(p,n), '{2}, '{1}, 1e-12)",
        ] {
            let model = compile_filter(expression).unwrap();
            assert_eq!(model.laplace_filters[0].output_abstol(), None);
        }
    }

    #[test]
    fn laplace_access_uses_the_root_and_named_derived_nature_uses_its_own_abstol() {
        let source = r#"
nature Precise : Voltage; abstol=3e-9; endnature
module lp(p,n); inout p,n; electrical p,n;
  analog begin
    I(p,n) <+ laplace_nd(V(p,n), '{1}, '{1,1}, V);
    I(p,n) <+ laplace_nd(V(p,n), '{1}, '{1,1}, Precise);
  end
endmodule"#;
        let model = crate::VerilogACompiler::default().compile(source).unwrap();
        let mut scales: Vec<_> = model
            .laplace_filters
            .iter()
            .map(|filter| filter.output_abstol().unwrap())
            .collect();
        scales.sort_by(f64::total_cmp);
        assert_eq!(scales, [3e-9, 1e-6]);
    }

    #[test]
    fn invalid_laplace_tolerance_points_at_the_operand_even_for_static_gain() {
        for operand in [
            "0",
            "-1p",
            "1e300 * 1e300",
            "V(p,n)",
            "$abstime",
            "NoNature",
            r#""V""#,
            "'{1}",
        ] {
            let source = format!(
                "module lp(p,n); inout p,n; electrical p,n; analog I(p,n) <+ laplace_nd(V(p,n), '{{1}}, '{{1}}, {operand}); endmodule"
            );
            let Err(crate::CompileError::Semantic(error)) =
                crate::VerilogACompiler::default().compile(&source)
            else {
                panic!("expected a semantic refusal for {operand}");
            };
            assert!(
                error.to_string().contains("laplace_nd tolerance"),
                "{error}"
            );
            assert_eq!(error.span.start as usize, source.rfind(operand).unwrap());
        }
        for expression in [
            "laplace_nd(V(p,n), '{1})",
            "laplace_zp(V(p,n),, '{-1,0}, 1u, 1u)",
        ] {
            let error = compile_filter(expression).unwrap_err();
            assert!(error.to_string().contains("expects 3..4"), "{error}");
        }
    }

    #[test]
    fn laplace_error_scale_uses_dynamic_output_and_only_accepted_history() {
        // 3 + 2/(1+s) at a unit BE step: x=1/2, Cx=1, y=4. The
        // projected Euler defect is 1/2 and the effective scale is .03.
        let mut model = compile_filter("laplace_nd(V(p,n), '{5,3}, '{1,1}, 0.01)").unwrap();
        let filter = &mut model.laplace_filters[0];
        let be = IntegrationCoefficients::backward_euler(1.0).unwrap();
        for input in [10.0, 1.0] {
            filter.step_with_integration(input, be).unwrap();
            let limit = filter.truncation_limit(be, 1.0, 0.0, 0.02).unwrap();
            let expected = 0.9 * ((0.01 + 0.02 * input) / (0.5 * input)).sqrt();
            assert!((limit - expected).abs() < 1e-14);
        }
        filter.commit();
        assert!(filter.truncation_limit(be, 1.0, 1.0, 0.02).is_none());
        for (rule, error) in [
            (
                IntegrationCoefficients::from_companion_values(2.0, 2.0, 0.0, false, true, 1.0)
                    .unwrap(),
                1.0 / 18.0,
            ),
            (
                IntegrationCoefficients::from_companion_values(1.5, 2.0, -0.5, true, false, 1.0)
                    .unwrap(),
                2.0 / 15.0,
            ),
        ] {
            filter.step_with_integration(1.0, rule).unwrap();
            let limit = filter.truncation_limit(rule, 1.0, 1.0, 0.0).unwrap();
            let expected = 0.9 * (0.01_f64 / error).cbrt();
            assert!((limit - expected).abs() < 1e-14);
        }
    }

    #[test]
    fn legacy_ir_laplace_nd_derivative_retains_the_primal_site_and_definition() {
        use crate::ir::arena::{ExprArena, Heavy, Node};
        use crate::ir::{DerivativeWrt, LaplaceSiteId, autodiff};

        let arena = &mut ExprArena::new();
        let site = LaplaceSiteId::from_span(crate::source::Span::dummy());
        let expr = arena.push(Node::Voltage(0, u32::MAX));
        let expression = arena.push_heavy(Heavy::LaplaceND {
            site,
            abstol: Some(1e-8),
            expr,
            numerator: vec![1.0e-310],
            denominator: vec![1.0e-310, 1.0],
        });
        let raw = autodiff::differentiate(arena, expression, &DerivativeWrt::Voltage(0));
        let derivative = autodiff::simplify(arena, raw);

        let Node::Heavy(_, heavy) = *arena.node(derivative) else {
            panic!("Laplace ND derivative must retain an explicit state-site action");
        };
        let Heavy::LaplaceNDDerivative {
            site: derivative_site,
            abstol,
            expr,
            numerator,
            denominator,
        } = arena.heavy(heavy)
        else {
            panic!("Laplace ND derivative must retain an explicit state-site action");
        };
        assert_eq!(*abstol, Some(1e-8));
        assert_eq!(
            *derivative_site,
            LaplaceSiteId::from_span(crate::source::Span::dummy())
        );
        assert!(matches!(*arena.node(*expr), Node::Const(1.0)));
        assert_eq!(*numerator, vec![1.0e-310]);
        assert_eq!(*denominator, vec![1.0e-310, 1.0]);
    }

    #[test]
    fn legacy_ir_laplace_zp_derivative_retains_the_primal_site_and_definition() {
        use crate::ir::arena::{ExprArena, Heavy, Node};
        use crate::ir::{DerivativeWrt, LaplaceSiteId, autodiff};

        let zeros = vec![(-1.0, 2.0), (-1.0, -2.0)];
        let poles = vec![(-3.0, 4.0), (-3.0, -4.0)];

        let arena = &mut ExprArena::new();
        let site = LaplaceSiteId::from_span(crate::source::Span::dummy());
        let expr = arena.push(Node::Voltage(0, u32::MAX));
        let expression = arena.push_heavy(Heavy::LaplaceZP {
            site,
            abstol: Some(1e-8),
            expr,
            zeros: zeros.clone(),
            poles: poles.clone(),
            gain: 2.0,
        });
        let raw = autodiff::differentiate(arena, expression, &DerivativeWrt::Voltage(0));
        let derivative = autodiff::simplify(arena, raw);

        let Node::Heavy(_, heavy) = *arena.node(derivative) else {
            panic!("Laplace ZP derivative must retain an explicit state-site action");
        };
        let Heavy::LaplaceZPDerivative {
            site: derivative_site,
            abstol,
            expr,
            zeros: derivative_zeros,
            poles: derivative_poles,
            gain,
        } = arena.heavy(heavy)
        else {
            panic!("Laplace ZP derivative must retain an explicit state-site action");
        };
        assert_eq!(*abstol, Some(1e-8));
        assert_eq!(
            *derivative_site,
            LaplaceSiteId::from_span(crate::source::Span::dummy())
        );
        assert!(matches!(*arena.node(*expr), Node::Const(1.0)));
        assert_eq!(*derivative_zeros, zeros);
        assert_eq!(*derivative_poles, poles);
        assert_eq!(*gain, 2.0);
    }

    #[test]
    fn origin_poles_allocate_only_uncancelled_solver_states() {
        for (numerator, denominator, unknowns) in [
            ("1", "0,1", 1),
            ("1", "0,0,1", 2),
            ("0,1", "0,0,1", 1),
            ("0,1", "0,1", 0),
            ("0", "0,1", 0),
            ("1", "1e-15,1", 0),
        ] {
            let model = compile_filter(&format!(
                "laplace_nd(V(p,n),'{{{numerator}}},'{{{denominator}}})"
            ))
            .unwrap();
            assert_eq!(
                model.internal_state_nodes.len(),
                unknowns,
                "{numerator} / {denominator}"
            );
        }
    }

    #[cfg(not(feature = "native"))]
    #[test]
    fn interpreter_returns_the_output_and_dc_constraint_for_a_coupled_pole() {
        let model = compile_filter("laplace_nd(V(p,n),'{2},'{0,1})").unwrap();
        let mut device =
            crate::device::VerilogADevice::try_new("coupled", std::sync::Arc::new(model), &[1, 0])
                .unwrap();
        device.try_set_internal_node_indices(&[2]).unwrap();
        device.update_all_voltages(&[3.0, 4.0]);
        // I(p,n) = x, and x' - 2 V(p,n) = 0 is a separate solver row.
        assert_eq!(device.try_evaluate().unwrap(), [4.0, -6.0]);
    }

    #[test]
    fn ordinary_laplace_calls_report_improper_shapes_without_panicking() {
        for expression in [
            "laplace_nd(V(p, n), '{1.0, 2.0}, '{0.5})",
            "laplace_zp(V(p, n), '{-1.0, 0.0, -2.0, 0.0}, '{-3.0, 0.0})",
        ] {
            let result = std::panic::catch_unwind(|| compile_filter(expression));
            let error = result
                .expect("compile validation must not panic")
                .expect_err("improper Laplace shape must fail compilation");
            assert!(
                error.to_string().contains("improper transfer function"),
                "unexpected diagnostic: {error}"
            );
        }
    }

    #[test]
    fn ordinary_laplace_zp_call_rejects_nonconjugate_roots() {
        let error =
            compile_filter("laplace_zp(V(p, n), '{1.0, 2.0, 3.0, -2.0}, '{-1.0, 0.0, -2.0, 0.0})")
                .expect_err("nonconjugate roots cannot define a real transfer function");
        assert!(
            error.to_string().contains("no conjugate partner"),
            "unexpected diagnostic: {error}"
        );
    }

    #[test]
    fn ordinary_laplace_call_accepts_tiny_common_scaling() {
        compile_filter("laplace_nd(V(p, n), '{1.0e-300}, '{1.0e-300, 1.0e-300})")
            .expect("absolute coefficient magnitude must not decide validity");
    }
}
