//! Wrapping C initialisation strategies in the Rust traits.
//!
//! A container's fields are only promised at `PNTOS_INITIALIZED_GOOD`, so
//! every read checks the status first and returns `Pending` otherwise.

use alloc::sync::Arc;

use aspn::TypeTimestamp;
use pntos_api::initialization::{
    EwcInitializationStrategy, InertialInitializationStrategy, InitialEstimate,
    InitialInertialSolution, InitializationStrategy, InitializationType, MotionNeeded,
    PendingStatus,
};
use pntos_api::{Error, Mediator, PntosMessage};

use crate::inertial_types::{import_alignment, pending_from};
use crate::matrix::import_estimate;
use crate::memory::ForeignRef;
use crate::message::export_message;
use crate::report::Reporter;
use crate::sys;

/// What both strategy kinds share.
macro_rules! common_strategy {
    ($name:ident, $c:ident) => {
        #[doc = concat!("A C `", stringify!($c), "`.")]
        pub struct $name {
            strategy: ForeignRef<sys::$c>,
            report: Reporter,
        }

        impl crate::memory::Wraps<sys::$c> for $name {
            fn wrapped(&self) -> &ForeignRef<sys::$c> {
                &self.strategy
            }
        }

        impl $name {
            /// Wrap the C strategy.
            pub fn new(strategy: ForeignRef<sys::$c>) -> Self {
                Self {
                    strategy,
                    report: Reporter::default(),
                }
            }

            /// Log messages that won't convert to `mediator`, instead of
            /// dropping them silently.
            pub fn logging_to(mut self, mediator: Arc<dyn Mediator>) -> Self {
                self.report = Reporter::to(Some(mediator));
                self
            }
        }

        impl InitializationStrategy for $name {
            /// "Any" if the strategy doesn't specify, so nobody keeps a vehicle
            /// still for no reason.
            fn motion_needed(&self) -> MotionNeeded {
                self.strategy
                    .common()
                    .request_motion_needed()
                    .map_or(MotionNeeded::Either, motion_from)
            }

            fn process_message(&self, message: Arc<PntosMessage>) {
                match export_message(&message) {
                    Ok(exported) => {
                        let _ = self.strategy.common().process_pntos_message(exported);
                    }
                    Err(e) => self.report.dropped("the initialization strategy", &e),
                }
            }
        }
    };
}

common_strategy!(
    ForeignInertialInitialization,
    PntosInertialInitializationStrategy
);
common_strategy!(ForeignEwcInitialization, PntosEwcInitializationStrategy);

impl InertialInitializationStrategy for ForeignInertialInitialization {
    /// NULL is `Failed`, since the header forbids it. So is `good` with
    /// no solution, or an unknown status.
    fn solution(&self) -> InitialInertialSolution {
        let failed = InitialInertialSolution::Pending(PendingStatus::Failed);
        match self.strategy.request_solution() {
            Ok(Some(solution)) => import_alignment(&solution).unwrap_or(failed),
            _ => failed,
        }
    }
}

impl EwcInitializationStrategy for ForeignEwcInitialization {
    /// NULL is `Waiting`, which the header allows below `good`.
    fn solution(&self) -> InitialEstimate {
        let Ok(Some(solution)) = self.strategy.request_solution() else {
            return InitialEstimate::Pending(PendingStatus::Waiting);
        };
        let status = solution.get().status;
        if status != sys::PntosInitializationStatus::PNTOS_INITIALIZED_GOOD {
            return InitialEstimate::Pending(pending_from(status).unwrap_or(PendingStatus::Failed));
        }
        // `good` promises an estimate.
        let estimate = solution
            .estimate_with_covariance()
            .and_then(|e| import_estimate(&e).ok());
        match estimate {
            Some(estimate) => InitialEstimate::Ready {
                time: TypeTimestamp {
                    elapsed_nsec: solution.get().time.elapsed_nsec,
                },
                estimate,
            },
            None => InitialEstimate::Pending(PendingStatus::Failed),
        }
    }
}

/// Unknown values become "any", which asks nothing of the caller.
fn motion_from(value: sys::PntosInitializationMotionNeeded::Type) -> MotionNeeded {
    match value {
        sys::PntosInitializationMotionNeeded::PNTOS_NO_MOTION => MotionNeeded::Stationary,
        sys::PntosInitializationMotionNeeded::PNTOS_MOTION_NEEDED => MotionNeeded::Dynamic,
        _ => MotionNeeded::Either,
    }
}

/// The C value for a strategy type.
pub(crate) fn initialization_type(kind: InitializationType) -> sys::PntosInitializationType::Type {
    match kind {
        InitializationType::Inertial => {
            sys::PntosInitializationType::PNTOS_INERTIAL_INITIALIZATION_STRATEGY
        }
        InitializationType::EstimateWithCovariance => {
            sys::PntosInitializationType::PNTOS_EWC_INITIALIZATION_STRATEGY
        }
        InitializationType::Unrecognized(v) => v,
        _ => sys::PntosInitializationType::PNTOS_INERTIAL_INITIALIZATION_STRATEGY,
    }
}

/// A C strategy's type, from the `type` field of what the plugin returned.
pub(crate) fn kind_of(
    strategy: &ForeignRef<sys::PntosCommonInitializationStrategy>,
) -> Result<InitializationType, Error> {
    match strategy.type_() {
        sys::PntosInitializationType::PNTOS_INERTIAL_INITIALIZATION_STRATEGY => {
            Ok(InitializationType::Inertial)
        }
        sys::PntosInitializationType::PNTOS_EWC_INITIALIZATION_STRATEGY => {
            Ok(InitializationType::EstimateWithCovariance)
        }
        other => Err(Error::Other(alloc::format!(
            "initialization strategy type {other} is from a newer pntOS than this build"
        ))),
    }
}
