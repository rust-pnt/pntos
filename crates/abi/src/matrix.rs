//! Converting matrices and vectors.
//!
//! `PntosMatrix` is row-major and nalgebra is column-major, so mixing them up
//! silently transposes. Covariances are symmetric and hide that, so the tests
//! use non-square, non-symmetric matrices.
//!
//! C has no vector type: vectors are `Nx1` matrices, and `1xN` is rejected.

use alloc::vec::Vec;

use pntos_api::state_modeling::{
    EstimateWithCovariance, EwcKind, Matrix, Vector, matrix_from_row_major, matrix_to_row_major,
};
use pntos_api::{Error, Result};

use crate::containers;
use crate::memory::ForeignRef;
use crate::sys;

/// Export a matrix to C.
pub fn export_matrix(m: &Matrix) -> ForeignRef<sys::PntosMatrix> {
    // Transposing produces a row-major copy without the per-index checks in
    // `matrix_to_row_major`. This runs many times per inertial sample.
    let data: Vec<f64> = if m.nrows() == 1 || m.ncols() == 1 {
        m.as_slice().to_vec()
    } else {
        m.transpose().data.into()
    };
    containers::matrix(m.nrows(), m.ncols(), data)
        .expect("a nalgebra matrix has `nrows × ncols` values")
}

/// Export a vector to C as an `Nx1` matrix.
pub fn export_vector(v: &Vector) -> ForeignRef<sys::PntosMatrix> {
    containers::matrix(v.len(), 1, v.as_slice().to_vec())
        .expect("a vector of `n` values is an `n × 1` matrix")
}

/// Read a matrix from C.
pub fn import_matrix(m: &ForeignRef<sys::PntosMatrix>) -> Result<Matrix> {
    let (rows, cols) = (m.rows(), m.cols());
    if rows.checked_mul(cols).is_none() {
        return Err(Error::Dimension(alloc::format!(
            "{rows}x{cols} is not an addressable matrix"
        )));
    }
    let data = m
        .values()
        .ok_or_else(|| Error::Dimension(alloc::format!("a {rows}x{cols} matrix has no data")))?;
    Ok(matrix_from_row_major(rows, cols, data)?)
}

/// Read a vector from C. Anything but `Nx1` is rejected.
pub fn import_vector(m: &ForeignRef<sys::PntosMatrix>) -> Result<Vector> {
    let (rows, cols) = (m.rows(), m.cols());
    // Reject `1xN` explicitly: reshaping would quietly accept it.
    if cols != 1 && rows != 0 && cols != 0 {
        return Err(Error::Dimension(alloc::format!(
            "a state vector is Nx1; this is {rows}x{cols}"
        )));
    }
    Ok(Vector::from_column_slice(import_matrix(m)?.as_slice()))
}

/// Export an estimate and covariance to C.
pub fn export_estimate(
    ewc: &EstimateWithCovariance,
) -> ForeignRef<sys::PntosEstimateWithCovariance> {
    let estimate: Vec<f64> = ewc.estimate().iter().copied().collect();
    let covariance = matrix_to_row_major(ewc.covariance());
    let exported = match ewc.kind() {
        // `length` means nothing for a quaternion.
        EwcKind::AttitudeQuaternion => containers::estimate_with_covariance(
            sys::PntosEstimateWithCovarianceType::PNTOS_EWC_ATTITUDE_QUAT,
            0,
            estimate,
            covariance,
        ),
        // Future kinds are exported as generic. Only quaternions have a
        // covariance that isn't sized like the estimate.
        _ => containers::estimate_with_covariance(
            sys::PntosEstimateWithCovarianceType::PNTOS_EWC_GENERIC,
            estimate.len(),
            estimate,
            covariance,
        ),
    };
    exported.expect("an `EstimateWithCovariance` has the lengths of its kind")
}

/// Read an estimate and covariance from C.
pub fn import_estimate(
    ewc: &ForeignRef<sys::PntosEstimateWithCovariance>,
) -> Result<EstimateWithCovariance> {
    let (type_, length) = (ewc.kind(), ewc.length());
    let known = [
        sys::PntosEstimateWithCovarianceType::PNTOS_EWC_GENERIC,
        sys::PntosEstimateWithCovarianceType::PNTOS_EWC_ATTITUDE_QUAT,
    ];
    if !known.contains(&type_) {
        return Err(Error::Dimension(alloc::format!(
            "estimate-with-covariance type {type_} is from a newer pntOS than this build"
        )));
    }
    let (Some(estimate), Some(covariance)) = (ewc.estimate(), ewc.covariance()) else {
        return Err(Error::Dimension(alloc::format!(
            "an estimate with covariance of type {type_} and length {length} has no data"
        )));
    };
    if type_ == sys::PntosEstimateWithCovarianceType::PNTOS_EWC_ATTITUDE_QUAT {
        return EstimateWithCovariance::attitude_quaternion(
            [estimate[0], estimate[1], estimate[2], estimate[3]],
            matrix_from_row_major(3, 3, covariance)?,
        );
    }
    EstimateWithCovariance::generic(
        Vector::from_column_slice(estimate),
        matrix_from_row_major(length, length, covariance)?,
    )
}

