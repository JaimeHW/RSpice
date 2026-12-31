//! Enum constants use the ordinary digital constant evaluator. Inspect the
//! unconverted value too, before an assignment could truncate it or lose X/Z.
use super::*;
use crate::ast::{DigitalExpr, Module, SvTypedef};
use crate::error::{SemanticError, SemanticErrorKind};

pub(crate) fn validate_enums(module: &Module) -> Result<crate::ast::SvEnumValues, SemanticError> {
    let mut labels = crate::ast::SvEnumValues::default();
    if !module.typedefs.iter().any(|ty| ty.enumeration().is_some()) {
        return Ok(labels);
    }
    let source = DigitalConstants::from_module(module);
    let defs = definitions(&source);
    let mut resolved = seeded(&source);
    let mut finished = HashSet::new();
    for enumeration in module.typedefs.iter().filter_map(SvTypedef::enumeration) {
        let mut used = HashMap::new();
        let mut members = Vec::with_capacity(enumeration.members.len());
        let mut previous: Option<FourStateValue> = None;
        for member in &enumeration.members {
            let name = member.name.as_str();
            let fail = |detail: String| {
                SemanticError::new(
                    SemanticErrorKind::SvPackage(format!("enumerator `{name}` {detail}")),
                    member.span,
                )
            };
            let invalid = |errors: Vec<DigitalLoweringDiagnostic>| {
                fail(
                    errors
                        .into_iter()
                        .map(|err| err.diagnostic.message)
                        .collect::<Vec<_>>()
                        .join(", "),
                )
            };
            let decl = defs
                .get(name)
                .ok_or_else(|| fail("has no definition".into()))?;
            resolve_names(
                &source,
                &defs,
                module.time_scale,
                BTreeSet::from([name.to_owned()]),
                &mut resolved,
                &mut finished,
            )
            .map_err(invalid)?;
            let Some((value, ty)) = resolved.bits.get(name) else {
                return Err(fail("requires an integral value".into()));
            };
            let value = value.clone();
            let signed = ty.signed;
            let width = value.width();
            if member.implicit {
                if let Some(prev) = &previous {
                    if prev.has_unknown() {
                        return Err(fail(
                            "cannot follow an X or Z value without an explicit value".into(),
                        ));
                    }
                    if (0..width).all(|i| {
                        prev.bit(i)
                            == if signed && i + 1 == width {
                                FourStateBit::Zero
                            } else {
                                FourStateBit::One
                            }
                    }) {
                        return Err(fail("overflows the enum base type".into()));
                    }
                }
            } else {
                let mut raw = (**decl).clone();
                raw.packed_range = None;
                raw.signedness = None;
                raw.sv_integral = None;
                let key = "$rspice enum source";
                resolved.bits.remove(key);
                resolve_one(key, &raw, &mut resolved, module.time_scale, false).map_err(invalid)?;
                let Some((bits, _)) = resolved.bits.get(key) else {
                    return Err(fail("requires an integral value".into()));
                };
                if bits.has_unknown() && decl.sv_integral.is_some_and(|ty| ty.is_two_state()) {
                    return Err(fail("contains X or Z in a two-state enum".into()));
                }
                let explicit = match decl.default.as_ref() {
                    Some(Expression::Digital(DigitalExpr::FourState(lit))) => {
                        lit.value.declared_width
                    }
                    Some(Expression::Number(n)) => {
                        n.raw.split_once('\'').and_then(|(s, _)| s.parse().ok())
                    }
                    _ => None,
                };
                if explicit.is_some_and(|n| n != width) {
                    return Err(fail(format!(
                        "uses a sized literal that does not match the {width}-bit base type"
                    )));
                }
                if bits.width() > width && value.extended(bits.width(), signed) != *bits {
                    return Err(fail("is outside the range of the enum base type".into()));
                }
            }
            let key = (value.aval().to_vec(), value.bval().to_vec());
            if let Some(first) = used.insert(key, name) {
                return Err(fail(format!("duplicates the value of `{first}`")));
            }
            members.push(rspice_veriloga_runtime::packed_word::PackedLabel {
                name: name.to_owned(),
                bits: (0..width).rev().map(|i| value.bit(i).as_char()).collect(),
            });
            previous = Some(value);
        }
        labels.insert(enumeration.span, members);
    }
    Ok(labels)
}
