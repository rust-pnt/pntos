//! Inertial data: forces and rates, sensor errors and alignments.

use alloc::string::String;
use alloc::sync::Arc;

use aspn::TypeTimestamp;
use pntos_api::inertial::{ForcesAndRates, InertialErrors};
use pntos_api::initialization::{
    InertialAlignment, InertialErrorCovariance, InitialInertialErrors, InitialInertialSolution,
};
use pntos_api::{Error, Result};

use crate::containers;
use crate::matrix::{export_matrix, import_matrix};
use crate::memory::ForeignRef;
use crate::message::{export_message, import_message};
use crate::sys;

/// Export forces and rates to C, in an ASPN IMU message reused for
/// specific force in `meas_accel` (NED) and rotation rate in `meas_gyro`. Only
/// the `frame` field shows this.
pub fn export_forces_and_rates(
    f: &ForcesAndRates,
) -> Result<ForeignRef<sys::PntosInertialForcesRates>> {
    let imu = aspn::MeasurementImu {
        header: aspn::TypeHeader {
            vendor_id: 0,
            device_id: 0,
            context_id: 0,
            sequence_id: 0,
        },
        time_of_validity: f.time,
        // Specific force and angular rate.
        IMU_type: aspn::MeasurementImuImuType::Sampled,
        meas_accel: f.specific_force_ned,
        meas_gyro: f.angular_rate_sensor,
        integrity: alloc::boxed::Box::new([]),
    };
    Ok(containers::forces_rates(
        &imu,
        sys::PntosInertialFrame::PNTOS_INERTIAL_FRAME_NED,
    )?)
}

/// Export sensor errors to C. The time isn't included. C passes it separately
/// to `correct_sensor_errors`.
pub fn export_errors(e: &InertialErrors) -> ForeignRef<sys::PntosStandardInertialErrors> {
    containers::inertial_errors(
        e.accel_biases,
        e.gyro_biases,
        e.accel_scale_factors,
        e.gyro_scale_factors,
    )
}

/// Read sensor errors from C, with the separately passed time.
pub fn import_errors(time: TypeTimestamp, e: &sys::PntosStandardInertialErrors) -> InertialErrors {
    InertialErrors {
        time,
        accel_biases: e.accel_biases,
        gyro_biases: e.gyro_biases,
        accel_scale_factors: e.accel_scale_factors,
        gyro_scale_factors: e.gyro_scale_factors,
    }
}

/// Read an alignment from C. The other fields are only promised at
/// `PNTOS_INITIALIZED_GOOD`, so anything less is
/// [`InitialInertialSolution::Pending`].
pub fn import_alignment(
    at: &ForeignRef<sys::PntosInitialInertialSolution>,
) -> Result<InitialInertialSolution> {
    let status = at.get().status;
    if status != sys::PntosInitializationStatus::PNTOS_INITIALIZED_GOOD {
        return Ok(InitialInertialSolution::Pending(
            pending_from(status).ok_or_else(|| {
                Error::Other(alloc::format!(
                    "initialization status {status} is from a newer pntOS than this build"
                ))
            })?,
        ));
    }

    let solution = at.solution().ok_or_else(|| {
        Error::Other(String::from(
            "an alignment with the status `good` must have a solution",
        ))
    })?;
    let solution = Arc::new(import_message(&solution)?);
    let time = solution.time_of_validity();

    // Errors and covariance come as a pair.
    let inertial_errors = match at.inertial_errors() {
        None => None,
        Some(errors) => {
            let errors = import_errors(time, errors.get());
            let covariance = at.inertial_error_covariance().ok_or_else(|| {
                Error::Other(String::from("sensor errors must have a covariance"))
            })?;
            // 6 for biases, 12 with scale factors.
            let covariance = InertialErrorCovariance::from_matrix(import_matrix(&covariance)?)?;
            Some(InitialInertialErrors { errors, covariance })
        }
    };

    Ok(InitialInertialSolution::Ready(InertialAlignment {
        solution,
        inertial_errors,
    }))
}

/// Export an alignment to C. A pending one only sets the status, since
/// readers mustn't look at the rest.
pub fn export_alignment(
    alignment: &InitialInertialSolution,
) -> Result<ForeignRef<sys::PntosInitialInertialSolution>> {
    let Some(ready) = alignment.ready() else {
        return Ok(containers::initial_inertial_solution(
            None,
            None,
            None,
            status_of(alignment.status()),
        ));
    };
    let errors = ready.inertial_errors.as_ref();
    Ok(containers::initial_inertial_solution(
        Some(export_message(&ready.solution)?),
        errors.map(|e| export_errors(&e.errors)),
        errors.map(|e| export_matrix(e.covariance.matrix())),
        sys::PntosInitializationStatus::PNTOS_INITIALIZED_GOOD,
    ))
}

pub(crate) fn status_of(
    status: pntos_api::initialization::InitializationStatus,
) -> sys::PntosInitializationStatus::Type {
    use pntos_api::initialization::InitializationStatus as S;
    match status {
        S::Waiting => sys::PntosInitializationStatus::PNTOS_WAITING,
        S::Coarse => sys::PntosInitializationStatus::PNTOS_INITIALIZING_COARSE,
        S::Fine => sys::PntosInitializationStatus::PNTOS_INITIALIZING_FINE,
        S::Good => sys::PntosInitializationStatus::PNTOS_INITIALIZED_GOOD,
        S::Failed => sys::PntosInitializationStatus::PNTOS_INITIALIZATION_FAILED,
        // Future statuses become `PNTOS_WAITING`, since only `good` promises a
        // payload.
        _ => sys::PntosInitializationStatus::PNTOS_WAITING,
    }
}

pub(crate) fn pending_from(
    status: sys::PntosInitializationStatus::Type,
) -> Option<pntos_api::initialization::PendingStatus> {
    use pntos_api::initialization::PendingStatus as P;
    match status {
        sys::PntosInitializationStatus::PNTOS_WAITING => Some(P::Waiting),
        sys::PntosInitializationStatus::PNTOS_INITIALIZING_COARSE => Some(P::Coarse),
        sys::PntosInitializationStatus::PNTOS_INITIALIZING_FINE => Some(P::Fine),
        sys::PntosInitializationStatus::PNTOS_INITIALIZATION_FAILED => Some(P::Failed),
        _ => None,
    }
}
