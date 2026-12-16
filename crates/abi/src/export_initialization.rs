//! Exporting Rust initialisation strategies to C.
//!
//! The inertial strategy's `request_solution` can't return NULL, so while
//! waiting it returns a container with all three payload fields NULL. The EWC
//! strategy's can return NULL, and only promises a result at
//! `PNTOS_INITIALIZING_FINE` or `PNTOS_INITIALIZED_GOOD`.
//!
//! `request_current_status` and the container's status come from the same
//! place, so they always agree.

use alloc::sync::Arc;

use pntos_api::initialization::{
    EwcInitializationStrategy, InertialInitializationStrategy, InitialEstimate,
    InitializationStatus, InitializationStrategyKind, InitializationType, MotionNeeded,
};
use pntos_api::{InitializationPlugin, Mediator, PluginType};

use crate::bound::Bound;
use crate::containers;
use crate::export::Shared;
use crate::inertial_types::{export_alignment, status_of};
use crate::matrix::export_estimate;
use crate::memory::ForeignRef;
use crate::message::import_message;
use crate::sys;
use crate::vtables::{
    CommonInitializationStrategyFields, EwcInitializationStrategyFields,
    ExportCommonInitializationStrategy, ExportEwcInitializationStrategy,
    ExportInertialInitializationStrategy, ExportInitializationPlugin,
    InertialInitializationStrategyFields, InitializationPluginFields,
    export_ewc_initialization_strategy, export_inertial_initialization_strategy,
    export_initialization_plugin as export_c_plugin,
};

/// Export an inertial initialisation strategy to C, returning one reference.
pub fn export_inertial_initialization(
    strategy: Arc<dyn InertialInitializationStrategy>,
    mediator: Option<Arc<dyn Mediator>>,
) -> ForeignRef<sys::PntosInertialInitializationStrategy> {
    if let Some(wrapped) = crate::memory::unwrap::<
        crate::import_initialization::ForeignInertialInitialization,
        _,
    >(&*strategy)
    {
        return wrapped;
    }
    export_inertial_initialization_strategy(
        Bound::new(strategy, "inertial initialization strategy", mediator),
        InertialInitializationStrategyFields {
            common: CommonInitializationStrategyFields {
                type_: sys::PntosInitializationType::PNTOS_INERTIAL_INITIALIZATION_STRATEGY,
            },
        },
    )
}

/// Export an estimate-with-covariance initialisation strategy to C, returning
/// one reference.
pub fn export_ewc_initialization(
    strategy: Arc<dyn EwcInitializationStrategy>,
    mediator: Option<Arc<dyn Mediator>>,
) -> ForeignRef<sys::PntosEwcInitializationStrategy> {
    if let Some(wrapped) = crate::memory::unwrap::<
        crate::import_initialization::ForeignEwcInitialization,
        _,
    >(&*strategy)
    {
        return wrapped;
    }
    export_ewc_initialization_strategy(
        Bound::new(strategy, "estimate initialization strategy", mediator),
        EwcInitializationStrategyFields {
            common: CommonInitializationStrategyFields {
                type_: sys::PntosInitializationType::PNTOS_EWC_INITIALIZATION_STRATEGY,
            },
        },
    )
}

/// The calls both strategy kinds share.
trait Strategy: Send + Sync {
    fn motion_needed(&self) -> MotionNeeded;
    fn status(&self) -> InitializationStatus;
    fn process_message(&self, message: Arc<pntos_api::PntosMessage>);
}

impl Strategy for dyn InertialInitializationStrategy {
    fn motion_needed(&self) -> MotionNeeded {
        pntos_api::initialization::InitializationStrategy::motion_needed(self)
    }
    fn status(&self) -> InitializationStatus {
        InertialInitializationStrategy::status(self)
    }
    fn process_message(&self, message: Arc<pntos_api::PntosMessage>) {
        pntos_api::initialization::InitializationStrategy::process_message(self, message);
    }
}

impl Strategy for dyn EwcInitializationStrategy {
    fn motion_needed(&self) -> MotionNeeded {
        pntos_api::initialization::InitializationStrategy::motion_needed(self)
    }
    fn status(&self) -> InitializationStatus {
        EwcInitializationStrategy::status(self)
    }
    fn process_message(&self, message: Arc<pntos_api::PntosMessage>) {
        pntos_api::initialization::InitializationStrategy::process_message(self, message);
    }
}

