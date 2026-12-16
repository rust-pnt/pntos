//! Initialisation, which bootstraps the estimation chain.
//!
//! A strategy watches sensor data until it can provide the platform's position
//! and attitude: the `alignment` for `InertialPlugin::new_inertial`, and the
//! initial estimate for `StandardFusionEngine::add_state_block`.
//!
//! You create a strategy, feed it messages, poll it, and use the answer. It
//! has no subscriptions, no outputs, no [`Plugin::init`] and no identity in
//! the system. It lasts as long as its [`Arc`].
//!
//! The `status` methods read the solution, so status and payload always
//! agree.
//!
//! Header errata: `new_initialization_strategy` documents the inertial strategy as
//! "castable to PntosInitialInertialSolution". It's actually a
//! `PntosInertialInitializationStrategy`. And `process_pntos_message` is
//! documented as returning a status, but returns `void`.

use alloc::format;
use alloc::sync::Arc;
use core::fmt;

use aspn::TypeTimestamp;

use crate::error::{Error, Result};
use crate::inertial::InertialErrors;
use crate::message::PntosMessage;
use crate::plugin::Plugin;
use crate::state_modeling::{EstimateWithCovariance, Matrix};

/// What kind of answer a strategy provides, which also sets the trait
/// [`InitializationPlugin::new_strategy`] returns.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum InitializationType {
    /// An ASPN solution to align an inertial, possibly with sensor error
    /// estimates. See [`InertialInitializationStrategy`].
    Inertial,
    /// An initial estimate and covariance for a state block. See
    /// [`EwcInitializationStrategy`].
    EstimateWithCovariance,
    /// A type from a newer pntOS revision, with its raw value.
    Unrecognized(u32),
}

impl fmt::Display for InitializationType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Inertial => f.write_str("inertial"),
            Self::EstimateWithCovariance => f.write_str("estimate with covariance"),
            Self::Unrecognized(v) => write!(f, "unrecognized({v})"),
        }
    }
}

/// Initialisation progress: `Waiting`, `Coarse`, `Fine`, `Good`, with
/// `Failed` possible from any of them. A failed strategy may restart.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum InitializationStatus {
    /// Waiting for usable data.
    Waiting,
    /// Working towards a first answer.
    Coarse,
    /// Refining a coarse answer that isn't usable yet.
    Fine,
    /// Usable. Inertials and filters can only start from this.
    Good,
    /// Failed. It may restart.
    Failed,
}

impl fmt::Display for InitializationStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Waiting => "waiting",
            Self::Coarse => "initializing coarse",
            Self::Fine => "initializing fine",
            Self::Good => "initialized good",
            Self::Failed => "initialization failed",
        })
    }
}

/// Every status except [`InitializationStatus::Good`], for a solution that
/// has no answer yet.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum PendingStatus {
    /// Waiting for usable data.
    Waiting,
    /// Working towards a first answer.
    Coarse,
    /// Refining a coarse answer that isn't usable yet.
    Fine,
    /// Failed. It may restart.
    Failed,
}

impl PendingStatus {
    /// The matching [`InitializationStatus`]. Never `Good`.
    pub fn status(self) -> InitializationStatus {
        match self {
            Self::Waiting => InitializationStatus::Waiting,
            Self::Coarse => InitializationStatus::Coarse,
            Self::Fine => InitializationStatus::Fine,
            Self::Failed => InitializationStatus::Failed,
        }
    }

    /// The reverse, or `None` for [`InitializationStatus::Good`]. When
    /// importing from C, `None` means the container must have a payload.
    pub fn from_status(status: InitializationStatus) -> Option<Self> {
        match status {
            InitializationStatus::Waiting => Some(Self::Waiting),
            InitializationStatus::Coarse => Some(Self::Coarse),
            InitializationStatus::Fine => Some(Self::Fine),
            InitializationStatus::Failed => Some(Self::Failed),
            InitializationStatus::Good => None,
        }
    }
}

/// What the platform needs to do for a strategy to work. Callers must respect
/// this, since a strategy can't reject data.
///
/// The C name `PNTOS_NO_MOTION` means "stationary data is required", but
/// reads like "no motion required", hence the different names here.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum MotionNeeded {
    /// The platform must be stationary.
    Stationary,
    /// The platform must be moving.
    Dynamic,
    /// Either is fine.
    Either,
}

