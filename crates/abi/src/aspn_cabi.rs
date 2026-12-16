//! ASPN messages in their C form, and conversions to and from the [`aspn`]
//! types.
//!
//! The layout comes from `aspn-c` via bindgen ([`crate::sys`]). `pntos-gen`
//! writes the conversions from the ICD.
//!
//! A missing array is a null pointer and a missing optional scalar is NaN,
//! since a plain `double` can't be null. An [`Arena`] owns the arrays a C
//! struct points to.

use alloc::boxed::Box;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::fmt;

pub use crate::layout::Arena;
use crate::layout::{Built, LayoutError, Str};

/// Converting an ASPN message to or from C failed.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum AbiError {
    /// The value breaks an ICD rule, e.g. a count that doesn't match its
    /// array, so the C struct would be inconsistent.
    Invalid(aspn::ValidationError),
    /// A length doesn't fit its ICD count field, or `n * n` overflows.
    ExtentOverflow {
        /// The ICD definition.
        def: &'static str,
        /// The field.
        field: &'static str,
        /// The length of the array.
        len: usize,
    },
    /// A non-zero count with a null array.
    NullWithCount {
        /// The ICD definition.
        def: &'static str,
        /// The field.
        field: &'static str,
        /// The count.
        count: usize,
    },
    /// A string contains a NUL.
    InteriorNul {
        /// The ICD definition.
        def: &'static str,
        /// The field.
        field: &'static str,
    },
    /// A string isn't valid UTF-8.
    InvalidUtf8 {
        /// The ICD definition.
        def: &'static str,
        /// The field.
        field: &'static str,
    },
    /// An enum value the ICD doesn't define.
    EnumOutOfRange {
        /// The ICD definition.
        def: &'static str,
        /// The field.
        field: &'static str,
        /// The ordinal.
        value: u64,
    },
    /// An array doesn't match its count.
    Layout(LayoutError),
}

impl From<LayoutError> for AbiError {
    fn from(e: LayoutError) -> Self {
        Self::Layout(e)
    }
}

impl fmt::Display for AbiError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid(rule) => write!(f, "{rule}"),
            Self::ExtentOverflow { def, field, len } => write!(
                f,
                "{def}.{field}: {len} elements exceed what the ICD count field can carry"
            ),
            Self::NullWithCount { def, field, count } => write!(
                f,
                "{def}.{field}: count says {count} elements but the pointer is null"
            ),
            Self::InteriorNul { def, field } => {
                write!(f, "{def}.{field}: the string has a NUL byte in it")
            }
            Self::InvalidUtf8 { def, field } => {
                write!(f, "{def}.{field}: not valid UTF-8")
            }
            Self::EnumOutOfRange { def, field, value } => write!(
                f,
                "{def}.{field}: {value} is outside the ordinals the ICD reserves."
            ),
            Self::Layout(e) => write!(f, "{e}"),
        }
    }
}

impl core::error::Error for AbiError {
    fn source(&self) -> Option<&(dyn core::error::Error + 'static)> {
        match self {
            Self::Invalid(rule) => Some(rule),
            Self::Layout(e) => Some(e),
            _ => None,
        }
    }
}

/// An ASPN type with a C representation.
///
/// ```no_run
/// use aspn::MeasurementPosition;
/// use pntos_abi::{Arena, CAbi};
///
/// # fn demo(fix: &MeasurementPosition) -> Result<(), pntos_abi::AbiError> {
/// // The C struct borrows the arena.
/// let arena = Arena::new();
/// let c_struct = fix.to_c(&arena)?;
///
/// let round_tripped = MeasurementPosition::from_c(&c_struct)?;
/// # Ok(()) }
/// ```
pub trait CAbi: Sized {
    /// The matching `#[repr(C)]` struct, with [`crate::layout`] pointer
    /// fields.
    type Repr: 'static;

    /// Convert to C, putting arrays in `arena`.
    ///
    /// Validates first, failing if arrays that share a count have different
    /// lengths, since C reads every array by its count. The result points
    /// into `arena`.
    fn to_c<'a>(&self, arena: &'a Arena) -> Result<Built<'a, Self::Repr>, AbiError>;

    /// Convert from C, copying everything it points to.
    fn from_c(c: &Self::Repr) -> Result<Self, AbiError>;
}

/// A struct that contains a message header. The header's message type isn't
/// in the ICD, so it's filled in from the outer message.
pub(crate) trait Headed: CAbi {
    /// [`CAbi::to_c`], with the outer message's type.
    fn to_c_with<'a>(
        &self,
        arena: &'a Arena,
        message_type: crate::sys::Aspn23MessageType::Type,
    ) -> Result<Built<'a, Self::Repr>, AbiError>;
}

// Helpers for the generated code.

