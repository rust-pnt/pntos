//! Exporting a Rust fusion engine to C.
//!
//! Blocks, processors and virtual blocks are identified by `char*` labels,
//! so a misspelt label just finds nothing.

use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;

use aspn::TypeTimestamp;
use pntos_api::fusion::{CrossCovariances, NewFusionEngine, StandardFusionEngine};
use pntos_api::{Error, FusionPlugin, Mediator, PluginType};

use crate::bound::Bound;
use crate::boundary::lossy;
use crate::containers;
use crate::export::Shared;
use crate::export_strategy::{export_fusion_strategy, fusion_type_from};
use crate::matrix::{
    export_estimate, export_matrix, export_vector, import_estimate, import_matrix, import_vector,
};
use crate::memory::ForeignRef;
use crate::message::import_message;
use crate::sys;
use crate::vtables::{
    CommonFusionEngineFields, ExportFusionPlugin, ExportStandardFusionEngine, FusionPluginFields,
    StandardFusionEngineFields, export_fusion_plugin as export_c_plugin,
    export_standard_fusion_engine,
};
use crate::{ForeignProcessor, ForeignStrategy, ForeignVirtualBlock};

type EngineBound = Bound<dyn StandardFusionEngine>;

/// Export a fusion engine to C, returning one reference.
pub fn export_fusion_engine(
    engine: Arc<dyn StandardFusionEngine>,
    mediator: Option<Arc<dyn Mediator>>,
) -> ForeignRef<sys::PntosStandardFusionEngine> {
    if let Some(wrapped) = crate::memory::unwrap::<crate::import_engine::ForeignEngine, _>(&*engine)
    {
        return wrapped;
    }
    let bound = EngineBound::new(engine, "fusion engine", mediator);
    export_standard_fusion_engine(
        bound,
        StandardFusionEngineFields {
            common: CommonFusionEngineFields {
                // A `dyn StandardFusionEngine` is always standard.
                engine_type: sys::PntosFusionType::PNTOS_FUSION_STANDARD_MODEL,
            },
        },
    )
}

impl ExportStandardFusionEngine for EngineBound {
    fn set_time(&self, time: sys::AspnTypeTimestamp) -> pntos_api::Result<()> {
        self.value.set_time(from_time(time))
    }

    fn get_time(&self) -> pntos_api::Result<sys::AspnTypeTimestamp> {
        Ok(to_time(self.value.time()))
    }

    fn set_strategy(
        &self,
        strategy: ForeignRef<sys::PntosStandardFusionStrategy>,
    ) -> pntos_api::Result<()> {
        self.value
            .set_strategy(Arc::new(ForeignStrategy::new(strategy)))
    }

    /// NULL means no strategy yet, so the engine isn't usable.
    fn get_strategy(
        &self,
    ) -> pntos_api::Result<Option<ForeignRef<sys::PntosStandardFusionStrategy>>> {
        Ok(self
            .value
            .strategy()
            .map(|s| export_fusion_strategy(s, self.mediator())))
    }

    fn get_num_states(&self) -> pntos_api::Result<usize> {
        Ok(self.value.num_states())
    }

    fn get_state_block_labels(
        &self,
    ) -> pntos_api::Result<Option<ForeignRef<sys::PntosStringArray>>> {
        labels_or_null(self.value.state_block_labels())
    }

    fn has_block(&self, block_label: &str) -> pntos_api::Result<bool> {
        Ok(self.value.has_block(block_label))
    }

    fn add_state_block(
        &self,
        block: ForeignRef<sys::PntosStandardStateBlock>,
        initial_estimate_covariance: ForeignRef<sys::PntosEstimateWithCovariance>,
        cross_covariances: Option<ForeignRef<sys::PntosCrossCovariances>>,
    ) -> pntos_api::Result<()> {
        let block = crate::import_statemodel::import_state_block(block)?;
        let initial = import_estimate(&initial_estimate_covariance)?;
        let cross = cross_covariances
            .as_ref()
            .map(read_cross_covariances)
            .transpose()?;
        self.value.add_state_block(block, initial, cross)
    }

    fn get_state_block_estimate(
        &self,
        block_label: &str,
    ) -> pntos_api::Result<Option<ForeignRef<sys::PntosMatrix>>> {
        Ok(self
            .value
            .state_block_estimate(block_label)
            .map(|v| export_vector(&v)))
    }

    fn get_state_block_covariance(
        &self,
        block_label: &str,
    ) -> pntos_api::Result<Option<ForeignRef<sys::PntosMatrix>>> {
        Ok(self
            .value
            .state_block_covariance(block_label)
            .map(|m| export_matrix(&m)))
    }