impl<S: ?Sized + Strategy + 'static> ExportCommonInitializationStrategy for Bound<S> {
    fn request_motion_needed(
        &self,
    ) -> pntos_api::Result<sys::PntosInitializationMotionNeeded::Type> {
        Ok(motion_of(self.value.motion_needed()))
    }

    fn request_current_status(&self) -> pntos_api::Result<sys::PntosInitializationStatus::Type> {
        Ok(status_of(self.value.status()))
    }

    fn process_pntos_message(
        &self,
        message: ForeignRef<sys::PntosMessage>,
    ) -> pntos_api::Result<()> {
        self.value
            .process_message(Arc::new(import_message(&message)?));
        Ok(())
    }
}

impl ExportInertialInitializationStrategy for Bound<dyn InertialInitializationStrategy> {
    fn request_solution(
        &self,
    ) -> pntos_api::Result<Option<ForeignRef<sys::PntosInitialInertialSolution>>> {
        Ok(Some(export_alignment(&self.value.solution())?))
    }
}

impl ExportEwcInitializationStrategy for Bound<dyn EwcInitializationStrategy> {
    /// NULL until there's an estimate.
    fn request_solution(
        &self,
    ) -> pntos_api::Result<Option<ForeignRef<sys::PntosInitialEstimateWithCovariance>>> {
        let InitialEstimate::Ready { time, estimate } = self.value.solution() else {
            return Ok(None);
        };
        Ok(Some(containers::initial_estimate_with_covariance(
            sys::AspnTypeTimestamp {
                elapsed_nsec: time.elapsed_nsec,
            },
            Some(export_estimate(&estimate)),
            sys::PntosInitializationStatus::PNTOS_INITIALIZED_GOOD,
        )))
    }
}

/// Export an initialisation plugin to C, returning one reference.
pub fn export_initialization_plugin(
    plugin: Arc<dyn InitializationPlugin>,
) -> Result<ForeignRef<sys::PntosInitializationPlugin>, crate::BridgeError> {
    if let Some(wrapped) =
        crate::memory::unwrap::<crate::loader::Foreign<sys::PntosInitializationPlugin>, _>(&*plugin)
    {
        return Ok(wrapped);
    }
    let shared = Shared::new(plugin);
    let common = shared.common(PluginType::Initialization)?;
    Ok(export_c_plugin(
        shared,
        InitializationPluginFields { common },
    ))
}

impl ExportInitializationPlugin for Shared<dyn InitializationPlugin> {
    fn is_initialization_type_supported(
        &self,
        type_: sys::PntosInitializationType::Type,
    ) -> pntos_api::Result<bool> {
        Ok(self.plugin.supports(initialization_type_from(type_)))
    }

    /// Returns the common base.
    fn new_initialization_strategy(
        &self,
        type_: sys::PntosInitializationType::Type,
        config_group: Option<&str>,
    ) -> pntos_api::Result<Option<ForeignRef<sys::PntosCommonInitializationStrategy>>> {
        let built = self
            .plugin
            .new_strategy(initialization_type_from(type_), config_group)?;
        Ok(Some(match built {
            InitializationStrategyKind::Inertial(s) => {
                export_inertial_initialization(s, self.mediator())
                    .common()
                    .clone()
            }
            InitializationStrategyKind::EstimateWithCovariance(s) => {
                export_ewc_initialization(s, self.mediator())
                    .common()
                    .clone()
            }
        }))
    }
}

fn motion_of(needed: MotionNeeded) -> sys::PntosInitializationMotionNeeded::Type {
    match needed {
        MotionNeeded::Stationary => sys::PntosInitializationMotionNeeded::PNTOS_NO_MOTION,
        MotionNeeded::Dynamic => sys::PntosInitializationMotionNeeded::PNTOS_MOTION_NEEDED,
        // Default to "any", so nobody keeps a vehicle still for no reason.
        _ => sys::PntosInitializationMotionNeeded::PNTOS_ANY_MOTION,
    }
}

fn initialization_type_from(kind: sys::PntosInitializationType::Type) -> InitializationType {
    match kind {
        sys::PntosInitializationType::PNTOS_INERTIAL_INITIALIZATION_STRATEGY => {
            InitializationType::Inertial
        }
        sys::PntosInitializationType::PNTOS_EWC_INITIALIZATION_STRATEGY => {
            InitializationType::EstimateWithCovariance
        }
        other => InitializationType::Unrecognized(other),
    }
}
