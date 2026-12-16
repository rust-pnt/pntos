//! Exporting a Rust fusion strategy to C.
//!
//! Most C calls return `void` or a `size_t`, so [`Bound`] logs errors through
//! the plugin's mediator and C gets a fallback value.

use alloc::sync::Arc;

use pntos_api::fusion_strategy::{StandardFusionStrategy, StateRange};
use pntos_api::state_modeling::FusionType;
use pntos_api::{FusionStrategyPlugin, Mediator, PluginType};

use crate::bound::Bound;
use crate::boundary::{Failure, Report};
use crate::export::Shared;
use crate::matrix::{export_matrix, export_vector, import_matrix, import_vector};
use crate::memory::ForeignRef;
use crate::model::{import_dynamics, import_measurement};
use crate::sys;
use crate::vtables::{
    CommonFusionStrategyFields, ExportFusionStrategyPlugin, ExportStandardFusionStrategy,
    FusionStrategyPluginFields, StandardFusionStrategyFields,
    export_fusion_strategy_plugin as export_c_plugin, export_standard_fusion_strategy,
};

type StrategyBound = Bound<dyn StandardFusionStrategy>;

/// Export a fusion strategy to C, returning one reference.
/// Errors are logged to `mediator`, or stderr if `None`.
pub fn export_fusion_strategy(
    strategy: Arc<dyn StandardFusionStrategy>,
    mediator: Option<Arc<dyn Mediator>>,
) -> ForeignRef<sys::PntosStandardFusionStrategy> {
    if let Some(wrapped) =
        crate::memory::unwrap::<crate::import_strategy::ForeignStrategy, _>(&*strategy)
    {
        return wrapped;
    }
    let bound = StrategyBound::new(strategy, "fusion strategy", mediator);
    export_standard_fusion_strategy(
        bound,
        StandardFusionStrategyFields {
            common: CommonFusionStrategyFields {
                // A `dyn StandardFusionStrategy` is always standard.
                engine_type: sys::PntosFusionType::PNTOS_FUSION_STANDARD_MODEL,
            },
        },
    )
}

impl ExportStandardFusionStrategy for StrategyBound {
    fn get_num_states(&self) -> pntos_api::Result<usize> {
        Ok(self.value.num_states())
    }

    /// The index of the first new state, or the old state count on error.
    fn add_states(
        &self,
        initial_estimate: ForeignRef<sys::PntosMatrix>,
        initial_covariance: ForeignRef<sys::PntosMatrix>,
        cross_covariance: Option<ForeignRef<sys::PntosMatrix>>,
    ) -> pntos_api::Result<usize> {
        let before = self.value.num_states();
        let added = (|| {
            let estimate = import_vector(&initial_estimate)?;
            let covariance = import_matrix(&initial_covariance)?;
            // NULL means no correlation with existing states.
            let cross = cross_covariance.as_ref().map(import_matrix).transpose()?;
            self.value
                .add_states(estimate, covariance, cross)
                .map(|range: StateRange| range.first())
        })();
        Ok(added.unwrap_or_else(|e| {
            self.report("add_states", Failure::Error(e));
            before
        }))
    }

    fn remove_states(&self, first_index: usize, count: usize) -> pntos_api::Result<()> {
        self.value
            .remove_states(StateRange::new(first_index, count))
    }

    /// NULL only when there are no states, as the header requires.
    fn get_estimate(&self) -> pntos_api::Result<Option<ForeignRef<sys::PntosMatrix>>> {
        Ok(self.value.estimate().map(|v| export_vector(&v)))
    }

    fn set_estimate_slice(
        &self,
        new_estimate: ForeignRef<sys::PntosMatrix>,
        first_index: usize,
    ) -> pntos_api::Result<()> {
        self.value
            .set_estimate_slice(&import_vector(&new_estimate)?, first_index)
    }

    fn get_covariance(&self) -> pntos_api::Result<Option<ForeignRef<sys::PntosMatrix>>> {
        Ok(self.value.covariance().map(|m| export_matrix(&m)))
    }

    fn set_covariance_block(
        &self,
        new_covariance: ForeignRef<sys::PntosMatrix>,
        first_row: usize,
        first_col: usize,
    ) -> pntos_api::Result<()> {
        self.value
            .set_covariance_block(&import_matrix(&new_covariance)?, first_row, first_col)
    }

