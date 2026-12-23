//! What a deck may state of a code model, apart from how the model runs.
//!
//! ngspice's code models are of two kinds here. The simulator evaluates the
//! instances of some ([`RegisteredModel::Running`]). The instances of the
//! others are always built as native elements, so all that is left of the
//! model is its [`CodeModelDeclaration`]: its ports, its parameters and what
//! it refuses of them. A declaration has nothing to evaluate, and
//! [`XspiceInstance`](super::XspiceInstance) takes only a running model, so
//! no circuit can hold an instance of one.

use std::any::Any;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;

use super::instance::{CodeModelVectorParams, declared_context, model_panic_error};
use super::{
    CallType, CmContext, CmResult, CodeModel, InputDataFileParameter, ParamSpec, PortConnection,
    PortSpec,
};
use crate::Value;

/// A code model whose instances are always built as native elements.
#[derive(Clone, Debug)]
pub struct CodeModelDeclaration {
    /// The name a model card gives.
    pub name: &'static str,
    pub description: &'static str,
    pub ports: Vec<PortSpec>,
    pub parameters: Vec<ParamSpec>,
    /// Refuses the parameters the model cannot take, once every parameter of
    /// the instance has its value.
    pub check: fn(&CmContext) -> CmResult<()>,
}

impl CodeModelDeclaration {
    /// The same declaration under another name.
    pub(crate) fn under(mut self, name: &'static str) -> Self {
        self.name = name;
        self
    }
}

/// A code model the registry holds: one the simulator evaluates, or the
/// declaration of one whose instances become native elements.
#[derive(Clone)]
pub enum RegisteredModel {
    Running(Arc<dyn CodeModel>),
    Declared(Arc<CodeModelDeclaration>),
}

impl std::fmt::Debug for RegisteredModel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let kind = match self {
            Self::Running(_) => "Running",
            Self::Declared(_) => "Declared",
        };
        f.debug_tuple(kind).field(&self.name()).finish()
    }
}

impl RegisteredModel {
    /// The name a model card gives.
    pub fn name(&self) -> &str {
        match self {
            Self::Running(model) => model.name(),
            Self::Declared(model) => model.name,
        }
    }

    pub fn description(&self) -> &str {
        match self {
            Self::Running(model) => model.description(),
            Self::Declared(model) => model.description,
        }
    }

    pub fn ports(&self) -> &[PortSpec] {
        match self {
            Self::Running(model) => model.ports(),
            Self::Declared(model) => &model.ports,
        }
    }

    pub fn parameters(&self) -> &[ParamSpec] {
        match self {
            Self::Running(model) => model.parameters(),
            Self::Declared(model) => &model.parameters,
        }
    }

    /// See [`CodeModel::input_data_file_parameters`]. No declared model reads
    /// a file.
    pub fn input_data_file_parameters(&self) -> &[InputDataFileParameter] {
        match self {
            Self::Running(model) => model.input_data_file_parameters(),
            Self::Declared(_) => &[],
        }
    }

    /// The model, when the simulator evaluates it.
    pub fn running(&self) -> Option<Arc<dyn CodeModel>> {
        match self {
            Self::Running(model) => Some(Arc::clone(model)),
            Self::Declared(_) => None,
        }
    }

    fn init(&self, ctx: &mut CmContext) -> CmResult<()> {
        match self {
            Self::Running(model) => model.init(ctx),
            Self::Declared(model) => (model.check)(ctx),
        }
    }
}

/// The parameters of one deck instance of either kind of model, defaulted and
/// checked as the model declares them and as it refuses them. What a
/// translation into native elements reads; it cannot be evaluated.
pub(crate) struct InstanceParameters {
    context: CmContext,
}

impl InstanceParameters {
    pub fn new(
        name: &str,
        model: &RegisteredModel,
        connections: &[PortConnection],
        params: &[(String, Value)],
        vectors: CodeModelVectorParams<'_>,
    ) -> CmResult<Self> {
        let context = declared_context(
            name,
            model.ports(),
            model.parameters(),
            connections,
            params,
            vectors,
        )?;
        Ok(Self { context })
    }

    /// Apply the owning engine's resource policy before the model's checks.
    pub fn set_resource_limits(&mut self, resource_limits: crate::resource::ResourceLimits) {
        self.context.set_resource_limits(resource_limits);
    }

    /// Refuse what the model refuses, in its words.
    pub fn check(&mut self, name: &str, model: &RegisteredModel) -> CmResult<()> {
        self.context.call_type = CallType::Init;
        catch_unwind(AssertUnwindSafe(|| model.init(&mut self.context))).unwrap_or_else(
            |payload: Box<dyn Any + Send + 'static>| {
                Err(model_panic_error(
                    model.name(),
                    name,
                    "initialization",
                    payload,
                ))
            },
        )
    }

    /// The value of the numeric parameter `name`.
    pub fn param(&self, name: &str) -> Value {
        self.context.param(name)
    }

    /// Whether the deck gives `name`, rather than leaving its default.
    pub fn param_was_provided(&self, name: &str) -> bool {
        self.context.param_was_provided(name)
    }

    pub fn string_param(&self, name: &str) -> Option<&str> {
        self.context.string_param(name)
    }

    pub fn real_vector_param(&self, name: &str) -> Option<&[Value]> {
        self.context.real_vector_param(name)
    }
}
