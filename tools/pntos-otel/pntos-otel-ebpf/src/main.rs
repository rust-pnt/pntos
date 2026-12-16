//! Forwards every pntos boundary probe to the loader.
//!
//! The loader attaches this one program at every probe, with the probe's
//! index in [`PROBES`](pntos_otel_common::PROBES) as the attach cookie.
//! Strings, message headers and plugin identifiers are read here, while the
//! call is still in progress.

#![no_std]
#![no_main]

use aya_ebpf::EbpfContext;
use aya_ebpf::helpers::generated::bpf_send_signal;
use aya_ebpf::helpers::{
    bpf_get_attach_cookie, bpf_get_current_pid_tgid, bpf_ktime_get_ns, bpf_probe_read_user,
    bpf_probe_read_user_str_bytes,
};
use aya_ebpf::macros::{map, uprobe};
use aya_ebpf::maps::{Array, LruHashMap, PerCpuArray, RingBuf};
use aya_ebpf::programs::ProbeContext;
use pntos_otel_common::{
    ARG, ARG_LOG_SOURCE, ARG_LOG_TEXT, ARG_MESSAGE, CALL_ENTER, Event, IDENTITY, LOADED,
    SERVE_ENTER, Text,
};

const SIGSTOP: u32 = 19;

#[map]
static EVENTS: RingBuf = RingBuf::with_byte_size(1 << 24, 0);

/// Events lost to a full ring buffer, per CPU.
#[map]
static DROPPED: PerCpuArray<u64> = PerCpuArray::with_max_entries(1, 0);

fn dropped() {
    if let Some(n) = DROPPED.get_ptr_mut(0) {
        // SAFETY: the entry is this CPU's, and this program doesn't migrate
        // while it runs.
        unsafe { *n += 1 };
    }
}

/// 1 at the index of each function whose receiver starts with
/// `PntosCommonPlugin`.
#[map]
static PLUGIN_FUNCTIONS: Array<u8> = Array::with_max_entries(1024, 0);

/// The plugins already identified.
#[map]
static IDENTIFIED: LruHashMap<u64, u8> = LruHashMap::with_max_entries(4096, 0);

#[unsafe(no_mangle)]
static PLUGIN_TYPE_OFFSET: u64 = 0;
#[unsafe(no_mangle)]
static IDENTIFIER_OFFSET: u64 = 0;
#[unsafe(no_mangle)]
static WRAPPED_OFFSET: u64 = 0;
#[unsafe(no_mangle)]
static SOURCE_OFFSET: u64 = 0;

fn global(g: &'static u64) -> u64 {
    // SAFETY: the loader writes the globals before loading, and nothing
    // writes them after.
    unsafe { core::ptr::read_volatile(g) }
}

/// Read a value from the traced process.
fn read<T>(addr: u64) -> Option<T> {
    // SAFETY: the helper checks the address and fails on a bad one.
    unsafe { bpf_probe_read_user(addr as *const T) }.ok()
}

#[uprobe(multi)]
pub fn boundary(ctx: ProbeContext) -> u32 {
    // SAFETY: `ctx` is the context this program was called with.
    let probe = unsafe { bpf_get_attach_cookie(ctx.as_ptr()) };
    let event = Event {
        probe,
        id: ctx.arg(0).unwrap_or(0),
        value: ctx.arg(1).unwrap_or(0),
        thread: bpf_get_current_pid_tgid(),
        // SAFETY: a plain helper call with no arguments.
        time: unsafe { bpf_ktime_get_ns() },
    };
    match (probe, event.id) {
        (ARG, ARG_LOG_SOURCE | ARG_LOG_TEXT) => text(event, event.value, [0; 4]),
        (ARG, ARG_MESSAGE) => message(event),
        (LOADED, _) => {
            if EVENTS.output(&event, 0).is_ok() {
                // SAFETY: a plain helper call. The signal goes to this process.
                unsafe { bpf_send_signal(SIGSTOP) };
            } else {
                dropped();
            }
        }
        _ => {
            if EVENTS.output(&event, 0).is_err() {
                dropped();
            }
            if probe == CALL_ENTER || probe == SERVE_ENTER {
                identify(&event);
            }
        }
    }
    0
}

/// Send `event` with the string at `addr`.
fn text(event: Event, addr: u64, key: [u64; 4]) {
    let Some(mut entry) = EVENTS.reserve::<Text>(0) else {
        dropped();
        return;
    };
    let out = entry.as_mut_ptr();
    // SAFETY: `out` is the reserved entry, which is a whole `Text`.
    unsafe {
        (*out).event = event;
        (*out).key = key;
        (*out).len = 0;
        if addr != 0
            && let Ok(s) = bpf_probe_read_user_str_bytes(addr as *const u8, &mut (*out).bytes)
        {
            (*out).len = s.len() as u64;
        }
    }
    entry.submit(0);
}

/// Send a message's type and source in place of the `PntosMessage*`.
fn message(mut event: Event) {
    let message = event.value;
    let Some(wrapped) = read::<u64>(message + global(&WRAPPED_OFFSET)) else {
        return;
    };
    let Some(mut key) = read::<[u64; 4]>(wrapped) else {
        return;
    };
    // The header's last two bytes are padding.
    key[2] &= 0x0000_ffff_ffff_ffff;
    event.value = key[0] & 0xffff_ffff;
    let source = read::<u64>(message + global(&SOURCE_OFFSET)).unwrap_or(0);
    text(event, source, key);
}

/// The first time a call enters a plugin, send its type and identifier.
fn identify(enter: &Event) {
    let plugin = enter.value;
    let index = enter.id as u32;
    if plugin == 0 || PLUGIN_FUNCTIONS.get(index).copied() != Some(1) {
        return;
    }
    if IDENTIFIED.get_ptr(&plugin).is_some() {
        return;
    }
    let _ = IDENTIFIED.insert(&plugin, &1, 0);
    let event = Event {
        probe: IDENTITY,
        id: read::<u32>(plugin + global(&PLUGIN_TYPE_OFFSET)).map_or(0, u64::from),
        value: plugin,
        thread: enter.thread,
        time: enter.time,
    };
    let identifier = read::<u64>(plugin + global(&IDENTIFIER_OFFSET)).unwrap_or(0);
    text(event, identifier, [0; 4]);
}

#[cfg(not(test))]
#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    loop {}
}
