use alloc::format;
use core::fmt;

use crate::error::{Error, Result};

use super::*;

/// The estimation model (`PntosFusionType`). Only [`FusionType::Standard`]
/// is implemented.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum FusionType {
    /// Jointly Gaussian states with additive white Gaussian noise.
    Standard,
    /// Weighted particles. **UNSTABLE** in the header.
    Sampled,
    /// Keeps past epochs and reprocesses them. **UNSTABLE** in the header.
    TimeDelayed,
    /// The standard model as a binary blob, e.g. for GPU filters.
    /// **UNSTABLE** in the header.
    StandardCompiled,
    /// A model from a newer pntOS revision, with its raw value.
    Unrecognized(u32),
}

impl fmt::Display for FusionType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let name = match self {
            Self::Standard => "standard",
            Self::Sampled => "sampled",
            Self::TimeDelayed => "time delayed",
            Self::StandardCompiled => "standard compiled",
            Self::Unrecognized(v) => return write!(f, "unrecognized({v})"),
        };
        f.write_str(name)
    }
}

/// What an [`EstimateWithCovariance`] contains
/// (`PntosEstimateWithCovarianceType`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum EwcKind {
    /// A Gaussian mean and covariance, `N` and `NxN`.
    Generic,
    /// An attitude: a quaternion with a 3x3 tilt-error covariance (rad²).
    AttitudeQuaternion,
}

/// An estimate and covariance, either generic or an attitude quaternion. The
/// constructors check the shapes.
#[derive(Debug, Clone, PartialEq)]
pub struct EstimateWithCovariance {
    kind: EwcKind,
    estimate: Vector,
    covariance: Matrix,
}

impl EstimateWithCovariance {
    /// An `N`-element mean with its `NxN` covariance.
    pub fn generic(estimate: Vector, covariance: Matrix) -> Result<Self> {
        let n = estimate.len();
        if covariance.nrows() != n || covariance.ncols() != n {
            return Err(Error::Dimension(format!(
                "a {n}-state estimate needs a {n}x{n} covariance, got {}x{}",
                covariance.nrows(),
                covariance.ncols()
            )));
        }
        Ok(Self {
            kind: EwcKind::Generic,
            estimate,
            covariance,
        })
    }

    /// An attitude. `quaternion` is ASPN's `[a, b, c, d]` with
    /// `a = cos(phi/2)`, and isn't normalised here. `tilt_covariance` is 3x3,
    /// in rad².
    pub fn attitude_quaternion(quaternion: [f64; 4], tilt_covariance: Matrix) -> Result<Self> {
        if tilt_covariance.nrows() != 3 || tilt_covariance.ncols() != 3 {
            return Err(Error::Dimension(format!(
                "an attitude quaternion needs a 3x3 tilt covariance, got {}x{}",
                tilt_covariance.nrows(),
                tilt_covariance.ncols()
            )));
        }
        Ok(Self {
            kind: EwcKind::AttitudeQuaternion,
            estimate: Vector::from_row_slice(&quaternion),
            covariance: tilt_covariance,
        })
    }

    /// Whether this is a generic estimate or a quaternion.
    pub fn kind(&self) -> EwcKind {
        self.kind
    }

    /// The estimate. Check [`EstimateWithCovariance::kind`] first.
    pub fn estimate(&self) -> &Vector {
        &self.estimate
    }

    /// The covariance. 3x3 for an attitude, even though the estimate is 4x1.
    pub fn covariance(&self) -> &Matrix {
        &self.covariance
    }

    /// The estimate and covariance, if generic.
    pub fn as_generic(&self) -> Option<(&Vector, &Matrix)> {
        match self.kind {
            EwcKind::Generic => Some((&self.estimate, &self.covariance)),
            _ => None,
        }
    }

    /// The quaternion and tilt covariance, if an attitude.
    pub fn as_attitude_quaternion(&self) -> Option<([f64; 4], &Matrix)> {
        match self.kind {
            EwcKind::AttitudeQuaternion => Some((
                [
                    self.estimate[0],
                    self.estimate[1],
                    self.estimate[2],
                    self.estimate[3],
                ],
                &self.covariance,
            )),
            _ => None,
        }
    }

    /// The estimate's length: `N` for generic, 4 for an attitude.
    pub fn len(&self) -> usize {
        self.estimate.len()
    }

    /// Whether the estimate has no rows.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The kind, the estimate and the covariance.
    pub fn into_parts(self) -> (EwcKind, Vector, Matrix) {
        (self.kind, self.estimate, self.covariance)
    }
}

/// The current estimate for a set of blocks (`PntosGenXandP`), stacked in
/// the order the labels are given.
///
/// In [`StateBlock::generate_dynamics`] it's the state at `time_from`. In
/// [`MeasurementProcessor::generate_model`] it's the state at the measurement
/// time, before the update.
///
/// It's only valid during the call. Unlike in C, a plugin can't keep it.
pub trait StateEstimateSource: core::any::Any + Send + Sync {
    /// The estimate and covariance for `block_labels`, in that order.
    /// [`Error::NotFound`] if a label doesn't exist.
    fn generate(&self, block_labels: &[&str]) -> Result<EstimateWithCovariance>;
}
