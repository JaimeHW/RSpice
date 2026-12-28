//! Arrays as arguments and variables of analog functions (Verilog-AMS LRM
//! 2.4 sections 4.7.1 and 4.7.2).
//!
//! A call lowered as statements gives an array argument storage of its own,
//! copied from the caller's array when the call starts and back when it ends.
//! An input array the function never writes shares the caller's cells, so a
//! table passed at every evaluation is not copied. A call that must stay an
//! expression, in a `$limit` function or a parameter's value, holds each
//! element's value in the substitution frame instead.

use super::*;
use crate::array_index::UnpackedArrayLayout;
use crate::array_values::{ArrayType, ElementType};

/// Diagnostic code for an array passed to one declared in the other direction.
const ARRAY_ARGUMENT_ORDER_CODE: &str = "VA-SEM-ARRAY-ARGUMENT-ORDER";

/// What one function's declarations say about its arrays. Resolved once per
/// module: the bounds are constants, the same at every call.
#[derive(Default)]
pub(super) struct FunctionArrays {
    /// The array arguments and the function's own arrays by name.
    types: HashMap<SmolStr, ArrayType>,
    /// Array arguments the body may write.
    written: HashSet<SmolStr>,
    /// Whether a call may write a variable of the module other than through
    /// an argument, itself or through a function it calls.
    writes_module: bool,
}

impl FunctionArrays {
    /// The declared shape of `name`, when it is an array.
    pub(super) fn get(&self, name: &SmolStr) -> Option<&ArrayType> {
        self.types.get(name)
    }
}

/// Where an output or inout array goes when the call ends.
pub(super) enum ArrayTarget {
    /// A whole array of the caller.
    Whole(SmolStr),
    /// The variables an assignment pattern lists, left to right.
    Listed(Vec<LValue>),
}

/// An array's ranges as a declaration writes them: `[0:2]`.
fn bounds_text(layout: &UnpackedArrayLayout) -> String {
    layout
        .axes()
        .iter()
        .map(|axis| format!("[{}:{}]", axis.left, axis.right))
        .collect()
}

fn size_text(layout: &UnpackedArrayLayout) -> String {
    let count = layout.len();
    format!(
        "{} ({count} element{})",
        bounds_text(layout),
        if count == 1 { "" } else { "s" }
    )
}

fn element_text(element: ElementType) -> &'static str {
    match element {
        ElementType::Real => "real",
        ElementType::Integral {
            width: 32,
            signed: true,
        } => "integer",
        ElementType::Integral { .. } => "vectors",
        ElementType::String => "string",
    }
}

fn argument_error(
    function: &SmolStr,
    argument: &SmolStr,
    detail: impl std::fmt::Display,
    span: Span,
) -> CompileError {
    CompileError::Semantic(SemanticError::new(
        SemanticErrorKind::InvalidExpression(format!(
            "Argument '{argument}' of analog function '{function}' {detail}"
        )),
        span,
    ))
}

/// The variable cell in `slot` of an array's storage.
pub(super) fn array_cell(name: &SmolStr, array: &AnalyzedArray, slot: usize, span: Span) -> LValue {
    let index = array.lower + slot as i64;
    LValue::ArrayAccess {
        name: name.clone(),
        normalized: true,
        index: Box::new(Expression::Number(NumberLit {
            value: index as f64,
            raw: index.to_string().into(),
            span,
        })),
        additional_indices: Vec::new(),
        span,
    }
}

fn identifier(name: &SmolStr, span: Span) -> Expression {
    Expression::Identifier(Identifier {
        name: name.clone(),
        span,
    })
}

