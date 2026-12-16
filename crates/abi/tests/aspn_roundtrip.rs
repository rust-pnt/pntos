//! ASPN values must survive Rust → C → Rust. (Layouts are checked by the
//! `verify-layout` feature.)

use aspn::*;
use pntos_abi::{Arena, CAbi};

fn header() -> TypeHeader {
    TypeHeader {
        vendor_id: 0x2353_4143,
        device_id: u64::MAX, // the C ABI keeps this, but LCM cannot
        context_id: 7,
        sequence_id: 1001,
    }
}

fn timestamp() -> TypeTimestamp {
    TypeTimestamp {
        elapsed_nsec: 1_718_200_000_123_456_789,
    }
}

fn integrity(method: u8, value: Option<f64>) -> TypeIntegrity {
    TypeIntegrity {
        integrity_method: TypeIntegrityIntegrityMethod::from_ordinal(method)
            .expect("an ordinal the ICD reserves"),
        integrity_value: value,
    }
}

fn position() -> MeasurementPosition {
    MeasurementPosition {
        header: header(),
        time_of_validity: timestamp(),
        reference_frame: MeasurementPositionReferenceFrame::Geodetic,
        term1: Some(-0.6109),
        term2: Some(2.0304),
        term3: None, // the altitude is missing
        covariance: SquareMatrix::from_row_major(vec![1.0, 0.1, 0.1, 4.0]).unwrap(),
        error_model: MeasurementPositionErrorModel::None,
        error_model_params: Box::new([]),
        integrity: Box::new([integrity(17, Some(0.875)), integrity(3, None)]),
    }
}

#[track_caller]
fn round_trip<T>(value: &T) -> T
where
    T: CAbi + PartialEq + core::fmt::Debug,
{
    let arena = Arena::new();
    let c = value.to_c(&arena).expect("to_c");
    let back = T::from_c(&c).expect("from_c");
    assert_eq!(&back, value, "conversion is not lossless");
    back
}

#[test]
fn scalars_and_nested_structs_survive() {
    round_trip(&header());
    round_trip(&timestamp());
}

/// A `uint64` device ID keeps its full value.
#[test]
fn uint64_survives_the_c_abi() {
    let h = round_trip(&header());
    assert_eq!(h.device_id, u64::MAX);
}

#[test]
fn a_full_message_survives() {
    round_trip(&position());
}

#[test]
fn absent_optional_scalars_survive_as_nan() {
    let arena = Arena::new();
    let c = position().to_c(&arena).unwrap();

    assert!(c.term3.is_nan(), "absence is spelled NaN on the wire");
    assert_eq!(c.term1, -0.6109);

    let back = MeasurementPosition::from_c(&c).unwrap();
    assert_eq!(back.term3, None);
}

#[test]
fn absent_optional_arrays_become_null() {
    let m = MetadataMagneticField {
        info: TypeMetadataheader {
            header: header(),
            sensor_description: String::from("mag0"),
            delta_t_nom: Some(0.005),
            timestamp_clock_id: 0,
            digits_of_precision: 9,
        },
        time_of_validity: timestamp(),
        mounting: TypeMounting {
            lever_arm: [0.1, 0.2, 0.3],
            lever_arm_sigma: [0.01; 3],
            orientation_quaternion: Some([1.0, 0.0, 0.0, 0.0]),
            orientation_tilt_error_covariance: Some([[0.0; 3]; 3]),
        },
        num_meas: 3,
        K: None,
        b: None,
    };

    let arena = Arena::new();
    let c = m.to_c(&arena).unwrap();
    assert!(c.k.is_null(), "an absent matrix is a null pointer");
    assert!(c.b.is_null());

    round_trip(&m);
}

#[test]
fn present_optional_arrays_survive() {
    let m = MetadataMagneticField {
        info: TypeMetadataheader {
            header: header(),
            sensor_description: String::new(),
            delta_t_nom: None,
            timestamp_clock_id: 0,
            digits_of_precision: 6,
        },
        time_of_validity: timestamp(),
        mounting: TypeMounting {
            lever_arm: [0.0; 3],
            lever_arm_sigma: [0.0; 3],
            orientation_quaternion: None,
            orientation_tilt_error_covariance: Some([
                [1.0, 0.0, 0.0],
                [0.0, 1.0, 0.0],
                [0.0, 0.0, 1.0],
            ]),
        },
        num_meas: 2,
        K: Some(SquareMatrix::from_row_major(vec![1.0, 0.0, 0.0, 1.0]).unwrap()),
        b: Some(Box::new([0.5, -0.5])),
    };
    round_trip(&m);
}