impl MotionNeeded {
    /// Finishes the sentence "the alignment needs ..."
    pub fn describe(self) -> &'static str {
        match self {
            Self::Stationary => "the platform held still",
            Self::Dynamic => "the platform moving",
            Self::Either => "no particular motion",
            // No wildcard, so new variants have to be named here.
        }
    }
}

/// Which [`InertialErrors`] terms an initial covariance covers, in order.
///
/// Same order as `PntosStandardInertialErrors`: accelerometer biases (m/s²),
/// gyro biases (rad/s), and for [`InertialErrorTerms::Full`] the accelerometer
/// and gyro scale factors (unitless). Each is X-Y-Z in the sensor frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum InertialErrorTerms {
    /// 6x6: accelerometer and gyro biases.
    Biases,
    /// 12x12: biases and scale factors.
    Full,
}

impl InertialErrorTerms {
    /// The covariance size: 6 or 12.
    pub fn dimension(self) -> usize {
        match self {
            Self::Biases => 6,
            Self::Full => 12,
        }
    }

    /// The terms for a covariance of this size, or `None` unless it's 6 or
    /// 12.
    pub fn from_dimension(dimension: usize) -> Option<Self> {
        match dimension {
            6 => Some(Self::Biases),
            12 => Some(Self::Full),
            _ => None,
        }
    }
}

/// A covariance of inertial error terms, tagged with which terms it covers.
/// Only the shape is checked.
#[derive(Debug, Clone, PartialEq)]
pub struct InertialErrorCovariance {
    terms: InertialErrorTerms,
    covariance: Matrix,
}

impl InertialErrorCovariance {
    /// A 6x6 over accelerometer and gyro biases.
    pub fn biases(covariance: Matrix) -> Result<Self> {
        Self::checked(InertialErrorTerms::Biases, covariance)
    }

    /// A 12x12 over biases and scale factors.
    pub fn full(covariance: Matrix) -> Result<Self> {
        Self::checked(InertialErrorTerms::Full, covariance)
    }

    /// Infer the terms from the matrix size, for matrices coming from C.
    /// Prefer [`InertialErrorCovariance::biases`] or
    /// [`InertialErrorCovariance::full`] when you know them.
    pub fn from_matrix(covariance: Matrix) -> Result<Self> {
        let (rows, cols) = (covariance.nrows(), covariance.ncols());
        if rows != cols {
            return Err(Error::Dimension(format!(
                "inertial error covariance must be square, got {rows}x{cols}"
            )));
        }
        let terms = InertialErrorTerms::from_dimension(rows).ok_or_else(|| {
            Error::Dimension(format!(
                "inertial error covariance must be 6x6 (biases) or 12x12 (full), got {rows}x{cols}"
            ))
        })?;
        Ok(Self { terms, covariance })
    }

    /// Which terms the rows and columns are.
    pub fn terms(&self) -> InertialErrorTerms {
        self.terms
    }

    /// The matrix.
    pub fn matrix(&self) -> &Matrix {
        &self.covariance
    }

    fn checked(terms: InertialErrorTerms, covariance: Matrix) -> Result<Self> {
        let n = terms.dimension();
        let (rows, cols) = (covariance.nrows(), covariance.ncols());
        if rows != n || cols != n {
            let over = match terms {
                InertialErrorTerms::Biases => "biases",
                InertialErrorTerms::Full => "biases and scale factors",
            };
            return Err(Error::Dimension(format!(
                "inertial error covariance over {over} must be {n}x{n}, got {rows}x{cols}"
            )));
        }
        Ok(Self { terms, covariance })
    }
}

/// Sensor errors with their covariance. Either can be null in C, but they're
/// only useful together.
#[derive(Debug, Clone, PartialEq)]
pub struct InitialInertialErrors {
    /// The errors and their time.
    pub errors: InertialErrors,
    /// Their covariance.
    pub covariance: InertialErrorCovariance,
}

/// A usable alignment. `solution` is required because its
/// `time_of_validity` is the only timestamp here.
#[derive(Debug, Clone)]
pub struct InertialAlignment {
    /// The alignment as an ASPN message, usually a
    /// `measurement_position_velocity_attitude`. The inertial's
    /// `request_reset_message_types` lists what it accepts.
    pub solution: Arc<PntosMessage>,
    /// Estimated sensor errors, or `None` for a static alignment. These go to
    /// the inertial's `correct_sensor_errors`, so a filter mustn't correct
    /// for them as well.
    pub inertial_errors: Option<InitialInertialErrors>,
}