impl SemanticAnalyzer {
    /// The arrays `function` declares, resolved at its first call.
    pub(super) fn function_arrays(
        &mut self,
        function: &FunctionDef,
    ) -> CompileResult<std::sync::Arc<FunctionArrays>> {
        if let Some(known) = self.function_arrays.get(&function.name) {
            return Ok(known.clone());
        }
        let has_arrays = function
            .params
            .iter()
            .any(|argument| !argument.dimensions.is_empty())
            || function
                .locals
                .iter()
                .flat_map(|declaration| &declaration.items)
                .any(|item| !item.dimensions.is_empty());
        let mut arrays = FunctionArrays::default();
        if has_arrays {
            // The bounds see the function's own parameters and the module's,
            // never the scope of the call that happens to be first.
            let shadows = std::mem::take(&mut self.array_bound_shadows);
            self.inline_stack
                .push((function.name.clone(), self.subst_stack.len()));
            self.subst_stack.push(HashMap::new());
            let resolved = self.resolve_function_arrays(function, &mut arrays);
            self.subst_stack.pop();
            self.inline_stack.pop();
            self.array_bound_shadows = shadows;
            resolved?;
            arrays.written = function
                .params
                .iter()
                .filter(|argument| !argument.dimensions.is_empty())
                .filter(|argument| {
                    function_effects::function_may_write(
                        function,
                        &argument.name,
                        &self.user_functions,
                    )
                })
                .map(|argument| argument.name.clone())
                .collect();
            arrays.writes_module =
                function_effects::writes_module_variable(function, &self.user_functions);
        }
        let arrays = std::sync::Arc::new(arrays);
        self.function_arrays
            .insert(function.name.clone(), arrays.clone());
        Ok(arrays)
    }

    fn resolve_function_arrays(
        &mut self,
        function: &FunctionDef,
        arrays: &mut FunctionArrays,
    ) -> CompileResult<()> {
        self.bind_function_parameters(function)?;
        let element = |var_type| match var_type {
            VarType::Real => ElementType::Real,
            VarType::Integer => ElementType::Integral {
                width: 32,
                signed: true,
            },
            VarType::String => ElementType::String,
        };
        for argument in &function.params {
            if argument.dimensions.is_empty() {
                continue;
            }
            let layout = self.declared_layout(&argument.name, &argument.dimensions)?;
            if !argument.direction_dimensions.is_empty() {
                let other = self.declared_layout(&argument.name, &argument.direction_dimensions)?;
                if other != layout {
                    return Err(argument_error(
                        &function.name,
                        &argument.name,
                        format_args!(
                            "is declared {} on its direction line and {} on its type line; make \
                             them the same.",
                            bounds_text(&other),
                            bounds_text(&layout)
                        ),
                        argument.dimensions[0].span,
                    ));
                }
            }
            let element = element(argument.param_type);
            arrays
                .types
                .insert(argument.name.clone(), ArrayType { layout, element });
        }
        for declaration in &function.locals {
            for item in &declaration.items {
                if item.dimensions.is_empty() {
                    continue;
                }
                let layout = self.declared_layout(&item.name, &item.dimensions)?;
                let element = element(declaration.var_type);
                arrays
                    .types
                    .insert(item.name.clone(), ArrayType { layout, element });
            }
        }
        Ok(())
    }

    fn declared_layout(
        &mut self,
        name: &SmolStr,
        dimensions: &[ArrayDimension],
    ) -> CompileResult<UnpackedArrayLayout> {
        let (axes, dependencies) = self.array_axes(name, dimensions)?;
        self.function_array_dependencies.extend(dependencies);
        Ok(array_layout(name, &axes, dimensions[0].span)?)
    }

    /// The parameters that fix the shape of an array in an analog function
    /// are part of the compiled structure.
    pub(super) fn protect_function_array_bounds(
        &mut self,
        module: &mut AnalyzedModule,
    ) -> CompileResult<()> {
        for (dependencies, span) in std::mem::take(&mut self.function_array_dependencies) {
            constant_dependencies::protect(module, &dependencies, span)?;
        }
        Ok(())
    }

    /// The array the function being inlined as an expression holds under
    /// `name`: its elements in storage order, and its shape.
    fn symbolic_array(&self, name: &SmolStr) -> Option<(&ArrayLiteralExpr, &ArrayType)> {
        let (function, _) = self.inline_stack.last()?;
        let Some(Expression::ArrayLiteral(values)) = self.substitution(name) else {
            return None;
        };
        Some((values, self.function_arrays.get(function)?.get(name)?))
    }

    pub(super) fn is_symbolic_array(&self, name: &SmolStr) -> bool {
        self.symbolic_array(name).is_some()
    }

