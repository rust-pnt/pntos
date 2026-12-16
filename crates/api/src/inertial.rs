//! Inertials: the free-running half of a loosely-coupled INS.
//!
//! An inertial takes IMU messages and returns a navigation solution for
//! any time in its buffer, plus the specific force an error model linearises
//! about. It tracks its own sensor errors, which a filter can correct.
//!
//! One [`InertialPlugin`] can create several inertials. Access isn't
//! serialised, so every method takes `&self`.
//!
//! There's no `is_time_in_range`: its answer "is only valid until another
//! method (for example, process_pntos_message) is called", so checking first
//! isn't safe. Methods that read the buffer return [`Option`] instead, and
//! [`Inertial::time_range`] is informational only.
//!
//! [`InertialKind`] has two variants because the headers only have structs
//! for two of the three [`InertialType`]s.

use alloc::sync::Arc;
use alloc::vec::Vec;
use core::fmt;

use aspn::TypeTimestamp;

use crate::error::Result;
use crate::message::{PntosMessage, PntosMessageType};
use crate::plugin::Plugin;

/// Which inertial model to create (`PntosInertialType`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum InertialType {
    /// Standard strapdown: "exactly three orthogonal gyros and three
    /// orthogonal accelerometers that are aligned with each other", which
    /// define the sensor frame. Creates an [`InertialKind::Mechanization`].
    StandardMechanization,

    /// Something else mechanises the IMU and this just buffers its output, so
    /// sensor errors can't be read or set and the solution can't be reset.
    /// Creates an [`InertialKind::External`].
    External,

    /// Misaligned gyros and accelerometers, or more than three non-orthogonal
    /// sensors of a kind. The headers mark it "(unimplemented)", so
    /// [`InertialPlugin::supports`] always returns `false`. The variant exists
    /// so a config asking for it can be rejected.
    NonOrthogonalMechanization,

    /// A model from a newer pntOS revision, with its raw value.
    Unrecognized(u32),
}

impl fmt::Display for InertialType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::StandardMechanization => "standard mechanization",
            Self::External => "external",
            Self::NonOrthogonalMechanization => "non-orthogonal mechanization",
            // No wildcard, so new variants have to be named here.
            Self::Unrecognized(v) => return write!(f, "unrecognized({v})"),
        })
    }
}

/// Whether a run of solutions includes resets
/// (`PntosInertialSolutionRangeType`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum SolutionRange {
    /// The best solution, including resets. It can jump at each reset, so
    /// don't difference two of them.
    BestKnown,

    /// Free-running from the first time in the run, ignoring later resets.
    /// Use this for differencing. It's why [`Inertial::solutions`] needs
    /// ascending times.
    NoUpdatesWithinRange,

    /// A mode from a newer pntOS revision. [`Inertial::solutions`] rejects
    /// it.
    Unrecognized(u32),
}

/// Specific force and angular rate, in m/s² and rad/s.
///
/// The C ABI's only frame is `PNTOS_INERTIAL_FRAME_NED`, but despite the name
/// the force is in NED and the rate in the sensor frame. The field names show
/// which is which.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ForcesAndRates {
    /// When these values apply. For
    /// [`Inertial::average_forces_and_rates`], the time of the average.
    pub time: TypeTimestamp,
    /// Specific force, north-east-down, m/s².
    pub specific_force_ned: [f64; 3],
    /// Angular rate of the sensor relative to the inertial frame, resolved in
    /// the *sensor* frame, rad/s.
    pub angular_rate_sensor: [f64; 3],
}

/// An inertial's estimate of its own sensor errors at a point in time
/// (`PntosStandardInertialErrors` plus the time).
///
/// pntOS doesn't define the sign conventions (whether biases are added or
/// subtracted, which side scale factors go), so only the implementation knows
/// them. That's why feedback is read-modify-write through
/// [`InertialMechanization::sensor_errors`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct InertialErrors {
    /// When these errors apply.
    pub time: TypeTimestamp,
    /// Accelerometer biases in the sensor's X-Y-Z frame, m/s².
    pub accel_biases: [f64; 3],
    /// Gyro biases in the sensor's X-Y-Z frame, rad/s.
    pub gyro_biases: [f64; 3],
    /// Accelerometer scale factor errors, unitless.
    pub accel_scale_factors: [f64; 3],
    /// Gyro scale factor errors, unitless.
    pub gyro_scale_factors: [f64; 3],
}

