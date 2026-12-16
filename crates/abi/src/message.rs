//! Converting `PntosMessage`s, a managed wrapper around an `AspnBase*` and a
//! source identifier.
//!
//! Exported messages own the ASPN struct and everything it points to.
//! Imported ones are copied into Rust types. A copy of one of our own exports
//! owns a reference to it and exports as it again. A copy of a C message
//! releases it, since no header forbids C from changing it later.

use crate::field_of;
use alloc::ffi::CString;
use alloc::sync::Arc;
use alloc::vec;
use alloc::vec::Vec;
use core::ffi::CStr;

use aspn::Message;
use pntos_api::{MarkerMessage, Payload, PntosMessage, PntosMessageType, SerializedMessage};

use crate::error::BridgeError;
use crate::layout::{self, Build, Built, Ref, Starts};
use crate::memory::{ForeignRef, export};
use crate::{Arena, CAbi, sys};

/// What an exported message owns. The C struct points into both.
struct MessagePayload {
    /// The ASPN struct and its arrays.
    arena: Arena,
    /// What `source_identifier` points to.
    source: CString,
}

/// Export a message to C, returning one reference. A message imported from
/// one of our own exports exports as that original.
pub fn export_message(
    message: &PntosMessage,
) -> Result<ForeignRef<sys::PntosMessage>, BridgeError> {
    if let Some(original) = message
        .origin()
        .and_then(|o| o.downcast_ref::<ForeignRef<sys::PntosMessage>>())
    {
        return Ok(original.clone());
    }
    // A NUL would silently truncate the identifier.
    let source = CString::new(message.source())
        .map_err(|_| BridgeError::InteriorNul("source_identifier"))?;
    let payload = MessagePayload {
        arena: Arena::new(),
        source,
    };

    match message.payload() {
        Payload::Aspn(aspn) => export_aspn(aspn, payload),
        Payload::Marker(m) => export_marker(m, payload),
        Payload::Serialized(m) => export_serialized(m, payload),
    }
}

/// Export messages to C as an array, with `None` as null. If one won't
/// convert the whole array fails, since null already means "no message".
pub(crate) fn export_message_array<'a>(
    messages: impl IntoIterator<Item = Option<&'a PntosMessage>>,
) -> Result<ForeignRef<sys::PntosMessageArray>, BridgeError> {
    let messages = messages
        .into_iter()
        .map(|m| m.map(export_message).transpose())
        .collect::<Result<Vec<_>, _>>()?;
    Ok(crate::containers::message_array(messages))
}

fn export_aspn(
    message: &Message,
    payload: MessagePayload,
) -> Result<ForeignRef<sys::PntosMessage>, BridgeError> {
    // Each arm has a different `Repr`, so a trait object won't work.
    dispatch_message!(message, m => export_one(m, payload))
}

fn export_one<T>(
    value: &T,
    payload: MessagePayload,
) -> Result<ForeignRef<sys::PntosMessage>, BridgeError>
where
    T: CAbi,
    T::Repr: Starts<sys::AspnBase> + Send + Sync,
{
    export(payload, |p| {
        let built = value.to_c(&p.arena)?;
        let aspn = &p.arena.alloc_built(vec![built])[0];
        Ok(wrap(aspn, &p.source))
    })
}

/// The `PntosMessage` wrapping a struct in the payload. ASPN structs start
/// with their header, so `wrapped_message` points at the whole struct, with
/// its provenance.
fn wrap<'a, D: Starts<sys::AspnBase>>(
    aspn: &'a D,
    source: &'a CStr,
) -> Built<'a, sys::PntosMessage> {
    Build::<sys::PntosMessage>::default()
        .prefix::<field_of!(sys::PntosMessage, wrapped_message), _, D>(Some(aspn))
        .str::<field_of!(sys::PntosMessage, source_identifier)>(Some(source))
        .finish()
}

fn export_marker(
    message: &MarkerMessage,
    payload: MessagePayload,
) -> Result<ForeignRef<sys::PntosMessage>, BridgeError> {
    let marker = sys::AspnExtendedMarkerMessage {
        base: header_for(PntosMessageType::Marker),
        elapsed_nsec: message.elapsed_nsec,
    };
    export(payload, |p| {
        let marker = &p.arena.alloc(vec![marker])[0];
        Ok::<_, BridgeError>(wrap(marker, &p.source))
    })
}

