//! Static probes on the C ABI boundary, for tracing from outside the process.
//!
//! Each probe is a `nop` plus a `.note.stapsdt` entry in SystemTap's SDT
//! format, which `perf`, bpftrace and eBPF collectors read. With nothing
//! attached, the `nop` is all that runs.
//!
//! Every probe takes two 64-bit arguments, always in the first two argument
//! registers, so a collector reads them the same way at any optimisation level.
//!
//! | probe | when | arguments |
//! |---|---|---|
//! | `pntos:call_enter` | before Rust calls a C vtable function | function index, receiver |
//! | `pntos:call_exit` | after it returns | function index, 0 |
//! | `pntos:serve_enter` | before Rust handles a call from C | function index, receiver |
//! | `pntos:serve_exit` | after it returns | function index, 1 on success |
//! | `pntos:arg` | after either entry, once per traced argument | key, value |
//! | `pntos:loaded` | after `dlopen` maps a plugin library and runs its constructors, before its loader function | 0, 0 |
//!
//! The function index is the span's position in `telemetry/registry/pntos.yaml`.
//!
//! `pntos:arg` passes a `PntosMessage*` for every message argument, and the
//! logging plugin's arguments as listed by the `ARG_*` keys. Strings are
//! passed as `char*`.

/// The probe itself: a `nop`, its note, and the shared `.stapsdt.base`
/// symbol that SDT readers use to correct for prelinking.
#[cfg(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64"),
    not(miri),
    not(kani)
))]
macro_rules! sdt_asm {
    ($name:literal, $args:literal, $($regs:tt)*) => {
        core::arch::asm!(
            "990: nop",
            ".pushsection .note.stapsdt, \"\", \"note\"",
            ".balign 4",
            ".4byte 992f-991f, 994f-993f, 3",
            "991: .asciz \"stapsdt\"",
            "992: .balign 4",
            "993: .8byte 990b",
            ".8byte _.stapsdt.base",
            ".8byte 0",
            ".asciz \"pntos\"",
            concat!(".asciz \"", $name, "\""),
            concat!(".asciz \"", $args, "\""),
            "994: .balign 4",
            ".popsection",
            // `R` stops the linker discarding the section, which no code uses.
            ".ifndef _.stapsdt.base",
            ".pushsection .stapsdt.base, \"aGR\", \"progbits\", .stapsdt.base, comdat",
            ".weak _.stapsdt.base",
            ".hidden _.stapsdt.base",
            "_.stapsdt.base: .space 1",
            ".size _.stapsdt.base, 1",
            ".popsection",
            ".endif",
            $($regs)*,
            options(nomem, nostack, preserves_flags),
        )
    };
}

#[cfg(all(target_os = "linux", target_arch = "x86_64", not(miri), not(kani)))]
macro_rules! sdt {
    ($name:literal, $a:expr, $b:expr) => {{
        let (a, b): (u64, u64) = ($a, $b);
        // SAFETY: the instruction is a `nop`. The directives only add a note
        // section describing it, and the inputs are read from registers.
        unsafe { sdt_asm!($name, "8@%rdi 8@%rsi", in("rdi") a, in("rsi") b) }
    }};
}

#[cfg(all(target_os = "linux", target_arch = "aarch64", not(miri), not(kani)))]
macro_rules! sdt {
    ($name:literal, $a:expr, $b:expr) => {{
        let (a, b): (u64, u64) = ($a, $b);
        // SAFETY: as on x86-64.
        unsafe { sdt_asm!($name, "8@x0 8@x1", in("x0") a, in("x1") b) }
    }};
}

#[cfg(not(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64"),
    not(miri),
    not(kani)
)))]
macro_rules! sdt {
    ($name:literal, $a:expr, $b:expr) => {{
        let _ = ($a, $b);
    }};
}

/// Before Rust calls the C function with this index.
#[inline(always)]
pub(crate) fn call_enter(id: u32, receiver: *const ()) {
    sdt!("call_enter", u64::from(id), receiver.addr() as u64);
}

/// After that call returns.
#[inline(always)]
pub(crate) fn call_exit(id: u32) {
    sdt!("call_exit", u64::from(id), 0);
}

/// Before Rust handles a call from C to the function with this index.
#[inline(always)]
pub(crate) fn serve_enter(id: u32, receiver: *const ()) {
    sdt!("serve_enter", u64::from(id), receiver.addr() as u64);
}

/// A logging plugin call's level.
pub(crate) const ARG_LOG_LEVEL: u32 = 0;
/// A logging plugin call's source plugin type.
pub(crate) const ARG_LOG_SOURCE_TYPE: u32 = 1;
/// A logging plugin call's source plugin identifier, as a `char*`.
pub(crate) const ARG_LOG_SOURCE: u32 = 2;
/// A logging plugin call's line, as a `char*`.
pub(crate) const ARG_LOG_TEXT: u32 = 3;
/// A `PntosMessage*` argument.
pub(crate) const ARG_MESSAGE: u32 = 4;

/// One argument of the call just entered.
#[inline(always)]
pub(crate) fn arg(key: u32, value: u64) {
    sdt!("arg", u64::from(key), value);
}

/// After the loader maps a plugin library. A collector can attach to the
/// library's probes here, before anything in it is called.
#[inline(always)]
pub(crate) fn loaded() {
    sdt!("loaded", 0, 0);
}

/// After it returns, with whether it succeeded.
#[inline(always)]
pub(crate) fn serve_exit(id: u32, ok: bool) {
    sdt!("serve_exit", u64::from(id), u64::from(ok));
}
