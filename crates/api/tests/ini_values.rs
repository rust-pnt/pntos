//! Registry values as INI. Anything INI can represent round-trips with its
//! type intact. Bytes can't be represented.

use std::sync::Arc;

use aspn::{
    MeasurementPosition, MeasurementPositionErrorModel, MeasurementPositionReferenceFrame, Message,
    SquareMatrix, TypeHeader, TypeTimestamp,
};
use pntos_api::{PntosMessage, RawFormat, Value};

fn round_trip(value: Value) {
    let ini = value
        .to_ini()
        .unwrap_or_else(|| panic!("{} should have an INI form", value.kind()));
    let back = Value::from_ini(&ini);
    assert_eq!(back, value, "`{ini}` did not read back as it was written");
}

#[test]
fn every_ini_representable_value_round_trips() {
    round_trip(Value::Str(String::from("hello")));
    round_trip(Value::Str(String::new()));
    round_trip(Value::Int(0));
    round_trip(Value::Int(-42));
    round_trip(Value::Int(i64::MAX));
    round_trip(Value::Bool(true));
    round_trip(Value::Bool(false));
    round_trip(Value::Double(0.5));
    round_trip(Value::Double(-1.25e-9));
    round_trip(Value::DoubleArray(vec![1.5, 2.5, 3.5]));
    round_trip(Value::StrArray(vec![
        String::from("a"),
        String::from("b c"),
    ]));
}

/// A whole-number `Double` mustn't come back as an `Int`
/// (`format!("{}", 2.0_f64)` is `"2"`).
#[test]
fn a_whole_double_stays_a_double() {
    let ini = Value::Double(2.0).to_ini().unwrap();
    assert!(
        ini.contains('.'),
        "a whole double must keep its point to read back as a double, got `{ini}`"
    );
    assert_eq!(Value::from_ini(&ini), Value::Double(2.0));

    let ini = Value::DoubleArray(vec![1.0, 2.0]).to_ini().unwrap();
    assert_eq!(
        Value::from_ini(&ini),
        Value::DoubleArray(vec![1.0, 2.0]),
        "an array of whole doubles must not decay, got `{ini}`"
    );
}

/// `to_ini` always quotes strings.
#[test]
fn a_numeric_looking_string_stays_a_string() {
    round_trip(Value::Str(String::from("7")));
    round_trip(Value::Str(String::from("0042")));
    round_trip(Value::Str(String::from("true")));
    round_trip(Value::Str(String::from("1.5")));
}

#[test]
fn an_unquoted_value_is_typed_by_shape() {
    assert_eq!(Value::from_ini("7"), Value::Int(7));
    assert_eq!(Value::from_ini("7.5"), Value::Double(7.5));
    assert_eq!(Value::from_ini("true"), Value::Bool(true));
    assert_eq!(Value::from_ini("false"), Value::Bool(false));
    assert_eq!(Value::from_ini("hello"), Value::Str(String::from("hello")));
    assert_eq!(Value::from_ini("  7  "), Value::Int(7), "surrounding space");
    assert_eq!(
        Value::from_ini("[1, 2, 3]"),
        Value::DoubleArray(vec![1.0, 2.0, 3.0])
    );
    assert_eq!(
        Value::from_ini("[a, 2]"),
        Value::StrArray(vec![String::from("a"), String::from("2")]),
        "a mixed list is a string list, not a half-parsed array"
    );
}

/// Bytes aren't written as base64, since that couldn't be told apart from a
/// string.
#[test]
fn bytes_have_no_ini_form() {
    assert_eq!(
        Value::Raw {
            format: RawFormat::Unspecified,
            data: vec![0, 1, 2],
        }
        .to_ini(),
        None,
    );

    let message = PntosMessage::new(
        Message::from(MeasurementPosition {
            header: TypeHeader {
                vendor_id: 0x2353_4143,
                device_id: 1,
                context_id: 0,
                sequence_id: 1,
            },
            time_of_validity: TypeTimestamp { elapsed_nsec: 1 },
            reference_frame: MeasurementPositionReferenceFrame::Geodetic,
            term1: Some(0.0),
            term2: Some(0.0),
            term3: Some(0.0),
            covariance: SquareMatrix::from_row_major(vec![
                1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0,
            ])
            .unwrap(),
            error_model: MeasurementPositionErrorModel::None,
            error_model_params: Box::new([]),
            integrity: Box::new([]),
        }),
        "/t",
    );
    assert_eq!(Value::Message(Arc::new(message)).to_ini(), None);
}

/// `to_ini` quotes an empty string.
#[test]
fn an_empty_string_is_not_an_absent_value() {
    assert_eq!(Value::Str(String::new()).to_ini().unwrap(), "\"\"");
    assert_eq!(Value::from_ini("\"\""), Value::Str(String::new()));
}
