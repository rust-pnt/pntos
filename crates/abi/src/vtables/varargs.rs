//! The ABI's two `printf`-style functions, written by hand since the
//! generated thunks can't take C varargs. Each formats the line and calls
//! the non-variadic version.

use alloc::string::String;
use core::ffi::{CStr, VaList, c_char, c_int};

use super::{
    ExportLoggingPlugin, ExportMediator, LOGGING_LOG_FMT_ID, MEDIATOR_LOG_FMT_ID, Receiver,
};
use crate::CStrRef;
use crate::boundary::{Failure, run, text};
use crate::{probe, sys};

unsafe extern "C" {
    /// The platform's formatter. [`VaList`] is the target's `va_list`.
    fn vsnprintf(buf: *mut c_char, n: usize, fmt: *const c_char, ap: VaList) -> c_int;
}

/// The buffer size for one line. Fixed, since a `va_list` can only be read
/// once, so there's no measuring first.
const LINE: usize = 1024;

/// Format a `printf` line, marking it if truncated. With `probe`, the line
/// goes to the `pntos:arg` probe as a logging plugin's line.
///
/// # Safety
///
/// `args` must match `fmt`, as for `printf`.
unsafe fn format(fmt: &CStr, args: VaList, probe: bool) -> Result<String, Failure> {
    let mut buf = [0u8; LINE];
    // SAFETY: `buf` is `LINE` bytes, and the caller guarantees the format and
    // arguments.
    let written = unsafe { vsnprintf(buf.as_mut_ptr().cast(), buf.len(), fmt.as_ptr(), args) };
    if probe {
        probe::arg(probe::ARG_LOG_TEXT, buf.as_ptr().addr() as u64);
    }
    let Ok(written) = usize::try_from(written) else {
        return Err(Failure::Error(pntos_api::Error::Other(
            "the platform formatter refused the line".into(),
        )));
    };
    // `vsnprintf` always NUL-terminates a non-empty buffer.
    let mut text = CStr::from_bytes_until_nul(&buf)
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    if written >= LINE {
        text.push_str("... [truncated]");
    }
    Ok(text)
}

/// `PntosMediator.log_message_fmt`.
pub(super) unsafe extern "C" fn mediator_log_fmt<O, F, T: ExportMediator>(
    self_: Receiver<'_, sys::PntosMediator>,
    level: sys::PntosLoggingLevel::Type,
    fmt: Option<CStrRef<'_>>,
    args: ...
) {
    let site = self_.as_ptr().cast_const().cast();
    let this = self_.payload::<O, F, T>();
    let _ = run(
        this,
        "PntosMediator.log_message_fmt",
        MEDIATOR_LOG_FMT_ID,
        site,
        || {
            let fmt = fmt.ok_or(Failure::Null("fmt"))?.as_c_str();
            // SAFETY: the header requires arguments that match the format.
            let text = unsafe { format(fmt, args, false) }?;
            this.log_message(level, &text).map_err(Failure::from)
        },
    );
}

/// `PntosLoggingPlugin.log_fmt`.
pub(super) unsafe extern "C" fn logging_log_fmt<O, F, T: ExportLoggingPlugin>(
    self_: Receiver<'_, sys::PntosLoggingPlugin>,
    source_plugin_type: sys::PntosPluginTypes::Type,
    source_plugin_identifier: Option<CStrRef<'_>>,
    level: sys::PntosLoggingLevel::Type,
    fmt: Option<CStrRef<'_>>,
    args: VaList<'_>,
) {
    let site = self_.as_ptr().cast_const().cast();
    let this = self_.payload::<O, F, T>();
    let _ = run(
        this,
        "PntosLoggingPlugin.log_fmt",
        LOGGING_LOG_FMT_ID,
        site,
        || {
            probe::arg(probe::ARG_LOG_LEVEL, u64::from(level));
            probe::arg(probe::ARG_LOG_SOURCE_TYPE, u64::from(source_plugin_type));
            probe::arg(
                probe::ARG_LOG_SOURCE,
                source_plugin_identifier.map_or(0, |s| s.as_ptr().addr() as u64),
            );
            let identifier = text(source_plugin_identifier, "source_plugin_identifier")?;
            let fmt = fmt.ok_or(Failure::Null("fmt"))?.as_c_str();
            // SAFETY: the header requires arguments that match the format.
            let text = unsafe { format(fmt, args, true) }?;
            this.log(source_plugin_type, identifier, level, &text)
                .map_err(Failure::from)
        },
    );
}
