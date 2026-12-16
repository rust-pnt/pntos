//! The readers against malformed input from a C plugin.

use core::ffi::CStr;

use pntos_abi::layout::{self, Build, Built, LayoutError, Str};
use pntos_abi::{AbiError, field_of, sys};

type Magnetic = sys::Aspn23MetadataMagneticField;
type K = field_of!(sys::Aspn23MetadataMagneticField, k);
type B = field_of!(sys::Aspn23MetadataMagneticField, b);

/// `num_meas` set but both arrays null.
fn counted(num_meas: u8) -> Built<'static, Magnetic> {
    Build::<Magnetic>::default()
        .shape::<field_of!(sys::Aspn23MetadataMagneticField, num_meas), _>(num_meas)
        .expect("a count that fits in a `u8`")
        .finish()
}

#[test]
fn a_zero_count_gives_an_empty_array() {
    let c = counted(0);
    let read = pntos_abi::read_slice(layout::array::<B, _, _>(&c), "d", "f");
    assert_eq!(read.unwrap().len(), 0);
}

#[test]
fn a_null_array_with_a_count_is_refused() {
    let c = counted(3);
    let read = pntos_abi::read_slice(layout::array::<B, _, _>(&c), "d", "f");
    assert_eq!(
        read.unwrap_err(),
        AbiError::NullWithCount {
            def: "d",
            field: "f",
            count: 3
        }
    );
}

/// A missing optional array, null or zero-length, is `None`.
#[test]
fn an_absent_optional_array_is_none() {
    let by_null = counted(4);
    let read = pntos_abi::read_opt_slice(layout::array::<B, _, _>(&by_null), "d", "f");
    assert_eq!(read.unwrap(), None);

    let by_count = counted(0);
    let read = pntos_abi::read_opt_slice(layout::array::<B, _, _>(&by_count), "d", "f");
    assert_eq!(read.unwrap(), None);
}

#[test]
fn an_extent_that_overflows_is_refused() {
    let read = pntos_abi::read_matrix(Err(LayoutError::Overflow { len: 9 }), 3, "d", "f");
    assert_eq!(
        read.unwrap_err(),
        AbiError::ExtentOverflow {
            def: "d",
            field: "f",
            len: 9
        }
    );
}

/// A missing optional matrix is `None`.
#[test]
fn an_absent_optional_matrix_is_none() {
    let by_null = counted(3);
    let read = pntos_abi::read_opt_matrix(layout::array::<K, _, _>(&by_null), 3, "d", "f");
    assert_eq!(read.unwrap(), None);

    let by_dim = counted(0);
    let read = pntos_abi::read_opt_matrix(layout::array::<K, _, _>(&by_dim), 0, "d", "f");
    assert_eq!(read.unwrap(), None);
}

/// A valid matrix comes back row-major with its shape.
#[test]
fn a_matrix_survives_with_its_shape() {
    let data = [1.0_f64, 2.0, 3.0, 4.0];
    let built = Build::<Magnetic>::default()
        .shape::<field_of!(sys::Aspn23MetadataMagneticField, num_meas), _>(2)
        .expect("a count that fits in a `u8`")
        .array::<K, _, _>(&data)
        .finish()
        .expect("four values for a 2 × 2 matrix");
    let read = pntos_abi::read_matrix(layout::array::<K, _, _>(&built), 2, "d", "f")
        .expect("a 2 × 2 matrix");
    assert_eq!(read.dim(), 2);
    assert_eq!(read.as_slice(), &data);
}

/// A C string, as a plugin would pass it.
fn c_string(text: &CStr) -> Str {
    // SAFETY: `text` outlives every use here.
    unsafe { Str::from_raw(text.as_ptr().cast_mut()) }
}

#[test]
fn a_string_that_is_not_utf8_is_refused() {
    // 0xFF can't start a UTF-8 sequence.
    let read = pntos_abi::read_str(&c_string(c"A\xFF"), "d", "f");
    assert_eq!(
        read.unwrap_err(),
        AbiError::InvalidUtf8 {
            def: "d",
            field: "f"
        }
    );
}

#[test]
fn a_null_string_is_empty() {
    let read = pntos_abi::read_str(&Str::default(), "d", "f");
    assert_eq!(read.unwrap(), "");
}

#[test]
fn a_string_survives_to_its_terminator() {
    let read = pntos_abi::read_str(&c_string(c"receiver-a"), "d", "f");
    assert_eq!(read.unwrap(), "receiver-a");
}
