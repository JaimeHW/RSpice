//! An emitted x64 image between code generation and execution, and the form
//! of it that another process can make executable.
//!
//! The machine code is position independent except for one thing: a helper
//! call loads the helper's absolute address with `movabs reg, imm64` and calls
//! the register. Those addresses move with every process, so a stored image
//! names each helper by its position in [`call_helper_addresses`] instead, and
//! the process that installs it writes its own addresses back. Which bytes are
//! such an address is never recorded; the decoder that verifies an image finds
//! them, in the image that was stored and again in the image that is loaded.

use super::super::model::{NativeEntryStarts, NativeModel, NativeRequiredStorage};
use super::super::runtime::ExecutableMemory;
#[cfg(all(windows, target_arch = "x86_64"))]
use super::super::runtime::WindowsX64RuntimeFunction;
use super::super::stored::{CallHelpers, StorableImage, StoredMachineImage, StoredNativeImage};
use super::verify_x64_image_layout;
use crate::codegen::CompiledModel;
use crate::native::{JitError, JitResult};
use serde::{Deserialize, Serialize};

const ADDRESS_BYTES: usize = 8;

/// The indirect calls of a verified image.
#[derive(Debug)]
pub(super) struct X64ImageCalls {
    /// Image offsets of the absolute address each helper call loads.
    pub(super) absolute: Vec<usize>,
    /// Indirect calls through anything else.
    pub(super) other: usize,
}

/// One Windows x64 `RUNTIME_FUNCTION`, as offsets from the image base.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct X64RuntimeFunction {
    pub(super) begin_address: u32,
    pub(super) end_address: u32,
    pub(super) unwind_info_address: u32,
}

pub(super) use super::super::stored::StoredImageLayout as X64ImageLayout;

/// An emitted and verified image that is not executable yet.
pub(crate) struct X64Image {
    /// The code, followed on Windows by its unwind data.
    bytes: Vec<u8>,
    code_len: usize,
    runtime_functions: Vec<X64RuntimeFunction>,
    layout: X64ImageLayout,
    calls: X64ImageCalls,
}

/// An x64 image another process can install.
#[derive(Serialize, Deserialize)]
pub(crate) struct StoredX64Image {
    /// [`X64Image::bytes`] with each helper address replaced by its position.
    #[serde(with = "super::super::stored::image_bytes")]
    bytes: Vec<u8>,
    code_len: usize,
    runtime_functions: Vec<X64RuntimeFunction>,
    layout: X64ImageLayout,
}

impl X64Image {
    pub(super) fn new(
        bytes: Vec<u8>,
        code_len: usize,
        runtime_functions: Vec<X64RuntimeFunction>,
        layout: X64ImageLayout,
        calls: X64ImageCalls,
    ) -> Self {
        Self {
            bytes,
            code_len,
            runtime_functions,
            layout,
            calls,
        }
    }

    pub(crate) fn install(self, model: &CompiledModel) -> JitResult<NativeModel> {
        #[cfg(all(windows, target_arch = "x86_64"))]
        let executable = {
            let functions = self
                .runtime_functions
                .iter()
                .map(|function| WindowsX64RuntimeFunction {
                    begin_address: function.begin_address,
                    end_address: function.end_address,
                    unwind_info_address: function.unwind_info_address,
                })
                .collect::<Vec<_>>();
            ExecutableMemory::allocate_with_windows_unwind(&self.bytes, &functions)?
        };
        #[cfg(not(all(windows, target_arch = "x86_64")))]
        let executable = ExecutableMemory::allocate(&self.bytes)?;

        let layout = self.layout;
        layout.jacobian_dependencies.validate(model)?;
        NativeModel::from_executable_image_with_dependencies(
            model.num_terminals,
            model.internal_nodes,
            model.num_variables,
            model.parameters.len(),
            model.branch_sources.len(),
            model.stamp_programs.len(),
            executable,
            layout.entries,
            NativeEntryStarts::new(layout.entry_starts),
            layout.current_dependencies,
            NativeRequiredStorage::for_model(model).with_prelude_slots(layout.prelude_slots),
            layout.assignment_coverage,
            layout.noise,
        )
        .map(|mut native| {
            native.jacobian_dependencies = layout.jacobian_dependencies;
            native
                .with_one_step_dae_split_safe(layout.one_step_dae_split_safe)
                .with_periodic_frame_defect(layout.periodic_frame_defect)
                .with_evaluated_variables(layout.evaluated_variables)
                .with_nonzero_jacobians(layout.nonzero_jacobians)
        })
    }