fn export_serialized(
    message: &SerializedMessage,
    payload: MessagePayload,
) -> Result<ForeignRef<sys::PntosMessage>, BridgeError> {
    type Serialized = sys::AspnExtendedSerializedMessage;
    // Anything longer would be silently truncated by the `u32` length.
    if message.data.len() > SerializedMessage::MAX_LEN {
        return Err(BridgeError::SerializedTooLong(message.data.len()));
    }
    export(payload, |p| {
        let identifier = p
            .arena
            .alloc_str(&message.identifier)
            .ok_or(BridgeError::InteriorNul("identifier"))?;
        let built = Build::new(Serialized {
            base: header_for(PntosMessageType::Serialized),
            elapsed_nsec: message.elapsed_nsec,
            ..Default::default()
        })
        .str::<field_of!(sys::AspnExtendedSerializedMessage, identifier)>(Some(identifier))
        .filled::<field_of!(sys::AspnExtendedSerializedMessage, data), _, _>(
            p.arena.alloc(message.data.clone()),
        )
        .map_err(|_| BridgeError::SerializedTooLong(message.data.len()))?
        .finish()?;
        let serialized = &p.arena.alloc_built(vec![built])[0];
        Ok(wrap(serialized, &p.source))
    })
}

/// An `AspnBase` with only the message type set. pntOS's own messages aren't
/// in the ICD, so nothing else applies.
fn header_for(ty: PntosMessageType) -> sys::AspnBase {
    sys::AspnBase {
        message_type: ty.ordinal() as sys::Aspn23MessageType::Type,
        ..Default::default()
    }
}

/// Copy a message from C into Rust. If the message is one of our own
/// exports, the copy owns a reference to it, and exports as it.
pub fn import_message(
    message: &ForeignRef<sys::PntosMessage>,
) -> Result<PntosMessage, BridgeError> {
    type Serialized = sys::AspnExtendedSerializedMessage;
    let c = message.get();
    let wrapped = &c.wrapped_message;
    let base = wrapped.get().ok_or(BridgeError::NullMessage)?;
    let message_type = PntosMessageType::from_ordinal(base.message_type as u16);

    let payload = match message_type {
        PntosMessageType::Aspn(ty) => Payload::Aspn(import_aspn(wrapped, ty)?),
        PntosMessageType::Marker => {
            let m = tagged::<sys::AspnExtendedMarkerMessage>(wrapped)
                .ok_or(BridgeError::NullMessage)?;
            Payload::Marker(MarkerMessage {
                elapsed_nsec: m.elapsed_nsec,
            })
        }
        PntosMessageType::Serialized => {
            let m = tagged::<Serialized>(wrapped).ok_or(BridgeError::NullMessage)?;
            Payload::Serialized(SerializedMessage {
                elapsed_nsec: m.elapsed_nsec,
                identifier: crate::read_str(&m.identifier, "serialized_message", "identifier")?,
                data: crate::read_slice(
                    layout::array::<field_of!(sys::AspnExtendedSerializedMessage, data), _, _>(m),
                    "serialized_message",
                    "data",
                )?
                .into_vec(),
            })
        }
        other => return Err(BridgeError::UnsupportedMessageType(other.ordinal())),
    };

    let source = crate::read_str(&c.source_identifier, "pntos_message", "source_identifier")?;
    let copy = PntosMessage::new(payload, source);
    Ok(match message.exported::<MessagePayload>() {
        Some(_) => copy.with_origin(Arc::new(message.clone())),
        None => copy,
    })
}

/// A C message struct and the message type in its header.
pub(crate) trait Tagged: Starts<sys::AspnBase> {
    const TYPE: PntosMessageType;
}

impl Tagged for sys::AspnExtendedMarkerMessage {
    const TYPE: PntosMessageType = PntosMessageType::Marker;
}

impl Tagged for sys::AspnExtendedSerializedMessage {
    const TYPE: PntosMessageType = PntosMessageType::Serialized;
}

/// The message as a `D`, or `None` if it's null or a different type.
#[allow(unsafe_code)]
fn tagged<D: Tagged>(base: &Ref<sys::AspnBase>) -> Option<&D> {
    let header = base.get()?;
    if PntosMessageType::from_ordinal(header.message_type as u16) != D::TYPE {
        return None;
    }
    // SAFETY: `common.h` guarantees a message is the type its header specifies,
    // and we just checked that's `D`.
    unsafe { base.downcast::<D>() }
}

/// Read an `AspnBase*` as the message type its header specifies.
fn import_aspn(base: &Ref<sys::AspnBase>, ty: aspn::MessageType) -> Result<Message, BridgeError> {
    // The reverse of `dispatch_message!`.
    Ok(dispatch_message_type!(
        ty,
        T => {
            let c = tagged::<<T as CAbi>::Repr>(base).ok_or(BridgeError::NullMessage)?;
            Message::from(<T as CAbi>::from_c(c)?)
        }
    ))
}

