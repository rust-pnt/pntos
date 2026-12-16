//! Wrapping a C inertial as an [`Inertial`] or [`InertialMechanization`].
//!
//! Only `inertial_type` shows whether the mechanization functions exist.
//! `process_pntos_message` and `reset_solution` return nothing, so we can't
//! tell when a C inertial rejects a message.

use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;

use aspn::TypeTimestamp;
use pntos_api::inertial::{
    ForcesAndRates, Inertial, InertialErrors, InertialMechanization, InertialType, SolutionRange,
};
use pntos_api::{Error, Mediator, PntosMessage, PntosMessageType, Result};

use crate::inertial_types::{export_errors, import_errors};
use crate::memory::ForeignRef;
use crate::message::{export_message, import_message};
use crate::report::Reporter;
use crate::sys;

/// A C inertial.
pub struct ForeignInertial {
    inertial: ForeignRef<sys::PntosCommonInertial>,
    report: Reporter,
}

/// A C inertial mechanization.
pub struct ForeignMechanization {
    common: ForeignInertial,
    mechanization: ForeignRef<sys::PntosStandardInertialMechanization>,
}

impl crate::memory::Wraps<sys::PntosCommonInertial> for ForeignInertial {
    fn wrapped(&self) -> &ForeignRef<sys::PntosCommonInertial> {
        &self.inertial
    }
}

impl ForeignInertial {
    /// Wrap a C inertial.
    pub fn new(inertial: ForeignRef<sys::PntosCommonInertial>) -> Self {
        Self {
            inertial,
            report: Reporter::default(),
        }
    }

    /// Log messages that won't convert to `mediator`, instead of dropping
    /// them silently.
    pub fn logging_to(mut self, mediator: Arc<dyn Mediator>) -> Self {
        self.report = Reporter::to(Some(mediator));
        self
    }

    /// The mechanization this inertial is part of, if it is one.
    pub fn kind(&self) -> InertialType {
        match self.inertial.inertial_type() {
            sys::PntosInertialType::PNTOS_STANDARD_INERTIAL_MECHANIZATION => {
                InertialType::StandardMechanization
            }
            sys::PntosInertialType::PNTOS_EXTERNAL_INERTIAL => InertialType::External,
            other => InertialType::Unrecognized(other),
        }
    }
}

impl crate::memory::Wraps<sys::PntosCommonInertial> for ForeignMechanization {
    fn wrapped(&self) -> &ForeignRef<sys::PntosCommonInertial> {
        &self.common.inertial
    }
}

impl crate::memory::Wraps<sys::PntosStandardInertialMechanization> for ForeignMechanization {
    fn wrapped(&self) -> &ForeignRef<sys::PntosStandardInertialMechanization> {
        &self.mechanization
    }
}

impl ForeignMechanization {
    /// Wrap as a mechanization if `inertial_type` is one, otherwise as a
    /// plain inertial.
    pub fn new(
        inertial: ForeignRef<sys::PntosCommonInertial>,
    ) -> core::result::Result<Self, ForeignInertial> {
        match inertial.mechanization() {
            Some(mechanization) => Ok(Self {
                common: ForeignInertial::new(inertial),
                mechanization,
            }),
            None => Err(ForeignInertial::new(inertial)),
        }
    }

    /// Log messages that won't convert to `mediator`, instead of dropping
    /// them silently.
    pub fn logging_to(mut self, mediator: Arc<dyn Mediator>) -> Self {
        self.common.report = Reporter::to(Some(mediator));
        self
    }
}

impl Inertial for ForeignInertial {
    /// `ASPN_UNDEFINED` if the inertial doesn't provide it.
    fn solution_message_type(&self) -> PntosMessageType {
        let ordinal = self.inertial.request_solution_message_type().unwrap_or(0);
        PntosMessageType::from_ordinal(u16::try_from(ordinal).unwrap_or(0))
    }

    fn current_solution(&self) -> Result<Arc<PntosMessage>> {
        let solution = self
            .inertial
            .request_current_solution()?
            .ok_or_else(|| Error::Other(String::from("the inertial has no current solution")))?;
        Ok(Arc::new(import_message(&solution)?))
    }

    fn solution(&self, time: TypeTimestamp) -> Option<Arc<PntosMessage>> {
        let solution = self.inertial.request_solution(to_time(time)).ok()??;
        import_message(&solution).ok().map(Arc::new)
    }

    fn solutions(
        &self,
        times: &[TypeTimestamp],
        range: SolutionRange,
    ) -> Result<Vec<Option<Arc<PntosMessage>>>> {
        let requested: Vec<sys::AspnTypeTimestamp> = times.iter().copied().map(to_time).collect();
        // The trait returns an entry per time, so NULL is an error.
        let array = self
            .inertial
            .request_solutions(&requested, solution_range(range))?
            .ok_or_else(|| {
                Error::Other(String::from(
                    "the inertial gave no answer for the requested times",
                ))
            })?;
        let messages = array.messages().ok_or_else(|| {
            Error::Other(String::from(
                "`PntosMessageArray.data` is null and `num_messages` is not 0",
            ))
        })?;
        if messages.len() != times.len() {
            return Err(Error::Dimension(alloc::format!(
                "asked for {} solutions and got {}",
                times.len(),
                messages.len()
            )));
        }
        Ok(messages
            .into_iter()
            .map(|m| m.and_then(|m| import_message(&m).ok()).map(Arc::new))
            .collect())
    }