#[cfg(test)]
#[allow(unsafe_code, clippy::undocumented_unsafe_blocks)]
mod tests {
    //! C structs that break the header in the ways we check for.

    use crate::field_of;

    use super::*;
    use crate::layout::{Array, Build, Built, Shape};
    use crate::memory::export_plain;

    fn lying_matrix(rows: usize, cols: usize) -> ForeignRef<sys::PntosMatrix> {
        // A null array passes. Reading it fails instead.
        export_plain((), |()| {
            Build::<sys::PntosMatrix>::default()
                .shape::<field_of!(sys::PntosMatrix, rows), _>(rows)
                .and_then(|b| b.shape::<field_of!(sys::PntosMatrix, cols), _>(cols))
                .expect("two counts written once each")
                .finish()
        })
    }

    fn lying_estimate(
        type_: sys::PntosEstimateWithCovarianceType::Type,
        length: usize,
        estimate: Vec<f64>,
        covariance: Vec<f64>,
    ) -> ForeignRef<sys::PntosEstimateWithCovariance> {
        let pointer = |v: &Vec<f64>| {
            if v.is_empty() {
                core::ptr::null_mut()
            } else {
                v.as_ptr().cast_mut()
            }
        };
        export_plain((estimate, covariance), |(e, c)| {
            // SAFETY: standing in for C. The arrays are in the payload, and an
            // unknown type has no extent to read them with.
            unsafe {
                Built::from_c(sys::PntosEstimateWithCovariance {
                    type_: Shape::from_raw(type_),
                    length: Shape::from_raw(length),
                    estimate: Array::from_raw(pointer(e)),
                    covariance: Array::from_raw(pointer(c)),
                    ..Default::default()
                })
            }
        })
    }

    /// The dimensions are `size_t`s from C, and the slice length is their
    /// product.
    #[test]
    fn a_dimension_product_that_overflows_is_refused() {
        let message = import_matrix(&lying_matrix(usize::MAX, 2))
            .unwrap_err()
            .to_string();
        assert!(message.contains("addressable"), "{message}");
    }

    #[test]
    fn an_empty_matrix_is_allowed_and_a_null_one_is_not() {
        assert_eq!(import_matrix(&lying_matrix(0, 0)).unwrap().nrows(), 0);
        assert!(import_matrix(&lying_matrix(2, 2)).is_err());
    }

    /// `length` means nothing for a quaternion, so C can put anything there.
    #[test]
    fn an_attitude_estimate_ignores_its_length() {
        let ewc = lying_estimate(
            sys::PntosEstimateWithCovarianceType::PNTOS_EWC_ATTITUDE_QUAT,
            64,
            alloc::vec![0.5; 4],
            alloc::vec![1.0, 0.0, 0.0, 0.0, 2.0, 0.0, 0.0, 0.0, 3.0],
        );
        let back = import_estimate(&ewc).unwrap();
        assert_eq!(back.estimate().len(), 4);
        assert_eq!(back.covariance()[(2, 2)], 3.0);
    }

    /// An unknown type can't be read as generic, since the type sets the
    /// array lengths.
    #[test]
    fn an_estimate_type_from_a_newer_pntos_is_refused() {
        let ewc = lying_estimate(
            99,
            2,
            alloc::vec![1.0, 2.0],
            alloc::vec![1.0, 0.0, 0.0, 1.0],
        );
        let message = import_estimate(&ewc).unwrap_err().to_string();
        assert!(message.contains("newer pntOS"), "{message}");
    }

    #[test]
    fn an_estimate_with_no_arrays_is_refused() {
        let ewc = lying_estimate(
            sys::PntosEstimateWithCovarianceType::PNTOS_EWC_GENERIC,
            3,
            Vec::new(),
            Vec::new(),
        );
        assert!(import_estimate(&ewc).is_err());
    }
}
