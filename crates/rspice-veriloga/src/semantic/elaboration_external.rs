//! Resolve what one module occurrence links outside the design.
//!
//! A SPICE leaf ([`crate::external_cells`]) left its module before analysis,
//! so the flattened hierarchy has no instance of it, and a discrete port on a
//! continuous net of its parent kept a signal of its own in the discrete pass
//! ([`super::super::digital_elaborate::HoistedConnection`]). Each occurrence's
//! scope says what every net they name stands for after flattening: a port of
//! the selected root, ground, or a net inside the design, which the host makes
//! a circuit node of.
//!
//! A continuous port of a child on a discrete net of its parent is the same
//! boundary seen from the other side ([`DiscreteBoundary`]). Verilog-AMS LRM
//! 2.4 section 7.8 inserts a connect module wherever the two domains meet in
//! the hierarchy, so the port is given an analog node of its own and the net's
//! signal is linked on it, where the host converts it with the connect rules
//! in force as it converts a deck-level port.

use super::{HierarchyElaborator, NodeBinding, ScopeMap};
use crate::ast::{DigitalVariableKind, Expression, Identifier, Module, PortDirection};
use crate::canonical_ir::{HirExternalLeaf, HirExternalNet, HirHoistedPort, PortId};
use crate::error::{CompileResult, SemanticError, SemanticErrorKind};
use crate::external_cells::unsupported;
use crate::semantic::{AnalyzedInternalNode, AnalyzedPort};
use crate::source::Span;
use smol_str::SmolStr;