impl InertialAlignment {
    /// The alignment time, from the solution.
    pub fn time(&self) -> TypeTimestamp {
        self.solution.time_of_validity()
    }
}

/// The answer from an [`InertialInitializationStrategy`]. There's no
/// cross-covariance between solution and sensor errors because C has nowhere
/// to put it.
#[derive(Debug, Clone)]
pub enum InitialInertialSolution {
    /// Not ready yet.
    Pending(PendingStatus),
    /// Ready. Always [`InitializationStatus::Good`].
    Ready(InertialAlignment),
}

impl InitialInertialSolution {
    /// `Good` if ready, otherwise the pending status.
    pub fn status(&self) -> InitializationStatus {
        match self {
            Self::Pending(pending) => pending.status(),
            Self::Ready(_) => InitializationStatus::Good,
        }
    }

    /// The alignment, if it is ready.
    pub fn ready(&self) -> Option<&InertialAlignment> {
        match self {
            Self::Ready(alignment) => Some(alignment),
            Self::Pending(_) => None,
        }
    }
}

/// The answer from an [`EwcInitializationStrategy`].
#[derive(Debug, Clone)]
pub enum InitialEstimate {
    /// Not ready yet.
    Pending(PendingStatus),
    /// Ready.
    Ready {
        /// When `estimate` applies.
        time: TypeTimestamp,
        /// The estimate and its covariance.
        estimate: EstimateWithCovariance,
    },
}

impl InitialEstimate {
    /// `Good` if ready, otherwise the pending status.
    pub fn status(&self) -> InitializationStatus {
        match self {
            Self::Pending(pending) => pending.status(),
            Self::Ready { .. } => InitializationStatus::Good,
        }
    }

    /// The time and the estimate, if they are ready.
    pub fn ready(&self) -> Option<(TypeTimestamp, &EstimateWithCovariance)> {
        match self {
            Self::Ready { time, estimate } => Some((*time, estimate)),
            Self::Pending(_) => None,
        }
    }
}

/// An initialisation strategy (`PntosCommonInitializationStrategy`). Status
/// comes from the solution instead of a method here.
pub trait InitializationStrategy: core::any::Any + Send + Sync {
    /// What the platform needs to be doing right now. Can change as the
    /// strategy moves through phases.
    fn motion_needed(&self) -> MotionNeeded;

    /// Feed it a message.
    ///
    /// There's no way to ask which types a strategy wants, so callers pass
    /// everything or filter by configured source. Log anything discarded.
    fn process_message(&self, message: Arc<PntosMessage>);
}

/// Produces an ASPN solution to start an inertial, possibly with sensor error
/// estimates.
pub trait InertialInitializationStrategy: InitializationStrategy {
    /// The current answer. Polled often, so keep the real work in
    /// [`InitializationStrategy::process_message`].
    fn solution(&self) -> InitialInertialSolution;

    /// Derived from [`solution`](Self::solution), so the two can't disagree.
    fn status(&self) -> InitializationStatus {
        self.solution().status()
    }
}

/// Produces an initial estimate and covariance. There are no state labels;
/// the meaning comes from configuration, and only the length can be checked
/// against the target block.
pub trait EwcInitializationStrategy: InitializationStrategy {
    /// The current answer. Polled often.
    fn solution(&self) -> InitialEstimate;

    /// Derived from [`solution`](Self::solution).
    fn status(&self) -> InitializationStatus {
        self.solution().status()
    }
}

/// A strategy, by kind.
#[derive(Clone)]
pub enum InitializationStrategyKind {
    /// Aligns an inertial.
    Inertial(Arc<dyn InertialInitializationStrategy>),
    /// Initialises a state block.
    EstimateWithCovariance(Arc<dyn EwcInitializationStrategy>),
}

impl InitializationStrategyKind {
    /// The strategy's type.
    pub fn initialization_type(&self) -> InitializationType {
        match self {
            Self::Inertial(_) => InitializationType::Inertial,
            Self::EstimateWithCovariance(_) => InitializationType::EstimateWithCovariance,
        }
    }

    /// The strategy, if it aligns an inertial.
    pub fn inertial(&self) -> Option<&Arc<dyn InertialInitializationStrategy>> {
        match self {
            Self::Inertial(strategy) => Some(strategy),
            Self::EstimateWithCovariance(_) => None,
        }
    }

