//! Exporting Rust state blocks, measurement processors, virtual blocks and
//! providers to C.
//!
//! Blocks that need an operating point (like inertial errors) get it through
//! `receive_aux_data`, since the factory has nowhere to pass one.
//!
//! The `PntosGenXandP*` C passes to `generate_dynamics` is wrapped in a
//! [`ForeignSource`] for the Rust side.

use alloc::sync::{Arc, Weak};
use alloc::vec::Vec;
use std::sync::Mutex;

use aspn::TypeTimestamp;
use pntos_api::fusion::StandardFusionEngine;
use pntos_api::state_modeling::{
    MeasurementProcessor, StateBlock, StateModelProvider, VirtualStateBlock,
};
use pntos_api::{Mediator, PluginType, StateModelingPlugin};

use crate::BridgeError;
use crate::bound::Bound;
use crate::boundary::{CStrings, c_string};
use crate::export::Shared;
use crate::export_strategy::fusion_type_from;
use crate::lending::ForeignSource;
use crate::matrix::{
    export_estimate, export_matrix, export_vector, import_estimate, import_vector,
};
use crate::memory::ForeignRef;
use crate::message::import_message;
use crate::model::{export_dynamics, export_measurement};
use crate::sys;
use crate::vtables::{
    CommonStateModelProviderFields, ExportStandardMeasurementProcessor, ExportStandardStateBlock,
    ExportStandardStateModelProvider, ExportStateModelingPlugin, ExportVirtualStateBlock,
    StandardMeasurementProcessorFields, StandardStateBlockFields, StandardStateModelProviderFields,
    StateModelingPluginFields, VirtualStateBlockFields, export_standard_measurement_processor,
    export_standard_state_block, export_standard_state_model_provider,
    export_state_modeling_plugin as export_c_plugin, export_virtual_state_block,
};

/// Export a state block to C, returning one reference. Fails if the label
/// contains a NUL.
pub fn export_state_block(
    block: Arc<dyn StateBlock>,
    mediator: Option<Arc<dyn Mediator>>,
) -> Result<ForeignRef<sys::PntosStandardStateBlock>, BridgeError> {
    if let Some(wrapped) =
        crate::memory::unwrap::<crate::import_statemodel::ForeignStateBlock, _>(&*block)
    {
        return Ok(wrapped);
    }
    let fields = StandardStateBlockFields {
        label: c_string(block.label(), "state block label")?,
        num_states: block.num_states(),
    };
    Ok(export_standard_state_block(
        Bound::new(block, "state block", mediator),
        fields,
    ))
}

impl ExportStandardStateBlock for Bound<dyn StateBlock> {
    fn receive_aux_data(&self, aux: ForeignRef<sys::PntosMessageArray>) -> pntos_api::Result<()> {
        self.value.receive_aux_data(&read_messages(&aux));
        Ok(())
    }

    fn generate_dynamics(
        &self,
        gen_x_and_p_func: ForeignRef<sys::PntosGenXandP>,
        time_from: sys::AspnTypeTimestamp,
        time_to: sys::AspnTypeTimestamp,
    ) -> pntos_api::Result<Option<ForeignRef<sys::PntosStandardDynamicsModel>>> {
        let source = ForeignSource::new(gen_x_and_p_func);
        let model =
            self.value
                .generate_dynamics(&source, from_time(time_from), from_time(time_to))?;
        Ok(Some(export_dynamics(&model)))
    }

    fn deep_clone(&self) -> pntos_api::Result<Option<ForeignRef<sys::PntosStandardStateBlock>>> {
        Ok(Some(export_state_block(
            self.value.clone_block(),
            self.mediator(),
        )?))
    }
}

/// Export a measurement processor to C, returning one reference. Fails if a
/// block label contains a NUL, since dropping it would change `H`'s columns.
pub fn export_processor(
    processor: Arc<dyn MeasurementProcessor>,
    mediator: Option<Arc<dyn Mediator>>,
) -> Result<ForeignRef<sys::PntosStandardMeasurementProcessor>, BridgeError> {
    if let Some(wrapped) =
        crate::memory::unwrap::<crate::import_statemodel::ForeignProcessor, _>(&*processor)
    {
        return Ok(wrapped);
    }
    let fields = StandardMeasurementProcessorFields {
        label: c_string(processor.label(), "processor label")?,
        state_block_labels: CStrings::new(
            processor.state_block_labels().into_iter().map(Some),
            "processor block label",
        )?,
    };
    Ok(export_standard_measurement_processor(
        Bound::new(processor, "measurement processor", mediator),
        fields,
    )?)
}

