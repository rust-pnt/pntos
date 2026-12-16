//! Fusion engines, which own the layout of the joint state vector.
//!
//! An engine only maps state block labels to columns. `x`, `P`, propagation
//! and updates are all in the [`StandardFusionStrategy`] the caller provides.
//!
//! `fusion.h` warns that until an engine has a strategy, "all other methods
//! are unsafe to be called". So [`FusionPlugin::new_fusion_engine`] returns a
//! [`NewFusionEngine`], and you can't get an `Arc<dyn StandardFusionEngine>`
//! without a strategy.
//!
//! [`StandardFusionEngine::propagate`] and [`StandardFusionEngine::update`]
//! call into blocks and processors, which can call back into the engine.
//! That's why every method takes `&self`. **Don't hold a lock across a call
//! that can re-enter.**

use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;

use aspn::TypeTimestamp;

use crate::error::Result;
use crate::fusion_strategy::StandardFusionStrategy;
use crate::message::PntosMessage;
use crate::plugin::Plugin;
use crate::state_modeling::{
    EstimateWithCovariance, FusionType, Matrix, MeasurementProcessor, StateBlock,
    StateEstimateSource, Vector, VirtualStateBlock,
};

/// Correlations between a new block and blocks already in the filter.
///
/// Each matrix has a row per state of the existing block and a column per
/// state of the new one. [`StandardFusionEngine::add_state_block`] returns
/// [`crate::Error::NotFound`] for an entry naming a block that isn't there.
#[derive(Debug, Clone, Default)]
pub struct CrossCovariances {
    entries: Vec<(String, Matrix)>,
}

impl CrossCovariances {
    /// No correlations.
    pub fn new() -> Self {
        Self::default()
    }

    /// Correlate the new block with `existing_block_label`.
    ///
    /// `rows_existing_cols_new` has a row per state of the existing block and
    /// a column per state of the new one. Adding the same block twice
    /// replaces the matrix.
    pub fn against(
        mut self,
        existing_block_label: impl Into<String>,
        rows_existing_cols_new: Matrix,
    ) -> Self {
        let label = existing_block_label.into();
        match self.entries.iter_mut().find(|(l, _)| *l == label) {
            Some(entry) => entry.1 = rows_existing_cols_new,
            None => self.entries.push((label, rows_existing_cols_new)),
        }
        self
    }

    /// Each correlated block's label and matrix.
    pub fn iter(&self) -> impl Iterator<Item = (&str, &Matrix)> {
        self.entries.iter().map(|(l, m)| (l.as_str(), m))
    }

    /// The number of correlated blocks.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether no block is correlated.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// Whether an update changed the filter.
///
/// [`MeasurementOutcome::Declined`] is a normal result. An `Err` from
/// [`StandardFusionEngine::update`] means the call itself was wrong.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MeasurementOutcome {
    /// The filter used the measurement.
    Applied,
    /// A processor rejected the measurement, and the filter did not change.
    Declined,
}

/// A fusion engine for pntOS's standard model: jointly Gaussian states,
/// additive white Gaussian noise, discrete time.
///
/// `generate_x_and_p` from the C engine is [`StateEstimateSource::generate`]
/// here.
///
/// Nothing here exposes column indexes. A processor writes its Jacobian
/// against its own state block labels and the engine maps the columns.
///
/// Implementations need their own interior mutability, and mustn't hold a
/// lock while calling into a block, processor or strategy.
pub trait StandardFusionEngine: StateEstimateSource {
    /// The time of the estimate. Propagation can be lazy, so this doesn't mean
    /// the estimate has actually been computed for it.
    fn time(&self) -> TypeTimestamp;

    /// Set the filter time without propagating.
    ///
    /// Only for setting the epoch before any blocks or measurements. Moving
    /// forward skips the interval's process noise. Moving back makes the next
    /// propagation interval negative, which blocks reject.
    fn set_time(&self, time: TypeTimestamp) -> Result<()>;

    /// The strategy doing the maths. Other methods are unsafe to call while
    /// this is `None`.
    fn strategy(&self) -> Option<Arc<dyn StandardFusionStrategy>>;

    /// Set the strategy. Prefer [`FusionEngineBuilder::with_strategy`].
    ///
    /// On a running engine the new strategy starts empty, so the
    /// implementation must copy `x` and `P` across.
    fn set_strategy(&self, strategy: Arc<dyn StandardFusionStrategy>) -> Result<()>;

    /// Total states across all [`StateBlock`]s. [`VirtualStateBlock`]s don't
    /// add any.
    fn num_states(&self) -> usize;

    /// Labels of all [`StateBlock`]s, in no particular order. Don't derive
    /// column offsets from it.
    fn state_block_labels(&self) -> Vec<String>;

    /// Whether there's a concrete [`StateBlock`] with this label. The getters
    /// and [`StateEstimateSource::generate`] also accept virtual blocks. See
    /// [`StandardFusionEngine::resolves`].
    fn has_block(&self, label: &str) -> bool;