impl HierarchyElaborator<'_> {
    /// List what the occurrence at `relative` below the root (empty at the
    /// root), whose scope is `scope`, links outside the design: the discrete
    /// ports of its children on its continuous nets, and the leaves `source`
    /// declares.
    pub(super) fn resolve_external_leaves(
        &mut self,
        source: &Module,
        scope: &ScopeMap,
        relative: &str,
    ) -> CompileResult<()> {
        for connection in self.hoisted.remove(relative).unwrap_or_default() {
            let subject = format!(
                "discrete port `{}` on continuous net `{}`",
                connection.signal, connection.net
            );
            let net = self.continuous_net(
                source,
                scope,
                relative,
                &subject,
                &connection.net,
                connection.span,
            )?;
            if net == HirExternalNet::Ground {
                return Err(unsupported(
                    format!(
                        "{subject}: the net is ground, the voltage reference rather than a net \
                         a discrete value can be read from or driven onto"
                    ),
                    connection.span,
                ));
            }
            let attributed = connection.supply.is_some() || connection.ground.is_some();
            self.hoist(HirHoistedPort {
                signal: connection.signal.clone(),
                bit: (!connection.real).then_some(0),
                direction: connection.direction,
                net,
                discipline: connection.discipline.clone(),
                supply_sensitivity: None,
                ground_sensitivity: None,
            });
            // The port's supply attributes name nets of its own module, whose
            // scope the walk reaches next.
            if attributed {
                self.sensitivities
                    .entry(connection.child.clone())
                    .or_default()
                    .push(connection);
            }
        }
        for connection in self.sensitivities.remove(relative).unwrap_or_default() {
            let resolve = |attribute: &str, name: &Option<SmolStr>| {
                name.as_ref()
                    .map(|name| {
                        self.sensitivity_net(
                            source,
                            scope,
                            relative,
                            (attribute, &connection.signal),
                            name,
                            connection.span,
                        )
                    })
                    .transpose()
            };
            let supply = resolve("supplySensitivity", &connection.supply)?;
            let ground = resolve("groundSensitivity", &connection.ground)?;
            if let Some(port) = self
                .flattened
                .hoisted_ports
                .iter_mut()
                .find(|port| port.signal == connection.signal)
            {
                port.supply_sensitivity = supply;
                port.ground_sensitivity = ground;
            }
        }
        for leaf in &source.external_leaves {
            let instance = qualify(relative, &leaf.name);
            let mut connections = Vec::with_capacity(leaf.actuals.len());
            for (formal, actual) in &leaf.actuals {
                let subject = format!(
                    "port `{formal}` of instance `{instance}` of SPICE cell `{}`",
                    leaf.cell
                );
                connections.push(self.external_net(source, scope, relative, &subject, actual)?);
            }
            self.flattened.external_leaves.push(HirExternalLeaf {
                cell: leaf.cell.clone(),
                instance,
                connections,
                parameters: leaf.parameters.clone(),
            });
        }
        Ok(())
    }

    fn hoist(&mut self, port: HirHoistedPort) {
        if !self.flattened.hoisted_ports.contains(&port) {
            self.flattened.hoisted_ports.push(port);
        }
    }

    fn external_net(
        &mut self,
        source: &Module,
        scope: &ScopeMap,
        relative: &str,
        subject: &str,
        actual: &Expression,
    ) -> CompileResult<HirExternalNet> {
        let Expression::Identifier(identifier) = actual else {
            return Err(unsupported(
                format!("{subject} must connect to a scalar net or to ground"),
                actual.span(),
            ));
        };
        if declares_vector(source, &identifier.name) {
            return Err(vector_refusal(subject, identifier));
        }
        if scope.discrete_nets.contains(&identifier.name)
            && !scope.ground_nodes.contains(&identifier.name)
        {
            return self.discrete_net(source, relative, subject, identifier);
        }
        self.continuous_net(
            source,
            scope,
            relative,
            subject,
            &identifier.name,
            identifier.span,
        )
    }

    fn continuous_net(
        &self,
        source: &Module,
        scope: &ScopeMap,
        relative: &str,
        subject: &str,
        name: &SmolStr,
        span: Span,
    ) -> CompileResult<HirExternalNet> {
        if scope.ground_nodes.contains(name) {
            return Ok(HirExternalNet::Ground);
        }
        if let Some(binding) = scope.nodes.get(name) {
            return Ok(self.external_node(&binding.name));
        }
        if declares_vector(source, name) {
            return Err(vector_refusal(
                subject,
                &Identifier {
                    name: name.clone(),
                    span,
                },
            ));
        }
        // A continuous net nothing in the analog half reads or contributes to
        // has no node there; the host makes one.
        if source
            .nets
            .iter()
            .any(|net| net.names.iter().any(|declared| declared == name))
        {
            return Ok(HirExternalNet::Net(qualify(relative, name)));
        }
        Err(SemanticError::new(
            SemanticErrorKind::UndeclaredSymbol { name: name.clone() },
            span,
        )
        .into())
    }

    /// A leaf port on a discrete net reads a variable the design drives; the
    /// variable is linked on a circuit node of its own, as a deck-level output
    /// is, and the converter that node needs is the deck's to choose.
    fn discrete_net(
        &mut self,
        source: &Module,
        relative: &str,
        subject: &str,
        identifier: &Identifier,
    ) -> CompileResult<HirExternalNet> {
        let name = &identifier.name;
        let variable = source.digital_variables.iter().any(|variable| {
            variable.kind == DigitalVariableKind::Reg
                && variable.items.iter().any(|item| &item.name == name)
        });
        if !variable {
            return Err(unsupported(
                format!(
                    "{subject} connects discrete net `{name}`; a SPICE cell port reads a `reg` \
                     the design drives, or joins a continuous net, where each discrete port is \
                     converted on its own, so declare `{name}` as one of those"
                ),
                identifier.span,
            ));
        }
        let signal = if relative.is_empty() {
            name.clone()
        } else {
            self.digital_signal_name(relative, name)?
        };
        if relative.is_empty()
            && let Some(index) = self
                .flattened
                .ports
                .iter()
                .position(|port| port.name == signal)
        {
            // A port of the root is already linked on the deck's node.
            return Ok(HirExternalNet::Port(PortId::from(index)));
        }
        // The variable's own discrete discipline selects its converter: the
        // one it declares, else the `default_discipline` in force where its
        // module was declared (Verilog-AMS LRM 2.4 section 3.8).
        let discipline = self
            .analyzed
            .modules
            .get(&source.name)
            .and_then(|module| {
                crate::semantic::hierarchy_connections::declared_discipline(source, module, name)
                    .or_else(|| module.default_for(name).cloned())
            })
            .filter(|discipline| {
                self.analyzed
                    .disciplines
                    .get_discipline(discipline)
                    .is_some_and(|discipline| {
                        discipline.domain == crate::disciplines::Domain::Discrete
                    })
            });
        let net = HirExternalNet::Net(signal.clone());
        self.hoist(HirHoistedPort {
            signal,
            bit: Some(0),
            direction: PortDirection::Output,
            net: net.clone(),
            discipline,
            supply_sensitivity: None,
            ground_sensitivity: None,
        });
        Ok(net)
    }

    /// What the flattened node `name` is from outside the design.
    fn external_node(&self, name: &SmolStr) -> HirExternalNet {
        if name == "0" || self.flattened.ground_nodes.contains(name) {
            HirExternalNet::Ground
        } else if let Some(index) = self
            .flattened
            .ports
            .iter()
            .position(|port| &port.name == name)
        {
            HirExternalNet::Port(PortId::from(index))
        } else {
            HirExternalNet::Net(name.clone())
        }
    }
}