impl InertialErrors {
    /// All zero at `time`. Writing this with
    /// [`InertialMechanization::set_sensor_errors`] clears any earlier
    /// correction.
    pub fn zero(time: TypeTimestamp) -> Self {
        Self {
            time,
            accel_biases: [0.0; 3],
            gyro_biases: [0.0; 3],
            accel_scale_factors: [0.0; 3],
            gyro_scale_factors: [0.0; 3],
        }
    }
}

/// An inertial (`PntosCommonInertial`). External inertials only have these
/// methods. An [`InertialMechanization`] can also be corrected.
pub trait Inertial: core::any::Any + Send + Sync {
    /// The message type of the solutions, usually a PVA.
    fn solution_message_type(&self) -> PntosMessageType;

    /// The latest solution. Can fail, even though the C ABI declares it
    /// non-nullable.
    fn current_solution(&self) -> Result<Arc<PntosMessage>>;

    /// The solution at `time`, interpolated if the implementation does that.
    /// `None` if `time` is outside [`Inertial::time_range`].
    fn solution(&self, time: TypeTimestamp) -> Option<Arc<PntosMessage>>;

    /// One solution per entry in `times`, `None` where the time isn't
    /// buffered.
    ///
    /// Fails if `times` isn't ascending or the inertial doesn't support
    /// `range`. [`SolutionRange`] is relative to the first time.
    fn solutions(
        &self,
        times: &[TypeTimestamp],
        range: SolutionRange,
    ) -> Result<Vec<Option<Arc<PntosMessage>>>>;

    /// The first and last buffered times, or `None` if the buffer is empty.
    /// Stale as soon as another method is called.
    fn time_range(&self) -> Option<(TypeTimestamp, TypeTimestamp)>;

    /// Message types [`Inertial::process_message`] accepts: usually IMU for a
    /// mechanisation, or the solution type for an external inertial.
    fn accepted_message_types(&self) -> Vec<PntosMessageType>;

    /// Add a message to the buffer. Messages of types not in
    /// [`Inertial::accepted_message_types`] are silently dropped, since the C
    /// function returns `void`.
    fn process_message(&self, message: Arc<PntosMessage>);

    /// Specific force and angular rate at `time`, for linearising an error
    /// model. `None` if `time` isn't buffered.
    fn forces_and_rates(&self, time: TypeTimestamp) -> Option<ForcesAndRates>;

    /// The average over `[from, to]`, if at least one end is buffered. It
    /// doesn't report how much of the interval it covered, so check
    /// [`Inertial::time_range`] first.
    fn average_forces_and_rates(
        &self,
        from: TypeTimestamp,
        to: TypeTimestamp,
    ) -> Option<ForcesAndRates>;
}

/// An inertial that mechanises raw IMU data and can be corrected
/// (`PntosStandardInertialMechanization`).
pub trait InertialMechanization: Inertial {
    /// Message types [`InertialMechanization::reset_solution`] accepts, or
    /// `None` if it can't be reset. Never an empty list.
    fn reset_message_types(&self) -> Option<Vec<PntosMessageType>>;

    /// Reset the solution from `message`. A partial message resets only what
    /// it has: a position-only message leaves velocity and attitude alone.
    ///
    /// Fails for types not in
    /// [`InertialMechanization::reset_message_types`]. Over the C ABI, which
    /// returns `void`, the error can only be logged.
    fn reset_solution(&self, message: Arc<PntosMessage>) -> Result<()>;

    /// Replace the sensor errors with `errors`. This overwrites. It doesn't
    /// add, despite the C name `correct_sensor_errors`.
    ///
    /// Errors fed back here mustn't also be corrected in the filter, or
    /// they're applied twice, so the filter must reset the states it passed
    /// in.
    fn set_sensor_errors(&self, errors: InertialErrors) -> Result<()>;

    /// The sensor errors at `time`, or `None` outside
    /// [`Inertial::time_range`]. Read these before
    /// [`InertialMechanization::set_sensor_errors`].
    fn sensor_errors(&self, time: TypeTimestamp) -> Option<InertialErrors>;
}

