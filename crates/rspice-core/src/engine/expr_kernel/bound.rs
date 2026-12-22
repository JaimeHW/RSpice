//! Compiled kernels bound to one expression's literals, kept across
//! analyses.
//!
//! An analysis specializes a time expression again on every run, and a
//! circuit binds its sources again on every build, so a kernel compiled on
//! its first call would be lowered again each time to find a shape already
//! compiled. The expression itself finds it here instead.

use super::instance::InstalledKernel;
use super::lower::Entries;
use crate::config::ExpressionDialect;
use crate::expr::{CompiledExpr, Expr, Instruction, LogarithmDomain};
use crate::resource::{BoundedCache, estimated_cache_entry_bytes};
use std::mem::Discriminant;
use std::sync::{Arc, LazyLock, Mutex, MutexGuard};

/// What an expression's kernel is asked for.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct Binding {
    pub(super) dialect: ExpressionDialect,
    pub(super) domain: LogarithmDomain,
    pub(super) entries: Entries,
    /// The derivatives a Taylor kernel among `entries` computes through.
    pub(super) taylor_order: usize,
    /// Whether the kernel compiles its rounding bound when first asked.
    pub(super) rounding: bool,
    /// The shared cache budget the kernel and its companions compile within.
    pub(super) cache_bytes: usize,
}

/// Everything a bound kernel is lowered from.
#[derive(Clone, PartialEq, Eq, Hash)]
pub(super) struct BoundKey {
    program: Box<[(Discriminant<Instruction>, u64)]>,
    source: Box<[(Discriminant<Expr>, u64)]>,
    /// The constants `smallsig()` compiled to.
    small_signal: Box<[usize]>,
    /// The node, branch and `sdt` places of the program.
    places: [usize; 3],
    binding: Binding,
}

/// Every bound kernel the shared cache budget keeps, oldest first out.
static KERNELS: LazyLock<Mutex<BoundedCache<BoundKey, Arc<InstalledKernel>>>> =
    LazyLock::new(Default::default);

fn kernels() -> MutexGuard<'static, BoundedCache<BoundKey, Arc<InstalledKernel>>> {
    KERNELS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

impl BoundKey {
    /// The key of the kernel `binding` asks of `program`, or `None` for one
    /// with a lookup table, whose points weigh more than lowering it does.
    pub(super) fn of(program: &CompiledExpr, binding: Binding) -> Option<Self> {
        if !program.lookup_tables.is_empty() {
            return None;
        }
        let mut source = Vec::new();
        push_tree(program, program.source()?, &mut source)?;
        let places = |map: &std::collections::HashMap<String, usize>| {
            map.values().map(|index| index + 1).max().unwrap_or(0)
        };
        Some(Self {
            program: program.instructions.iter().map(instruction).collect(),
            source: source.into(),
            small_signal: program.small_signal_constants.as_slice().into(),
            places: [
                places(&program.node_map),
                places(&program.branch_map),
                program.sdt_count,
            ],
            binding,
        })
    }

    pub(super) fn find(&self) -> Option<Arc<InstalledKernel>> {
        kernels().get_cloned(self)
    }

    /// Keep `kernel` under this key, or answer the one another worker kept.
    pub(super) fn keep(self, kernel: InstalledKernel) -> Arc<InstalledKernel> {
        let shape = &kernel.shape;
        let bytes = estimated_cache_entry_bytes::<Self, Arc<InstalledKernel>>(
            std::mem::size_of_val(&*self.program)
                + std::mem::size_of_val(&*self.source)
                + std::mem::size_of_val(&*self.small_signal),
            // The kernel holds its shape, and so its share of the shape's
            // image, whether or not the cache of shapes still does.
            std::mem::size_of::<InstalledKernel>()
                + std::mem::size_of_val(&*kernel.pool)
                + shape.kernels.code_bytes() / shape.kernels.len().max(1),
        );
        let limit = self.binding.cache_bytes;
        kernels().insert_or_get(self, Arc::new(kernel), bytes, limit)
    }
}