/// A discrete net of one occurrence that continuous ports of its children
/// join: the analog node they share, and which ways they face it.
///
/// Section 7.8.3's default `merged` mode gives a net one connect module for
/// each way it is crossed, so every continuous port on the net joins one node
/// and the net's signal is linked on that node once.
#[derive(Debug)]
pub(super) struct DiscreteBoundary {
    node: SmolStr,
    real: bool,
    discipline: Option<SmolStr>,
    /// A continuous `input` or `inout` reads the net, which the discrete
    /// side then drives onto the node.
    read: bool,
    /// A continuous `output` or `inout` drives the net from the node.
    driven: bool,
    /// The nets the supply attributes of the net name, when the net is a port
    /// of a module below the root: its converter's supply and ground. A root
    /// port's attributes reach the host with the port itself.
    supply: Option<HirExternalNet>,
    ground: Option<HirExternalNet>,
}

impl HierarchyElaborator<'_> {
    /// The node continuous port `port` of instance `path` lands on where it
    /// joins `net`, a discrete net of its parent, the occurrence `parent`
    /// below the root (empty at the root) whose source is `parent_source`.
    pub(super) fn discrete_boundary(
        &mut self,
        (parent, parent_source, parent_scope): (&str, &Module, &ScopeMap),
        net: &Identifier,
        port: &AnalyzedPort,
        path: &str,
    ) -> CompileResult<NodeBinding> {
        let (signal, width, variable) = self.discrete_signal(parent, &net.name)?;
        // A vector reaches here one lane at a time, as a select, which the
        // caller refuses; a whole vector on a scalar port is a width mismatch.
        if width > 1 {
            return Err(super::internal_error(format!(
                "{width}-bit discrete net `{}` reached continuous port `{}` of `{path}` whole",
                net.name, port.name
            )));
        }
        let read = matches!(port.direction, PortDirection::Input | PortDirection::Inout);
        let driven = matches!(port.direction, PortDirection::Output | PortDirection::Inout);
        // A converter that drives the net is a continuous driver of it, which
        // a variable cannot have: only procedural code assigns one.
        if driven && variable {
            return Err(SemanticError::new(
                SemanticErrorKind::InvalidContribution(format!(
                    "the {} port `{}` of instance `{path}` is continuous and drives `{}`, a \
                     variable; IEEE 1364-2005 section 12.3.9.2 connects an output or inout port \
                     to a net, so connect it to a wire",
                    if port.direction == PortDirection::Output {
                        "output"
                    } else {
                        "inout"
                    },
                    port.name,
                    net.name
                )),
                net.span,
            )
            .into());
        }
        // A net the parent receives through an `input` port may not be driven
        // from below it, by a continuous port any more than by a discrete one.
        if driven && parent_scope.input_nets.contains(&net.name) {
            return Err(
                crate::semantic::digital_elaborate::input_port_connection_error(
                    &signal, port, path, net.span,
                ),
            );
        }
        let binding = |node: SmolStr| NodeBinding {
            port_boundaries: Vec::new(),
            name: node,
            discipline: Some(port.discipline.clone()),
        };
        if let Some(boundary) = self.discrete_boundaries.get_mut(&signal) {
            boundary.read |= read;
            boundary.driven |= driven;
            let node = boundary.node.clone();
            if let Some(shared) = self
                .flattened
                .internal_nodes
                .iter()
                .find(|internal| internal.name == node)
            {
                self.analyzed
                    .connect_rules
                    .check_net_compatibility(
                        &self.analyzed.disciplines,
                        &shared.discipline,
                        &port.discipline,
                        &net.name,
                    )
                    .map_err(|cause| {
                        unsupported(
                            format!(
                                "The disciplines of instance `{path}` port `{}` do not match: \
                                 {cause}",
                                port.name
                            ),
                            net.span,
                        )
                    })?;
            }
            return Ok(binding(node));
        }
        // The net's own discrete discipline selects its connect module: the
        // one it declares, else the `default_discipline` in force where its
        // module was declared (section 3.8).
        let discipline = self
            .analyzed
            .modules
            .get(&parent_source.name)
            .and_then(|module| {
                crate::semantic::hierarchy_connections::declared_discipline(
                    parent_source,
                    module,
                    &net.name,
                )
                .or_else(|| module.default_for(&net.name).cloned())
            })
            .filter(|discipline| {
                self.analyzed
                    .disciplines
                    .get_discipline(discipline)
                    .is_some_and(|discipline| {
                        discipline.domain == crate::disciplines::Domain::Discrete
                    })
            });
        let node = if !signal.contains('.') && self.used_names.insert(signal.clone()) {
            signal.clone()
        } else {
            self.fresh_name(&net.name)
        };
        let index = self.flattened.internal_nodes.len();
        self.flattened.internal_nodes.push(AnalyzedInternalNode {
            name: node.clone(),
            discipline: port.discipline.clone(),
            is_state: false,
            laplace_abstol: None,
            index,
        });
        // A port of a module below the root that carries supply attributes
        // converts at the nets they name, in the scope that declares it.
        let attributes = self
            .analyzed
            .modules
            .get(&parent_source.name)
            .and_then(|module| {
                module
                    .ports
                    .iter()
                    .find(|declared| declared.name == net.name)
            })
            .filter(|_| !parent.is_empty())
            .map(|declared| {
                (
                    declared.supply_sensitivity.clone(),
                    declared.ground_sensitivity.clone(),
                )
            })
            .unwrap_or_default();
        let resolve = |attribute: &str, name: &Option<SmolStr>| {
            name.as_ref()
                .map(|name| {
                    self.sensitivity_net(
                        parent_source,
                        parent_scope,
                        parent,
                        (attribute, &signal),
                        name,
                        net.span,
                    )
                })
                .transpose()
        };
        let supply = resolve("supplySensitivity", &attributes.0)?;
        let ground = resolve("groundSensitivity", &attributes.1)?;
        self.discrete_boundaries.insert(
            signal,
            DiscreteBoundary {
                node: node.clone(),
                real: width == 0,
                discipline,
                read,
                driven,
                supply,
                ground,
            },
        );
        Ok(binding(node))
    }

    /// The net the `attribute` (`supplySensitivity` or `groundSensitivity`)
    /// of the discrete port whose signal is `signal` names: `name`, resolved in
    /// the scope of the module that declares the port, the occurrence
    /// `relative` below the root. A supply is a continuous net of that module
    /// other than ground.
    fn sensitivity_net(
        &self,
        source: &Module,
        scope: &ScopeMap,
        relative: &str,
        (attribute, signal): (&str, &str),
        name: &SmolStr,
        span: Span,
    ) -> CompileResult<HirExternalNet> {
        let refuse = |why: &str| -> crate::error::CompileError {
            SemanticError::new(
                SemanticErrorKind::InvalidExpression(format!(
                    "the {attribute} attribute of discrete port `{signal}` names `{name}`, \
                     which {why}; name the net that powers the port"
                )),
                span,
            )
            .into()
        };
        if scope.discrete_nets.contains(name) {
            return Err(refuse(
                "is a discrete net, and a supply is a continuous one",
            ));
        }
        let net = self
            .continuous_net(source, scope, relative, attribute, name, span)
            .map_err(|_| refuse("is not a continuous net of its module"))?;
        if net == HirExternalNet::Ground && attribute == "supplySensitivity" {
            return Err(refuse("is ground"));
        }
        Ok(net)
    }

    /// The elaborated signal of discrete net `local` of the occurrence
    /// `parent` below the root, its width, and whether it is a variable.
    fn discrete_signal(&self, parent: &str, local: &str) -> CompileResult<(SmolStr, u32, bool)> {
        let found = if parent.is_empty() {
            self.flattened
                .digital
                .signals
                .iter()
                .find(|signal| signal.name == local)
                .map(|signal| (signal.name.clone(), signal.width, is_variable(signal)))
        } else {
            let signal = self.digital_signal_name(parent, local)?;
            self.digital_frames
                .get(parent)
                .map(|&index| &self.flattened.digital.instances[index])
                .and_then(|frame| {
                    frame
                        .signals
                        .iter()
                        .find(|candidate| candidate.declared.name == local)
                })
                .map(|declared| {
                    let declared = &declared.declared;
                    (signal, declared.width, is_variable(declared))
                })
        };
        found.ok_or_else(|| {
            super::internal_error(format!(
                "discrete net `{local}` of occurrence `{parent}` has no elaborated signal"
            ))
        })
    }

    /// Link each discrete net that continuous ports join on the node they
    /// share, facing the way they cross it: a net the analog side only reads
    /// is driven onto the node, one it only drives is read from it, and one it
    /// does both to is linked both ways.
    pub(super) fn hoist_discrete_boundaries(&mut self) {
        for (signal, boundary) in std::mem::take(&mut self.discrete_boundaries) {
            let direction = match (boundary.read, boundary.driven) {
                (true, false) => PortDirection::Output,
                (false, true) => PortDirection::Input,
                _ => PortDirection::Inout,
            };
            self.hoist(HirHoistedPort {
                signal,
                bit: (!boundary.real).then_some(0),
                direction,
                net: HirExternalNet::Net(boundary.node),
                discipline: boundary.discipline,
                supply_sensitivity: boundary.supply,
                ground_sensitivity: boundary.ground,
            });
        }
    }
}