impl ExportStandardMeasurementProcessor for Bound<dyn MeasurementProcessor> {
    fn receive_aux_data(&self, aux: ForeignRef<sys::PntosMessageArray>) -> pntos_api::Result<()> {
        self.value.receive_aux_data(&read_messages(&aux));
        Ok(())
    }

    /// NULL if the processor declines the measurement.
    fn generate_model(
        &self,
        message: ForeignRef<sys::PntosMessage>,
        gen_x_and_p_func: ForeignRef<sys::PntosGenXandP>,
    ) -> pntos_api::Result<Option<ForeignRef<sys::PntosStandardMeasurementModel>>> {
        let message = import_message(&message)?;
        let source = ForeignSource::new(gen_x_and_p_func);
        Ok(self
            .value
            .generate_model(&message, &source)?
            .map(|model| export_measurement(&model)))
    }

    fn deep_clone(
        &self,
    ) -> pntos_api::Result<Option<ForeignRef<sys::PntosStandardMeasurementProcessor>>> {
        Ok(Some(export_processor(
            self.value.clone_processor(),
            self.mediator(),
        )?))
    }
}

/// Export a virtual state block to C, returning one reference.
pub fn export_virtual_block(
    block: Arc<dyn VirtualStateBlock>,
    mediator: Option<Arc<dyn Mediator>>,
) -> Result<ForeignRef<sys::PntosVirtualStateBlock>, BridgeError> {
    if let Some(wrapped) =
        crate::memory::unwrap::<crate::import_statemodel::ForeignVirtualBlock, _>(&*block)
    {
        return Ok(wrapped);
    }
    let fields = VirtualStateBlockFields {
        source: c_string(block.source(), "virtual block source")?,
        target: c_string(block.target(), "virtual block target")?,
    };
    Ok(export_virtual_state_block(
        Bound::new(block, "virtual state block", mediator),
        fields,
    ))
}

impl ExportVirtualStateBlock for Bound<dyn VirtualStateBlock> {
    fn receive_aux_data(&self, aux: ForeignRef<sys::PntosMessageArray>) -> pntos_api::Result<()> {
        self.value.receive_aux_data(&read_messages(&aux));
        Ok(())
    }

    fn convert(
        &self,
        estimate_with_covariance: ForeignRef<sys::PntosEstimateWithCovariance>,
        time: sys::AspnTypeTimestamp,
    ) -> pntos_api::Result<Option<ForeignRef<sys::PntosEstimateWithCovariance>>> {
        let ewc = import_estimate(&estimate_with_covariance)?;
        let converted = self.value.convert(&ewc, from_time(time))?;
        Ok(Some(export_estimate(&converted)))
    }

    fn convert_estimate(
        &self,
        estimate: ForeignRef<sys::PntosMatrix>,
        time: sys::AspnTypeTimestamp,
    ) -> pntos_api::Result<Option<ForeignRef<sys::PntosMatrix>>> {
        let estimate = import_vector(&estimate)?;
        let converted = self.value.convert_estimate(&estimate, from_time(time))?;
        Ok(Some(export_vector(&converted)))
    }

    /// Rows are target states, columns are source states.
    fn jacobian(
        &self,
        estimate: ForeignRef<sys::PntosMatrix>,
        time: sys::AspnTypeTimestamp,
    ) -> pntos_api::Result<Option<ForeignRef<sys::PntosMatrix>>> {
        let estimate = import_vector(&estimate)?;
        let jacobian = self.value.jacobian(&estimate, from_time(time))?;
        Ok(Some(export_matrix(&jacobian)))
    }

    fn deep_clone(&self) -> pntos_api::Result<Option<ForeignRef<sys::PntosVirtualStateBlock>>> {
        Ok(Some(export_virtual_block(
            self.value.clone_virtual_block(),
            self.mediator(),
        )?))
    }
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

fn from_time(t: sys::AspnTypeTimestamp) -> TypeTimestamp {
    TypeTimestamp {
        elapsed_nsec: t.elapsed_nsec,
    }
}

/// Export a state modelling plugin to C, returning one reference.
pub fn export_state_modeling_plugin(
    plugin: Arc<dyn StateModelingPlugin>,
) -> Result<ForeignRef<sys::PntosStateModelingPlugin>, BridgeError> {
    if let Some(wrapped) =
        crate::memory::unwrap::<crate::loader::Foreign<sys::PntosStateModelingPlugin>, _>(&*plugin)
    {
        return Ok(wrapped);
    }
    let shared = Shared::new(plugin);
    let common = shared.common(PluginType::StateModeling)?;
    Ok(export_c_plugin(
        shared,
        StateModelingPluginFields { common },
    ))
}

impl ExportStateModelingPlugin for Shared<dyn StateModelingPlugin> {
    fn is_fusion_type_supported(
        &self,
        type_: sys::PntosFusionType::Type,
    ) -> pntos_api::Result<bool> {
        Ok(self.plugin.supports(fusion_type_from(type_)))
    }

