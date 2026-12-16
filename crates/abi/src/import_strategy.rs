//! Wrapping a C fusion strategy as a [`StandardFusionStrategy`].
//!
//! Most C functions return `void`, so they return `Ok` here. `add_states`
//! compares the state count before and after to catch failures, and the
//! getters' NULL for an empty filter becomes `None`.

use alloc::string::String;
use alloc::sync::Arc;

use pntos_api::fusion_strategy::{StandardFusionStrategy, StateRange};
use pntos_api::state_modeling::{DynamicsModel, Matrix, MeasurementModel, Vector};
use pntos_api::{Error, Result};

use crate::matrix::{export_matrix, export_vector, import_matrix, import_vector};
use crate::memory::ForeignRef;
use crate::model::{export_dynamics, export_measurement};
use crate::sys;

/// A C fusion strategy.
pub struct ForeignStrategy {
    strategy: ForeignRef<sys::PntosStandardFusionStrategy>,
}

impl crate::memory::Wraps<sys::PntosStandardFusionStrategy> for ForeignStrategy {
    fn wrapped(&self) -> &ForeignRef<sys::PntosStandardFusionStrategy> {
        &self.strategy
    }
}

impl ForeignStrategy {
    /// Wrap a C fusion strategy.
    pub fn new(strategy: ForeignRef<sys::PntosStandardFusionStrategy>) -> Self {
        Self { strategy }
    }
}

impl StandardFusionStrategy for ForeignStrategy {
    fn num_states(&self) -> usize {
        self.strategy.get_num_states().unwrap_or(0)
    }

    fn add_states(
        &self,
        initial_estimate: Vector,
        initial_covariance: Matrix,
        cross_covariance: Option<Matrix>,
    ) -> Result<StateRange> {
        let count = initial_estimate.len();
        if count == 0 {
            return Err(Error::Dimension(String::from(
                "a state block must have at least one state",
            )));
        }
        let before = self.num_states();
        let first = self.strategy.add_states(
            export_vector(&initial_estimate),
            export_matrix(&initial_covariance),
            cross_covariance.as_ref().map(export_matrix),
        )?;
        // C can't report errors, so check the count changed by the right amount.
        let after = self.num_states();
        if after != before + count {
            return Err(Error::Other(alloc::format!(
                "the strategy got {count} more states and has {after}, and not {}",
                before + count
            )));
        }
        Ok(StateRange::new(first, count))
    }

    fn remove_states(&self, range: StateRange) -> Result<()> {
        if range.is_empty() {
            return Ok(());
        }
        Ok(self.strategy.remove_states(range.first(), range.count())?)
    }

    fn estimate(&self) -> Option<Vector> {
        // NULL means no states.
        import_vector(&self.strategy.get_estimate().ok()??).ok()
    }

    fn set_estimate_slice(&self, estimate: &Vector, first_index: usize) -> Result<()> {
        Ok(self
            .strategy
            .set_estimate_slice(export_vector(estimate), first_index)?)
    }

    fn covariance(&self) -> Option<Matrix> {
        import_matrix(&self.strategy.get_covariance().ok()??).ok()
    }

    /// Writes the transpose first, since unlike the trait C doesn't write the
    /// mirror. Same order as `write_mirrored_block`.
    fn set_covariance_block(
        &self,
        covariance: &Matrix,
        first_row: usize,
        first_col: usize,
    ) -> Result<()> {
        if first_row != first_col {
            self.strategy.set_covariance_block(
                export_matrix(&covariance.transpose()),
                first_col,
                first_row,
            )?;
        }
        Ok(self
            .strategy
            .set_covariance_block(export_matrix(covariance), first_row, first_col)?)
    }

    fn set_covariance_diagonal_block(&self, covariance: &Matrix, first_state: usize) -> Result<()> {
        Ok(self
            .strategy
            .set_covariance_slice(export_matrix(covariance), first_state)?)
    }

    fn propagate(&self, dynamics: &DynamicsModel) -> Result<()> {
        Ok(self.strategy.propagate(export_dynamics(dynamics))?)
    }

    fn update(&self, measurement: &MeasurementModel) -> Result<()> {
        Ok(self.strategy.update(export_measurement(measurement))?)
    }

    fn clone_strategy(&self) -> Arc<dyn StandardFusionStrategy> {
        match self.strategy.deep_clone() {
            Ok(Some(clone)) => Arc::new(Self::new(clone)),
            // The trait can't return an error, and an empty filter mustn't
            // pass for the real one.
            _ => Arc::new(Unclonable),
        }
    }
}

/// What a failed clone returns: no states, and every change fails.
struct Unclonable;

impl StandardFusionStrategy for Unclonable {
    fn num_states(&self) -> usize {
        0
    }
    fn add_states(&self, _: Vector, _: Matrix, _: Option<Matrix>) -> Result<StateRange> {
        Err(declined())
    }
    fn remove_states(&self, _: StateRange) -> Result<()> {
        Err(declined())
    }
    fn estimate(&self) -> Option<Vector> {
        None
    }
    fn set_estimate_slice(&self, _: &Vector, _: usize) -> Result<()> {
        Err(declined())
    }
    fn covariance(&self) -> Option<Matrix> {
        None
    }
    fn set_covariance_block(&self, _: &Matrix, _: usize, _: usize) -> Result<()> {
        Err(declined())
    }
    fn set_covariance_diagonal_block(&self, _: &Matrix, _: usize) -> Result<()> {
        Err(declined())
    }
    fn propagate(&self, _: &DynamicsModel) -> Result<()> {
        Err(declined())
    }
    fn update(&self, _: &MeasurementModel) -> Result<()> {
        Err(declined())
    }
    fn clone_strategy(&self) -> Arc<dyn StandardFusionStrategy> {
        Arc::new(Unclonable)
    }
}

fn declined() -> Error {
    Error::Unsupported(String::from("the C fusion strategy declined a clone"))
}