    fn time_range(&self) -> Option<(TypeTimestamp, TypeTimestamp)> {
        let earliest = self.inertial.request_earliest_time().ok()?;
        let latest = self.inertial.request_latest_time().ok()?;
        // `[0, 0]` is a valid range for an inertial aligned at the epoch, so
        // ask `is_time_in_range` first and only compare times if it fails.
        let has_range = match self.inertial.is_time_in_range(earliest) {
            Ok(in_range) => in_range,
            Err(_) => latest.elapsed_nsec > earliest.elapsed_nsec,
        };
        has_range.then_some((from_time(earliest), from_time(latest)))
    }

    fn accepted_message_types(&self) -> Vec<PntosMessageType> {
        message_types(self.inertial.request_process_pntos_message_types()).unwrap_or_default()
    }

    fn process_message(&self, message: Arc<PntosMessage>) {
        match export_message(&message) {
            Ok(exported) => {
                let _ = self.inertial.process_pntos_message(exported);
            }
            Err(e) => self.report.dropped("the inertial", &e),
        }
    }

    fn forces_and_rates(&self, time: TypeTimestamp) -> Option<ForcesAndRates> {
        read_forces_and_rates(
            &self
                .inertial
                .request_forces_and_rates(to_time(time))
                .ok()??,
        )
    }

    fn average_forces_and_rates(
        &self,
        from: TypeTimestamp,
        to: TypeTimestamp,
    ) -> Option<ForcesAndRates> {
        let average = self
            .inertial
            .request_average_forces_and_rates(to_time(from), to_time(to))
            .ok()??;
        read_forces_and_rates(&average)
    }
}

impl Inertial for ForeignMechanization {
    fn solution_message_type(&self) -> PntosMessageType {
        self.common.solution_message_type()
    }
    fn current_solution(&self) -> Result<Arc<PntosMessage>> {
        self.common.current_solution()
    }
    fn solution(&self, time: TypeTimestamp) -> Option<Arc<PntosMessage>> {
        self.common.solution(time)
    }
    fn solutions(
        &self,
        times: &[TypeTimestamp],
        range: SolutionRange,
    ) -> Result<Vec<Option<Arc<PntosMessage>>>> {
        self.common.solutions(times, range)
    }
    fn time_range(&self) -> Option<(TypeTimestamp, TypeTimestamp)> {
        self.common.time_range()
    }
    fn accepted_message_types(&self) -> Vec<PntosMessageType> {
        self.common.accepted_message_types()
    }
    fn process_message(&self, message: Arc<PntosMessage>) {
        self.common.process_message(message);
    }
    fn forces_and_rates(&self, time: TypeTimestamp) -> Option<ForcesAndRates> {
        self.common.forces_and_rates(time)
    }
    fn average_forces_and_rates(
        &self,
        from: TypeTimestamp,
        to: TypeTimestamp,
    ) -> Option<ForcesAndRates> {
        self.common.average_forces_and_rates(from, to)
    }
}

impl InertialMechanization for ForeignMechanization {
    /// NULL means it can't be reset: `None`.
    fn reset_message_types(&self) -> Option<Vec<PntosMessageType>> {
        message_types(self.mechanization.request_reset_message_types())
    }

    /// C returns `void`, so a rejected message goes unnoticed.
    fn reset_solution(&self, message: Arc<PntosMessage>) -> Result<()> {
        Ok(self
            .mechanization
            .reset_solution(export_message(&message)?)?)
    }

    /// The C struct has no time, so it's passed separately.
    fn set_sensor_errors(&self, errors: InertialErrors) -> Result<()> {
        Ok(self
            .mechanization
            .correct_sensor_errors(to_time(errors.time), export_errors(&errors))?)
    }

    fn sensor_errors(&self, time: TypeTimestamp) -> Option<InertialErrors> {
        let errors = self
            .mechanization
            .request_sensor_errors(to_time(time))
            .ok()??;
        Some(import_errors(time, errors.get()))
    }
}

/// A returned message type array's entries, or `None` for NULL or an error.
fn message_types(
    array: core::result::Result<Option<ForeignRef<sys::PntosMessageTypeArray>>, crate::BridgeError>,
) -> Option<Vec<PntosMessageType>> {
    let array = array.ok()??;
    Some(
        array
            .types()
            .unwrap_or_default()
            .iter()
            .filter_map(|&t| u16::try_from(t).ok())
            .map(PntosMessageType::from_ordinal)
            .collect(),
    )
}

/// The forces and rates, or `None` for an unknown frame, since the numbers
/// mean nothing without it.
fn read_forces_and_rates(f: &ForeignRef<sys::PntosInertialForcesRates>) -> Option<ForcesAndRates> {
    if f.get().frame != sys::PntosInertialFrame::PNTOS_INERTIAL_FRAME_NED {
        return None;
    }
    let imu = f.forces_and_rates()?;
    Some(ForcesAndRates {
        time: from_time(imu.time_of_validity),
        specific_force_ned: imu.meas_accel,
        angular_rate_sensor: imu.meas_gyro,
    })
}

fn solution_range(range: SolutionRange) -> sys::PntosInertialSolutionRangeType::Type {
    match range {
        SolutionRange::BestKnown => {
            sys::PntosInertialSolutionRangeType::PNTOS_INERTIAL_BEST_KNOWN_SOLUTION
        }
        SolutionRange::Unrecognized(raw) => raw,
        _ => sys::PntosInertialSolutionRangeType::PNTOS_INERTIAL_NO_UPDATES_WITHIN_RANGE,
    }
}

fn to_time(t: TypeTimestamp) -> sys::AspnTypeTimestamp {
    sys::AspnTypeTimestamp {
        elapsed_nsec: t.elapsed_nsec,
    }
}

fn from_time(t: sys::AspnTypeTimestamp) -> TypeTimestamp {
    TypeTimestamp {
        elapsed_nsec: t.elapsed_nsec,
    }
}