    /// Rows are the first block, columns the second.
    fn get_state_block_cross_covariance(
        &self,
        block_label1: &str,
        block_label2: &str,
    ) -> pntos_api::Result<Option<ForeignRef<sys::PntosMatrix>>> {
        Ok(self
            .value
            .state_block_cross_covariance(block_label1, block_label2)
            .map(|m| export_matrix(&m)))
    }

    fn set_state_block_estimate(
        &self,
        block_label: &str,
        estimate: ForeignRef<sys::PntosMatrix>,
    ) -> pntos_api::Result<()> {
        self.value
            .set_state_block_estimate(block_label, import_vector(&estimate)?)
    }

    fn set_state_block_covariance(
        &self,
        block_label: &str,
        covariance: ForeignRef<sys::PntosMatrix>,
    ) -> pntos_api::Result<()> {
        self.value
            .set_state_block_covariance(block_label, import_matrix(&covariance)?)
    }

    fn set_state_block_cross_covariance(
        &self,
        block_label1: &str,
        block_label2: &str,
        covariance: ForeignRef<sys::PntosMatrix>,
    ) -> pntos_api::Result<()> {
        self.value.set_state_block_cross_covariance(
            block_label1,
            block_label2,
            import_matrix(&covariance)?,
        )
    }

    fn remove_state_block(&self, block_label: &str) -> pntos_api::Result<()> {
        self.value.remove_state_block(block_label)
    }

    fn get_virtual_state_block_target_labels(
        &self,
    ) -> pntos_api::Result<Option<ForeignRef<sys::PntosStringArray>>> {
        labels_or_null(self.value.virtual_state_block_target_labels())
    }

    fn has_virtual_state_block(&self, vsb_target_label: &str) -> pntos_api::Result<bool> {
        Ok(self.value.has_virtual_state_block(vsb_target_label))
    }

    fn add_virtual_state_block(
        &self,
        virtual_state_block: ForeignRef<sys::PntosVirtualStateBlock>,
    ) -> pntos_api::Result<()> {
        self.value
            .add_virtual_state_block(Arc::new(ForeignVirtualBlock::new(virtual_state_block)?))
    }

    fn remove_virtual_state_block(&self, vsb_target_label: &str) -> pntos_api::Result<()> {
        self.value.remove_virtual_state_block(vsb_target_label)
    }

    fn get_measurement_processor_labels(
        &self,
    ) -> pntos_api::Result<Option<ForeignRef<sys::PntosStringArray>>> {
        labels_or_null(self.value.measurement_processor_labels())
    }

    fn has_processor(&self, processor_label: &str) -> pntos_api::Result<bool> {
        Ok(self.value.has_processor(processor_label))
    }

    fn add_measurement_processor(
        &self,
        processor: ForeignRef<sys::PntosStandardMeasurementProcessor>,
    ) -> pntos_api::Result<()> {
        self.value
            .add_measurement_processor(Arc::new(ForeignProcessor::new(processor)?))
    }

    fn remove_measurement_processor(&self, processor_label: &str) -> pntos_api::Result<()> {
        self.value.remove_measurement_processor(processor_label)
    }

    fn propagate(&self, time: sys::AspnTypeTimestamp) -> pntos_api::Result<()> {
        self.value.propagate(from_time(time))
    }

    fn update(
        &self,
        processor_label: &str,
        message: ForeignRef<sys::PntosMessage>,
    ) -> pntos_api::Result<()> {
        let message = import_message(&message)?;
        self.value
            .update(processor_label, Arc::new(message))
            .map(|_| ())
    }

    fn peek_ahead(
        &self,
        time: sys::AspnTypeTimestamp,
        block_labels: Vec<&str>,
    ) -> pntos_api::Result<Option<ForeignRef<sys::PntosEstimateWithCovariance>>> {
        let ewc = self.value.peek_ahead(from_time(time), &block_labels)?;
        Ok(Some(export_estimate(&ewc)))
    }

    /// Like `peek_ahead` at the engine's current time.
    fn generate_x_and_p(
        &self,
        block_labels: Vec<&str>,
    ) -> pntos_api::Result<Option<ForeignRef<sys::PntosEstimateWithCovariance>>> {
        let ewc = self.value.peek_ahead(self.value.time(), &block_labels)?;
        Ok(Some(export_estimate(&ewc)))
    }

    fn give_state_block_aux_data(
        &self,
        block_label: &str,
        aux: ForeignRef<sys::PntosMessageArray>,
    ) -> pntos_api::Result<()> {
        self.value
            .give_state_block_aux_data(block_label, &read_messages(&aux))
    }

    fn give_measurement_processor_aux_data(
        &self,
        processor_label: &str,
        aux: ForeignRef<sys::PntosMessageArray>,
    ) -> pntos_api::Result<()> {
        self.value
            .give_measurement_processor_aux_data(processor_label, &read_messages(&aux))
    }

