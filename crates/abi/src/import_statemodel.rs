//! C state blocks, measurement processors and virtual blocks, wrapped in the
//! Rust traits.
//!
//! `label` and `num_states` are fixed struct fields, so they're read once up
//! front. A NULL `label` is rejected, since every unlabelled block would match
//! each other.
//!
//! The `&dyn StateEstimateSource` passed to `generate_dynamics` and
//! `generate_model` reaches C as a `PntosGenXandP*`, made by [`lend`] and
//! revoked when the call returns.

use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;

use aspn::TypeTimestamp;
use pntos_api::state_modeling::{
    DynamicsModel, EstimateWithCovariance, Matrix, MeasurementModel, MeasurementProcessor,
    StateBlock, StateEstimateSource, StateModelProvider, Vector, VirtualStateBlock,
};
use pntos_api::{Error, Mediator, PntosMessage, Result};

use crate::boundary::lossy;
use crate::import::whole_list;
use crate::lending::lend;
use crate::matrix::{
    export_estimate, export_vector, import_estimate, import_matrix, import_vector,
};
use crate::memory::ForeignRef;
use crate::message::{export_message, export_message_array};
use crate::model::{import_dynamics, import_measurement};
use crate::report::Reporter;
use crate::sys;

/// Pass `aux` to `receive`, logging anything that won't convert.
fn give_aux(
    report: &Reporter,
    who: &str,
    aux: &[Arc<PntosMessage>],
    receive: impl FnOnce(
        ForeignRef<sys::PntosMessageArray>,
    ) -> core::result::Result<(), crate::BridgeError>,
) {
    match export_message_array(aux.iter().map(|m| Some(m.as_ref()))) {
        Ok(array) => {
            let _ = receive(array);
        }
        Err(e) => report.dropped(who, &e),
    }
}

/// A C state block.
pub struct ForeignStateBlock {
    block: ForeignRef<sys::PntosStandardStateBlock>,
    label: String,
    num_states: usize,
    report: Reporter,
}

impl crate::memory::Wraps<sys::PntosStandardStateBlock> for ForeignStateBlock {
    fn wrapped(&self) -> &ForeignRef<sys::PntosStandardStateBlock> {
        &self.block
    }
}

/// The Rust block behind `block`, if [`crate::export_state_block`] made it.
fn exported_block(block: &ForeignRef<sys::PntosStandardStateBlock>) -> Option<Arc<dyn StateBlock>> {
    let (bound, _) = block.exported::<(
        crate::bound::Bound<dyn StateBlock>,
        crate::vtables::StandardStateBlockFields,
    )>()?;
    Some(Arc::clone(&bound.value))
}

/// A C state block as a [`StateBlock`]. One that [`crate::export_state_block`]
/// made comes back as the Rust block it was.
pub fn import_state_block(
    block: ForeignRef<sys::PntosStandardStateBlock>,
) -> Result<Arc<dyn StateBlock>> {
    match exported_block(&block) {
        Some(original) => Ok(original),
        None => Ok(Arc::new(ForeignStateBlock::new(block)?)),
    }
}

impl ForeignStateBlock {
    /// Wrap a C block. Fails without a label, since the engine finds blocks
    /// by label.
    pub fn new(block: ForeignRef<sys::PntosStandardStateBlock>) -> Result<Self> {
        let label = block.label().map(lossy).ok_or_else(|| {
            Error::Config(String::from(
                "a state block must have a label: the engine addresses it by its label",
            ))
        })?;
        let num_states = block.num_states();
        if num_states == 0 {
            return Err(Error::Dimension(alloc::format!(
                "state block `{label}` has no states"
            )));
        }
        Ok(Self {
            block,
            label,
            num_states,
            report: Reporter::default(),
        })
    }

    /// Log messages that won't convert to `mediator`, instead of dropping
    /// them silently.
    pub fn logging_to(mut self, mediator: Arc<dyn Mediator>) -> Self {
        self.report = Reporter::to(Some(mediator));
        self
    }
}

impl StateBlock for ForeignStateBlock {
    fn label(&self) -> &str {
        &self.label
    }

    fn num_states(&self) -> usize {
        self.num_states
    }

    fn receive_aux_data(&self, aux: &[Arc<PntosMessage>]) {
        give_aux(&self.report, &self.label, aux, |a| {
            self.block.receive_aux_data(a)
        });
    }