/// `instruction`, its literal by its bits.
fn instruction(instruction: &Instruction) -> (Discriminant<Instruction>, u64) {
    use Instruction::{
        Abs, Acos, Acosh, Add, And, Asin, Asinh, Atan, Atan2, Atanh, Ceil, Cos, Cosh, Div, Dup, Eq,
        Eq0, Exp, Floor, FunctionPow, Ge, Ge0, Gt, Gt0, HspiceSign, IfElse, Le, Le0, Limit, Ln,
        LoadCurrent, LoadVoltage, Log, Log10, LookupTable, Lt, Lt0, Max, Min, Mod, Mul, Ne, Ne0,
        Neg, Not, Or, Pow, PushConst, PushFreq, PushGmin, PushTemperature, PushThermalVoltage,
        PushTime, Pwl, Pwr, Pwrs, Round, Sdt, SeededRandom, Sign, Sin, Sinh, SpiceExp, SpicePulse,
        SpiceSffm, SpiceSin, Sqr, Sqrt, Stp, Sub, Table, Tan, Tanh, Trunc, U2, Uramp, Ustep,
    };
    let operand = match instruction {
        PushConst(value) => value.to_bits(),
        LoadVoltage(index) | LoadCurrent(index) | LookupTable(index) | Sdt(index) => *index as u64,
        Min(count) | Max(count) | Limit(count) | Table(count) | Pwl(count) | SpicePulse(count)
        | SpiceSin(count) | SpiceExp(count) | SpiceSffm(count) => *count as u64,
        SeededRandom(function, count) => (*function as u64) << 32 | *count as u64,
        PushTime | Dup | PushFreq | PushTemperature | PushThermalVoltage | PushGmin | Add | Sub
        | Mul | Div | Pow | FunctionPow | Lt | Le | Gt | Ge | Eq | Ne | And | Or | Neg | Not
        | Abs | Sqrt | Exp | Log | Ln | Log10 | Sin | Cos | Tan | Asin | Acos | Atan | Atan2
        | Sinh | Cosh | Tanh | Asinh | Acosh | Atanh | Trunc | Floor | Ceil | Round | Sqr | Pwr
        | Pwrs | Sign | HspiceSign | Uramp | Stp | Ustep | U2 | Eq0 | Ne0 | Gt0 | Lt0 | Ge0
        | Le0 | Mod | IfElse => 0,
    };
    (std::mem::discriminant(instruction), operand)
}

/// `expr` in prefix order, its literals by their bits and its nodes and
/// branches by their places in `program`: the names are not in the kernel.
fn push_tree(
    program: &CompiledExpr,
    expr: &Expr,
    tree: &mut Vec<(Discriminant<Expr>, u64)>,
) -> Option<()> {
    let operand = match expr {
        Expr::Const(value) => value.to_bits(),
        Expr::NodeVoltage(name) => *program.node_map.get(name)? as u64,
        Expr::BranchCurrent(name) => *program.branch_map.get(name)? as u64,
        Expr::Binary { op, .. } => *op as u64,
        Expr::Unary { op, .. } => *op as u64,
        Expr::Function { func, args } => (*func as u64) << 32 | args.len() as u64,
        Expr::Time | Expr::Frequency | Expr::Temperature | Expr::ThermalVoltage | Expr::Gmin => 0,
        Expr::StringLiteral(_) | Expr::LookupTable { .. } => return None,
    };
    tree.push((std::mem::discriminant(expr), operand));
    match expr {
        Expr::Binary { left, right, .. } => {
            push_tree(program, left, tree)?;
            push_tree(program, right, tree)
        }
        Expr::Unary { operand, .. } => push_tree(program, operand, tree),
        Expr::Function { args, .. } => args
            .iter()
            .try_for_each(|arg| push_tree(program, arg, tree)),
        _ => Some(()),
    }
}