#[cfg(test)]
#[allow(unsafe_code, clippy::undocumented_unsafe_blocks)]
mod tests {
    use super::*;
    use alloc::string::ToString;
    use aspn::*;

    fn header() -> TypeHeader {
        TypeHeader {
            vendor_id: 0x2353_4143,
            device_id: 42,
            context_id: 1,
            sequence_id: 7,
        }
    }

    fn position() -> PntosMessage {
        PntosMessage::new(
            Message::from(MeasurementPosition {
                header: header(),
                time_of_validity: TypeTimestamp {
                    elapsed_nsec: 1_718_200_000_123_456_789,
                },
                reference_frame: MeasurementPositionReferenceFrame::Geodetic,
                term1: Some(-0.61),
                term2: Some(2.03),
                term3: None,
                covariance: SquareMatrix::from_row_major(alloc::vec![1.0, 0.0, 0.0, 4.0]).unwrap(),
                error_model: MeasurementPositionErrorModel::None,
                error_model_params: alloc::boxed::Box::new([]),
                integrity: alloc::boxed::Box::new([]),
            }),
            "/pntos/position",
        )
    }

    /// Export, import, and release the reference like a C plugin would.
    #[track_caller]
    fn round_trip(m: &PntosMessage) -> PntosMessage {
        let exported = export_message(m).expect("export");
        let back = import_message(&exported).expect("import");
        assert_eq!(&back, m, "message did not survive the boundary");
        back
    }

    #[test]
    fn an_aspn_message_survives() {
        round_trip(&position());
    }

    #[test]
    fn the_discriminant_identifies_the_payload() {
        let exported = export_message(&position()).unwrap();
        let base = exported
            .get()
            .wrapped_message
            .get()
            .expect("a non-null message");
        assert_eq!(
            base.message_type as u16,
            pntos_api::PntosMessageType::Aspn(aspn::MessageType::MeasurementPosition).ordinal(),
            "C reads the type from the header"
        );
    }

    #[test]
    fn the_source_identifier_survives() {
        let m = round_trip(&position());
        assert_eq!(m.source(), "/pntos/position");
    }

    #[test]
    fn a_marker_survives() {
        round_trip(&PntosMessage::new(
            MarkerMessage {
                elapsed_nsec: -42_000,
            },
            "clock",
        ));
    }

    #[test]
    fn a_serialized_message_survives() {
        round_trip(&PntosMessage::new(
            SerializedMessage {
                elapsed_nsec: 1_234,
                identifier: "vendor.calibration".to_string(),
                // NULs are fine: it's bytes with an explicit length.
                data: alloc::vec![1, 2, 3, 0, 5],
            },
            "internal",
        ));
    }

    /// Serialized messages have their own time. The header has this field,
    /// but the API document doesn't.
    #[test]
    fn a_serialized_message_carries_a_timestamp() {
        let m = PntosMessage::new(
            SerializedMessage {
                elapsed_nsec: 987_654,
                identifier: "vendor.calibration".to_string(),
                data: alloc::vec![7],
            },
            "internal",
        );
        assert_eq!(m.time_of_validity().elapsed_nsec, 987_654);
        assert_eq!(round_trip(&m).time_of_validity().elapsed_nsec, 987_654);
    }

    #[test]
    fn an_imported_message_exports_as_its_original() {
        let exported = export_message(&position()).unwrap();
        let imported = import_message(&exported).unwrap();
        let again = export_message(&imported).unwrap();
        assert_eq!(again.as_ptr(), exported.as_ptr());
        assert_eq!(imported, position());
    }

    /// A NUL in the source would change it, so it's rejected.
    #[test]
    fn an_interior_nul_in_the_source_is_refused() {
        let (payload, _) = position().into_parts();
        let m = PntosMessage::new(payload, "bad\0source");
        assert_eq!(
            export_message(&m).unwrap_err(),
            BridgeError::InteriorNul("source_identifier")
        );
    }

    #[test]
    fn a_null_wrapped_message_is_refused() {
        let exported = export_message(&position()).unwrap();
        // Pretend to be a C plugin that clears the field.
        unsafe { (*exported.as_ptr()).wrapped_message = Ref::default() };
        assert_eq!(
            import_message(&exported).unwrap_err(),
            BridgeError::NullMessage
        );
    }
}