    /// Add a block, growing the state vector by its width.
    ///
    /// `initial` is Nx1 with an NxN covariance, N being the block's state
    /// count. `None` for `cross_covariances` means zero correlation, which is
    /// wrong for a block being re-added after removal. See
    /// [`CrossCovariances`] for the orientation.
    ///
    /// Return [`crate::Error::Unsupported`] if `initial` is an attitude
    /// quaternion: the headers don't specify whether that's four states or three
    /// tilt errors.
    fn add_state_block(
        &self,
        block: Arc<dyn StateBlock>,
        initial: EstimateWithCovariance,
        cross_covariances: Option<CrossCovariances>,
    ) -> Result<()>;

    /// Remove a block, shrinking the state vector by its width.
    ///
    /// Later blocks shift down, so the engine must re-index them. Nothing
    /// checks whether anything still depends on the block.
    fn remove_state_block(&self, label: &str) -> Result<()>;

    /// A copy of the block's current estimate, or `None` if nothing has this
    /// label. Works for a [`VirtualStateBlock`]'s target too, in its
    /// representation.
    fn state_block_estimate(&self, label: &str) -> Option<Vector>;

    /// A copy of the block's current covariance. Like the estimate, works for
    /// virtual block targets.
    fn state_block_covariance(&self, label: &str) -> Option<Matrix>;

    /// Rows are `label1`'s states, columns are `label2`'s.
    fn state_block_cross_covariance(&self, label1: &str, label2: &str) -> Option<Matrix>;

    /// Overwrite a block's estimate, leaving `P` alone. Concrete blocks only.
    /// The header discourages this "if other options are available".
    fn set_state_block_estimate(&self, label: &str, estimate: Vector) -> Result<()>;

    /// Overwrite a block's own covariance, leaving its correlations alone.
    /// Concrete blocks only, and discouraged like
    /// [`StandardFusionEngine::set_state_block_estimate`].
    fn set_state_block_covariance(&self, label: &str, covariance: Matrix) -> Result<()>;

    /// Overwrite the correlation between two blocks. Rows are `label1`'s
    /// states, columns are `label2`'s. Implementations also write the
    /// transpose.
    fn set_state_block_cross_covariance(
        &self,
        label1: &str,
        label2: &str,
        covariance: Matrix,
    ) -> Result<()>;

    /// Target labels of all [`VirtualStateBlock`]s. A label being here doesn't
    /// mean its source exists. Check
    /// [`StandardFusionEngine::has_virtual_state_block`].
    fn virtual_state_block_target_labels(&self) -> Vec<String>;

    /// Whether the virtual block with this target can produce an estimate,
    /// i.e. its chain of sources (which can include other virtual blocks)
    /// ends at a concrete block in the engine.
    fn has_virtual_state_block(&self, target_label: &str) -> bool;

    /// Add a virtual state block under its target label.
    ///
    /// It adds no states. The getters and [`StateEstimateSource::generate`]
    /// then accept the target label and return the source's states in the
    /// virtual block's representation. The source can be added later.
    fn add_virtual_state_block(&self, block: Arc<dyn VirtualStateBlock>) -> Result<()>;

    /// Remove a virtual state block by target label. Processors and other
    /// virtual blocks that used it no longer resolve it.
    fn remove_virtual_state_block(&self, target_label: &str) -> Result<()>;

    /// The labels of the measurement processors.
    fn measurement_processor_labels(&self) -> Vec<String>;

    /// Whether the engine has a processor with this label.
    fn has_processor(&self, label: &str) -> bool;

    /// Add a processor for [`StandardFusionEngine::update`] to use by label.
    /// Its blocks can be added later. They're resolved on each update.
    fn add_measurement_processor(&self, processor: Arc<dyn MeasurementProcessor>) -> Result<()>;

    /// Remove the processor with this label.
    fn remove_measurement_processor(&self, label: &str) -> Result<()>;

    /// Move the filter forward to `time`.
    ///
    /// This can be lazy, so a block's dynamics error might only show up in a
    /// later getter. Propagating backwards isn't possible.
    fn propagate(&self, time: TypeTimestamp) -> Result<()>;

    /// The joint state transition over the interval ending at `time`, if the
    /// engine keeps it.
    ///
    /// **An extension to `fusion.h`** (`get_retained_transition` in C).
    /// Smoothers need this matrix, and otherwise would have to rebuild it from
    /// blocks they assembled themselves, ruling out state models they didn't.
    /// `None` means smoothing is unavailable.
    fn retained_transition(&self, _time: TypeTimestamp) -> Option<Matrix> {
        None
    }

    /// Run a measurement through a processor and apply the update,
    /// propagating to the measurement's time first if needed.
    fn update(
        &self,
        processor_label: &str,
        message: Arc<PntosMessage>,
    ) -> Result<MeasurementOutcome>;