    fn generate_dynamics(
        &self,
        states: &dyn StateEstimateSource,
        time_from: TypeTimestamp,
        time_to: TypeTimestamp,
    ) -> Result<DynamicsModel> {
        let model = lend(states, |source| {
            self.block
                .generate_dynamics(source.clone(), to_time(time_from), to_time(time_to))
        })?
        .ok_or_else(|| {
            Error::Other(alloc::format!(
                "state block `{}` gave no dynamics model",
                self.label
            ))
        })?;
        import_dynamics(&model)
    }

    fn clone_block(&self) -> Arc<dyn StateBlock> {
        match self.block.deep_clone().ok().flatten().map(Self::new) {
            Some(Ok(copy)) => Arc::new(Self {
                report: self.report.clone(),
                ..copy
            }),
            // The trait can't return an error, so a failed clone returns a block
            // that fails every call.
            _ => Arc::new(Unclonable(self.label.clone(), self.num_states)),
        }
    }
}

/// What a failed clone of a state block returns.
struct Unclonable(String, usize);

impl StateBlock for Unclonable {
    fn label(&self) -> &str {
        &self.0
    }
    fn num_states(&self) -> usize {
        self.1
    }
    fn receive_aux_data(&self, _aux: &[Arc<PntosMessage>]) {}
    fn generate_dynamics(
        &self,
        _states: &dyn StateEstimateSource,
        _from: TypeTimestamp,
        _to: TypeTimestamp,
    ) -> Result<DynamicsModel> {
        Err(declined(&self.0))
    }
    fn clone_block(&self) -> Arc<dyn StateBlock> {
        Arc::new(Unclonable(self.0.clone(), self.1))
    }
}

/// A C measurement processor.
pub struct ForeignProcessor {
    processor: ForeignRef<sys::PntosStandardMeasurementProcessor>,
    label: String,
    /// The blocks `H` covers, in column order.
    block_labels: Vec<String>,
    report: Reporter,
}

impl crate::memory::Wraps<sys::PntosStandardMeasurementProcessor> for ForeignProcessor {
    fn wrapped(&self) -> &ForeignRef<sys::PntosStandardMeasurementProcessor> {
        &self.processor
    }
}

impl ForeignProcessor {
    /// Wrap a C measurement processor, or fail if it has no label.
    pub fn new(processor: ForeignRef<sys::PntosStandardMeasurementProcessor>) -> Result<Self> {
        let label = processor.label().map(lossy).ok_or_else(|| {
            Error::Config(String::from("a measurement processor must have a label"))
        })?;
        // `H`'s column layout.
        let block_labels = whole_list(processor.state_block_labels()).ok_or_else(|| {
            Error::Config(alloc::format!(
                "processor `{label}` has a null entry in its state block labels"
            ))
        })?;
        Ok(Self {
            processor,
            label,
            block_labels,
            report: Reporter::default(),
        })
    }

    /// Log messages that won't convert to `mediator`, instead of dropping
    /// them silently.
    pub fn logging_to(mut self, mediator: Arc<dyn Mediator>) -> Self {
        self.report = Reporter::to(Some(mediator));
        self
    }
}

impl MeasurementProcessor for ForeignProcessor {
    fn label(&self) -> &str {
        &self.label
    }

    fn state_block_labels(&self) -> Vec<&str> {
        self.block_labels.iter().map(String::as_str).collect()
    }

    fn receive_aux_data(&self, aux: &[Arc<PntosMessage>]) {
        give_aux(&self.report, &self.label, aux, |a| {
            self.processor.receive_aux_data(a)
        });
    }

    /// NULL from C declines the measurement: `Ok(None)`.
    fn generate_model(
        &self,
        message: &PntosMessage,
        states: &dyn StateEstimateSource,
    ) -> Result<Option<MeasurementModel>> {
        let message = export_message(message)?;
        let model = lend(states, |source| {
            self.processor.generate_model(message, source.clone())
        })?;
        model.as_ref().map(import_measurement).transpose()
    }

    fn clone_processor(&self) -> Arc<dyn MeasurementProcessor> {
        match self.processor.deep_clone().ok().flatten().map(Self::new) {
            Some(Ok(copy)) => Arc::new(Self {
                report: self.report.clone(),
                ..copy
            }),
            _ => Arc::new(UnclonableProcessor(
                self.label.clone(),
                self.block_labels.clone(),
            )),
        }
    }
}

/// What a failed clone of a processor returns.
struct UnclonableProcessor(String, Vec<String>);

impl MeasurementProcessor for UnclonableProcessor {
    fn label(&self) -> &str {
        &self.0
    }
    fn state_block_labels(&self) -> Vec<&str> {
        self.1.iter().map(String::as_str).collect()
    }
    fn receive_aux_data(&self, _aux: &[Arc<PntosMessage>]) {}
    fn generate_model(
        &self,
        _message: &PntosMessage,
        _states: &dyn StateEstimateSource,
    ) -> Result<Option<MeasurementModel>> {
        Err(declined(&self.0))
    }
    fn clone_processor(&self) -> Arc<dyn MeasurementProcessor> {
        Arc::new(UnclonableProcessor(self.0.clone(), self.1.clone()))
    }
}

