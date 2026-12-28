use super::*;
use crate::Value;
use crate::xspice::{CmError, EvaluationPhase, InputDataFileParameter, data_file};
use std::sync::Arc;

//=============================================================================
// Memory
//=============================================================================

/// RAM model
#[derive(Debug, Default)]
pub struct DigitalRam;

const D_RAM_INITIALIZED: usize = 0;
const D_RAM_PREV_WRITE_EN: usize = 1;
const D_RAM_PREV_SELECT: usize = 2;
const D_RAM_ADDRESS_START: usize = 3;
const D_RAM_SELECT_VALUE_MIN: i64 = 0;
const D_RAM_SELECT_VALUE_MAX: i64 = 32_767;
const D_RAM_IC_MIN: i64 = 0;
const D_RAM_IC_MAX: i64 = 2;
const D_RAM_READ_DELAY_MIN: Value = 1.0e-12;
const D_RAM_BITS_PER_PACKED_STATE: usize = 31;
const D_RAM_CODE_MASK: u64 = 0b11;
const D_RAM_SCRATCH_STATE_RESOURCE: &str = "d_ram.scratch_state";
const D_RAM_INPUT_CODES_RESOURCE: &str = "d_ram.input_codes";
const D_RAM_SHAPE_RESOURCE: &str = "d_ram.shape";
const D_RAM_PROGRAM_RESOURCE: &str = "d_ram.program";
/// What a `data_out` bit drives in PSpice mode while the outputs are
/// released, beside the cell codes 0, 1 and 2.
const D_RAM_RELEASED: i64 = 3;
/// PSpice mode's delays, in the order `d_ram_pspice_delay` reads them:
/// address to data rising and falling, out of Z rising and falling, and
/// into Z from high and from low.
const D_RAM_PSPICE_DELAYS: [&str; 6] = [
    "address_rise_delay",
    "address_fall_delay",
    "enable_rise_delay",
    "enable_fall_delay",
    "release_high_delay",
    "release_low_delay",
];
const D_RAM_DATA_FILES: [InputDataFileParameter; 1] = [InputDataFileParameter {
    name: "init_file",
    trim: true,
    empty_uses_default: false,
}];