    /// Returns the common base, which the caller casts after checking
    /// `engine_type`.
    fn new_state_model_provider(
        &self,
        type_: sys::PntosFusionType::Type,
    ) -> pntos_api::Result<Option<ForeignRef<sys::PntosCommonStateModelProvider>>> {
        let provider = self
            .plugin
            .new_state_model_provider(fusion_type_from(type_))?;
        Ok(Some(
            export_state_model_provider(provider, self.mediator())?
                .common()
                .clone(),
        ))
    }
}

struct ProviderPayload {
    bound: Bound<dyn StateModelProvider>,
    /// Engines passed to this provider. Models only get a `Weak`, so the
    /// provider, which outlives them, keeps the strong reference.
    engines: Mutex<Vec<Arc<dyn StandardFusionEngine>>>,
}

impl crate::boundary::Report for ProviderPayload {
    fn report(&self, method: &'static str, failure: crate::boundary::Failure) {
        self.bound.report(method, failure);
    }
}

impl ProviderPayload {
    /// The engine as a `Weak`, for a model.
    fn engine(
        &self,
        engine: Option<ForeignRef<sys::PntosStandardFusionEngine>>,
    ) -> Option<Weak<dyn StandardFusionEngine>> {
        let engine = crate::import_engine::import_engine(engine?);
        let weak = Arc::downgrade(&engine);
        self.engines
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(engine);
        Some(weak)
    }
}

/// Export a state model provider to C, returning one reference.
///
/// `kind` is an index into the kind lists. Empty lists are `NULL` with a zero
/// count, as the header requires.
pub fn export_state_model_provider(
    provider: Arc<dyn StateModelProvider>,
    mediator: Option<Arc<dyn Mediator>>,
) -> Result<ForeignRef<sys::PntosStandardStateModelProvider>, BridgeError> {
    if let Some(wrapped) =
        crate::memory::unwrap::<crate::import_statemodel::ForeignStateModelProvider, _>(&*provider)
    {
        return Ok(wrapped);
    }
    let kinds = |names: Vec<&str>, what| CStrings::new(names.into_iter().map(Some), what);
    let fields = StandardStateModelProviderFields {
        common: CommonStateModelProviderFields {
            engine_type: sys::PntosFusionType::PNTOS_FUSION_STANDARD_MODEL,
        },
        processor_identifiers: kinds(provider.processor_kinds(), "processor kind")?,
        block_identifiers: kinds(provider.block_kinds(), "state block kind")?,
        virtual_block_identifiers: kinds(provider.virtual_block_kinds(), "virtual block kind")?,
    };
    let payload = ProviderPayload {
        bound: Bound::new(provider, "state model provider", mediator),
        engines: Mutex::default(),
    };
    Ok(export_standard_state_model_provider(payload, fields)?)
}

impl ExportStandardStateModelProvider for ProviderPayload {
    fn new_processor(
        &self,
        processor_index: usize,
        engine: Option<ForeignRef<sys::PntosStandardFusionEngine>>,
        label: &str,
        state_block_labels: Vec<&str>,
        config_group: Option<&str>,
    ) -> pntos_api::Result<Option<ForeignRef<sys::PntosStandardMeasurementProcessor>>> {
        let processor = self.bound.value.new_processor(
            processor_index,
            self.engine(engine),
            label,
            &state_block_labels,
            config_group,
        )?;
        Ok(Some(export_processor(processor, self.bound.mediator())?))
    }

    fn new_block(
        &self,
        block_index: usize,
        engine: Option<ForeignRef<sys::PntosStandardFusionEngine>>,
        label: &str,
        config_group: Option<&str>,
    ) -> pntos_api::Result<Option<ForeignRef<sys::PntosStandardStateBlock>>> {
        let block =
            self.bound
                .value
                .new_block(block_index, self.engine(engine), label, config_group)?;
        Ok(Some(export_state_block(block, self.bound.mediator())?))
    }

    fn new_virtual_block(
        &self,
        virtual_block_index: usize,
        source_label: &str,
        target_label: &str,
        config_group: Option<&str>,
    ) -> pntos_api::Result<Option<ForeignRef<sys::PntosVirtualStateBlock>>> {
        let block = self.bound.value.new_virtual_block(
            virtual_block_index,
            source_label,
            target_label,
            config_group,
        )?;
        Ok(Some(export_virtual_block(block, self.bound.mediator())?))
    }
}