    /// The strategy, if it initialises a state block.
    pub fn estimate_with_covariance(&self) -> Option<&Arc<dyn EwcInitializationStrategy>> {
        match self {
            Self::EstimateWithCovariance(strategy) => Some(strategy),
            Self::Inertial(_) => None,
        }
    }

    /// The status of the strategy.
    pub fn status(&self) -> InitializationStatus {
        match self {
            Self::Inertial(strategy) => strategy.status(),
            Self::EstimateWithCovariance(strategy) => strategy.status(),
        }
    }
}

/// Creates initialisation strategies, of either or both types, each from its
/// own config group.
pub trait InitializationPlugin: Plugin {
    /// Whether this plugin can create this type. [`InitializationPlugin::new_strategy`]
    /// can still fail with [`Error::Config`] for a bad group.
    fn supports(&self, initialization_type: InitializationType) -> bool;

    /// Create a strategy of `initialization_type`, configured from the
    /// registry group `config_group`. A plugin can reject `None` with
    /// [`Error::Config`].
    fn new_strategy(
        &self,
        initialization_type: InitializationType,
        config_group: Option<&str>,
    ) -> Result<InitializationStrategyKind>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_covariance_of_the_wrong_size_is_rejected_rather_than_reinterpreted() {
        assert!(matches!(
            InertialErrorCovariance::biases(Matrix::identity(12, 12)),
            Err(Error::Dimension(_))
        ));
        assert!(matches!(
            InertialErrorCovariance::full(Matrix::identity(6, 6)),
            Err(Error::Dimension(_))
        ));
        assert!(matches!(
            InertialErrorCovariance::from_matrix(Matrix::identity(9, 9)),
            Err(Error::Dimension(_))
        ));
        assert!(matches!(
            InertialErrorCovariance::from_matrix(Matrix::zeros(6, 12)),
            Err(Error::Dimension(_))
        ));
    }

    #[test]
    fn the_abi_import_path_recovers_the_ordering_from_the_dimension() {
        let biases = InertialErrorCovariance::from_matrix(Matrix::identity(6, 6)).unwrap();
        assert_eq!(biases.terms(), InertialErrorTerms::Biases);
        let full = InertialErrorCovariance::from_matrix(Matrix::identity(12, 12)).unwrap();
        assert_eq!(full.terms(), InertialErrorTerms::Full);
        assert_eq!(full.matrix().nrows(), InertialErrorTerms::Full.dimension());
    }

    #[test]
    fn a_pending_answer_can_never_report_a_good_initialisation() {
        for pending in [
            PendingStatus::Waiting,
            PendingStatus::Coarse,
            PendingStatus::Fine,
            PendingStatus::Failed,
        ] {
            let solution = InitialInertialSolution::Pending(pending);
            assert_ne!(solution.status(), InitializationStatus::Good);
            assert!(solution.ready().is_none());

            let estimate = InitialEstimate::Pending(pending);
            assert_ne!(estimate.status(), InitializationStatus::Good);
            assert!(estimate.ready().is_none());
        }
    }

    #[test]
    fn good_is_the_one_status_a_pending_answer_cannot_be_built_from() {
        assert_eq!(PendingStatus::from_status(InitializationStatus::Good), None);
        for status in [
            InitializationStatus::Waiting,
            InitializationStatus::Coarse,
            InitializationStatus::Fine,
            InitializationStatus::Failed,
        ] {
            assert_eq!(
                PendingStatus::from_status(status).map(PendingStatus::status),
                Some(status)
            );
        }
    }

    #[test]
    fn what_the_alignment_needs_reads_as_english() {
        for (needed, expected) in [
            (
                MotionNeeded::Stationary,
                "the alignment needs the platform held still",
            ),
            (
                MotionNeeded::Dynamic,
                "the alignment needs the platform moving",
            ),
            (
                MotionNeeded::Either,
                "the alignment needs no particular motion",
            ),
        ] {
            let sentence = alloc::format!("the alignment needs {}", needed.describe());
            assert_eq!(sentence, expected);
            // Descriptions are lower case. Variant names aren't.
            assert!(
                !needed
                    .describe()
                    .chars()
                    .next()
                    .is_some_and(char::is_uppercase),
                "{needed:?} is spelling itself"
            );
        }
    }
}