/// A newly created inertial. Two variants because the headers only have two
/// structs. See [`InertialType::NonOrthogonalMechanization`].
pub enum InertialKind {
    /// A mechanisation, which can be reset and corrected.
    Mechanization(Arc<dyn InertialMechanization>),
    /// An external inertial, which is read-only.
    External(Arc<dyn Inertial>),
}

impl InertialKind {
    /// Either kind as an [`Inertial`].
    pub fn as_inertial(&self) -> Arc<dyn Inertial> {
        match self {
            Self::Mechanization(i) => i.clone(),
            Self::External(i) => i.clone(),
        }
    }
}

/// Creates inertials (`PntosInertialPlugin`), each from its own config group.
/// The plugin doesn't own them once created.
pub trait InertialPlugin: Plugin {
    /// Whether this plugin can create `inertial_type`. Must be `false` for
    /// [`InertialType::NonOrthogonalMechanization`] and
    /// [`InertialType::Unrecognized`].
    fn supports(&self, inertial_type: InertialType) -> bool;

    /// Create an inertial, starting from `alignment`, configured from the
    /// registry group `config_group`.
    ///
    /// Return [`InertialKind::Mechanization`] for
    /// [`InertialType::StandardMechanization`] and [`InertialKind::External`]
    /// for [`InertialType::External`].
    fn new_inertial(
        &self,
        inertial_type: InertialType,
        alignment: Arc<PntosMessage>,
        config_group: Option<&str>,
    ) -> Result<InertialKind>;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::Error;
    use alloc::string::String;
    use alloc::vec;

    struct Stub;

    impl Inertial for Stub {
        fn solution_message_type(&self) -> PntosMessageType {
            PntosMessageType::Marker
        }
        fn current_solution(&self) -> Result<Arc<PntosMessage>> {
            Err(Error::Unavailable(String::new()))
        }
        fn solution(&self, _time: TypeTimestamp) -> Option<Arc<PntosMessage>> {
            None
        }
        fn solutions(
            &self,
            times: &[TypeTimestamp],
            _range: SolutionRange,
        ) -> Result<Vec<Option<Arc<PntosMessage>>>> {
            Ok(times.iter().map(|_| None).collect())
        }
        fn time_range(&self) -> Option<(TypeTimestamp, TypeTimestamp)> {
            None
        }
        fn accepted_message_types(&self) -> Vec<PntosMessageType> {
            vec![PntosMessageType::Marker]
        }
        fn process_message(&self, _message: Arc<PntosMessage>) {}
        fn forces_and_rates(&self, _time: TypeTimestamp) -> Option<ForcesAndRates> {
            None
        }
        fn average_forces_and_rates(
            &self,
            _from: TypeTimestamp,
            _to: TypeTimestamp,
        ) -> Option<ForcesAndRates> {
            None
        }
    }

    impl InertialMechanization for Stub {
        fn reset_message_types(&self) -> Option<Vec<PntosMessageType>> {
            None
        }
        fn reset_solution(&self, _message: Arc<PntosMessage>) -> Result<()> {
            Ok(())
        }
        fn set_sensor_errors(&self, _errors: InertialErrors) -> Result<()> {
            Ok(())
        }
        fn sensor_errors(&self, _time: TypeTimestamp) -> Option<InertialErrors> {
            None
        }
    }

    #[test]
    fn zeroed_errors_carry_the_time_they_were_zeroed_at() {
        let t = TypeTimestamp {
            elapsed_nsec: 1_234,
        };
        let e = InertialErrors::zero(t);
        assert_eq!(e.time, t);
        assert_eq!(e.accel_biases, [0.0; 3]);
        assert_eq!(e.gyro_scale_factors, [0.0; 3]);
    }

    #[test]
    fn a_mechanization_is_reachable_as_a_plain_inertial() {
        let kind = InertialKind::Mechanization(Arc::new(Stub));
        let common = kind.as_inertial();
        assert_eq!(common.solution_message_type(), PntosMessageType::Marker);
    }

    #[test]
    fn a_run_of_solutions_answers_every_requested_time() {
        let stub = Stub;
        let times = [
            TypeTimestamp { elapsed_nsec: 1 },
            TypeTimestamp { elapsed_nsec: 2 },
            TypeTimestamp { elapsed_nsec: 3 },
        ];
        let out = stub.solutions(&times, SolutionRange::BestKnown).unwrap();
        assert_eq!(out.len(), times.len());
    }
}
