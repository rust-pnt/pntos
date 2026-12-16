//! Matrices across the ABI, checking orientation.
//!
//! Every matrix here is non-symmetric and non-square, since symmetry hides a
//! transpose and squareness hides swapped dimensions.

use pntos_abi::{export_matrix, export_vector, import_matrix, import_vector, sys};
use pntos_api::state_modeling::{Matrix, Vector};

/// A 2x3 matrix:
///
/// ```text
///   1  2  3
///   4  5  6
/// ```
fn oblong() -> Matrix {
    Matrix::from_row_slice(2, 3, &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0])
}

#[test]
fn a_matrix_is_handed_over_row_major() {
    let m = oblong();
    let exported = export_matrix(&m);
    let view = exported.get();

    assert_eq!(view.rows.get(), 2);
    assert_eq!(view.cols.get(), 3);

    // Row-major. Reading it column-major would return 1,2 / 3,4 / 5,6.
    let data = exported.values().unwrap();
    assert_eq!(data, &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0]);
}

#[test]
fn a_matrix_survives_the_round_trip_unchanged() {
    let m = oblong();
    let exported = export_matrix(&m);
    let back = import_matrix(&exported).expect("a matrix we just built");

    assert_eq!(back.nrows(), 2, "rows must not become cols");
    assert_eq!(back.ncols(), 3);
    assert_eq!(back, m);

    // Check every element as well as the shape.
    assert_eq!(back[(0, 2)], 3.0);
    assert_eq!(back[(1, 0)], 4.0);
}

#[test]
fn a_transposed_matrix_is_not_mistaken_for_the_original() {
    // A bridge that transposed both ways would pass the round trip above.
    let m = oblong();
    let exported = export_matrix(&m);
    let back = import_matrix(&exported).unwrap();

    assert_ne!(
        back,
        m.transpose(),
        "the round trip must not land on the transpose"
    );

    // The transpose looks different at the boundary.
    let t = m.transpose();
    let exported_t = export_matrix(&t);
    let view = exported_t.get();
    assert_eq!(view.rows.get(), 3, "3x2, not 2x3");
    assert_eq!(view.cols.get(), 2);
    let data = exported_t.values().unwrap();
    assert_eq!(data, &[1.0, 4.0, 2.0, 5.0, 3.0, 6.0]);
}

#[test]
fn a_vector_is_a_column() {
    let v = Vector::from_column_slice(&[7.0, 8.0, 9.0]);
    let exported = export_vector(&v);
    let view = exported.get();

    assert_eq!(view.rows.get(), 3, "Nx1");
    assert_eq!(view.cols.get(), 1);

    let back = import_vector(&exported).expect("our own vector");
    assert_eq!(back, v);
}

#[test]
fn a_row_vector_is_refused_rather_than_reshaped() {
    // `1xN` and `Nx1` have identical data, so only the shape check catches
    // this.
    let row = Matrix::from_row_slice(1, 3, &[7.0, 8.0, 9.0]);
    let exported = export_matrix(&row);

    let refused = import_vector(&exported);
    assert!(refused.is_err(), "1x3 is not a state vector");
    let message = refused.unwrap_err().to_string();
    assert!(message.contains("1x3"), "{message}");
}

use pntos_abi::{export_estimate, import_estimate};
use pntos_api::state_modeling::{EstimateWithCovariance, EwcKind};

#[test]
fn a_generic_estimate_round_trips_with_its_covariance() {
    // Deliberately non-symmetric, so a transposed read shows up.
    let estimate = Vector::from_column_slice(&[1.0, 2.0, 3.0]);
    let covariance = Matrix::from_row_slice(
        3,
        3,
        &[
            1.0, 2.0, 3.0, //
            4.0, 5.0, 6.0, //
            7.0, 8.0, 9.0,
        ],
    );
    let ewc = EstimateWithCovariance::generic(estimate.clone(), covariance.clone()).unwrap();

    let exported = export_estimate(&ewc);
    assert_eq!(exported.get().length.get(), 3);

    let back = import_estimate(&exported).expect("our own estimate");
    assert_eq!(back.kind(), EwcKind::Generic);
    assert_eq!(back.estimate(), &estimate);
    assert_eq!(back.covariance(), &covariance);
    assert_eq!(back.covariance()[(0, 2)], 3.0, "and not 7.0");
}

/// An attitude is 4 and 3x3 regardless of `length`, which the header marks as
/// unused here. Reading `length * length` values would overrun the buffer.
#[test]
fn an_attitude_estimate_is_four_and_three_by_three() {
    let tilt = Matrix::from_row_slice(
        3,
        3,
        &[
            1e-4, 1e-6, 2e-6, //
            1e-6, 2e-4, 3e-6, //
            2e-6, 3e-6, 9e-4,
        ],
    );
    let ewc =
        EstimateWithCovariance::attitude_quaternion([1.0, 0.0, 0.0, 0.0], tilt.clone()).unwrap();

    let exported = export_estimate(&ewc);
    let view = exported.get();
    assert_eq!(
        view.type_.get(),
        sys::PntosEstimateWithCovarianceType::PNTOS_EWC_ATTITUDE_QUAT
    );
    assert_eq!(
        view.length.get(),
        0,
        "the header says unused, so it carries nothing a reader could act on"
    );

    let back = import_estimate(&exported).expect("our own attitude");
    assert_eq!(back.kind(), EwcKind::AttitudeQuaternion);
    assert_eq!(back.estimate().len(), 4);
    assert_eq!(back.covariance(), &tilt);
}
