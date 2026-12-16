//! Fusion strategies: just the estimator maths.
//!
//! A [`StandardFusionStrategy`] owns `x` and `P`, propagates them through a
//! dynamics model and updates them with measurements. States are plain column
//! indexes. Labels, times, message types and composition are the fusion
//! plugin's job.
//!
//! There's no clock: `Phi` and `Qd` already include the interval, so nothing
//! catches propagating the same interval twice.
//!
//! The C functions return `void` or a nullable pointer, so over the ABI an
//! `Err` can only be logged.
//!
//! A rejected operation mustn't change the filter, so validate before writing.
//! Covariance writes also write the mirror, but nothing else checks `P` for
//! symmetry or definiteness.

use alloc::sync::Arc;

use crate::error::Result;
use crate::plugin::Plugin;
use crate::state_modeling::{DynamicsModel, FusionType, Matrix, MeasurementModel, Vector};

/// A run of adjacent filter states, such as one block's states in the joint
/// vector.
pub use pnt_primitives::estimation::StateRange;

/// Bayesian inference on a linearised discrete-time system with Gaussian
/// noise (`PntosStandardFusionStrategy`).
///
/// The engine relies on two indexing rules:
///
/// - `add_states` appends: the returned range starts at the
///   [`num_states`](Self::num_states) from just before the call.
/// - `remove_states` compacts: later states shift down by `count`, leaving no
///   gap.
///
/// Nothing else moves a state. A strategy that reorders internally must still
/// present the original order.
///
/// [`estimate`](Self::estimate) and [`covariance`](Self::covariance) return
/// owned copies that don't alias the filter.
pub trait StandardFusionStrategy: core::any::Any + Send + Sync {
    /// The number of states.
    fn num_states(&self) -> usize;

    /// Add `M` states with their initial estimate and covariance.
    ///
    /// `initial_estimate` is Mx1 and `initial_covariance` MxM.
    /// `cross_covariance` is NxM, N being the existing state count, with rows
    /// for existing states and columns for new ones. `None` means zero.
    ///
    /// Returns [`Error::Dimension`](crate::Error::Dimension) if the shapes
    /// don't line up or `initial_estimate` is empty.
    fn add_states(
        &self,
        initial_estimate: Vector,
        initial_covariance: Matrix,
        cross_covariance: Option<Matrix>,
    ) -> Result<StateRange>;

    /// Remove a run of states, shifting later states down. An empty range is
    /// a no-op.
    ///
    /// The range must end at or before `num_states`, otherwise
    /// [`Error::NotFound`](crate::Error::NotFound). (The header has `>=`,
    /// which would make the last block impossible to remove.)
    fn remove_states(&self, range: StateRange) -> Result<()>;

    /// A copy of the Nx1 estimate, or `None` if there are no states.
    fn estimate(&self) -> Option<Vector>;

    /// Overwrite part of the estimate starting at `first_index`, leaving `P`
    /// alone. Returns [`Error::Dimension`](crate::Error::Dimension), writing
    /// nothing, if it would run past the end.
    fn set_estimate_slice(&self, estimate: &Vector, first_index: usize) -> Result<()>;

    /// A copy of the NxN covariance, or `None` if there are no states.
    fn covariance(&self) -> Option<Matrix>;

    /// Overwrite the block whose top-left corner is `(first_row, first_col)`.
    /// Returns [`Error::Dimension`](crate::Error::Dimension), writing nothing,
    /// if it would run past the end.
    ///
    /// pntOS leaves the mirror region up to the caller. Every strategy here
    /// writes it too, since a factorised filter has no choice, and the ABI
    /// layer makes C strategies do the same. A caller that writes both halves
    /// won't notice (see Open-PNT/pntOS-C#2).
    fn set_covariance_block(
        &self,
        covariance: &Matrix,
        first_row: usize,
        first_col: usize,
    ) -> Result<()>;

    /// Overwrite one block's own covariance, on the diagonal at
    /// `(first_state, first_state)`, leaving its correlations alone.
    ///
    /// The C name is `set_covariance_slice`, but the Python API uses that
    /// name for the general case.
    fn set_covariance_diagonal_block(&self, covariance: &Matrix, first_state: usize) -> Result<()>;

    /// Propagate one step: `x` through [`DynamicsModel::propagate`] (the
    /// model's `g`), and `P <- Phi P Phi' + Qd` with `Phi` as `g`'s Jacobian.
    ///
    /// `Phi` and `Qd` must be NxN, where N is [`num_states`](Self::num_states)
    /// and not zero, otherwise [`Error::Dimension`](crate::Error::Dimension).
    ///
    /// (The header mentions "the H matrix in `dynamics_model`", which doesn't
    /// exist.)
    fn propagate(&self, dynamics: &DynamicsModel) -> Result<()>;

    /// Apply a measurement update at the current time. The engine has to
    /// propagate to the measurement time first.
    ///
    /// `H` is mxN, `z` mx1 and `R` mxm, where N is
    /// [`num_states`](Self::num_states) and not zero, otherwise
    /// [`Error::Dimension`](crate::Error::Dimension).
    ///
    /// The innovation is `z - h(x)` from [`MeasurementModel::predict`]. `H` is
    /// only used for the gain and covariance update.
    ///
    /// (The header mentions "the Phi matrix in `measurement_model`". It means
    /// `H`.)
    fn update(&self, measurement: &MeasurementModel) -> Result<()>;

    /// An independent deep copy. Returning a clone of the same `Arc` would
    /// type-check, but then the engine's `peek_ahead` would change the real
    /// filter.
    fn clone_strategy(&self) -> Arc<dyn StandardFusionStrategy>;
}

/// Creates filters. The strategy is "a low level computational engine". The
/// fusion plugin does the bookkeeping.
pub trait FusionStrategyPlugin: Plugin {
    /// Whether this plugin can create `fusion_type`. Must be `false` for
    /// [`FusionType::Unrecognized`].
    fn supports(&self, fusion_type: FusionType) -> bool;

    /// Create a new, empty, independent filter. Returns
    /// [`Error::Unsupported`](crate::Error::Unsupported) exactly when
    /// [`supports`](Self::supports) is `false`. Only the standard model exists
    /// in the headers.
    fn new_fusion_strategy(
        &self,
        fusion_type: FusionType,
    ) -> Result<Arc<dyn StandardFusionStrategy>>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_range_is_half_open() {
        let r = StateRange::new(6, 3);
        assert_eq!(r.first(), 6);
        assert_eq!(r.count(), 3);
        assert_eq!(r.end(), 9);
        assert!(!r.is_empty());
    }

    #[test]
    fn an_empty_range_names_nothing() {
        let r = StateRange::new(4, 0);
        assert!(r.is_empty());
        assert_eq!(r.end(), r.first());
    }
}