    /// Whether `name`, in the function being inlined, is an array, wherever
    /// its elements are held.
    pub(super) fn is_function_array(&self, name: &SmolStr) -> bool {
        match self.substitution(name) {
            Some(Expression::Identifier(held)) => self.arrays.contains_key(&held.name),
            Some(Expression::ArrayLiteral(_)) => self.is_symbolic_array(name),
            _ => false,
        }
    }

    /// The type of the array `name` refers to here, in an expression.
    fn array_type_in_expression(&self, name: &str) -> Option<ArrayType> {
        let name = SmolStr::from(name);
        if let Some((_, array)) = self.symbolic_array(&name) {
            return Some(array.clone());
        }
        let name = self.resolve_substituted_name(&name);
        let array = self.arrays.get(&name)?;
        let element = match self.symbols.lookup(&name)?.value_type {
            ValueType::Real | ValueType::NatureAccess => ElementType::Real,
            ValueType::Integer => ElementType::Integral {
                width: 32,
                signed: true,
            },
            _ => return None,
        };
        Some(ArrayType {
            layout: UnpackedArrayLayout::new(&array.declared_dimensions, max_array_elements())
                .ok()?,
            element,
        })
    }

    /// Refuse an array passed where the function takes a single value.
    pub(super) fn check_scalar_argument(
        &self,
        function: &SmolStr,
        argument: &FunctionParam,
        actual: &Expression,
    ) -> CompileResult<()> {
        let detail = match actual {
            Expression::Identifier(id) => {
                let layout = if let Some((_, array)) = self.symbolic_array(&id.name) {
                    array.layout.clone()
                } else {
                    let name = self.resolve_substituted_name(&id.name);
                    let Some(array) = self.arrays.get(&name) else {
                        return Ok(());
                    };
                    array_layout(&name, &array.declared_dimensions, id.span)?
                };
                format!(
                    "is a single value, but '{}' is an array {}; pass one element.",
                    id.name,
                    size_text(&layout)
                )
            }
            Expression::ArrayLiteral(list) if list.assignment_pattern => {
                "is a single value, but a list is passed; declare the argument as an array or \
                 pass one value."
                    .to_owned()
            }
            _ => return Ok(()),
        };
        Err(argument_error(
            function,
            &argument.name,
            detail,
            actual.span(),
        ))
    }

    /// Check the array passed to an array argument, and return its type when
    /// it is a variable. Bounds may differ; the number of elements and their
    /// type may not.
    fn check_array_argument(
        &mut self,
        function: &SmolStr,
        argument: &FunctionParam,
        declared: &ArrayType,
        actual: &Expression,
        passed: impl FnOnce(&Self, &str) -> Option<ArrayType>,
    ) -> CompileResult<Option<ArrayType>> {
        let error = |detail: String| {
            Err(argument_error(
                function,
                &argument.name,
                detail,
                actual.span(),
            ))
        };
        let id = match actual {
            Expression::Identifier(id) => id,
            Expression::ArrayLiteral(_) => return Ok(None),
            _ => {
                return error(format!(
                    "is an array {}, but a single value is passed.",
                    size_text(&declared.layout)
                ));
            }
        };
        let Some(passed) = passed(self, &id.name) else {
            if !self.identifier_resolves(&id.name) {
                return Err(CompileError::Semantic(SemanticError::new(
                    SemanticErrorKind::UndeclaredSymbol {
                        name: id.name.clone(),
                    },
                    id.span,
                )));
            }
            return error(format!(
                "is an array {}, but '{}' is not an array.",
                size_text(&declared.layout),
                id.name
            ));
        };
        let axes = || declared.layout.axes().iter().zip(passed.layout.axes());
        if declared.layout.axes().len() != passed.layout.axes().len()
            || axes().any(|(axis, passed)| axis.len() != passed.len())
        {
            return error(format!(
                "is an array {}, but '{}' is {}; make them the same size.",
                size_text(&declared.layout),
                id.name,
                size_text(&passed.layout)
            ));
        }
        if passed.element != declared.element {
            return error(format!(
                "is an array of {}, but '{}' is an array of {}; declare both alike.",
                element_text(declared.element),
                id.name,
                element_text(passed.element)
            ));
        }
        if axes().any(|(axis, passed)| {
            axis.len() > 1 && (axis.left < axis.right) != (passed.left < passed.right)
        }) {
            let first = |layout: &UnpackedArrayLayout| -> String {
                layout
                    .axes()
                    .iter()
                    .map(|axis| format!("[{}]", axis.left))
                    .collect()
            };
            self.warn(
                ARRAY_ARGUMENT_ORDER_CODE,
                format!(
                    "Argument '{0}' of analog function '{function}' is declared {1}, but '{2}' is \
                     declared {3}. Elements are passed from left to right, so {0}{4} is {2}{5}. \
                     Declare both in the same direction to keep each index",
                    argument.name,
                    bounds_text(&declared.layout),
                    id.name,
                    bounds_text(&passed.layout),
                    first(&declared.layout),
                    first(&passed.layout),
                ),
                id.span,
            );
        }
        Ok(Some(passed))
    }