type DRamScratchStateResource = Vec<i64>;
/// The cell codes `init_file` or `init_data` give, from address zero's
/// first data bit on.
type DRamProgramResource = Vec<i64>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct DMemoryShapeSignature {
    address_width: usize,
    word_width: usize,
    output_width: usize,
    select_width: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct DMemoryShape {
    address_width: usize,
    word_width: usize,
    select_width: usize,
    memory_start: usize,
    memory_bits: usize,
    memory_states: usize,
}

#[derive(Debug, Clone)]
struct DMemoryShapeResource {
    signature: DMemoryShapeSignature,
    shape: DMemoryShape,
}

#[derive(Debug, Default)]
struct DMemoryInputCodes {
    address: Vec<i64>,
    data: Vec<i64>,
    select: Vec<i64>,
}

fn d_ram_data_start(address_width: usize) -> usize {
    D_RAM_ADDRESS_START + address_width
}

fn d_ram_memory_start(address_width: usize, word_width: usize) -> usize {
    d_ram_data_start(address_width) + word_width
}

fn d_ram_error(message: impl Into<String>) -> CmError {
    CmError::EvaluationError(format!("d_ram: {}", message.into()))
}

fn d_ram_read_delay(ctx: &CmContext) -> CmResult<Value> {
    let value = ctx.param_or("read_delay", 100.0e-9);
    if !value.is_finite() {
        return Err(CmError::InvalidParameter {
            name: "read_delay".to_string(),
            message: format!("delay must be finite, got {value}"),
        });
    }
    Ok(value.max(D_RAM_READ_DELAY_MIN))
}

fn d_ram_integer_param(
    ctx: &CmContext,
    name: &str,
    default: Value,
    min: i64,
    max: i64,
) -> CmResult<i64> {
    let value = ctx.param_or(name, default).round();
    if !value.is_finite() {
        return Err(CmError::InvalidParameter {
            name: name.to_string(),
            message: format!("integer parameter must be finite, got {value}"),
        });
    }
    Ok((value as i64).clamp(min, max))
}

fn d_ram_shape_signature(ctx: &CmContext) -> DMemoryShapeSignature {
    DMemoryShapeSignature {
        address_width: ctx.port_width("address"),
        word_width: ctx.port_width("data_in"),
        output_width: ctx.port_width("data_out"),
        select_width: ctx.port_width("select"),
    }
}

fn d_ram_shape_from_signature(signature: DMemoryShapeSignature) -> CmResult<DMemoryShape> {
    if signature.address_width == 0 {
        return Err(d_ram_error("address port must have at least one bit"));
    }
    if signature.word_width == 0 {
        return Err(d_ram_error("data_in port must have at least one bit"));
    }
    if signature.output_width != signature.word_width {
        return Err(d_ram_error(format!(
            "data_out width {} does not match data_in width {}",
            signature.output_width, signature.word_width
        )));
    }
    if signature.select_width == 0 {
        return Err(d_ram_error("select port must have at least one bit"));
    }
    if signature.select_width > 16 {
        return Err(d_ram_error(format!(
            "select width {} exceeds ngspice d_ram maximum of 16",
            signature.select_width
        )));
    }

    if signature.address_width >= usize::BITS as usize {
        return Err(d_ram_error(format!(
            "address width {} is too large",
            signature.address_width
        )));
    }

    let word_count = 1usize << signature.address_width;
    let memory_bits = word_count
        .checked_mul(signature.word_width)
        .ok_or_else(|| d_ram_error("memory size overflows usize"))?;
    let memory_start = d_ram_memory_start(signature.address_width, signature.word_width);
    let memory_states = memory_bits.div_ceil(D_RAM_BITS_PER_PACKED_STATE);
    memory_start
        .checked_add(memory_states)
        .ok_or_else(|| d_ram_error("state size overflows usize"))?;

    Ok(DMemoryShape {
        address_width: signature.address_width,
        word_width: signature.word_width,
        select_width: signature.select_width,
        memory_start,
        memory_bits,
        memory_states,
    })
}

/// Test-only uncached variant; production resolves the shape through
/// `d_ram_cached_shape`.
#[cfg(test)]
fn d_ram_shape(ctx: &CmContext) -> CmResult<DMemoryShape> {
    d_ram_shape_from_signature(d_ram_shape_signature(ctx))
}

fn d_ram_cached_shape(ctx: &mut CmContext) -> CmResult<DMemoryShape> {
    let signature = d_ram_shape_signature(ctx);
    if let Some(resource) = ctx.resource::<DMemoryShapeResource>(D_RAM_SHAPE_RESOURCE)
        && resource.signature == signature
    {
        return Ok(resource.shape);
    }

    let shape = d_ram_shape_from_signature(signature)?;
    ctx.set_resource(
        D_RAM_SHAPE_RESOURCE,
        Arc::new(DMemoryShapeResource { signature, shape }),
    );
    Ok(shape)
}

fn d_ram_state_code(value: DigitalValue) -> i64 {
    match value.state {
        DigitalState::Zero | DigitalState::ZeroR | DigitalState::ZeroZ => 0,
        DigitalState::One | DigitalState::OneR | DigitalState::OneZ => 1,
        _ => 2,
    }
}

fn d_ram_value_from_code(code: i64, strength: DigitalStrength) -> DigitalValue {
    let state = match code {
        0 => DigitalState::Zero,
        1 => DigitalState::One,
        _ => DigitalState::Unknown,
    };
    DigitalValue::new(state, strength)
}

fn d_ram_fill_vector_state_codes(
    ctx: &CmContext,
    name: &str,
    width: usize,
    codes: &mut Vec<i64>,
) -> CmResult<()> {
    crate::xspice::context::try_reserve_to_len(codes, width).map_err(|err| {
        d_ram_error(format!(
            "unable to reserve {width} {name} input state code(s): {err}"
        ))
    })?;

    let values = ctx.input_digital_vector_values(name).unwrap_or(&[]);
    codes.clear();
    for index in 0..width {
        codes.push(
            values
                .get(index)
                .copied()
                .map(d_ram_state_code)
                .unwrap_or_else(|| d_ram_state_code(DigitalValue::default())),
        );
    }
    Ok(())
}

fn d_ram_fill_input_codes(
    ctx: &CmContext,
    shape: DMemoryShape,
    codes: &mut DMemoryInputCodes,
) -> CmResult<()> {
    d_ram_fill_vector_state_codes(ctx, "address", shape.address_width, &mut codes.address)?;
    d_ram_fill_vector_state_codes(ctx, "data_in", shape.word_width, &mut codes.data)?;
    d_ram_fill_vector_state_codes(ctx, "select", shape.select_width, &mut codes.select)?;
    Ok(())
}

fn d_ram_take_input_codes(ctx: &mut CmContext) -> DMemoryInputCodes {
    ctx.resource_mut::<DMemoryInputCodes>(D_RAM_INPUT_CODES_RESOURCE)
        .map(std::mem::take)
        .unwrap_or_default()
}

fn d_ram_restore_input_codes(ctx: &mut CmContext, codes: DMemoryInputCodes) {
    if let Some(resource) = ctx.resource_mut::<DMemoryInputCodes>(D_RAM_INPUT_CODES_RESOURCE) {
        *resource = codes;
    } else {
        ctx.set_resource(D_RAM_INPUT_CODES_RESOURCE, Arc::new(codes));
    }
}

fn d_ram_select_code(ctx: &CmContext, shape: DMemoryShape, select_codes: &[i64]) -> CmResult<i64> {
    let select_value = d_ram_integer_param(
        ctx,
        "select_value",
        1.0,
        D_RAM_SELECT_VALUE_MIN,
        D_RAM_SELECT_VALUE_MAX,
    )?;

    for (bit_idx, &select_code) in select_codes.iter().enumerate().take(shape.select_width) {
        let expected = (select_value >> bit_idx) & 1;
        if select_code != expected {
            return Ok(0);
        }
    }

    Ok(1)
}

fn d_ram_address_index_from_codes(address: impl Iterator<Item = i64>) -> Option<usize> {
    let mut index = 0usize;
    for (bit_idx, code) in address.enumerate() {
        match code {
            0 => {}
            1 => index |= 1usize << bit_idx,
            _ => return None,
        }
    }
    Some(index)
}

fn d_ram_address_index(address_codes: &[i64]) -> Option<usize> {
    d_ram_address_index_from_codes(address_codes.iter().copied())
}

fn d_ram_memory_index(shape: DMemoryShape, address_index: usize, bit: usize) -> usize {
    address_index * shape.word_width + bit
}

fn d_ram_state_len(shape: DMemoryShape) -> usize {
    shape.memory_start + shape.memory_states
}

fn d_ram_fill_state_snapshot(
    ctx: &CmContext,
    shape: DMemoryShape,
    state: &mut Vec<i64>,
) -> CmResult<()> {
    let len = d_ram_state_len(shape);
    crate::xspice::context::try_reserve_to_len(state, len).map_err(|err| {
        d_ram_error(format!(
            "unable to reserve {len} scratch state entries: {err}"
        ))
    })?;
    state.resize(len, 0);
    for (index, slot) in state.iter_mut().enumerate() {
        *slot = ctx.int_state(index);
    }
    Ok(())
}

fn d_ram_state(ctx: &CmContext, scratch_state: Option<&[i64]>, index: usize) -> i64 {
    scratch_state
        .and_then(|state| state.get(index).copied())
        .unwrap_or_else(|| ctx.int_state(index))
}

fn d_ram_set_state(
    ctx: &mut CmContext,
    scratch_state: &mut Option<&mut [i64]>,
    index: usize,
    value: i64,
) {
    if let Some(state) = scratch_state.as_deref_mut() {
        if index < state.len() {
            state[index] = value;
        }
    } else {
        ctx.set_int_state(index, value);
    }
}

fn d_ram_packed_state_index(shape: DMemoryShape, memory_bit: usize) -> usize {
    shape.memory_start + memory_bit / D_RAM_BITS_PER_PACKED_STATE
}

fn d_ram_packed_state_shift(memory_bit: usize) -> usize {
    (memory_bit % D_RAM_BITS_PER_PACKED_STATE) * 2
}

fn d_ram_packed_pattern(code: i64) -> i64 {
    let code = (code as u64) & D_RAM_CODE_MASK;
    let mut pattern = 0u64;
    for bit in 0..D_RAM_BITS_PER_PACKED_STATE {
        pattern |= code << (bit * 2);
    }
    pattern as i64
}

fn d_ram_memory_state(
    ctx: &CmContext,
    scratch_state: Option<&[i64]>,
    shape: DMemoryShape,
    address_index: usize,
    bit: usize,
) -> i64 {
    let memory_bit = d_ram_memory_index(shape, address_index, bit);
    let packed = d_ram_state(
        ctx,
        scratch_state,
        d_ram_packed_state_index(shape, memory_bit),
    ) as u64;
    let code = ((packed >> d_ram_packed_state_shift(memory_bit)) & D_RAM_CODE_MASK) as i64;
    code.min(2)
}

fn d_ram_set_memory_state(
    ctx: &mut CmContext,
    scratch_state: &mut Option<&mut [i64]>,
    shape: DMemoryShape,
    address_index: usize,
    bit: usize,
    code: i64,
) {
    let memory_bit = d_ram_memory_index(shape, address_index, bit);
    let state_index = d_ram_packed_state_index(shape, memory_bit);
    let shift = d_ram_packed_state_shift(memory_bit);
    let packed = d_ram_state(ctx, scratch_state.as_deref(), state_index) as u64;
    let updated =
        (packed & !(D_RAM_CODE_MASK << shift)) | (((code as u64) & D_RAM_CODE_MASK) << shift);
    d_ram_set_state(ctx, scratch_state, state_index, updated as i64);
}

fn d_ram_fill_memory_state(
    ctx: &mut CmContext,
    scratch_state: &mut Option<&mut [i64]>,
    shape: DMemoryShape,
    code: i64,
) {
    let pattern = d_ram_packed_pattern(code);
    for index in 0..shape.memory_states {
        d_ram_set_state(ctx, scratch_state, shape.memory_start + index, pattern);
    }
}

fn d_ram_write_word(
    ctx: &mut CmContext,
    scratch_state: &mut Option<&mut [i64]>,
    shape: DMemoryShape,
    address_index: Option<usize>,
    data_codes: &[i64],
) {
    let Some(address_index) = address_index else {
        d_ram_fill_memory_state(ctx, scratch_state, shape, 2);
        return;
    };

    for (bit, &data_code) in data_codes.iter().enumerate().take(shape.word_width) {
        let code = data_code;
        d_ram_set_memory_state(ctx, scratch_state, shape, address_index, bit, code);
    }
}

fn d_ram_set_outputs(
    ctx: &mut CmContext,
    scratch_state: Option<&[i64]>,
    shape: DMemoryShape,
    address_index: Option<usize>,
    strength: DigitalStrength,
    delay: Value,
) -> CmResult<()> {
    ctx.set_output_digital_vector_from_context_fn(
        "data_out",
        shape.word_width,
        delay,
        |ctx, bit| {
            let code = address_index
                .map(|address_index| {
                    d_ram_memory_state(ctx, scratch_state, shape, address_index, bit)
                })
                .unwrap_or(2);
            d_ram_value_from_code(code, strength)
        },
    )
}

fn d_ram_set_uniform_outputs(
    ctx: &mut CmContext,
    shape: DMemoryShape,
    code: i64,
    strength: DigitalStrength,
    delay: Value,
) -> CmResult<()> {
    let value = d_ram_value_from_code(code, strength);
    ctx.set_output_digital_vector_from_context_fn("data_out", shape.word_width, delay, |_, _| value)
}

fn d_ram_set_input_data_outputs(
    ctx: &mut CmContext,
    shape: DMemoryShape,
    address_index: Option<usize>,
    data_codes: &[i64],
    strength: DigitalStrength,
    delay: Value,
) -> CmResult<()> {
    ctx.set_output_digital_vector_from_context_fn("data_out", shape.word_width, delay, |_, bit| {
        let code = if address_index.is_some() {
            data_codes[bit]
        } else {
            2
        };
        d_ram_value_from_code(code, strength)
    })
}

fn d_ram_store_previous(
    ctx: &mut CmContext,
    scratch_state: &mut Option<&mut [i64]>,
    shape: DMemoryShape,
    write_en: i64,
    select: i64,
    inputs: &DMemoryInputCodes,
) {
    d_ram_set_state(ctx, scratch_state, D_RAM_PREV_WRITE_EN, write_en);
    d_ram_set_state(ctx, scratch_state, D_RAM_PREV_SELECT, select);
    for (idx, code) in inputs.address.iter().copied().enumerate() {
        d_ram_set_state(ctx, scratch_state, D_RAM_ADDRESS_START + idx, code);
    }
    let data_start = d_ram_data_start(shape.address_width);
    for (idx, code) in inputs.data.iter().copied().enumerate() {
        d_ram_set_state(ctx, scratch_state, data_start + idx, code);
    }
}

fn d_ram_previous_address_changed(
    ctx: &CmContext,
    scratch_state: Option<&[i64]>,
    shape: DMemoryShape,
    address_codes: &[i64],
) -> bool {
    (0..shape.address_width)
        .any(|idx| d_ram_state(ctx, scratch_state, D_RAM_ADDRESS_START + idx) != address_codes[idx])
}

fn d_ram_previous_data_changed(
    ctx: &CmContext,
    scratch_state: Option<&[i64]>,
    shape: DMemoryShape,
    data_codes: &[i64],
) -> bool {
    let data_start = d_ram_data_start(shape.address_width);
    (0..shape.word_width)
        .any(|idx| d_ram_state(ctx, scratch_state, data_start + idx) != data_codes[idx])
}

/// One RAM access as the model sees it: whether it is a write, whether the
/// device is selected, and which cell the address decoded to.
#[derive(Clone, Copy)]
struct DMemoryAccess {
    write_en: i64,
    select: i64,
    address_index: Option<usize>,
}

fn d_ram_evaluate_with_state(
    ctx: &mut CmContext,
    shape: DMemoryShape,
    access: DMemoryAccess,
    inputs: &DMemoryInputCodes,
    ic: i64,
    read_delay: Value,
    mut scratch_state: Option<&mut [i64]>,
) -> CmResult<()> {
    let DMemoryAccess {
        write_en,
        select,
        address_index,
    } = access;
    if ctx.time == 0.0 || d_ram_state(ctx, scratch_state.as_deref(), D_RAM_INITIALIZED) == 0 {
        d_ram_fill_memory_state(ctx, &mut scratch_state, shape, ic);
        let programmed = d_ram_program_memory(ctx, &mut scratch_state, shape);

        if select == 1 && write_en == 0 && programmed {
            d_ram_set_outputs(
                ctx,
                scratch_state.as_deref(),
                shape,
                address_index,
                DigitalStrength::Strong,
                0.0,
            )?;
        } else if select == 1 && write_en == 0 {
            d_ram_set_uniform_outputs(ctx, shape, ic, DigitalStrength::Strong, 0.0)?;
        } else {
            d_ram_set_uniform_outputs(ctx, shape, 2, DigitalStrength::HighZ, 0.0)?;
        }

        d_ram_set_state(ctx, &mut scratch_state, D_RAM_INITIALIZED, 1);
        d_ram_store_previous(ctx, &mut scratch_state, shape, write_en, select, inputs);
        return Ok(());
    }

    let select_changed = select != d_ram_state(ctx, scratch_state.as_deref(), D_RAM_PREV_SELECT);
    let write_changed = write_en != d_ram_state(ctx, scratch_state.as_deref(), D_RAM_PREV_WRITE_EN);

    if select_changed {
        if select == 1 {
            if write_en == 0 {
                d_ram_set_outputs(
                    ctx,
                    scratch_state.as_deref(),
                    shape,
                    address_index,
                    DigitalStrength::Strong,
                    read_delay,
                )?;
            } else {
                d_ram_write_word(ctx, &mut scratch_state, shape, address_index, &inputs.data);
                d_ram_set_input_data_outputs(
                    ctx,
                    shape,
                    address_index,
                    &inputs.data,
                    DigitalStrength::HighZ,
                    read_delay,
                )?;
            }
        } else if write_en == 0 {
            d_ram_set_uniform_outputs(ctx, shape, 2, DigitalStrength::HighZ, read_delay)?;
        }
    } else if write_changed
        || d_ram_previous_address_changed(ctx, scratch_state.as_deref(), shape, &inputs.address)
        || d_ram_previous_data_changed(ctx, scratch_state.as_deref(), shape, &inputs.data)
    {
        if write_en == 1 {
            if select == 1 {
                d_ram_write_word(ctx, &mut scratch_state, shape, address_index, &inputs.data);
                d_ram_set_input_data_outputs(
                    ctx,
                    shape,
                    address_index,
                    &inputs.data,
                    DigitalStrength::HighZ,
                    read_delay,
                )?;
            }
        } else if select == 1 {
            d_ram_set_outputs(
                ctx,
                scratch_state.as_deref(),
                shape,
                address_index,
                DigitalStrength::Strong,
                read_delay,
            )?;
        }
    }

    d_ram_store_previous(ctx, &mut scratch_state, shape, write_en, select, inputs);
    Ok(())
}

/// Overlay the cells `init_file` or `init_data` program on those `ic`
/// filled; whether there were any.
fn d_ram_program_memory(
    ctx: &mut CmContext,
    scratch_state: &mut Option<&mut [i64]>,
    shape: DMemoryShape,
) -> bool {
    let Some(program) = ctx.resource::<DRamProgramResource>(D_RAM_PROGRAM_RESOURCE) else {
        return false;
    };
    for (memory_bit, &code) in program.iter().enumerate() {
        let (address_index, bit) = (memory_bit / shape.word_width, memory_bit % shape.word_width);
        d_ram_set_memory_state(ctx, scratch_state, shape, address_index, bit, code);
    }
    true
}

/// The cell codes `init_file`, an Intel hex file, or else `init_data`
/// gives, from address zero's first data bit on. An Intel hex file's bytes
/// run msb first; a byte it skips is unknown. The bytes are one stream of
/// bits whatever the word width, so a word narrower or wider than a byte
/// takes the next bits in order: PSpice's Reference Guide does not say how
/// it reads a file for such words, and this is RSpice's reading.
fn d_ram_program(ctx: &CmContext, shape: DMemoryShape) -> CmResult<Vec<i64>> {
    let invalid = |name: &str, message: String| CmError::InvalidParameter {
        name: name.to_string(),
        message,
    };
    let reserve = |name: &str, count: usize| -> CmResult<Vec<i64>> {
        if count > shape.memory_bits {
            return Err(invalid(
                name,
                format!(
                    "gives {count} bits for the {} cells of {} words of {} bits",
                    shape.memory_bits,
                    shape.memory_bits / shape.word_width,
                    shape.word_width
                ),
            ));
        }
        let mut program = Vec::new();
        program
            .try_reserve_exact(count)
            .map_err(|err| invalid(name, format!("unable to reserve {count} cells: {err}")))?;
        Ok(program)
    };
    let path = ctx.string_param("init_file").unwrap_or("").trim();
    if path.is_empty() {
        let bits = ctx
            .string_param("init_data")
            .unwrap_or("")
            .chars()
            .filter(|ch| !ch.is_whitespace());
        let mut program = reserve("init_data", bits.clone().count())?;
        for bit in bits {
            program.push(match bit {
                '0' => 0,
                '1' => 1,
                'X' | 'x' => 2,
                other => {
                    return Err(invalid(
                        "init_data",
                        format!("'{other}' is not a bit; init_data takes 0, 1 and X"),
                    ));
                }
            });
        }
        Ok(program)
    } else {
        let limits = ctx.resource_limits();
        let text = data_file::read_to_string_limited(path, limits.max_external_data_bytes)
            .map_err(|error| invalid("init_file", format!("cannot read '{path}': {error}")))?;
        let bytes = d_ram_intel_hex_bytes(
            &text,
            shape.memory_bits.div_ceil(8),
            limits.max_external_data_values,
        )
        .map_err(|message| invalid("init_file", format!("'{path}' {message}")))?;
        // The decoder already checked the expanded length before filling gaps.
        let mut program = reserve("init_file", bytes.len() * 8)?;
        for byte in bytes {
            program.extend(
                (0..8)
                    .rev()
                    .map(|bit| byte.map_or(2, |byte| i64::from((byte >> bit) & 1))),
            );
        }
        Ok(program)
    }
}

/// The bytes an Intel hex file sets, by address, up to `capacity`; `None`
/// where it sets none. Data, end-of-file and the segment and linear
/// extended-address records are read, start-address records skipped, and
/// each record's checksum checked.
fn d_ram_intel_hex_bytes(
    text: &str,
    capacity: usize,
    cell_limit: usize,
) -> Result<Vec<Option<u8>>, String> {
    let mut bytes: Vec<Option<u8>> = Vec::new();
    let mut base = 0usize;
    for (index, raw) in text.lines().enumerate() {
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        let at = |message: String| format!("line {}: {message}", index + 1);
        let digits = line
            .strip_prefix(':')
            .ok_or_else(|| at("an Intel hex record starts with ':'".to_string()))?;
        if digits.len() > 2 * (usize::from(u8::MAX) + 5) {
            return Err(at(
                "the record's length does not match its byte count".to_string()
            ));
        }
        let record = (0..digits.len())
            .step_by(2)
            .map(|start| {
                digits
                    .get(start..start + 2)
                    // Unsigned integer parsing also accepts a leading '+'.
                    .filter(|pair| !pair.starts_with('+'))
                    .and_then(|pair| u8::from_str_radix(pair, 16).ok())
            })
            .collect::<Option<Vec<u8>>>()
            .ok_or_else(|| at("a record is pairs of hexadecimal digits".to_string()))?;
        let count = usize::from(record.first().copied().unwrap_or(0));
        if record.len() != count + 5 {
            return Err(at(
                "the record's length does not match its byte count".to_string()
            ));
        }
        if record.iter().fold(0u8, |sum, byte| sum.wrapping_add(*byte)) != 0 {
            return Err(at("the record's checksum does not match".to_string()));
        }
        let offset = usize::from(u16::from_be_bytes([record[1], record[2]]));
        let data = &record[4..4 + count];
        match (record[3], count) {
            (0x00, 0) => {}
            (0x00, _) => {
                let end = base
                    .checked_add(offset)
                    .and_then(|start| start.checked_add(count))
                    .ok_or_else(|| at("record address overflows usize".to_string()))?;
                if end > capacity {
                    return Err(at(format!(
                        "sets byte {} of a memory of {capacity} bytes",
                        end - 1
                    )));
                }
                if bytes.len() < end {
                    // Sparse gaps become unknown cells in the decoded program.
                    let cells = end
                        .checked_mul(8)
                        .ok_or_else(|| at("cell count overflows usize".to_string()))?;
                    crate::resource::ResourceLimitError::ensure(
                        crate::resource::ResourceKind::ExternalDataValues,
                        cells,
                        cell_limit,
                    )
                    .map_err(|error| at(error.to_string()))?;
                    bytes
                        .try_reserve(end - bytes.len())
                        .map_err(|err| at(format!("unable to reserve {end} bytes: {err}")))?;
                    bytes.resize(end, None);
                }
                for (slot, byte) in bytes[end - count..end].iter_mut().zip(data) {
                    *slot = Some(*byte);
                }
            }
            (0x01, _) => break,
            (0x02, 2) => base = usize::from(u16::from_be_bytes([data[0], data[1]])) << 4,
            (0x04, 2) => base = usize::from(u16::from_be_bytes([data[0], data[1]])) << 16,
            (0x03 | 0x05, _) => {}
            (kind, _) => {
                return Err(at(format!(
                    "record type {kind:02X} with {count} data bytes is not an Intel hex record"
                )));
            }
        }
    }
    Ok(bytes)
}

/// Whether the outputs are enabled in PSpice mode: 1 while `select` matches
/// `select_value`, 2 while it would but for an unknown bit, 0 otherwise.
fn d_ram_pspice_select_code(
    ctx: &CmContext,
    shape: DMemoryShape,
    select_codes: &[i64],
) -> CmResult<i64> {
    let select_value = d_ram_integer_param(
        ctx,
        "select_value",
        1.0,
        D_RAM_SELECT_VALUE_MIN,
        D_RAM_SELECT_VALUE_MAX,
    )?;
    let mut code = 1;
    for (bit_idx, &select_code) in select_codes.iter().enumerate().take(shape.select_width) {
        match select_code {
            2 => code = 2,
            select_code if select_code != (select_value >> bit_idx) & 1 => return Ok(0),
            _ => {}
        }
    }
    Ok(code)
}

fn d_ram_pspice_delays(ctx: &CmContext) -> CmResult<[Value; 6]> {
    let mut delays = [0.0; 6];
    for (delay, name) in delays.iter_mut().zip(D_RAM_PSPICE_DELAYS) {
        let value = ctx.param_or(name, 0.0);
        if !value.is_finite() {
            return Err(CmError::InvalidParameter {
                name: name.to_string(),
                message: format!("delay must be finite, got {value}"),
            });
        }
        *delay = value.max(D_RAM_READ_DELAY_MIN);
    }
    Ok(delays)
}

/// The delay a `data_out` bit takes from driving `previous` to `target`:
/// out of Z, into Z, or else between levels, as the address moved it.
fn d_ram_pspice_delay(delays: [Value; 6], previous: i64, target: i64) -> Value {
    let [
        address_rise,
        address_fall,
        enable_rise,
        enable_fall,
        release_high,
        release_low,
    ] = delays;
    match (previous, target) {
        (D_RAM_RELEASED, 1) => enable_rise,
        (D_RAM_RELEASED, 0) => enable_fall,
        (D_RAM_RELEASED, _) => enable_rise.min(enable_fall),
        (1, D_RAM_RELEASED) => release_high,
        (0, D_RAM_RELEASED) => release_low,
        (_, D_RAM_RELEASED) => release_high.min(release_low),
        (_, 1) => address_rise,
        (_, 0) => address_fall,
        _ => address_rise.min(address_fall),
    }
}

/// PSpice's RAM and ROM, `pspice` set, on the same cells. `select` enables
/// only the outputs: they drive the addressed word while it matches
/// `select_value`, X while a bit of it is unknown, and let go otherwise. A
/// write lands as `write_en` falls; a fall from or to X writes X. Each
/// output bit takes the delay of its own change. The data_in slots hold
/// what each data_out bit last drove, since a write takes its data as
/// write_en falls rather than following it.
fn d_ram_pspice_evaluate_with_state(
    ctx: &mut CmContext,
    shape: DMemoryShape,
    access: DMemoryAccess,
    inputs: &DMemoryInputCodes,
    ic: i64,
    cause: Option<Value>,
    mut scratch_state: Option<&mut [i64]>,
) -> CmResult<()> {
    let delays = d_ram_pspice_delays(ctx)?;
    let initializing =
        ctx.time == 0.0 || d_ram_state(ctx, scratch_state.as_deref(), D_RAM_INITIALIZED) == 0;
    if initializing {
        d_ram_fill_memory_state(ctx, &mut scratch_state, shape, ic);
        d_ram_program_memory(ctx, &mut scratch_state, shape);
    } else {
        let previous = d_ram_state(ctx, scratch_state.as_deref(), D_RAM_PREV_WRITE_EN);
        match (previous, access.write_en) {
            (1, 0) => d_ram_write_word(
                ctx,
                &mut scratch_state,
                shape,
                access.address_index,
                &inputs.data,
            ),
            (1, 2) | (2, 0) => d_ram_write_word(
                ctx,
                &mut scratch_state,
                shape,
                access.address_index,
                &vec![2; shape.word_width],
            ),
            _ => {}
        }
    }

    let data_start = d_ram_data_start(shape.address_width);
    for bit in 0..shape.word_width {
        let target = match access.select {
            1 => access.address_index.map_or(2, |address_index| {
                d_ram_memory_state(ctx, scratch_state.as_deref(), shape, address_index, bit)
            }),
            0 => D_RAM_RELEASED,
            _ => 2,
        };
        let previous = d_ram_state(ctx, scratch_state.as_deref(), data_start + bit);
        if !initializing && previous == target {
            continue;
        }
        let delay = if initializing {
            0.0
        } else {
            delay_from_input_event(ctx, cause, d_ram_pspice_delay(delays, previous, target))
        };
        let value = if target == D_RAM_RELEASED {
            d_ram_value_from_code(2, DigitalStrength::HighZ)
        } else {
            d_ram_value_from_code(target, DigitalStrength::Strong)
        };
        ctx.set_output_digital_vector_element("data_out", bit, value, delay);
        d_ram_set_state(ctx, &mut scratch_state, data_start + bit, target);
    }
    d_ram_set_state(ctx, &mut scratch_state, D_RAM_INITIALIZED, 1);
    d_ram_set_state(
        ctx,
        &mut scratch_state,
        D_RAM_PREV_WRITE_EN,
        access.write_en,
    );
    Ok(())
}

impl CodeModel for DigitalRam {
    fn name(&self) -> &str {
        "d_ram"
    }
    fn description(&self) -> &str {
        "Random access memory"
    }

    fn ports(&self) -> &[PortSpec] {
        use std::sync::OnceLock;
        static PORTS: OnceLock<Vec<PortSpec>> = OnceLock::new();
        PORTS.get_or_init(|| {
            vec![
                PortSpec::vector_input("data_in", PortType::Digital).with_vector_min_len(1),
                PortSpec::vector_output("data_out", PortType::Digital).with_vector_min_len(1),
                PortSpec::vector_input("address", PortType::Digital).with_vector_min_len(1),
                PortSpec::input("write_en", PortType::Digital),
                PortSpec::vector_input("select", PortType::Digital).with_vector_len_range(1, 16),
            ]
        })
    }

    fn parameters(&self) -> &[ParamSpec] {
        use std::sync::OnceLock;
        static PARAMS: OnceLock<Vec<ParamSpec>> = OnceLock::new();
        PARAMS.get_or_init(|| {
            vec![
                ParamSpec::integer("select_value", 1)
                    .with_description("Active select value, clamped to official range"),
                ParamSpec::integer("ic", 2)
                    .with_description("Initial bit state, clamped to official range"),
                ParamSpec::real("read_delay", 100.0e-9)
                    .with_description("Read propagation delay, clamped to official lower limit"),
                ParamSpec::real("data_load", 1.0e-12),
                ParamSpec::real("address_load", 1.0e-12),
                ParamSpec::real("select_load", 1.0e-12),
                ParamSpec::real("enable_load", 1.0e-12),
                ParamSpec::string("init_file", "").with_description(
                    "Intel hex file whose bytes fill the cells from address zero's first data \
                     bit on; it wins over init_data",
                ),
                ParamSpec::string("init_data", "").with_description(
                    "Bits 0, 1 or X that fill the cells from address zero's first data bit on",
                ),
                ParamSpec::boolean("pspice", false).with_description(
                    "Behave as PSpice's RAM and ROM: select enables only the outputs, a write \
                     lands as write_en falls, and each output bit takes the delay of its change",
                ),
                ParamSpec::real("address_rise_delay", 0.0)
                    .with_description("PSpice mode: address to data, low to high"),
                ParamSpec::real("address_fall_delay", 0.0)
                    .with_description("PSpice mode: address to data, high to low"),
                ParamSpec::real("enable_rise_delay", 0.0)
                    .with_description("PSpice mode: enable to data, Z to high"),
                ParamSpec::real("enable_fall_delay", 0.0)
                    .with_description("PSpice mode: enable to data, Z to low"),
                ParamSpec::real("release_high_delay", 0.0)
                    .with_description("PSpice mode: enable to data, high to Z"),
                ParamSpec::real("release_low_delay", 0.0)
                    .with_description("PSpice mode: enable to data, low to Z"),
            ]
        })
    }

    fn input_data_file_parameters(&self) -> &[InputDataFileParameter] {
        &D_RAM_DATA_FILES
    }

    fn can_skip_unchanged_event_inputs(&self) -> bool {
        true
    }

    fn init(&self, ctx: &mut CmContext) -> CmResult<()> {
        d_ram_integer_param(
            ctx,
            "select_value",
            1.0,
            D_RAM_SELECT_VALUE_MIN,
            D_RAM_SELECT_VALUE_MAX,
        )?;
        d_ram_integer_param(ctx, "ic", 2.0, D_RAM_IC_MIN, D_RAM_IC_MAX)?;
        let shape = d_ram_cached_shape(ctx)?;
        let program = d_ram_program(ctx, shape)?;
        ctx.try_allocate_int_states(d_ram_state_len(shape))?;
        if program.is_empty() {
            ctx.remove_resource(D_RAM_PROGRAM_RESOURCE);
        } else {
            ctx.set_resource(D_RAM_PROGRAM_RESOURCE, Arc::new(program));
        }
        ctx.set_int_state(D_RAM_INITIALIZED, 0);
        ctx.set_resource(D_RAM_SCRATCH_STATE_RESOURCE, Arc::new(Vec::<i64>::new()));
        ctx.set_resource(
            D_RAM_INPUT_CODES_RESOURCE,
            Arc::new(DMemoryInputCodes::default()),
        );
        Ok(())
    }
    fn evaluate(&self, ctx: &mut CmContext) -> CmResult<()> {
        let shape = d_ram_cached_shape(ctx)?;
        let mut inputs = d_ram_take_input_codes(ctx);
        let result = (|| {
            d_ram_fill_input_codes(ctx, shape, &mut inputs)?;
            let write_en = d_ram_state_code(ctx.input_digital("write_en").unwrap_or_default());
            let pspice = ctx.param("pspice") > 0.5;
            let select = if pspice {
                d_ram_pspice_select_code(ctx, shape, &inputs.select)?
            } else {
                d_ram_select_code(ctx, shape, &inputs.select)?
            };
            let address_index = d_ram_address_index(&inputs.address);
            let ic = d_ram_integer_param(ctx, "ic", 2.0, D_RAM_IC_MIN, D_RAM_IC_MAX)?;
            // A read answers the latest change on any input, and is owed its
            // delay after that change rather than after the timepoint.
            let cause = latest_input_event_time(ctx, &["data_in", "address", "write_en", "select"]);
            let read_delay = delay_from_input_event(ctx, cause, d_ram_read_delay(ctx)?);
            let evaluate_with_state = |ctx: &mut CmContext, scratch: Option<&mut [i64]>| {
                let access = DMemoryAccess {
                    write_en,
                    select,
                    address_index,
                };
                if pspice {
                    d_ram_pspice_evaluate_with_state(
                        ctx, shape, access, &inputs, ic, cause, scratch,
                    )
                } else {
                    d_ram_evaluate_with_state(ctx, shape, access, &inputs, ic, read_delay, scratch)
                }
            };

            if ctx.evaluation_phase() == EvaluationPhase::RollbackableProbe {
                let mut scratch = {
                    let scratch = ctx
                        .resource_make_mut::<DRamScratchStateResource>(D_RAM_SCRATCH_STATE_RESOURCE)
                        .ok_or_else(|| d_ram_error("scratch state is not initialized"))?;
                    std::mem::take(scratch)
                };
                let result = d_ram_fill_state_snapshot(ctx, shape, &mut scratch)
                    .and_then(|()| evaluate_with_state(ctx, Some(scratch.as_mut_slice())));
                let restore = ctx
                    .resource_make_mut::<DRamScratchStateResource>(D_RAM_SCRATCH_STATE_RESOURCE)
                    .ok_or_else(|| d_ram_error("scratch state is not initialized"))
                    .map(|scratch_slot| {
                        *scratch_slot = scratch;
                    });
                match (result, restore) {
                    (Ok(()), Ok(())) => Ok(()),
                    (Err(err), Ok(())) => Err(err),
                    (_, Err(err)) => Err(err),
                }
            } else {
                evaluate_with_state(ctx, None)
            }
        })();
        d_ram_restore_input_codes(ctx, inputs);
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::xspice::context::InputValue;
    use crate::xspice::{AnalysisType, EvaluationPhase, ParamType, PortDirection};

    fn param_summary(model: &dyn CodeModel) -> Vec<(&str, ParamType, Value)> {
        model
            .parameters()
            .iter()
            .map(|param| (param.name.as_str(), param.param_type, param.default))
            .collect()
    }

    /// One expected digital port: name, direction, whether it is a vector,
    /// and its vector length bounds.
    type DigitalPortShape<'a> = (&'a str, PortDirection, bool, Option<usize>, Option<usize>);

    fn assert_digital_ports(model: &dyn CodeModel, expected: &[DigitalPortShape<'_>]) {
        let ports = model.ports();
        assert_eq!(
            ports
                .iter()
                .map(|port| port.name.as_str())
                .collect::<Vec<_>>(),
            expected
                .iter()
                .map(|(name, _, _, _, _)| *name)
                .collect::<Vec<_>>()
        );
        for (port, (_, direction, is_vector, min_len, max_len)) in ports.iter().zip(expected) {
            assert_eq!(port.direction, *direction, "{} direction", port.name);
            assert_eq!(
                port.default_type,
                PortType::Digital,
                "{} default type",
                port.name
            );
            assert_eq!(
                port.allowed_types,
                vec![PortType::Digital],
                "{} allowed types",
                port.name
            );
            assert_eq!(port.is_vector, *is_vector, "{} vector flag", port.name);
            assert!(!port.null_allowed, "{} nullability", port.name);
            assert_eq!(port.vector_min_len, *min_len, "{} min length", port.name);
            assert_eq!(port.vector_max_len, *max_len, "{} max length", port.name);
        }
    }

    #[test]
    fn d_ram_metadata_matches_ngspice46_interface() {
        assert_digital_ports(
            &DigitalRam,
            &[
                ("data_in", PortDirection::In, true, Some(1), None),
                ("data_out", PortDirection::Out, true, Some(1), None),
                ("address", PortDirection::In, true, Some(1), None),
                ("write_en", PortDirection::In, false, None, None),
                ("select", PortDirection::In, true, Some(1), Some(16)),
            ],
        );
        assert_eq!(
            param_summary(&DigitalRam),
            vec![
                ("select_value", ParamType::Integer, 1.0),
                ("ic", ParamType::Integer, 2.0),
                ("read_delay", ParamType::Real, 100.0e-9),
                ("data_load", ParamType::Real, 1.0e-12),
                ("address_load", ParamType::Real, 1.0e-12),
                ("select_load", ParamType::Real, 1.0e-12),
                ("enable_load", ParamType::Real, 1.0e-12),
                ("init_file", ParamType::String, 0.0),
                ("init_data", ParamType::String, 0.0),
                ("pspice", ParamType::Boolean, 0.0),
                ("address_rise_delay", ParamType::Real, 0.0),
                ("address_fall_delay", ParamType::Real, 0.0),
                ("enable_rise_delay", ParamType::Real, 0.0),
                ("enable_fall_delay", ParamType::Real, 0.0),
                ("release_high_delay", ParamType::Real, 0.0),
                ("release_low_delay", ParamType::Real, 0.0),
            ]
        );
    }

    fn ram_context() -> CmContext {
        let mut ctx = CmContext::new();
        ctx.set_port_width("data_in", 1);
        ctx.set_port_width("data_out", 1);
        ctx.set_port_width("address", 1);
        ctx.set_port_width("select", 1);
        ctx.set_param("select_value", 1.0);
        ctx.set_param("ic", 1.0);
        ctx.set_param("read_delay", 2.0e-9);
        ctx.set_input(
            "data_in",
            InputValue::DigitalVector(vec![DigitalValue::zero()]),
        );
        ctx.set_input(
            "address",
            InputValue::DigitalVector(vec![DigitalValue::zero()]),
        );
        ctx.set_input_digital("write_en", DigitalValue::zero());
        ctx.set_input(
            "select",
            InputValue::DigitalVector(vec![DigitalValue::one()]),
        );
        ctx
    }

    fn evaluate_ram_with_phase(ctx: &mut CmContext, time: Value, phase: EvaluationPhase) {
        ctx.time = time;
        ctx.analysis = AnalysisType::Transient;
        ctx.set_evaluation_phase(phase);
        DigitalRam.evaluate(ctx).expect("d_ram evaluates");
    }

    fn evaluate_ram(ctx: &mut CmContext, time: Value) {
        evaluate_ram_with_phase(ctx, time, EvaluationPhase::DirectEvaluation);
    }

    fn assert_invalid_param(result: CmResult<()>, expected_name: &str) {
        match result {
            Err(CmError::InvalidParameter { name, .. }) => assert_eq!(name, expected_name),
            other => panic!("expected InvalidParameter for {expected_name}, got {other:?}"),
        }
    }

    fn take_data_out(ctx: &mut CmContext) -> (DigitalValue, Value) {
        let mut events = ctx.take_pending_events();
        let event = events
            .drain(..)
            .find(|event| event.port_name == "data_out")
            .expect("data_out event is scheduled");
        assert_eq!(event.values.len(), 1);
        (event.values[0], event.delay)
    }

    fn take_data_out_vector(ctx: &mut CmContext) -> (Vec<DigitalValue>, Value) {
        let mut events = ctx.take_pending_events();
        let event = events
            .drain(..)
            .find(|event| event.port_name == "data_out")
            .expect("data_out event is scheduled");
        (event.values, event.delay)
    }

    #[test]
    fn d_ram_rejects_nonfinite_read_delay() {
        let mut ctx = ram_context();
        ctx.set_param("read_delay", f64::INFINITY);
        DigitalRam.init(&mut ctx).expect("d_ram initializes");

        assert_invalid_param(DigitalRam.evaluate(&mut ctx), "read_delay");
    }

    #[test]
    fn d_ram_rejects_nonfinite_integer_params_before_casting() {
        let mut select_ctx = ram_context();
        select_ctx.set_param("select_value", f64::NAN);
        assert_invalid_param(DigitalRam.init(&mut select_ctx), "select_value");

        let mut ic_ctx = ram_context();
        ic_ctx.set_param("ic", f64::INFINITY);
        assert_invalid_param(DigitalRam.init(&mut ic_ctx), "ic");

        let mut mutated_select_ctx = ram_context();
        DigitalRam
            .init(&mut mutated_select_ctx)
            .expect("d_ram initializes with finite integer params");
        mutated_select_ctx.set_param("select_value", f64::NEG_INFINITY);
        assert_invalid_param(DigitalRam.evaluate(&mut mutated_select_ctx), "select_value");

        let mut mutated_ic_ctx = ram_context();
        DigitalRam
            .init(&mut mutated_ic_ctx)
            .expect("d_ram initializes with finite integer params");
        mutated_ic_ctx.set_param("ic", f64::NAN);
        assert_invalid_param(DigitalRam.evaluate(&mut mutated_ic_ctx), "ic");
    }

    #[test]
    fn d_ram_shape_cache_reuses_and_refreshes_for_port_width_changes() {
        let mut ctx = ram_context();

        let first_shape = d_ram_cached_shape(&mut ctx).expect("d_ram shape caches");
        let first_resource = ctx
            .resource::<DMemoryShapeResource>(D_RAM_SHAPE_RESOURCE)
            .expect("shape resource is installed");
        let second_shape = d_ram_cached_shape(&mut ctx).expect("d_ram shape reuses cache");
        let second_resource = ctx
            .resource::<DMemoryShapeResource>(D_RAM_SHAPE_RESOURCE)
            .expect("shape resource remains installed");

        assert_eq!(first_shape, second_shape);
        assert!(
            std::sync::Arc::ptr_eq(&first_resource, &second_resource),
            "unchanged d_ram port widths should reuse the cached memory shape"
        );

        ctx.set_port_width("address", 2);
        let updated_shape = d_ram_cached_shape(&mut ctx).expect("d_ram shape refreshes");
        let updated_resource = ctx
            .resource::<DMemoryShapeResource>(D_RAM_SHAPE_RESOURCE)
            .expect("updated shape resource is installed");

        assert_eq!(updated_shape.address_width, 2);
        assert_eq!(updated_shape.memory_bits, 4);
        assert!(
            !std::sync::Arc::ptr_eq(&first_resource, &updated_resource),
            "changed d_ram port widths must refresh the cached memory shape"
        );
    }

    #[test]
    fn d_ram_write_read_and_unknown_address_follow_ngspice_source_branches() {
        let mut ctx = ram_context();
        DigitalRam.init(&mut ctx).expect("d_ram initializes");

        evaluate_ram(&mut ctx, 0.0);
        let (initial, initial_delay) = take_data_out(&mut ctx);
        assert_eq!(initial, DigitalValue::one());
        assert_eq!(initial_delay, 0.0);

        ctx.set_input_digital("write_en", DigitalValue::one());
        ctx.set_input(
            "data_in",
            InputValue::DigitalVector(vec![DigitalValue::zero()]),
        );
        evaluate_ram(&mut ctx, 1.0e-9);
        let (write_output, write_delay) = take_data_out(&mut ctx);
        assert_eq!(
            write_output,
            DigitalValue::new(DigitalState::Zero, DigitalStrength::HighZ),
            "ngspice drives written data state with HI_IMPEDANCE strength during writes"
        );
        assert_eq!(write_delay, 2.0e-9);

        ctx.set_input_digital("write_en", DigitalValue::zero());
        evaluate_ram(&mut ctx, 2.0e-9);
        let (read_output, read_delay) = take_data_out(&mut ctx);
        assert_eq!(
            read_output,
            DigitalValue::zero(),
            "readback should return the written zero with STRONG strength"
        );
        assert_eq!(read_delay, 2.0e-9);

        ctx.set_input_digital("write_en", DigitalValue::one());
        ctx.set_input(
            "address",
            InputValue::DigitalVector(vec![DigitalValue::unknown()]),
        );
        ctx.set_input(
            "data_in",
            InputValue::DigitalVector(vec![DigitalValue::one()]),
        );
        evaluate_ram(&mut ctx, 3.0e-9);
        let (unknown_write, _) = take_data_out(&mut ctx);
        assert_eq!(
            unknown_write,
            DigitalValue::new(DigitalState::Unknown, DigitalStrength::HighZ),
            "ngspice poisons the entire RAM and outputs UNKNOWN/HI_Z on unknown-address writes"
        );

        ctx.set_input_digital("write_en", DigitalValue::zero());
        ctx.set_input(
            "address",
            InputValue::DigitalVector(vec![DigitalValue::zero()]),
        );
        evaluate_ram(&mut ctx, 4.0e-9);
        let (poisoned_read, _) = take_data_out(&mut ctx);
        assert_eq!(
            poisoned_read,
            DigitalValue::unknown(),
            "reading any valid address after an unknown-address write returns poisoned UNKNOWN"
        );
    }

    #[test]
    fn d_ram_unknown_write_enable_is_branch_dependent_like_ngspice() {
        let mut ctx = ram_context();
        ctx.set_param("ic", 0.0);
        ctx.set_input(
            "select",
            InputValue::DigitalVector(vec![DigitalValue::zero()]),
        );
        ctx.set_input_digital("write_en", DigitalValue::unknown());
        ctx.set_input(
            "data_in",
            InputValue::DigitalVector(vec![DigitalValue::one()]),
        );
        DigitalRam.init(&mut ctx).expect("d_ram initializes");

        evaluate_ram(&mut ctx, 0.0);
        let (initial, _) = take_data_out(&mut ctx);
        assert_eq!(
            initial,
            DigitalValue::new(DigitalState::Unknown, DigitalStrength::HighZ)
        );

        ctx.set_input(
            "select",
            InputValue::DigitalVector(vec![DigitalValue::one()]),
        );
        evaluate_ram(&mut ctx, 1.0e-9);
        let (selected_unknown_write_en, _) = take_data_out(&mut ctx);
        assert_eq!(
            selected_unknown_write_en,
            DigitalValue::new(DigitalState::One, DigitalStrength::HighZ),
            "ngspice treats UNKNOWN write_en as a write when select changes active"
        );

        ctx.set_input(
            "data_in",
            InputValue::DigitalVector(vec![DigitalValue::zero()]),
        );
        evaluate_ram(&mut ctx, 2.0e-9);
        let (already_selected_unknown_write_en, _) = take_data_out(&mut ctx);
        assert_eq!(
            already_selected_unknown_write_en,
            DigitalValue::one(),
            "ngspice treats UNKNOWN write_en as a read on non-select input changes"
        );

        ctx.set_input_digital("write_en", DigitalValue::zero());
        evaluate_ram(&mut ctx, 3.0e-9);
        let (readback, _) = take_data_out(&mut ctx);
        assert_eq!(
            readback,
            DigitalValue::one(),
            "the non-select UNKNOWN write_en branch must not overwrite stored data"
        );
    }

    #[test]
    fn d_ram_multi_bit_word_uses_streamed_inputs_for_write_and_readback() {
        let mut ctx = CmContext::new();
        ctx.set_port_width("data_in", 2);
        ctx.set_port_width("data_out", 2);
        ctx.set_port_width("address", 2);
        ctx.set_port_width("select", 1);
        ctx.set_param("select_value", 1.0);
        ctx.set_param("ic", 0.0);
        ctx.set_param("read_delay", 3.0e-9);
        ctx.set_input(
            "address",
            InputValue::DigitalVector(vec![DigitalValue::one(), DigitalValue::zero()]),
        );
        ctx.set_input(
            "data_in",
            InputValue::DigitalVector(vec![DigitalValue::zero(), DigitalValue::zero()]),
        );
        ctx.set_input_digital("write_en", DigitalValue::zero());
        ctx.set_input(
            "select",
            InputValue::DigitalVector(vec![DigitalValue::one()]),
        );

        DigitalRam.init(&mut ctx).expect("d_ram initializes");
        evaluate_ram(&mut ctx, 0.0);
        let _ = take_data_out_vector(&mut ctx);

        ctx.set_input_digital("write_en", DigitalValue::one());
        ctx.set_input(
            "data_in",
            InputValue::DigitalVector(vec![DigitalValue::one(), DigitalValue::zero()]),
        );
        evaluate_ram(&mut ctx, 1.0e-9);
        let (write_output, write_delay) = take_data_out_vector(&mut ctx);
        assert_eq!(
            write_output,
            vec![
                DigitalValue::new(DigitalState::One, DigitalStrength::HighZ),
                DigitalValue::new(DigitalState::Zero, DigitalStrength::HighZ)
            ]
        );
        assert_eq!(write_delay, 3.0e-9);

        ctx.set_input_digital("write_en", DigitalValue::zero());
        evaluate_ram(&mut ctx, 2.0e-9);
        let (readback, read_delay) = take_data_out_vector(&mut ctx);
        assert_eq!(readback, vec![DigitalValue::one(), DigitalValue::zero()]);
        assert_eq!(read_delay, 3.0e-9);
    }

    #[test]
    fn d_ram_rollbackable_probe_does_not_commit_memory_or_previous_inputs() {
        let mut ctx = ram_context();
        DigitalRam.init(&mut ctx).expect("d_ram initializes");

        evaluate_ram(&mut ctx, 0.0);
        let (initial, _) = take_data_out(&mut ctx);
        assert_eq!(initial, DigitalValue::one());

        let shape = d_ram_shape(&ctx).expect("test RAM shape is valid");
        assert_eq!(d_ram_memory_state(&ctx, None, shape, 0, 0), 1);

        ctx.set_input_digital("write_en", DigitalValue::one());
        ctx.set_input(
            "data_in",
            InputValue::DigitalVector(vec![DigitalValue::zero()]),
        );
        evaluate_ram_with_phase(&mut ctx, 1.0e-9, EvaluationPhase::RollbackableProbe);
        let (trial_write, trial_delay) = take_data_out(&mut ctx);
        assert_eq!(
            trial_write,
            DigitalValue::new(DigitalState::Zero, DigitalStrength::HighZ)
        );
        assert_eq!(trial_delay, 2.0e-9);

        assert_eq!(
            d_ram_memory_state(&ctx, None, shape, 0, 0),
            1,
            "rollbackable write probe must not alter stored RAM contents"
        );
        assert_eq!(
            ctx.int_state(D_RAM_PREV_WRITE_EN),
            0,
            "rollbackable probe must not commit edge-tracking state"
        );

        ctx.set_input_digital("write_en", DigitalValue::zero());
        ctx.set_input(
            "select",
            InputValue::DigitalVector(vec![DigitalValue::zero()]),
        );
        evaluate_ram(&mut ctx, 2.0e-9);
        let _ = take_data_out(&mut ctx);

        ctx.set_input(
            "select",
            InputValue::DigitalVector(vec![DigitalValue::one()]),
        );
        evaluate_ram(&mut ctx, 3.0e-9);
        let (readback, _) = take_data_out(&mut ctx);
        assert_eq!(
            readback,
            DigitalValue::one(),
            "accepted read after rollbackable write probe must see the committed memory"
        );
    }

    #[test]
    fn d_ram_init_data_programs_cells_over_ic() {
        let mut ctx = ram_context();
        ctx.set_string_param("init_data", "0");
        DigitalRam.init(&mut ctx).expect("d_ram initializes");

        // Cell 0 is programmed 0; cell 1 keeps ic, 1.
        evaluate_ram(&mut ctx, 0.0);
        assert_eq!(take_data_out(&mut ctx), (DigitalValue::zero(), 0.0));
        ctx.set_input(
            "address",
            InputValue::DigitalVector(vec![DigitalValue::one()]),
        );
        evaluate_ram(&mut ctx, 1.0e-9);
        assert_eq!(take_data_out(&mut ctx), (DigitalValue::one(), 2.0e-9));
    }

    #[test]
    fn d_ram_reinitializing_without_a_program_restores_ic() {
        for pspice in [0.0, 1.0] {
            let mut original = ram_context();
            original.set_param("pspice", pspice);
            original.set_string_param("init_data", "0");
            DigitalRam.init(&mut original).unwrap();
            let mut cleared = original.clone();
            cleared.set_string_param("init_data", "  ");
            DigitalRam.init(&mut cleared).unwrap();

            evaluate_ram(&mut cleared, 0.0);
            evaluate_ram(&mut original, 0.0);
            assert_eq!(take_data_out(&mut cleared).0, DigitalValue::one());
            assert_eq!(take_data_out(&mut original).0, DigitalValue::zero());
        }
    }

    #[test]
    fn d_ram_rejects_unaddressable_state_before_replacing_the_program() {
        let mut ctx = ram_context();
        ctx.set_string_param("init_data", "0");
        DigitalRam.init(&mut ctx).unwrap();
        let program = ctx
            .resource::<DRamProgramResource>(D_RAM_PROGRAM_RESOURCE)
            .unwrap();
        // Two words fit in usize bits, but even one unpacked word of i64
        // input history cannot be addressed as a Rust allocation.
        ctx.set_port_width("data_in", usize::MAX / 3);
        ctx.set_port_width("data_out", usize::MAX / 3);
        ctx.set_string_param("init_data", "");
        assert!(matches!(
            DigitalRam.init(&mut ctx),
            Err(CmError::EvaluationError(message)) if message.contains("integer state")
        ));
        let retained = ctx
            .resource::<DRamProgramResource>(D_RAM_PROGRAM_RESOURCE)
            .unwrap();
        assert!(Arc::ptr_eq(&program, &retained));
    }

    #[test]
    fn d_ram_refuses_a_program_larger_than_its_cells() {
        let mut ctx = ram_context();
        ctx.set_string_param("init_data", "010");
        assert_invalid_param(DigitalRam.init(&mut ctx), "init_data");
        let mut ctx = ram_context();
        ctx.set_string_param("init_data", "0Z");
        assert_invalid_param(DigitalRam.init(&mut ctx), "init_data");
    }

    #[test]
    fn d_ram_reads_intel_hex_bytes_msb_first() {
        assert_eq!(
            d_ram_intel_hex_bytes(":020001001234B7\n:00000001FF\n:0100000099\n", 4, 24),
            Ok(vec![None, Some(0x12), Some(0x34)])
        );
        assert_eq!(
            d_ram_intel_hex_bytes(":020001001234B8\n", 4, 32),
            Err("line 1: the record's checksum does not match".to_string())
        );
        assert_eq!(
            d_ram_intel_hex_bytes(":020003001234B5\n", 4, 32),
            Err("line 1: sets byte 4 of a memory of 4 bytes".to_string())
        );
        assert_eq!(d_ram_intel_hex_bytes(":00000100FF\n", 4, 0), Ok(vec![]));
        for record in [":+1000000A55A", ":01000000+AF5"] {
            assert_eq!(
                d_ram_intel_hex_bytes(record, 1, 8),
                Err("line 1: a record is pairs of hexadecimal digits".to_string())
            );
        }
    }

    #[test]
    fn d_ram_charges_sparse_hex_programs_for_every_expanded_cell() {
        let _guard = data_file::test_registry_guard();
        let path = "d_ram_sparse_program.hex";
        data_file::register_data_file(path, ":01000300A557\n:00000001FF\n").unwrap();
        let mut ctx = ram_context();
        ctx.set_port_width("address", 5);
        ctx.set_string_param("init_file", path);
        let mut limits = ctx.resource_limits();
        limits.max_external_data_values = 31;
        ctx.set_resource_limits(limits);
        assert!(matches!(
            DigitalRam.init(&mut ctx),
            Err(CmError::InvalidParameter { name, message })
                if name == "init_file" && message.contains("external_data_values")
        ));
        limits.max_external_data_values = 32;
        ctx.set_resource_limits(limits);
        DigitalRam.init(&mut ctx).unwrap();
        let program = ctx
            .resource::<DRamProgramResource>(D_RAM_PROGRAM_RESOURCE)
            .unwrap();
        assert_eq!(program[..24], [2; 24]);
        assert_eq!(program[24..], [1, 0, 1, 0, 0, 1, 0, 1]);
        data_file::unregister_data_file(path).unwrap();
    }

    /// PSpice mode: select gates only the outputs, a write lands as
    /// write_en falls, and each bit takes the delay of its change.
    #[test]
    fn d_ram_pspice_mode_writes_as_write_en_falls() {
        let mut ctx = ram_context();
        ctx.set_param("pspice", 1.0);
        ctx.set_param("ic", 2.0);
        for (name, delay) in D_RAM_PSPICE_DELAYS
            .iter()
            .zip([5.0e-9, 3.0e-9, 7.0e-9, 6.0e-9, 2.0e-9, 1.0e-9])
        {
            ctx.set_param(name, delay);
        }
        ctx.set_input(
            "select",
            InputValue::DigitalVector(vec![DigitalValue::zero()]),
        );
        DigitalRam.init(&mut ctx).expect("d_ram initializes");
        evaluate_ram(&mut ctx, 0.0);
        let released = d_ram_value_from_code(2, DigitalStrength::HighZ);
        assert_eq!(take_data_out(&mut ctx), (released, 0.0));

        // A write while the outputs are released lands as write_en falls.
        ctx.set_input_digital("write_en", DigitalValue::one());
        evaluate_ram(&mut ctx, 1.0e-9);
        assert!(ctx.take_pending_events().is_empty());
        ctx.set_input_digital("write_en", DigitalValue::zero());
        evaluate_ram(&mut ctx, 2.0e-9);
        assert!(ctx.take_pending_events().is_empty());

        // Out of Z to the written 0 takes enable_fall_delay.
        ctx.set_input(
            "select",
            InputValue::DigitalVector(vec![DigitalValue::one()]),
        );
        evaluate_ram(&mut ctx, 3.0e-9);
        assert_eq!(take_data_out(&mut ctx), (DigitalValue::zero(), 6.0e-9));

        // While write_en is high the outputs keep the stored word; the new
        // one arrives as it falls, after address_rise_delay.
        ctx.set_input(
            "data_in",
            InputValue::DigitalVector(vec![DigitalValue::one()]),
        );
        ctx.set_input_digital("write_en", DigitalValue::one());
        evaluate_ram(&mut ctx, 20.0e-9);
        assert!(ctx.take_pending_events().is_empty());
        ctx.set_input_digital("write_en", DigitalValue::zero());
        evaluate_ram(&mut ctx, 21.0e-9);
        assert_eq!(take_data_out(&mut ctx), (DigitalValue::one(), 5.0e-9));

        // An unknown select drives X; letting go from 1 takes
        // release_high_delay.
        ctx.set_input(
            "select",
            InputValue::DigitalVector(vec![DigitalValue::unknown()]),
        );
        evaluate_ram(&mut ctx, 30.0e-9);
        assert_eq!(take_data_out(&mut ctx), (DigitalValue::unknown(), 3.0e-9));
        ctx.set_input(
            "select",
            InputValue::DigitalVector(vec![DigitalValue::one()]),
        );
        evaluate_ram(&mut ctx, 40.0e-9);
        assert_eq!(take_data_out(&mut ctx), (DigitalValue::one(), 5.0e-9));
        ctx.set_input(
            "select",
            InputValue::DigitalVector(vec![DigitalValue::zero()]),
        );
        evaluate_ram(&mut ctx, 50.0e-9);
        assert_eq!(take_data_out(&mut ctx), (released, 2.0e-9));
    }
}