/// A C virtual state block.
pub struct ForeignVirtualBlock {
    block: ForeignRef<sys::PntosVirtualStateBlock>,
    source: String,
    target: String,
    report: Reporter,
}

impl crate::memory::Wraps<sys::PntosVirtualStateBlock> for ForeignVirtualBlock {
    fn wrapped(&self) -> &ForeignRef<sys::PntosVirtualStateBlock> {
        &self.block
    }
}

impl ForeignVirtualBlock {
    /// Wrap a C virtual block. Fails without a source or target.
    pub fn new(block: ForeignRef<sys::PntosVirtualStateBlock>) -> Result<Self> {
        let source = block.source().map(lossy).ok_or_else(|| {
            Error::Config(String::from("a virtual state block must have a source"))
        })?;
        let target = block.target().map(lossy).ok_or_else(|| {
            Error::Config(String::from("a virtual state block must have a target"))
        })?;
        Ok(Self {
            block,
            source,
            target,
            report: Reporter::default(),
        })
    }

    /// Log messages that won't convert to `mediator`, instead of dropping
    /// them silently.
    pub fn logging_to(mut self, mediator: Arc<dyn Mediator>) -> Self {
        self.report = Reporter::to(Some(mediator));
        self
    }

    fn refused(&self, what: &str) -> Error {
        Error::Other(alloc::format!(
            "the virtual block for `{}` gave no {what}",
            self.target
        ))
    }
}

impl VirtualStateBlock for ForeignVirtualBlock {
    fn source(&self) -> &str {
        &self.source
    }

    fn target(&self) -> &str {
        &self.target
    }

    fn receive_aux_data(&self, aux: &[Arc<PntosMessage>]) {
        give_aux(&self.report, &self.target, aux, |a| {
            self.block.receive_aux_data(a)
        });
    }

    fn convert_estimate(&self, estimate: &Vector, time: TypeTimestamp) -> Result<Vector> {
        let converted = self
            .block
            .convert_estimate(export_vector(estimate), to_time(time))?
            .ok_or_else(|| self.refused("estimate"))?;
        import_vector(&converted)
    }

    /// Rows are target states, columns are source states.
    fn jacobian(&self, estimate: &Vector, time: TypeTimestamp) -> Result<Matrix> {
        let jacobian = self
            .block
            .jacobian(export_vector(estimate), to_time(time))?
            .ok_or_else(|| self.refused("Jacobian"))?;
        import_matrix(&jacobian)
    }

    /// Prefers C's own `convert`, which may do better than `J P Jᵀ`.
    fn convert(
        &self,
        ewc: &EstimateWithCovariance,
        time: TypeTimestamp,
    ) -> Result<EstimateWithCovariance> {
        if let Ok(Some(converted)) = self.block.convert(export_estimate(ewc), to_time(time)) {
            return import_estimate(&converted);
        }
        let converted = self.convert_estimate(ewc.estimate(), time)?;
        let j = self.jacobian(ewc.estimate(), time)?;
        EstimateWithCovariance::generic(converted, &j * ewc.covariance() * j.transpose())
    }

    fn clone_virtual_block(&self) -> Arc<dyn VirtualStateBlock> {
        match self.block.deep_clone().ok().flatten().map(Self::new) {
            Some(Ok(copy)) => Arc::new(Self {
                report: self.report.clone(),
                ..copy
            }),
            _ => Arc::new(UnclonableVirtual(self.source.clone(), self.target.clone())),
        }
    }
}

/// What a failed clone of a virtual block returns.
struct UnclonableVirtual(String, String);

impl VirtualStateBlock for UnclonableVirtual {
    fn source(&self) -> &str {
        &self.0
    }
    fn target(&self) -> &str {
        &self.1
    }
    fn receive_aux_data(&self, _aux: &[Arc<PntosMessage>]) {}
    fn convert_estimate(&self, _estimate: &Vector, _time: TypeTimestamp) -> Result<Vector> {
        Err(declined(&self.1))
    }
    fn jacobian(&self, _estimate: &Vector, _time: TypeTimestamp) -> Result<Matrix> {
        Err(declined(&self.1))
    }
    fn clone_virtual_block(&self) -> Arc<dyn VirtualStateBlock> {
        Arc::new(UnclonableVirtual(self.0.clone(), self.1.clone()))
    }
}