    /// The elements passed to an array argument, left to right.
    fn array_argument_elements(
        &mut self,
        function: &SmolStr,
        argument: &FunctionParam,
        declared: &ArrayType,
        actual: &Expression,
        passed: Option<&ArrayType>,
    ) -> CompileResult<Vec<Expression>> {
        if let (Expression::Identifier(id), Some(passed)) = (actual, passed) {
            return Ok((0..passed.layout.len())
                .map(|ordinal| {
                    crate::array_values::element_read(&id.name, &passed.layout, ordinal, id.span)
                })
                .collect());
        }
        let list = actual
            .clone()
            .into_unpacked_array_value(declared.layout.axes().len());
        let mut counts = Vec::new();
        let elements =
            crate::array_values::initializer_elements(&list, &declared.layout, |expression| {
                counts.push(expression.clone());
                self.array_pattern_count(expression)
            })
            .map_err(|reason| {
                argument_error(
                    function,
                    &argument.name,
                    format_args!(
                        "is an array {}, which the list passed does not match: {reason}.",
                        size_text(&declared.layout)
                    ),
                    actual.span(),
                )
            })?
            .into_iter()
            .cloned()
            .collect();
        self.function_array_dependencies
            .extend(self.array_pattern_dependencies(&counts, actual.span())?);
        Ok(elements)
    }

    /// The caller's array an input argument can read in place: the same
    /// bounds, and nothing the call does writes it.
    fn shared_array_argument(
        &self,
        arrays: &FunctionArrays,
        argument: &FunctionParam,
        declared: &ArrayType,
        actual: &Expression,
    ) -> Option<SmolStr> {
        let Expression::Identifier(id) = actual else {
            return None;
        };
        if argument.direction != ParamDirection::Input
            || arrays.written.contains(&argument.name)
            || arrays.writes_module
            || self.is_symbolic_array(&id.name)
        {
            return None;
        }
        let name = self.resolve_substituted_name(&id.name);
        let passed = &self.arrays.get(&name)?.declared_dimensions;
        declared
            .layout
            .axes()
            .iter()
            .map(|axis| (axis.left, axis.right))
            .eq(passed.iter().copied())
            .then_some(name)
    }

    /// Where the elements of an output or inout array go. Element addresses
    /// are fixed before the call, as a scalar argument's are.
    pub(super) fn array_argument_target(
        &mut self,
        function: &FunctionDef,
        arrays: &FunctionArrays,
        argument: &FunctionParam,
        actual: &Expression,
        module: &AnalyzedModule,
    ) -> CompileResult<ArrayTarget> {
        let declared = arrays.get(&argument.name).expect("array argument");
        let passed = self.check_array_argument(
            &function.name,
            argument,
            declared,
            actual,
            |analyzer, name| analyzer.analog_array_value_type(name, module),
        )?;
        if let Expression::Identifier(id) = actual {
            let name = self.resolve_substituted_name(&id.name);
            if self.parameter_arrays.contains(&name) {
                return Err(argument_error(
                    &function.name,
                    &argument.name,
                    format_args!(
                        "is set by the function, but '{}' is a parameter; pass a variable.",
                        id.name
                    ),
                    id.span,
                ));
            }
            return Ok(ArrayTarget::Whole(name));
        }
        self.array_argument_elements(&function.name, argument, declared, actual, passed.as_ref())?
            .iter()
            .map(|value| {
                self.check_scalar_argument(&function.name, argument, value)?;
                self.function_output_lvalue(&function.name, argument, value)
            })
            .collect::<CompileResult<_>>()
            .map(ArrayTarget::Listed)
    }

