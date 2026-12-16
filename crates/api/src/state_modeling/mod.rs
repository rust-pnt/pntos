//! State modelling: state blocks, measurement processors and virtual state
//! blocks.
//!
//! [`StateBlock`], [`MeasurementProcessor`] and [`VirtualStateBlock`] are the
//! object-safe traits that cross the ABI. `state_modeling.h` requires a
//! processor's model to match the states of the blocks it lists, but the C
//! ABI doesn't check that.
//!
//! The headers don't specify where to linearise, so this API does:
//!
//! - [`StateBlock::generate_dynamics`] sees the state at `time_from`, before
//!   propagating.
//! - [`MeasurementProcessor::generate_model`] sees the state propagated to the
//!   measurement time, before the update (confirmed in Open-PNT/pntOS-C#3).
//!
//! `PntosMatrix` is row-major and nalgebra is column-major. Always convert
//! with [`matrix_from_row_major`] and [`matrix_to_row_major`].

mod block;
mod estimate;
mod model;
mod numeric;

#[cfg(test)]
mod tests;

pub use block::{
    MeasurementProcessor, StateBlock, StateModelProvider, StateModelingPlugin, VirtualStateBlock,
};
pub use estimate::{EstimateWithCovariance, EwcKind, FusionType, StateEstimateSource};
pub use model::{DynamicsModel, MeasurementModel};
pub use numeric::{
    Matrix, MatrixView, MatrixViewMut, Vector, VectorView, matrix_from_row_major,
    matrix_to_row_major,
};