/// Narrow a length to its ICD count field's type.
#[doc(hidden)]
pub fn extent<T: TryFrom<usize>>(
    len: usize,
    def: &'static str,
    field: &'static str,
) -> Result<T, AbiError> {
    T::try_from(len).map_err(|_| AbiError::ExtentOverflow { def, field, len })
}

/// The error for an array `layout::array` couldn't read.
fn missing(e: LayoutError, def: &'static str, field: &'static str) -> AbiError {
    match e {
        LayoutError::Null { len } => AbiError::NullWithCount {
            def,
            field,
            count: len,
        },
        LayoutError::Overflow { len } => AbiError::ExtentOverflow { def, field, len },
        e => AbiError::Layout(e),
    }
}

/// Copy an array of plain values.
#[doc(hidden)]
pub fn read_slice<T: Copy>(
    values: Result<&[T], LayoutError>,
    def: &'static str,
    field: &'static str,
) -> Result<Box<[T]>, AbiError> {
    Ok(values.map_err(|e| missing(e, def, field))?.into())
}

/// Copy an optional array. Null or empty means missing.
#[doc(hidden)]
pub fn read_opt_slice<T: Copy>(
    values: Result<&[T], LayoutError>,
    def: &'static str,
    field: &'static str,
) -> Result<Option<Box<[T]>>, AbiError> {
    match values {
        Err(LayoutError::Null { .. }) => Ok(None),
        Ok([]) => Ok(None),
        values => read_slice(values, def, field).map(Some),
    }
}

/// Convert an array of nested ASPN structs.
#[doc(hidden)]
pub fn read_structs<C, T>(
    values: Result<&[C], LayoutError>,
    def: &'static str,
    field: &'static str,
) -> Result<Box<[T]>, AbiError>
where
    T: CAbi<Repr = C>,
{
    values
        .map_err(|e| missing(e, def, field))?
        .iter()
        .map(T::from_c)
        .collect::<Result<Vec<_>, _>>()
        .map(Vec::into_boxed_slice)
}

/// Copy a `dim × dim` row-major matrix.
#[doc(hidden)]
pub fn read_matrix(
    values: Result<&[f64], LayoutError>,
    dim: usize,
    def: &'static str,
    field: &'static str,
) -> Result<aspn::SquareMatrix<f64>, AbiError> {
    let data = read_slice(values, def, field)?;
    aspn::SquareMatrix::with_dim(dim, data).map_err(|_| AbiError::ExtentOverflow {
        def,
        field,
        len: dim,
    })
}

/// Copy an optional matrix. Null or zero-sized means missing.
#[doc(hidden)]
pub fn read_opt_matrix(
    values: Result<&[f64], LayoutError>,
    dim: usize,
    def: &'static str,
    field: &'static str,
) -> Result<Option<aspn::SquareMatrix<f64>>, AbiError> {
    match values {
        Err(LayoutError::Null { .. }) => Ok(None),
        _ if dim == 0 => Ok(None),
        values => read_matrix(values, dim, def, field).map(Some),
    }
}

/// Copy a string. Strings aren't optional in the ICD, so null reads as empty.
#[doc(hidden)]
pub fn read_str(s: &Str, def: &'static str, field: &'static str) -> Result<String, AbiError> {
    s.get().map_or(Ok(String::new()), |s| {
        s.to_str()
            .map(ToString::to_string)
            .map_err(|_| AbiError::InvalidUtf8 { def, field })
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    #[test]
    fn empty_slices_need_no_allocation() {
        let arena = Arena::new();
        assert!(arena.alloc(Vec::<f64>::new()).is_empty());
        assert!(arena.is_empty());
    }

    #[test]
    fn allocations_stay_readable() {
        let arena = Arena::new();
        let a = arena.alloc(vec![1.0f64, 2.0, 3.0]);
        let b = arena.alloc(vec![9u8, 8]);
        // Later allocations mustn't move earlier ones.
        assert_eq!(a, [1.0, 2.0, 3.0]);
        assert_eq!(b, [9, 8]);
        assert_eq!(arena.len(), 2);
    }

    #[test]
    fn strings_are_nul_terminated() {
        let arena = Arena::new();
        assert_eq!(arena.alloc_str("mag0"), Some(c"mag0"));
    }

    #[test]
    fn a_string_with_a_nul_is_refused() {
        let arena = Arena::new();
        assert_eq!(arena.alloc_str("before\0after"), None);
        assert!(arena.is_empty());
    }

    #[test]
    fn a_null_array_with_a_count_fails_and_an_optional_one_is_absent() {
        let null = Err(LayoutError::Null { len: 3 });
        assert_eq!(
            read_slice::<f64>(null.clone(), "d", "f"),
            Err(AbiError::NullWithCount {
                def: "d",
                field: "f",
                count: 3
            })
        );
        assert_eq!(read_opt_slice::<f64>(null, "d", "f"), Ok(None));
    }
}
