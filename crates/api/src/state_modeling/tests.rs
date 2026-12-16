use alloc::vec;

use crate::error::Error;

use super::*;

#[test]
fn row_major_is_the_only_crossing() {
    let m = matrix_from_row_major(2, 3, &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0]).unwrap();
    // Row-major: the second element is row 0, column 1.
    assert_eq!(m[(0, 1)], 2.0);
    assert_eq!(m[(1, 0)], 4.0);
    assert_eq!(matrix_to_row_major(&m), vec![1.0, 2.0, 3.0, 4.0, 5.0, 6.0]);

    assert!(matches!(
        matrix_from_row_major(2, 3, &[1.0]),
        Err(pnt_primitives::Error::Dimension(_))
    ));
}

#[test]
fn a_quaternion_cannot_be_read_with_the_generic_contract() {
    let ewc =
        EstimateWithCovariance::attitude_quaternion([1.0, 0.0, 0.0, 0.0], Matrix::zeros(3, 3))
            .unwrap();

    assert_eq!(ewc.len(), 4);
    assert_eq!(ewc.covariance().shape(), (3, 3));
    assert!(ewc.as_generic().is_none());
    assert!(ewc.as_attitude_quaternion().is_some());

    assert!(matches!(
        EstimateWithCovariance::generic(Vector::zeros(4), Matrix::zeros(3, 3)),
        Err(Error::Dimension(_))
    ));
}