    /// Give an array argument its storage and its value for one call lowered
    /// as statements. Returns the array the body reads under its name.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn bind_array_argument(
        &mut self,
        function: &FunctionDef,
        arrays: &FunctionArrays,
        argument: &FunctionParam,
        actual: &Expression,
        storage: SmolStr,
        module: &mut AnalyzedModule,
        sink: &mut Vec<AnalyzedStatement>,
    ) -> CompileResult<SmolStr> {
        let declared = arrays.get(&argument.name).expect("array argument");
        let span = argument.span;
        let values = if argument.direction == ParamDirection::Output {
            let zero = Self::function_zero(argument.param_type, span);
            vec![zero; declared.layout.len()]
        } else {
            let passed = self.check_array_argument(
                &function.name,
                argument,
                declared,
                actual,
                |analyzer, name| analyzer.analog_array_value_type(name, module),
            )?;
            if let Some(shared) = self.shared_array_argument(arrays, argument, declared, actual) {
                self.symbols.mark_used(&shared);
                return Ok(shared);
            }
            self.array_argument_elements(
                &function.name,
                argument,
                declared,
                actual,
                passed.as_ref(),
            )?
        };
        let axes: Vec<_> = declared
            .layout
            .axes()
            .iter()
            .map(|axis| (axis.left, axis.right))
            .collect();
        let array = Self::register_array_storage(
            &argument.name,
            axes,
            argument.param_type,
            &storage,
            span,
            module,
        )?;
        module.arrays.insert(storage.clone(), array.clone());
        self.arrays.insert(storage.clone(), array.clone());
        self.define_symbol(Symbol {
            name: storage.clone(),
            kind: SymbolKind::Variable,
            value_type: Self::value_type_for_var_type(argument.param_type),
            span,
            attrs: Default::default(),
        })?;
        // The storage is new, so no value read below is written here first.
        for (ordinal, value) in values.into_iter().enumerate() {
            let slot = declared
                .layout
                .declaration_slot(ordinal)
                .expect("array argument element");
            let assignment = AssignmentStmt {
                target: array_cell(&storage, &array, slot, span),
                value,
                span,
            };
            self.analyze_assignment(&assignment, module, sink)?;
        }
        Ok(storage)
    }

    /// The statement that copies an output or inout array back to the caller.
    pub(super) fn array_argument_result(
        &self,
        arrays: &FunctionArrays,
        argument: &SmolStr,
        storage: &SmolStr,
        target: ArrayTarget,
        span: Span,
    ) -> AnalogStatement {
        let assignment = |target, value| {
            AnalogStatement::Assignment(AssignmentStmt {
                target,
                value,
                span,
            })
        };
        match target {
            ArrayTarget::Whole(name) => {
                assignment(LValue::Variable { name, span }, identifier(storage, span))
            }
            ArrayTarget::Listed(targets) => {
                let layout = &arrays.get(argument).expect("array argument").layout;
                AnalogStatement::Block(BlockStmt {
                    name: None,
                    span,
                    parameters: Vec::new(),
                    variables: Vec::new(),
                    statements: targets
                        .into_iter()
                        .enumerate()
                        .map(|(ordinal, target)| {
                            assignment(
                                target,
                                crate::array_values::element_read(storage, layout, ordinal, span),
                            )
                        })
                        .collect(),
                })
            }
        }
    }

    /// The value of an array argument in a call inlined as an expression.
    pub(super) fn symbolic_array_argument(
        &mut self,
        function: &FunctionDef,
        arrays: &FunctionArrays,
        argument: &FunctionParam,
        actual: &Expression,
    ) -> CompileResult<Expression> {
        let declared = arrays.get(&argument.name).expect("array argument");
        let passed = self.check_array_argument(
            &function.name,
            argument,
            declared,
            actual,
            Self::array_type_in_expression,
        )?;
        if let Some(shared) = self.shared_array_argument(arrays, argument, declared, actual) {
            self.symbols.mark_used(&shared);
            return Ok(identifier(&shared, actual.span()));
        }
        let values = self.array_argument_elements(
            &function.name,
            argument,
            declared,
            actual,
            passed.as_ref(),
        )?;
        self.symbolic_array_value(declared, values, actual.span())
    }

    /// The initial value of a function's own array, zero where the
    /// declaration gives none.
    pub(super) fn symbolic_array_initializer(
        &mut self,
        item: &VariableItem,
        var_type: VarType,
        arrays: &FunctionArrays,
    ) -> CompileResult<Expression> {
        let declared = arrays.get(&item.name).expect("function array");
        let values = match &item.init {
            None => vec![Self::function_zero(var_type, item.span); declared.layout.len()],
            Some(initializer) => {
                self.symbolic_assignment_values(&item.name, declared, initializer)?
            }
        };
        self.symbolic_array_value(declared, values, item.span)
    }

    /// The elements of a whole-array value assigned to `name`.
    fn symbolic_assignment_values(
        &mut self,
        name: &SmolStr,
        declared: &ArrayType,
        value: &Expression,
    ) -> CompileResult<Vec<Expression>> {
        let mut counts = Vec::new();
        let elements = crate::array_values::assignment_elements(
            value,
            declared,
            |name| self.array_type_in_expression(name),
            |expression| {
                counts.push(expression.clone());
                self.array_pattern_count(expression)
            },
        )
        .map_err(|detail| self.array_coordinate_error(name, &detail, value.span()))?;
        self.function_array_dependencies
            .extend(self.array_pattern_dependencies(&counts, value.span())?);
        Ok(elements)
    }

    /// Lower `values`, listed left to right, into the frame value of an
    /// array: its elements in storage order.
    fn symbolic_array_value(
        &mut self,
        declared: &ArrayType,
        values: Vec<Expression>,
        span: Span,
    ) -> CompileResult<Expression> {
        let mut elements = vec![None; values.len()];
        for (ordinal, value) in values.into_iter().enumerate() {
            let slot = declared
                .layout
                .declaration_slot(ordinal)
                .expect("array element");
            elements[slot] = Some(self.symbolic_element(declared.element, &value)?);
        }
        Ok(Expression::ArrayLiteral(ArrayLiteralExpr {
            elements: elements
                .into_iter()
                .map(|value| ArrayLiteralElement::Value(value.expect("every slot has a value")))
                .collect(),
            keys: None,
            assignment_pattern: true,
            span,
        }))
    }

    fn symbolic_element(
        &mut self,
        element: ElementType,
        value: &Expression,
    ) -> CompileResult<Expression> {
        let target = match element {
            ElementType::Real => ValueType::Real,
            ElementType::Integral { .. } => ValueType::Integer,
            ElementType::String => ValueType::String,
        };
        let sized = self.size_analog_operands(value, target);
        let value = self.lower_expression_without_side_effects(
            sized.as_ref().unwrap_or(value),
            "analog function body",
        )?;
        self.coerce_substitution(value, target)
    }

    /// The storage slot `indices` select in the symbolic array `name`: a
    /// constant, or a checked expression of the slot.
    fn symbolic_slot(
        &mut self,
        name: &SmolStr,
        indices: &[&Expression],
        span: Span,
    ) -> CompileResult<Expression> {
        let (_, declared) = self.symbolic_array(name).expect("symbolic array");
        let bounds: Vec<_> = declared
            .layout
            .axes()
            .iter()
            .map(|axis| (axis.left, axis.right))
            .collect();
        self.lower_array_coordinates(name, &bounds, indices, span)
    }

    /// An element of an array held in the frame. An index known only during
    /// the run selects among the elements.
    pub(super) fn lower_symbolic_array_read(
        &mut self,
        name: &SmolStr,
        indices: &[&Expression],
        span: Span,
    ) -> CompileResult<Expression> {
        let slot = self.symbolic_slot(name, indices, span)?;
        let constant = self.constant_array_index(&slot, name)?;
        let (values, _) = self.symbolic_array(name).expect("symbolic array");
        let element = |element: &ArrayLiteralElement| match element {
            ArrayLiteralElement::Value(value) => value.clone(),
            ArrayLiteralElement::Replication(_) => unreachable!("the elements are written out"),
        };
        if let Some(slot) = constant {
            return Ok(element(&values.elements[slot as usize]));
        }
        let mut elements = values.elements.iter().map(element).enumerate().rev();
        let (_, mut selected) = elements.next().expect("an array has an element");
        for (offset, value) in elements {
            selected = Expression::Conditional(ConditionalExpr {
                condition: Box::new(Self::binary_expr(
                    BinaryOp::Eq,
                    slot.clone(),
                    Self::number_expr(offset as f64, span),
                )),
                then_expr: Box::new(value),
                else_expr: Box::new(selected),
                span,
            });
        }
        Ok(selected)
    }

    /// An assignment to an array held in the frame, whole or to one element.
    /// Returns whether `assign` was one.
    pub(super) fn assign_symbolic_array(
        &mut self,
        assign: &AssignmentStmt,
        guard: Option<&Expression>,
    ) -> CompileResult<bool> {
        let name = assign.target_name();
        let Some((_, declared)) = self.symbolic_array(name) else {
            return Ok(false);
        };
        let declared = declared.clone();
        let mut written = match &assign.target {
            LValue::Variable { .. } => {
                let values = self.symbolic_assignment_values(name, &declared, &assign.value)?;
                let Expression::ArrayLiteral(list) =
                    self.symbolic_array_value(&declared, values, assign.span)?
                else {
                    unreachable!("an array's value is a list");
                };
                list.elements
            }
            LValue::ArrayAccess {
                index,
                additional_indices,
                span,
                ..
            } => {
                let indices: Vec<_> = std::iter::once(index.as_ref())
                    .chain(additional_indices)
                    .collect();
                let slot = self.symbolic_slot(name, &indices, *span)?;
                let constant = self.constant_array_index(&slot, name)?;
                let value = self.symbolic_element(declared.element, &assign.value)?;
                let (values, _) = self.symbolic_array(name).expect("symbolic array");
                let mut elements = values.elements.clone();
                for (offset, element) in elements.iter_mut().enumerate() {
                    let ArrayLiteralElement::Value(previous) = element else {
                        unreachable!("the elements are written out");
                    };
                    match constant {
                        Some(slot) if slot as usize == offset => *previous = value.clone(),
                        Some(_) => {}
                        None => {
                            *previous = Expression::Conditional(ConditionalExpr {
                                condition: Box::new(Self::binary_expr(
                                    BinaryOp::Eq,
                                    slot.clone(),
                                    Self::number_expr(offset as f64, *span),
                                )),
                                then_expr: Box::new(value.clone()),
                                else_expr: Box::new(previous.clone()),
                                span: *span,
                            });
                        }
                    }
                }
                elements
            }
        };
        let name = name.clone();
        let frame = self.subst_stack.last_mut().expect("function frame");
        let Some(Expression::ArrayLiteral(held)) = frame.get_mut(&name) else {
            unreachable!("a function's arrays live in its own frame");
        };
        if let Some(guard) = guard {
            for (written, held) in written.iter_mut().zip(&held.elements) {
                let (ArrayLiteralElement::Value(value), ArrayLiteralElement::Value(previous)) =
                    (written, held)
                else {
                    unreachable!("the elements are written out");
                };
                *value = Expression::Conditional(ConditionalExpr {
                    condition: Box::new(guard.clone()),
                    then_expr: Box::new(value.clone()),
                    else_expr: Box::new(previous.clone()),
                    span: assign.span,
                });
            }
        }
        held.elements = written;
        Ok(true)
    }

    /// A `for` loop in a function inlined as an expression runs its passes
    /// now, so its count must be a constant.
    pub(super) fn exec_function_for(
        &mut self,
        loop_: &ForStmt,
        guard: Option<&Expression>,
        variable_types: &HashMap<SmolStr, ValueType>,
    ) -> CompileResult<()> {
        let Some(&counter_type) = variable_types.get(&loop_.var) else {
            return Err(CompileError::Semantic(SemanticError::new(
                SemanticErrorKind::UndeclaredSymbol {
                    name: loop_.var.clone(),
                },
                loop_.span,
            )));
        };
        let sized = self.sized_for_loop(loop_, counter_type);
        let loop_ = sized.as_ref();
        let first =
            self.lower_expression_without_side_effects(&loop_.init, "analog function body")?;
        let mut value = self.constant_loop_assignment(&first, counter_type);
        let count = match value {
            Some(value)
                if *loop_.update.target_name() == loop_.var
                    && !function_effects::may_write_variable(
                        &loop_.body,
                        &loop_.var,
                        &self.user_functions,
                    ) =>
            {
                self.static_for_iteration_count(loop_, value, counter_type)?
            }
            _ => None,
        };
        let Some(count) = count else {
            return Err(symbolic_loop_error(loop_.span));
        };
        let span = loop_.span;
        let before = self
            .lookup_substitution(&loop_.var)
            .unwrap_or_else(|| Self::number_expr(0.0, span));
        let set = |this: &mut Self, value: Expression| {
            this.subst_stack
                .last_mut()
                .expect("function frame")
                .insert(loop_.var.clone(), value);
        };
        // The passes run only under the guard, so the counter is a constant
        // inside them whatever the guard is.
        for _ in 0..count {
            set(self, value.expect("counted pass").literal(span));
            self.exec_function_statement(&loop_.body, guard, variable_types)?;
            value = self.constant_loop_update(loop_, counter_type);
        }
        let last = value
            .ok_or_else(|| symbolic_loop_error(span))?
            .literal(span);
        let last = match guard {
            Some(guard) => Expression::Conditional(ConditionalExpr {
                condition: Box::new(guard.clone()),
                then_expr: Box::new(last),
                else_expr: Box::new(before),
                span,
            }),
            None => last,
        };
        set(self, last);
        Ok(())
    }

    /// [`Self::exec_function_for`] for `repeat`.
    pub(super) fn exec_function_repeat(
        &mut self,
        loop_: &RepeatStmt,
        guard: Option<&Expression>,
        variable_types: &HashMap<SmolStr, ValueType>,
    ) -> CompileResult<()> {
        let count =
            self.lower_expression_without_side_effects(&loop_.count, "analog function body")?;
        let count = match self.constant_loop_assignment(&count, ValueType::Integer) {
            Some(ConstantValue::Integer(count))
                if count <= crate::compile_stack::unroll_limit() as i64 =>
            {
                count
            }
            _ => return Err(symbolic_loop_error(loop_.span)),
        };
        for _ in 0..count {
            self.exec_function_statement(&loop_.body, guard, variable_types)?;
        }
        Ok(())
    }
}

pub(super) fn symbolic_loop_error(span: Span) -> CompileError {
    CompileError::Semantic(SemanticError::new(
        SemanticErrorKind::UnsupportedFeature(
            "A function that `$limit` or a parameter's value calls can loop only a number of \
             times fixed when the module compiles; use a `for` or `repeat` with a constant count."
                .into(),
        ),
        span,
    ))
}

/// The storage order of an array with these bounds.
pub(super) fn array_layout(
    name: &str,
    axes: &[(i64, i64)],
    span: Span,
) -> Result<UnpackedArrayLayout, SemanticError> {
    UnpackedArrayLayout::new(axes, max_array_elements()).map_err(|_| {
        let elements = axes.iter().fold(1_u128, |elements, (left, right)| {
            elements.saturating_mul(u128::from(left.abs_diff(*right)) + 1)
        });
        SemanticError::new(
            SemanticErrorKind::UnsupportedFeature(format!(
                "Array '{name}' has {elements} elements, more than this computer's memory holds"
            )),
            span,
        )
    })
}