    /// What the estimate and covariance of `block_labels` would be at `time`,
    /// without changing the filter. Blocks are stacked in label order.
    ///
    /// `time` must not be before the filter time, every label must be a block
    /// in the engine, and there must be at least one.
    ///
    /// Implementations propagate a deep clone. A shallow one would share the
    /// strategy and change the real filter.
    fn peek_ahead(
        &self,
        time: TypeTimestamp,
        block_labels: &[&str],
    ) -> Result<EstimateWithCovariance>;

    /// Give auxiliary messages to a state block. These are things like lever
    /// arms, calibrations or base station positions that pntOS doesn't
    /// interpret. Returns [`crate::Error::NotFound`] for an unknown label.
    fn give_state_block_aux_data(&self, label: &str, aux: &[Arc<PntosMessage>]) -> Result<()>;

    /// Like [`StandardFusionEngine::give_state_block_aux_data`], for a
    /// measurement processor.
    fn give_measurement_processor_aux_data(
        &self,
        label: &str,
        aux: &[Arc<PntosMessage>],
    ) -> Result<()>;

    /// Like [`StandardFusionEngine::give_state_block_aux_data`], for a virtual
    /// state block, addressed by its target label.
    fn give_virtual_state_block_aux_data(
        &self,
        target_label: &str,
        aux: &[Arc<PntosMessage>],
    ) -> Result<()>;

    /// A deep copy, including all blocks, processors, virtual blocks and the
    /// strategy. (The header's list leaves out virtual blocks. Copy them
    /// anyway.)
    fn clone_engine(&self) -> Arc<dyn StandardFusionEngine>;

    /// Whether `label` is a concrete block or a virtual block whose sources
    /// resolve. The getters, [`StateEstimateSource::generate`] and processor
    /// state block labels accept any such label. [`StandardFusionEngine::peek_ahead`]
    /// only accepts concrete blocks.
    fn resolves(&self, label: &str) -> bool {
        self.has_block(label) || self.has_virtual_state_block(label)
    }
}

/// A newly created engine, which may still need a strategy.
pub enum NewFusionEngine {
    /// Ready to use, with its own strategy.
    Ready(Arc<dyn StandardFusionEngine>),
    /// The engine needs a strategy before a caller can use it.
    NeedsStrategy(FusionEngineBuilder),
}

/// An engine without a strategy. Call [`FusionEngineBuilder::with_strategy`]
/// to get a usable one.
pub struct FusionEngineBuilder {
    engine: Arc<dyn StandardFusionEngine>,
}

impl FusionEngineBuilder {
    /// Wrap an engine with no strategy.
    pub fn new(engine: Arc<dyn StandardFusionEngine>) -> Self {
        Self { engine }
    }

    /// Give the engine a strategy and return it ready to use.
    pub fn with_strategy(
        self,
        strategy: Arc<dyn StandardFusionStrategy>,
    ) -> Result<Arc<dyn StandardFusionEngine>> {
        self.engine.set_strategy(strategy)?;
        Ok(self.engine)
    }

    /// The engine, still without a strategy. Only for `pntos-abi`, which has to
    /// pass it to C like that. Use [`with_strategy`](Self::with_strategy)
    /// instead.
    pub fn into_engine(self) -> Arc<dyn StandardFusionEngine> {
        self.engine
    }
}

/// Creates fusion engines, which handle state layout and measurement routing.
/// The maths is done by a fusion *strategy*.
pub trait FusionPlugin: Plugin {
    /// Whether this plugin can create an engine for `fusion_type`.
    fn supports(&self, fusion_type: FusionType) -> bool;

    /// Create an engine. Only [`FusionType::Standard`] exists in the headers;
    /// the others return [`crate::Error::Unsupported`].
    fn new_fusion_engine(&self, fusion_type: FusionType) -> Result<NewFusionEngine>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cross_covariances_keep_the_order_they_were_built_in() {
        let cc = CrossCovariances::new()
            .against("pinson", Matrix::from_element(15, 2, 1.0))
            .against("clock", Matrix::from_element(2, 2, 2.0));

        assert_eq!(cc.len(), 2);
        let labels: Vec<&str> = cc.iter().map(|(l, _)| l).collect();
        assert_eq!(labels, ["pinson", "clock"]);
    }

    #[test]
    fn rows_are_the_existing_block_and_columns_are_the_new_one() {
        let cc = CrossCovariances::new().against("pinson", Matrix::zeros(15, 2));
        let (_, m) = cc.iter().next().unwrap();
        assert_eq!(m.nrows(), 15);
        assert_eq!(m.ncols(), 2);
    }

    #[test]
    fn naming_a_block_twice_replaces_rather_than_duplicating() {
        let cc = CrossCovariances::new()
            .against("clock", Matrix::from_element(2, 2, 1.0))
            .against("clock", Matrix::from_element(2, 2, 9.0));

        assert_eq!(cc.len(), 1);
        let (label, m) = cc.iter().next().unwrap();
        assert_eq!(label, "clock");
        assert_eq!(m[(0, 0)], 9.0);
    }

    #[test]
    fn no_correlations_is_the_same_statement_as_none() {
        assert!(CrossCovariances::new().is_empty());
        assert!(CrossCovariances::default().is_empty());
    }
}