    /// C's `set_covariance_slice` is a diagonal block, so `first_state` is
    /// both the row and the column.
    fn set_covariance_slice(
        &self,
        new_covariance: ForeignRef<sys::PntosMatrix>,
        first_state: usize,
    ) -> pntos_api::Result<()> {
        self.value
            .set_covariance_diagonal_block(&import_matrix(&new_covariance)?, first_state)
    }

    fn propagate(
        &self,
        dynamics_model: ForeignRef<sys::PntosStandardDynamicsModel>,
    ) -> pntos_api::Result<()> {
        self.value.propagate(&import_dynamics(&dynamics_model)?)
    }

    fn update(
        &self,
        measurement_model: ForeignRef<sys::PntosStandardMeasurementModel>,
    ) -> pntos_api::Result<()> {
        self.value.update(&import_measurement(&measurement_model)?)
    }

    /// A deep copy, as the header requires. A shallow one would share the
    /// covariance.
    fn deep_clone(
        &self,
    ) -> pntos_api::Result<Option<ForeignRef<sys::PntosStandardFusionStrategy>>> {
        Ok(Some(export_fusion_strategy(
            self.value.clone_strategy(),
            self.mediator(),
        )))
    }
}

/// Export a fusion strategy plugin to C, returning one reference.
pub fn export_fusion_strategy_plugin(
    plugin: Arc<dyn FusionStrategyPlugin>,
) -> Result<ForeignRef<sys::PntosFusionStrategyPlugin>, crate::BridgeError> {
    if let Some(wrapped) =
        crate::memory::unwrap::<crate::loader::Foreign<sys::PntosFusionStrategyPlugin>, _>(&*plugin)
    {
        return Ok(wrapped);
    }
    let shared = Shared::new(plugin);
    let common = shared.common(PluginType::FusionStrategy)?;
    Ok(export_c_plugin(
        shared,
        FusionStrategyPluginFields { common },
    ))
}

impl ExportFusionStrategyPlugin for Shared<dyn FusionStrategyPlugin> {
    fn is_fusion_type_supported(
        &self,
        type_: sys::PntosFusionType::Type,
    ) -> pntos_api::Result<bool> {
        Ok(self.plugin.supports(fusion_type_from(type_)))
    }

    /// Returns the common base, which the caller casts after checking
    /// `engine_type`, or NULL for an unsupported type.
    fn new_fusion_strategy(
        &self,
        type_: sys::PntosFusionType::Type,
    ) -> pntos_api::Result<Option<ForeignRef<sys::PntosCommonFusionStrategy>>> {
        let strategy = self.plugin.new_fusion_strategy(fusion_type_from(type_))?;
        Ok(Some(
            export_fusion_strategy(strategy, self.mediator())
                .common()
                .clone(),
        ))
    }
}

/// The C value for a fusion type. Unknown values keep their number.
pub(crate) fn fusion_type(value: FusionType) -> sys::PntosFusionType::Type {
    match value {
        FusionType::Standard => sys::PntosFusionType::PNTOS_FUSION_STANDARD_MODEL,
        FusionType::Sampled => sys::PntosFusionType::PNTOS_FUSION_SAMPLED_MODEL,
        FusionType::TimeDelayed => sys::PntosFusionType::PNTOS_FUSION_TIME_DELAYED_MODEL,
        // Pass it through, so a plugin that knows it can handle it.
        FusionType::Unrecognized(v) => v,
        // Required by `non_exhaustive`. A future variant would need a value.
        _ => sys::PntosFusionType::PNTOS_FUSION_STANDARD_MODEL,
    }
}

pub(crate) fn fusion_type_from(value: sys::PntosFusionType::Type) -> FusionType {
    match value {
        sys::PntosFusionType::PNTOS_FUSION_STANDARD_MODEL => FusionType::Standard,
        sys::PntosFusionType::PNTOS_FUSION_SAMPLED_MODEL => FusionType::Sampled,
        sys::PntosFusionType::PNTOS_FUSION_TIME_DELAYED_MODEL => FusionType::TimeDelayed,
        // `PNTOS_FUSION_STANDARD_COMPILED_MODEL` and anything newer.
        other => FusionType::Unrecognized(other),
    }
}
