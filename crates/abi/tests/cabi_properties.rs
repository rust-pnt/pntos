//! Property tests of the C conversion for every ICD definition, with values
//! from `aspn`'s `arbitrary` feature. Too slow for Miri, which runs
//! `aspn_roundtrip.rs` instead.

#![cfg(not(miri))]

#[macro_use]
mod support;

use ::arbitrary::{Arbitrary, Unstructured};
use aspn::arbitrary::Unchecked;
use aspn::*;
use pntos_abi::{Arena, CAbi};
use proptest::prelude::*;

fn entropy() -> impl Strategy<Value = Vec<u8>> {
    proptest::collection::vec(any::<u8>(), 0..2048)
}

fn value<T: for<'a> Arbitrary<'a>>(bytes: &[u8]) -> T {
    T::arbitrary(&mut Unstructured::new(bytes)).expect("a value from any bytes")
}

macro_rules! properties {
    ($ty:ident, $module:ident) => {
        mod $module {
            use super::*;

            proptest! {
                /// A valid value round-trips through C.
                #[test]
                fn a_valid_value_round_trips(bytes in entropy()) {
                    let value: $ty = value(&bytes);
                    prop_assert_eq!(value.validate(), Ok(()));

                    let arena = Arena::new();
                    let c = value.to_c(&arena);
                    prop_assert!(c.is_ok(), "{:?}", c.err());
                    let back = $ty::from_c(&c.unwrap());
                    prop_assert!(back.is_ok(), "{:?}", back);
                    // Compare `Debug` output, since NaN isn't equal to itself.
                    prop_assert_eq!(format!("{:?}", back.unwrap()), format!("{value:?}"));
                }

                /// Any value either fails to convert, or is valid and
                /// round-trips.
                #[test]
                fn a_value_that_converts_is_valid(bytes in entropy()) {
                    let Unchecked(value): Unchecked<$ty> = value(&bytes);
                    let arena = Arena::new();
                    if let Ok(c) = value.to_c(&arena) {
                        prop_assert_eq!(value.validate(), Ok(()));
                        let back = $ty::from_c(&c);
                        prop_assert!(back.is_ok(), "{:?}", back);
                    }
                }
            }
        }
    };
}

for_each_definition!(properties);
