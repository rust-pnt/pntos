//! Wrapping a C fusion engine as a [`StandardFusionEngine`].
//!
//! Many C functions return `void`, so they always return `Ok` here. Check the
//! state count, labels or getters to see what happened. In particular,
//! `update` can't tell a rejected measurement from an accepted one.

use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;

use aspn::TypeTimestamp;
use pntos_api::fusion::{CrossCovariances, MeasurementOutcome, StandardFusionEngine};
use pntos_api::fusion_strategy::StandardFusionStrategy;
use pntos_api::state_modeling::{
    EstimateWithCovariance, Matrix, MeasurementProcessor, StateBlock, StateEstimateSource, Vector,
    VirtualStateBlock,
};
use pntos_api::{Error, PntosMessage, Result};

use crate::BridgeError;
use crate::containers;
use crate::import::read_string_array;
use crate::matrix::{
    export_estimate, export_matrix, export_vector, import_estimate, import_matrix, import_vector,
};
use crate::memory::ForeignRef;
use crate::message::{export_message, export_message_array};
use crate::sys;

/// A C fusion engine.
pub struct ForeignEngine {
    engine: ForeignRef<sys::PntosStandardFusionEngine>,
}

impl crate::memory::Wraps<sys::PntosStandardFusionEngine> for ForeignEngine {
    fn wrapped(&self) -> &ForeignRef<sys::PntosStandardFusionEngine> {
        &self.engine
    }
}

/// A C fusion engine as a [`StandardFusionEngine`]. One that
/// [`crate::export_fusion_engine`] made comes back as the Rust engine it was.
pub fn import_engine(
    engine: ForeignRef<sys::PntosStandardFusionEngine>,
) -> Arc<dyn StandardFusionEngine> {
    match engine.exported::<(
        crate::bound::Bound<dyn StandardFusionEngine>,
        crate::vtables::StandardFusionEngineFields,
    )>() {
        Some((bound, _)) => Arc::clone(&bound.value),
        None => Arc::new(ForeignEngine::new(engine)),
    }
}

impl ForeignEngine {
    /// Wrap a C fusion engine.
    pub fn new(engine: ForeignRef<sys::PntosStandardFusionEngine>) -> Self {
        Self { engine }
    }

    /// A returned label list, or nothing on error.
    fn labels(
        list: core::result::Result<Option<ForeignRef<sys::PntosStringArray>>, BridgeError>,
    ) -> Vec<String> {
        match list {
            Ok(Some(list)) => read_string_array(&list),
            _ => Vec::new(),
        }
    }

    fn aux(
        &self,
        give: impl FnOnce(ForeignRef<sys::PntosMessageArray>) -> core::result::Result<(), BridgeError>,
        aux: &[Arc<PntosMessage>],
    ) -> Result<()> {
        Ok(give(export_message_array(
            aux.iter().map(|m| Some(m.as_ref())),
        )?)?)
    }
}

/// The engine as an estimate source, via C's `generate_x_and_p`.
impl StateEstimateSource for ForeignEngine {
    fn generate(&self, block_labels: &[&str]) -> Result<EstimateWithCovariance> {
        let labels: Vec<Option<&str>> = block_labels.iter().copied().map(Some).collect();
        let ewc = self
            .engine
            .generate_x_and_p(Some(&labels))?
            .ok_or_else(|| {
                Error::NotFound(String::from(
                    "the engine has none of the blocks, or got no labels",
                ))
            })?;
        import_estimate(&ewc)
    }
}

impl StandardFusionEngine for ForeignEngine {
    fn time(&self) -> TypeTimestamp {
        TypeTimestamp {
            elapsed_nsec: self.engine.get_time().map_or(0, |t| t.elapsed_nsec),
        }
    }

    fn set_time(&self, time: TypeTimestamp) -> Result<()> {
        Ok(self.engine.set_time(to_time(time))?)
    }

    fn strategy(&self) -> Option<Arc<dyn StandardFusionStrategy>> {
        // NULL means no strategy yet.
        let strategy = self.engine.get_strategy().ok()??;
        Some(Arc::new(crate::ForeignStrategy::new(strategy)))
    }

    fn set_strategy(&self, strategy: Arc<dyn StandardFusionStrategy>) -> Result<()> {
        Ok(self
            .engine
            .set_strategy(crate::export_fusion_strategy(strategy, None))?)
    }

    fn num_states(&self) -> usize {
        self.engine.get_num_states().unwrap_or(0)
    }

    fn state_block_labels(&self) -> Vec<String> {
        Self::labels(self.engine.get_state_block_labels())
    }

    fn has_block(&self, label: &str) -> bool {
        self.engine.has_block(label).unwrap_or(false)
    }

    fn add_state_block(
        &self,
        block: Arc<dyn StateBlock>,
        initial: EstimateWithCovariance,
        cross: Option<CrossCovariances>,
    ) -> Result<()> {
        let block = crate::export_state_block(block, None)?;
        let cross = cross
            .map(|c| containers::cross_covariances(c.iter().map(|(l, m)| (l, export_matrix(m)))))
            .transpose()?;
        let before = self.num_states();
        self.engine
            .add_state_block(block, export_estimate(&initial), cross)?;
        // C returns `void`. A block that wasn't added leaves the count alone.
        if self.num_states() == before {
            return Err(Error::Other(String::from(
                "the engine got a state block and added no states",
            )));
        }
        Ok(())
    }

    fn remove_state_block(&self, label: &str) -> Result<()> {
        Ok(self.engine.remove_state_block(label)?)
    }