/// Whether a discrete signal is a variable rather than a net.
fn is_variable(signal: &crate::semantic::AnalyzedDigitalSignal) -> bool {
    matches!(
        signal.class,
        crate::semantic::DigitalSignalClass::Variable(_)
    )
}

fn vector_refusal(subject: &str, identifier: &Identifier) -> crate::error::CompileError {
    unsupported(
        format!(
            "{subject} connects vector `{}`; a SPICE cell port is one scalar net, and this \
             compiler does not spread a vector over ports, so connect one bit of it",
            identifier.name
        ),
        identifier.span,
    )
}

/// Whether `module` declares `name` as a vector or an array.
fn declares_vector(module: &Module, name: &str) -> bool {
    module.nets.iter().any(|net| {
        net.names.iter().any(|declared| declared == name)
            && (net.range.is_some() || net.dimensions.iter().any(|(array, _)| array == name))
    }) || module
        .port_declarations
        .iter()
        .any(|port| port.range.is_some() && port.names.iter().any(|declared| declared == name))
        || module.digital_nets.iter().any(|net| {
            net.items.iter().any(|item| {
                item.name == name && (net.range.is_some() || !item.dimensions.is_empty())
            })
        })
        || module.digital_variables.iter().any(|variable| {
            variable.items.iter().any(|item| {
                item.name == name && (variable.range.is_some() || !item.dimensions.is_empty())
            })
        })
}

fn qualify(prefix: &str, leaf: &str) -> SmolStr {
    if prefix.is_empty() {
        SmolStr::from(leaf)
    } else {
        SmolStr::from(format!("{prefix}.{leaf}"))
    }
}
