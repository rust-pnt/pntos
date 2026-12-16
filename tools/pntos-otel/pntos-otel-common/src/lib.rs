//! The records that pntos-otel's eBPF program sends to its loader.

#![no_std]

/// One probe hit.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Event {
    /// Which probe: an index into [`PROBES`], or [`IDENTITY`].
    pub probe: u64,
    /// The probe's first argument: the function's probe index, or an
    /// argument's key.
    pub id: u64,
    /// The probe's second argument.
    pub value: u64,
    /// The process ID in the high 32 bits and the thread ID in the low 32.
    pub thread: u64,
    /// Nanoseconds since boot.
    pub time: u64,
}

/// An event with a string read from the process.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Text {
    pub event: Event,
    /// For a message, its first 32 bytes without padding: the ASPN header
    /// and, for most types, the time of validity. A message keeps these
    /// when the runtime copies it, so they identify it across threads.
    pub key: [u64; 4],
    /// The string's length, without the NUL.
    pub len: u64,
    pub bytes: [u8; TEXT_LEN],
}

/// The longest string in a [`Text`]. Longer strings are cut short.
pub const TEXT_LEN: usize = 1024;

impl Event {
    /// The size of an event in the ring buffer.
    pub const SIZE: usize = core::mem::size_of::<Self>();

    /// Read an event from the ring buffer.
    pub fn from_bytes(bytes: &[u8]) -> Option<Self> {
        let field = |i: usize| {
            let chunk = bytes.get(i * 8..i * 8 + 8)?;
            Some(u64::from_ne_bytes(chunk.try_into().ok()?))
        };
        Some(Self {
            probe: field(0)?,
            id: field(1)?,
            value: field(2)?,
            thread: field(3)?,
            time: field(4)?,
        })
    }
}

impl Text {
    /// The size of a text record in the ring buffer.
    pub const SIZE: usize = core::mem::size_of::<Self>();

    /// Read a text record from the ring buffer: its event, key and string.
    pub fn from_bytes(bytes: &[u8]) -> Option<(Event, [u64; 4], &[u8])> {
        let event = Event::from_bytes(bytes)?;
        let word = |i: usize| {
            let at = Event::SIZE + i * 8;
            Some(u64::from_ne_bytes(bytes.get(at..at + 8)?.try_into().ok()?))
        };
        let key = [word(0)?, word(1)?, word(2)?, word(3)?];
        let len = word(4)? as usize;
        let start = Event::SIZE + 5 * 8;
        Some((event, key, bytes.get(start..start + len.min(TEXT_LEN))?))
    }
}

/// The probe names in `pntos-abi`, in cookie order.
pub const PROBES: [&str; 6] = [
    "call_enter",
    "call_exit",
    "serve_enter",
    "serve_exit",
    "arg",
    "loaded",
];

/// The cookie of each probe.
pub const CALL_ENTER: u64 = 0;
/// See [`CALL_ENTER`].
pub const CALL_EXIT: u64 = 1;
/// See [`CALL_ENTER`].
pub const SERVE_ENTER: u64 = 2;
/// See [`CALL_ENTER`].
pub const SERVE_EXIT: u64 = 3;
/// See [`CALL_ENTER`].
pub const ARG: u64 = 4;
/// See [`CALL_ENTER`]. The eBPF program stops the process here until the
/// loader has attached to the new library and sends `SIGCONT`.
pub const LOADED: u64 = 5;

/// A plugin's identity, read the first time a call enters it. `id` is the
/// plugin type, `value` the plugin's address and the text its identifier.
pub const IDENTITY: u64 = 6;

/// The keys of `pntos:arg`, as in `pntos-abi`'s `probe` module.
pub const ARG_LOG_LEVEL: u64 = 0;
/// See [`ARG_LOG_LEVEL`].
pub const ARG_LOG_SOURCE_TYPE: u64 = 1;
/// See [`ARG_LOG_LEVEL`]. Sent as a [`Text`].
pub const ARG_LOG_SOURCE: u64 = 2;
/// See [`ARG_LOG_LEVEL`]. Sent as a [`Text`].
pub const ARG_LOG_TEXT: u64 = 3;
/// See [`ARG_LOG_LEVEL`]. Sent as a [`Text`] with the message type as the
/// value and the message's source as the text.
pub const ARG_MESSAGE: u64 = 4;

/// The layout the eBPF program reads, set by the loader from `pntos-abi`.
pub mod layout {
    /// The globals' names in the eBPF program.
    pub const PLUGIN_TYPE: &str = "PLUGIN_TYPE_OFFSET";
    /// See [`PLUGIN_TYPE`].
    pub const IDENTIFIER: &str = "IDENTIFIER_OFFSET";
    /// See [`PLUGIN_TYPE`].
    pub const WRAPPED: &str = "WRAPPED_OFFSET";
    /// See [`PLUGIN_TYPE`].
    pub const SOURCE: &str = "SOURCE_OFFSET";
}