/// Three row arrays and an N×N covariance, all sharing one count.
#[test]
fn parallel_arrays_survive_together() {
    let m = MeasurementTime {
        header: header(),
        time_of_validity: timestamp(),
        time_of_validity_attosec: 42,
        obs: [(0, 1, 10), (3, 2, 20), (5, 3, 30)]
            .map(
                |(clock_id, elapsed_nsec, elapsed_attosec)| MeasurementTimeObs {
                    clock_id,
                    elapsed_nsec,
                    elapsed_attosec,
                },
            )
            .into(),
        digits_of_precision: 9,
        covariance: SquareMatrix::zeros(3),
        error_model: MeasurementTimeErrorModel::None,
        error_model_params: Box::new([]),
        integrity: Box::new([]),
    };
    let back = round_trip(&m);
    back.validate()
        .expect("a converted message stays consistent");
}

#[test]
fn strings_and_arrays_of_nested_structs_survive() {
    let m = TypeMetadataheader {
        header: header(),
        sensor_description: String::from("ASPN test sensor π µ"),
        delta_t_nom: Some(0.01),
        timestamp_clock_id: 2,
        digits_of_precision: 6,
    };
    round_trip(&m);

    let d = MeasurementDirection2dToPoints {
        header: header(),
        time_of_validity: timestamp(),
        obs: Box::new([]),
    };
    round_trip(&d);
}

/// The conversion fills in `message_type`, which isn't in the ICD, matching
/// the C enum.
#[test]
fn messages_stamp_their_discriminant() {
    let arena = Arena::new();

    let c = position().to_c(&arena).unwrap();
    assert_eq!(
        c.header.message_type,
        pntos_abi::sys::Aspn23MessageType::ASPN_MEASUREMENT_POSITION
    );
    assert_eq!(
        c.header.message_type as u16,
        pntos_api::PntosMessageType::Aspn(aspn::MessageType::MeasurementPosition).ordinal()
    );

    // Metadata has its header inside `type_metadataheader`.
    let m = MetadataMagneticField {
        info: TypeMetadataheader {
            header: header(),
            sensor_description: String::new(),
            delta_t_nom: None,
            timestamp_clock_id: 0,
            digits_of_precision: 0,
        },
        time_of_validity: timestamp(),
        mounting: TypeMounting {
            lever_arm: [0.0; 3],
            lever_arm_sigma: [0.0; 3],
            orientation_quaternion: None,
            orientation_tilt_error_covariance: None,
        },
        num_meas: 3,
        K: None,
        b: None,
    };
    let c = m.to_c(&arena).unwrap();
    assert_eq!(
        c.info.header.message_type,
        pntos_abi::sys::Aspn23MessageType::ASPN_METADATA_MAGNETIC_FIELD
    );
}

/// A `type_*` is a component, with no message type.
#[test]
fn shared_types_carry_no_discriminant() {
    let arena = Arena::new();
    let c = header().to_c(&arena).unwrap();
    assert_eq!(
        c.message_type,
        pntos_abi::sys::Aspn23MessageType::ASPN_UNDEFINED,
        "a header converted on its own has nothing to identify"
    );
}

/// A non-zero count with a null pointer is an error, and the pointer isn't
/// read.
#[test]
fn a_null_array_with_a_nonzero_count_is_rejected() {
    let arena = Arena::new();
    let c = position().to_c(&arena).unwrap();

    // Pretend a C plugin cleared the array but left the count.
    // SAFETY: the copy has no `Drop`, and the original isn't read again.
    let mut lying = unsafe { core::ptr::read(&*c) };
    lying.integrity = Default::default();
    let err = MeasurementPosition::from_c(&lying).unwrap_err();
    assert_eq!(
        err,
        pntos_abi::AbiError::NullWithCount {
            def: "measurement_position",
            field: "integrity",
            count: 2,
        }
    );
}

#[test]
fn an_empty_message_allocates_nothing() {
    let arena = Arena::new();
    let m = MeasurementDirection2dToPoints {
        header: header(),
        time_of_validity: timestamp(),
        obs: Box::new([]),
    };
    let c = m.to_c(&arena).unwrap();
    assert!(c.obs.is_null(), "an empty array is a null pointer");
    assert!(arena.is_empty(), "and needs no backing allocation");
}