fn declined(who: &str) -> Error {
    Error::Unsupported(alloc::format!("`{who}` declined a clone"))
}

fn to_time(t: TypeTimestamp) -> sys::AspnTypeTimestamp {
    sys::AspnTypeTimestamp {
        elapsed_nsec: t.elapsed_nsec,
    }
}

/// A C state model provider. `kind` is an index into its lists in both APIs,
/// so it's passed through unchanged.
pub struct ForeignStateModelProvider {
    provider: ForeignRef<sys::PntosStandardStateModelProvider>,
    blocks: Vec<String>,
    processors: Vec<String>,
    virtual_blocks: Vec<String>,
    report: Reporter,
}

impl crate::memory::Wraps<sys::PntosStandardStateModelProvider> for ForeignStateModelProvider {
    fn wrapped(&self) -> &ForeignRef<sys::PntosStandardStateModelProvider> {
        &self.provider
    }
}

impl ForeignStateModelProvider {
    /// Wrap a C state model provider, and read the labels of its models.
    pub fn new(provider: ForeignRef<sys::PntosStandardStateModelProvider>) -> Result<Self> {
        // `kind` indexes these lists, so skipping an entry would shift the
        // rest.
        let list = |names| {
            whole_list(names).ok_or_else(|| {
                Error::Config(String::from(
                    "a state model provider has a null entry in an identifier list",
                ))
            })
        };
        Ok(Self {
            blocks: list(provider.block_identifiers())?,
            processors: list(provider.processor_identifiers())?,
            virtual_blocks: list(provider.virtual_block_identifiers())?,
            provider,
            report: Reporter::default(),
        })
    }

    /// Have this provider's objects log messages that won't convert to
    /// `mediator`, instead of dropping them silently.
    pub fn logging_to(mut self, mediator: Arc<dyn Mediator>) -> Self {
        self.report = Reporter::to(Some(mediator));
        self
    }
}

impl StateModelProvider for ForeignStateModelProvider {
    fn block_kinds(&self) -> Vec<&str> {
        self.blocks.iter().map(String::as_str).collect()
    }

    fn processor_kinds(&self) -> Vec<&str> {
        self.processors.iter().map(String::as_str).collect()
    }

    fn virtual_block_kinds(&self) -> Vec<&str> {
        self.virtual_blocks.iter().map(String::as_str).collect()
    }

    /// No engine is passed to C: the header only lends it for the call, and
    /// we only have a `Weak`.
    fn new_block(
        &self,
        kind: usize,
        _engine: Option<alloc::sync::Weak<dyn pntos_api::fusion::StandardFusionEngine>>,
        label: &str,
        config_group: Option<&str>,
    ) -> Result<Arc<dyn StateBlock>> {
        let block = self
            .provider
            .new_block(kind, None, label, config_group)?
            .ok_or_else(|| {
                Error::Unavailable(alloc::format!("the provider declined block kind {kind}"))
            })?;
        if let Some(original) = exported_block(&block) {
            return Ok(original);
        }
        Ok(Arc::new(ForeignStateBlock {
            report: self.report.clone(),
            ..ForeignStateBlock::new(block)?
        }))
    }

    fn new_processor(
        &self,
        kind: usize,
        _engine: Option<alloc::sync::Weak<dyn pntos_api::fusion::StandardFusionEngine>>,
        label: &str,
        state_block_labels: &[&str],
        config_group: Option<&str>,
    ) -> Result<Arc<dyn MeasurementProcessor>> {
        let labels: Vec<Option<&str>> = state_block_labels.iter().copied().map(Some).collect();
        let processor = self
            .provider
            .new_processor(kind, None, label, Some(&labels), config_group)?
            .ok_or_else(|| {
                Error::Unavailable(alloc::format!(
                    "the provider declined processor kind {kind}"
                ))
            })?;
        Ok(Arc::new(ForeignProcessor {
            report: self.report.clone(),
            ..ForeignProcessor::new(processor)?
        }))
    }

    fn new_virtual_block(
        &self,
        kind: usize,
        source_label: &str,
        target_label: &str,
        config_group: Option<&str>,
    ) -> Result<Arc<dyn VirtualStateBlock>> {
        let block = self
            .provider
            .new_virtual_block(kind, source_label, target_label, config_group)?
            .ok_or_else(|| {
                Error::Unavailable(alloc::format!(
                    "the provider declined virtual block kind {kind}"
                ))
            })?;
        Ok(Arc::new(ForeignVirtualBlock {
            report: self.report.clone(),
            ..ForeignVirtualBlock::new(block)?
        }))
    }
}