    /// The image with every helper address replaced by the helper's position,
    /// or `None` when it calls something no other process could find.
    fn to_stored_image(&self) -> Option<StoredX64Image> {
        if self.calls.other != 0 {
            return None;
        }
        let helpers = CallHelpers::get();
        let mut bytes = self.bytes.clone();
        for &offset in &self.calls.absolute {
            let slot = bytes.get_mut(offset..offset + ADDRESS_BYTES)?;
            let address = usize::try_from(u64::from_le_bytes(slot.try_into().ok()?)).ok()?;
            let position = helpers.position(address)?;
            slot.copy_from_slice(&(position as u64).to_le_bytes());
        }
        Some(StoredX64Image {
            bytes,
            code_len: self.code_len,
            runtime_functions: self.runtime_functions.clone(),
            layout: self.layout.clone(),
        })
    }

    /// Verify a stored image as freshly emitted code is verified, then give
    /// each helper call this process's address for that helper.
    fn from_stored_image(stored: StoredX64Image, model: &CompiledModel) -> JitResult<Self> {
        let StoredX64Image {
            mut bytes,
            code_len,
            runtime_functions,
            layout,
        } = stored;
        let refused = |detail: String| JitError::Verifier {
            model: model.name.clone(),
            detail: format!("stored native image: {detail}").into(),
        };
        if code_len == 0 || code_len > bytes.len() {
            return Err(refused(format!(
                "code length {code_len} for an image of {} bytes",
                bytes.len()
            )));
        }
        validate_runtime_functions(&runtime_functions, &bytes, code_len).map_err(refused)?;

        let calls = verify_x64_image_layout(model, &bytes[..code_len], &layout.entry_starts)?;
        if calls.other != 0 {
            return Err(refused(format!(
                "{} indirect call(s) without a helper address",
                calls.other
            )));
        }
        let helpers = CallHelpers::get();
        for &offset in &calls.absolute {
            let slot = &mut bytes[offset..offset + ADDRESS_BYTES];
            let position = u64::from_le_bytes(slot.try_into().expect("an eight-byte slot"));
            let address = usize::try_from(position)
                .ok()
                .and_then(|position| helpers.address(position))
                .ok_or_else(|| refused(format!("call at byte {offset} names helper {position}")))?;
            slot.copy_from_slice(&(address as u64).to_le_bytes());
        }
        Ok(Self {
            bytes,
            code_len,
            runtime_functions,
            layout,
            calls,
        })
    }
}

impl StorableImage for X64Image {
    fn install(self, model: &CompiledModel) -> JitResult<NativeModel> {
        X64Image::install(self, model)
    }

    fn to_stored(&self) -> Option<StoredNativeImage> {
        self.to_stored_image()
            .map(|image| StoredNativeImage::new(StoredMachineImage::X64(image)))
    }

    fn from_stored(stored: StoredNativeImage, model: &CompiledModel) -> JitResult<Self> {
        let refused = |detail: String| JitError::Verifier {
            model: model.name.clone(),
            detail: format!("stored native image: {detail}").into(),
        };
        match stored.into_machine().map_err(refused)? {
            StoredMachineImage::X64(image) => Self::from_stored_image(image, model),
            StoredMachineImage::AArch64(_) => {
                Err(refused("an AArch64 image on an x64 host".into()))
            }
        }
    }
}

/// The unwind table of a stored image must describe its own code, in order,
/// and its unwind records must tile the image's tail exactly, as
/// `append_windows_x64_unwind_metadata` writes them: each on the next
/// four-byte boundary, the last ending at the image's end. A record cut short
/// or run past the end is refused, so Windows is never handed unwind data the
/// image does not hold. Off Windows an image has none.
fn validate_runtime_functions(
    functions: &[X64RuntimeFunction],
    bytes: &[u8],
    code_len: usize,
) -> Result<(), String> {
    let image_len = bytes.len();
    if !cfg!(all(windows, target_arch = "x86_64")) {
        return if functions.is_empty() && code_len == image_len {
            Ok(())
        } else {
            Err("unwind data on a host that registers none".into())
        };
    }
    let mut previous_end = 0;
    let mut unwind_end = code_len;
    for (index, function) in functions.iter().enumerate() {
        let begin = function.begin_address as usize;
        let end = function.end_address as usize;
        let unwind = function.unwind_info_address as usize;
        match unwind_record_len(bytes, unwind) {
            Some(record)
                if begin >= previous_end
                    && end > begin
                    && end <= code_len
                    && unwind == unwind_end.next_multiple_of(4)
                    && unwind + record <= image_len =>
            {
                previous_end = end;
                unwind_end = unwind + record;
            }
            _ => {
                return Err(format!(
                    "runtime function {index} spans {begin}..{end} with unwind data at {unwind} \
                     for {code_len} code bytes in {image_len}"
                ));
            }
        }
    }
    if unwind_end != image_len {
        return Err(format!(
            "unwind data ends at byte {unwind_end} of an image of {image_len} bytes"
        ));
    }
    Ok(())
}

/// The length of the unwind record at `at`: a version-1 header with no
/// handler, then its unwind codes, padded to an even count.
fn unwind_record_len(bytes: &[u8], at: usize) -> Option<usize> {
    let header = bytes.get(at..at.checked_add(4)?)?;
    (header[0] == 1).then(|| 4 + 2 * usize::from(header[2]).next_multiple_of(2))
}

