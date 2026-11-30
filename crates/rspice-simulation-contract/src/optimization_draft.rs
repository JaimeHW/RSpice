//! What an optimization search aims for and how it searches: the goal of
//! its objective and the engine's algorithm.

/// Optimization objective strategy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OptimizationGoalMode {
    /// Minimize objective value.
    Minimize,
    /// Maximize objective value.
    Maximize,
    /// Reach a specific objective value.
    Target,
}

/// Optimization algorithm choice.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OptimizationAlgorithmMode {
    /// Gradient descent with line search.
    GradientDescent,
    /// Pattern search (direct search).
    PatternSearch,
    /// Simulated annealing.
    SimulatedAnnealing,
}