    fn state_block_estimate(&self, label: &str) -> Option<Vector> {
        import_vector(&self.engine.get_state_block_estimate(label).ok()??).ok()
    }

    fn state_block_covariance(&self, label: &str) -> Option<Matrix> {
        import_matrix(&self.engine.get_state_block_covariance(label).ok()??).ok()
    }

    /// Rows are the first block, columns the second.
    fn state_block_cross_covariance(&self, first: &str, second: &str) -> Option<Matrix> {
        let m = self
            .engine
            .get_state_block_cross_covariance(first, second)
            .ok()??;
        import_matrix(&m).ok()
    }

    fn set_state_block_estimate(&self, label: &str, estimate: Vector) -> Result<()> {
        Ok(self
            .engine
            .set_state_block_estimate(label, export_vector(&estimate))?)
    }

    fn set_state_block_covariance(&self, label: &str, covariance: Matrix) -> Result<()> {
        Ok(self
            .engine
            .set_state_block_covariance(label, export_matrix(&covariance))?)
    }

    fn set_state_block_cross_covariance(
        &self,
        first: &str,
        second: &str,
        covariance: Matrix,
    ) -> Result<()> {
        Ok(self.engine.set_state_block_cross_covariance(
            first,
            second,
            export_matrix(&covariance),
        )?)
    }

    fn virtual_state_block_target_labels(&self) -> Vec<String> {
        Self::labels(self.engine.get_virtual_state_block_target_labels())
    }

    fn has_virtual_state_block(&self, target: &str) -> bool {
        self.engine.has_virtual_state_block(target).unwrap_or(false)
    }

    fn add_virtual_state_block(&self, block: Arc<dyn VirtualStateBlock>) -> Result<()> {
        let target = String::from(block.target());
        self.engine
            .add_virtual_state_block(crate::export_virtual_block(block, None)?)?;
        // C returns `void`, so check with `has_virtual_state_block`.
        if !self.has_virtual_state_block(&target) {
            return Err(Error::Other(alloc::format!(
                "the engine did not add the virtual state block for `{target}`"
            )));
        }
        Ok(())
    }

    fn remove_virtual_state_block(&self, target: &str) -> Result<()> {
        Ok(self.engine.remove_virtual_state_block(target)?)
    }

    fn measurement_processor_labels(&self) -> Vec<String> {
        Self::labels(self.engine.get_measurement_processor_labels())
    }

    fn has_processor(&self, label: &str) -> bool {
        self.engine.has_processor(label).unwrap_or(false)
    }

    fn add_measurement_processor(&self, processor: Arc<dyn MeasurementProcessor>) -> Result<()> {
        let label = String::from(processor.label());
        self.engine
            .add_measurement_processor(crate::export_processor(processor, None)?)?;
        if !self.has_processor(&label) {
            return Err(Error::Other(alloc::format!(
                "the engine did not add the measurement processor `{label}`"
            )));
        }
        Ok(())
    }

    fn remove_measurement_processor(&self, label: &str) -> Result<()> {
        Ok(self.engine.remove_measurement_processor(label)?)
    }

    fn propagate(&self, time: TypeTimestamp) -> Result<()> {
        Ok(self.engine.propagate(to_time(time))?)
    }

    /// Always `Applied`, since C returns `void`.
    fn update(
        &self,
        processor_label: &str,
        message: Arc<PntosMessage>,
    ) -> Result<MeasurementOutcome> {
        self.engine
            .update(processor_label, export_message(&message)?)?;
        Ok(MeasurementOutcome::Applied)
    }

    fn peek_ahead(
        &self,
        time: TypeTimestamp,
        block_labels: &[&str],
    ) -> Result<EstimateWithCovariance> {
        let labels: Vec<Option<&str>> = block_labels.iter().copied().map(Some).collect();
        let ewc = self
            .engine
            .peek_ahead(to_time(time), Some(&labels))?
            .ok_or_else(|| Error::NotFound(String::from("the engine cannot peek to that time")))?;
        import_estimate(&ewc)
    }

    /// `None` if the engine doesn't keep it or doesn't implement
    /// `get_retained_transition`.
    fn retained_transition(&self, time: TypeTimestamp) -> Option<Matrix> {
        import_matrix(&self.engine.get_retained_transition(to_time(time)).ok()??).ok()
    }

    fn give_state_block_aux_data(&self, label: &str, aux: &[Arc<PntosMessage>]) -> Result<()> {
        self.aux(|a| self.engine.give_state_block_aux_data(label, a), aux)
    }

    fn give_measurement_processor_aux_data(
        &self,
        label: &str,
        aux: &[Arc<PntosMessage>],
    ) -> Result<()> {
        self.aux(
            |a| self.engine.give_measurement_processor_aux_data(label, a),
            aux,
        )
    }

    fn give_virtual_state_block_aux_data(
        &self,
        label: &str,
        aux: &[Arc<PntosMessage>],
    ) -> Result<()> {
        self.aux(
            |a| self.engine.give_virtual_state_block_aux_data(label, a),
            aux,
        )
    }

    fn clone_engine(&self) -> Arc<dyn StandardFusionEngine> {
        match self.engine.deep_clone() {
            Ok(Some(clone)) => Arc::new(Self::new(clone)),
            // The trait can't return an error, so a failed clone shares this
            // engine. An empty one would silently lose every block.
            _ => Arc::new(Self::new(self.engine.clone())),
        }
    }
}

fn to_time(t: TypeTimestamp) -> sys::AspnTypeTimestamp {
    sys::AspnTypeTimestamp {
        elapsed_nsec: t.elapsed_nsec,
    }
}