#[cfg(all(test, target_arch = "x86_64"))]
mod tests {
    use super::{ADDRESS_BYTES, X64Image, X64RuntimeFunction};
    use crate::codegen::CompiledModel;
    use crate::native::abi::CALL_HELPER_NAMES;
    use crate::native::x64::emit_model_with_canonical_ir;
    use crate::{CompilerOptions, VerilogACompiler};

    fn emitted() -> (CompiledModel, X64Image) {
        let source = r#"
module stored_x64_image(p, n);
  inout p, n;
  electrical p, n;
  parameter real is = 1e-14;
  analog begin
    I(p, n) <+ is * (limexp(V(p, n) / 0.025) - 1) + sin(V(p, n)) + exp(-V(p, n));
    I(p, n) <+ $table_model(V(p), V(n), "0 0 0; 2 0 0; 0 2 0; 2 2 4", "1,1");
  end
endmodule
"#;
        let compiler = VerilogACompiler::new(CompilerOptions::default());
        let model = compiler.compile(source).expect("compile bytecode model");
        let artifact = compiler
            .compile_canonical_ir(source)
            .expect("compile canonical IR");
        let image = emit_model_with_canonical_ir(&model, &artifact).expect("emit native image");
        (model, image)
    }

    fn address_at(bytes: &[u8], offset: usize) -> u64 {
        u64::from_le_bytes(
            bytes[offset..offset + ADDRESS_BYTES]
                .try_into()
                .expect("an eight-byte slot"),
        )
    }

    /// Stored and restored in one process, an image comes back byte for
    /// byte, and what was stored holds no address of this process.
    #[test]
    fn a_stored_image_restores_to_the_image_that_was_emitted() {
        let (model, image) = emitted();
        assert!(
            image.calls.absolute.len() >= 3,
            "the fixture calls helpers: {:?}",
            image.calls
        );
        let stored = image.to_stored_image().expect("every helper is listed");
        let mut found_grid = false;
        for &offset in &image.calls.absolute {
            let position = address_at(&stored.bytes, offset);
            assert!(position < CALL_HELPER_NAMES.len() as u64);
            found_grid |= CALL_HELPER_NAMES[position as usize] == "table_grid_native";
        }
        assert!(found_grid, "the stored image relocates the grid lookup");

        let restored =
            X64Image::from_stored_image(stored, &model).expect("restore the stored image");
        assert_eq!(restored.bytes, image.bytes);
        assert_eq!(restored.code_len, image.code_len);
        assert_eq!(restored.runtime_functions, image.runtime_functions);
        assert_eq!(restored.layout.entries, image.layout.entries);
        assert_eq!(restored.calls.absolute, image.calls.absolute);
        restored
            .install(&model)
            .expect("install the restored image");
    }

    #[test]
    fn a_stored_image_that_names_an_unknown_helper_or_holds_damaged_code_is_refused() {
        let (model, image) = emitted();
        let offset = image.calls.absolute[0];

        let mut stored = image.to_stored_image().expect("store");
        stored.bytes[offset..offset + ADDRESS_BYTES].copy_from_slice(&u64::MAX.to_le_bytes());
        let error = X64Image::from_stored_image(stored, &model)
            .err()
            .expect("an unknown helper is refused");
        assert!(error.to_string().contains("names helper"), "{error}");

        // The call after the address becomes `ud2`, which no image holds.
        let mut stored = image.to_stored_image().expect("store");
        let call = offset + ADDRESS_BYTES;
        stored.bytes[call..call + 2].copy_from_slice(&[0x0F, 0x0B]);
        assert!(X64Image::from_stored_image(stored, &model).is_err());

        let mut stored = image.to_stored_image().expect("store");
        stored.code_len = stored.bytes.len() + 1;
        assert!(X64Image::from_stored_image(stored, &model).is_err());

        let mut stored = image.to_stored_image().expect("store");
        let misplaced = X64RuntimeFunction {
            begin_address: 0,
            end_address: 1,
            unwind_info_address: 1,
        };
        match stored.runtime_functions.first_mut() {
            Some(function) => function.unwind_info_address = 1,
            None => stored.runtime_functions.push(misplaced),
        }
        assert!(X64Image::from_stored_image(stored, &model).is_err());
    }

    /// A helper missing from the list cannot be named by a stored image, so
    /// an image that calls it would never be stored. The list names every
    /// helper the ABI defines, in the order it defines them.
    #[test]
    fn the_call_helper_list_names_every_helper_the_abi_defines() {
        let source = include_str!("../abi.rs");
        let tests = source
            .find("\nmod tests {")
            .expect("the ABI has a test module");
        let defined: Vec<&str> = source[..tests]
            .split("extern \"C\" fn ")
            .skip(1)
            .filter_map(|rest| rest.split_once('(').map(|(name, _)| name))
            .collect();
        assert_eq!(CALL_HELPER_NAMES, defined.as_slice());
    }
}