    fn give_virtual_state_block_aux_data(
        &self,
        target_label: &str,
        aux: ForeignRef<sys::PntosMessageArray>,
    ) -> pntos_api::Result<()> {
        self.value
            .give_virtual_state_block_aux_data(target_label, &read_messages(&aux))
    }

    /// A deep copy, as the header requires. A shallow one would share the
    /// covariance.
    fn deep_clone(&self) -> pntos_api::Result<Option<ForeignRef<sys::PntosStandardFusionEngine>>> {
        Ok(Some(export_fusion_engine(
            self.value.clone_engine(),
            self.mediator(),
        )))
    }

    /// NULL if the engine doesn't keep it, which is normal for a
    /// forward-only filter.
    fn get_retained_transition(
        &self,
        time: sys::AspnTypeTimestamp,
    ) -> pntos_api::Result<Option<ForeignRef<sys::PntosMatrix>>> {
        Ok(self
            .value
            .retained_transition(from_time(time))
            .map(|phi| export_matrix(&phi)))
    }
}

/// Import a new block's cross-covariances: labels and matrices in two
/// matching arrays.
fn read_cross_covariances(
    c: &ForeignRef<sys::PntosCrossCovariances>,
) -> pntos_api::Result<CrossCovariances> {
    let (Some(labels), Some(matrices)) = (c.block_labels(), c.matrices()) else {
        return Err(Error::Config(
            "a cross-covariance set needs labels and matrices".into(),
        ));
    };
    let mut built = CrossCovariances::new();
    for (i, (label, matrix)) in labels.into_iter().zip(matrices).enumerate() {
        let label = label
            .map(lossy)
            .ok_or_else(|| Error::Config(alloc::format!("cross covariance {i} has no label")))?;
        let matrix = matrix
            .ok_or_else(|| Error::Config(alloc::format!("no cross covariance for `{label}`")))?;
        // Rows are the existing block, columns the new one.
        built = built.against(label, import_matrix(&matrix)?);
    }
    Ok(built)
}

/// The messages in an aux data array, skipping null entries and ones that
/// won't convert.
fn read_messages(array: &ForeignRef<sys::PntosMessageArray>) -> Vec<Arc<pntos_api::PntosMessage>> {
    array
        .messages()
        .unwrap_or_default()
        .into_iter()
        .flatten()
        .filter_map(|m| import_message(&m).ok().map(Arc::new))
        .collect()
}

/// A string array, or NULL if empty, as the header expects.
fn labels_or_null(
    labels: Vec<String>,
) -> pntos_api::Result<Option<ForeignRef<sys::PntosStringArray>>> {
    if labels.is_empty() {
        return Ok(None);
    }
    Ok(Some(containers::string_array(labels)?))
}

fn from_time(t: sys::AspnTypeTimestamp) -> TypeTimestamp {
    TypeTimestamp {
        elapsed_nsec: t.elapsed_nsec,
    }
}

fn to_time(t: TypeTimestamp) -> sys::AspnTypeTimestamp {
    sys::AspnTypeTimestamp {
        elapsed_nsec: t.elapsed_nsec,
    }
}

/// Export a fusion plugin to C, returning one reference.
pub fn export_fusion_plugin(
    plugin: Arc<dyn FusionPlugin>,
) -> Result<ForeignRef<sys::PntosFusionPlugin>, crate::BridgeError> {
    if let Some(wrapped) =
        crate::memory::unwrap::<crate::loader::Foreign<sys::PntosFusionPlugin>, _>(&*plugin)
    {
        return Ok(wrapped);
    }
    let shared = Shared::new(plugin);
    let common = shared.common(PluginType::Fusion)?;
    Ok(export_c_plugin(shared, FusionPluginFields { common }))
}

impl ExportFusionPlugin for Shared<dyn FusionPlugin> {
    fn is_fusion_type_supported(
        &self,
        type_: sys::PntosFusionType::Type,
    ) -> pntos_api::Result<bool> {
        Ok(self.plugin.supports(fusion_type_from(type_)))
    }

    /// Returns the common base. In C, whether it still needs a strategy is
    /// shown by `get_strategy` returning NULL.
    fn new_fusion_engine(
        &self,
        type_: sys::PntosFusionType::Type,
    ) -> pntos_api::Result<Option<ForeignRef<sys::PntosCommonFusionEngine>>> {
        let engine = match self.plugin.new_fusion_engine(fusion_type_from(type_))? {
            NewFusionEngine::Ready(engine) => engine,
            NewFusionEngine::NeedsStrategy(builder) => builder.into_engine(),
        };
        Ok(Some(
            export_fusion_engine(engine, self.mediator())
                .common()
                .clone(),
        ))
    }
}
