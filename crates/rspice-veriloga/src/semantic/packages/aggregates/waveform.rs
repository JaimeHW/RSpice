//! Resolve type views once per specialized declaration, reusing the actual
//! member positions and enum values used for execution.
use super::*;
use rspice_veriloga_runtime::packed_word::{PackedField, PackedKind, PackedWordLayout};

pub(super) fn capture_fields(types: &mut SvTypes, layouts: &BTreeMap<SmolStr, Layout>) {
    fn visit(
        layout: &Layout,
        parent: Option<u32>,
        base: u32,
        aliases: &BTreeMap<SmolStr, SvPackedType>,
        fields: &mut Vec<SvWaveField>,
    ) {
        for member in &layout.members {
            let child = &member.data;
            let index = fields.len() as u32;
            let offset = base + member.offset;
            fields.push(SvWaveField {
                key: child.key.clone(),
                parent,
                name: member.name.clone(),
                offset,
                range: aliases[&child.key]
                    .range
                    .as_ref()
                    .map(|_| (child.bounds.msb, child.bounds.lsb)),
            });
            if child.packed.is_none() {
                visit(child, Some(index), offset, aliases, fields);
            }
        }
    }

    types.packed_fields.clear();
    for key in types.objects.values() {
        if let Some(layout) = layouts.get(key)
            && !types.packed_fields.contains_key(key)
        {
            let mut fields = Vec::new();
            visit(layout, None, 0, &types.aliases, &mut fields);
            types.packed_fields.insert(key.clone(), fields);
        }
    }
}

pub(crate) fn word_layouts(
    module: &Module,
    locals: &SvEnumValues,
) -> Result<HashMap<SmolStr, Arc<PackedWordLayout>>, SemanticError> {
    let mut layouts = HashMap::new();
    let Some(types) = module.sv_types.as_ref() else {
        return Ok(layouts);
    };
    for key in types.objects.values() {
        let Some(ty) = types.aliases.get(key) else {
            continue;
        };
        if let Some(layout) = &ty.record {
            layouts.entry(key.clone()).or_insert_with(|| layout.clone());
            continue;
        }
        if layouts.contains_key(key) || (ty.enumeration.is_none() && ty.aggregate.is_none()) {
            continue;
        }
        let mut enumerations = Vec::new();
        let mut tables = HashMap::new();
        let mut kind = |ty: &SvPackedType| -> Result<_, SemanticError> {
            if let Some(data) = &ty.aggregate {
                return Ok(if data.union {
                    PackedKind::Union
                } else {
                    PackedKind::Struct
                });
            }
            let Some(data) = &ty.enumeration else {
                return Ok(PackedKind::Bits);
            };
            if let Some(&index) = tables.get(&data.span) {
                return Ok(PackedKind::Enumeration(index));
            }
            let labels = locals
                .get(&data.span)
                .or_else(|| types.imported_enums.get(&data.span))
                .ok_or_else(|| error("unresolved enum encoding".into(), data.span))?;
            let index = enumerations.len() as u32;
            tables.insert(data.span, index);
            enumerations.push(labels.clone());
            Ok(PackedKind::Enumeration(index))
        };
        let root = kind(ty)?;
        let mut fields = Vec::new();
        if let Some(members) = types.packed_fields.get(key) {
            for field in members {
                let ty = &types.aliases[&field.key];
                fields.push(PackedField {
                    parent: field.parent,
                    name: field.name.to_string(),
                    offset: field.offset,
                    range: field.range,
                    signed: ty.signedness.is_signed(),
                    kind: kind(ty)?,
                });
            }
        }
        layouts.insert(
            key.clone(),
            Arc::new(PackedWordLayout {
                kind: root,
                fields,
                enumerations,
            }),
        );
    }
    Ok(layouts)
}
