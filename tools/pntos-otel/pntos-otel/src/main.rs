//! Trace a pntOS system from outside the process.
//!
//! ```text
//! pntos-otel [--otlp] --pid <pid>        attach to a running pntosd
//! pntos-otel [--otlp] -- <command>...    start a command and trace it from its first call
//! pntos-otel --list <file>               list the pntos probes in a binary or plugin
//! ```
//!
//! Without `--otlp` the span trees are printed. Tracing needs `CAP_BPF` and
//! `CAP_PERFMON`. Grant them to the binary once, and it runs as a normal user:
//!
//! ```text
//! sudo setcap cap_bpf,cap_perfmon=ep pntos-otel
//! ```
//!
//! With `--otlp`, the standard `OTEL_EXPORTER_OTLP_*` variables set the
//! endpoint and headers.

mod export;
mod notes;
#[rustfmt::skip]
#[allow(dead_code)]
mod spans;
mod trace;

use std::collections::{BTreeSet, HashMap};
use std::num::NonZeroU32;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use aya::maps::{Array, PerCpuArray, RingBuf};
use aya::programs::UProbe;
use aya::programs::uprobe::{UProbeAttachLocation, UProbeAttachPoint, UProbeScope};
use pntos_abi::sys::{PntosCommonPlugin, PntosMessage};
use pntos_otel_common::{Event, LOADED, PROBES, Text, layout};

const USAGE: &str = "usage: pntos-otel [--otlp] (--pid <pid> | -- <command>...) | --list <file>";

/// The process to trace.
enum Target {
    Pid(u32),
    Command(Vec<String>),
}

fn main() -> Result<()> {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    if let [flag, file] = args.as_slice()
        && flag == "--list"
    {
        return list(Path::new(file));
    }
    let otlp = args.first().is_some_and(|a| a == "--otlp");
    if otlp {
        args.remove(0);
    }
    let target = match args.as_slice() {
        [flag, pid] if flag == "--pid" => Target::Pid(pid.parse().context("the pid must be a number")?),
        [dashes, command @ ..] if dashes == "--" && !command.is_empty() => {
            Target::Command(command.to_vec())
        }
        _ => bail!(USAGE),
    };
    trace(target, otlp)
}

fn list(file: &Path) -> Result<()> {
    let data = std::fs::read(file).with_context(|| format!("reading {}", file.display()))?;
    let probes = notes::probes(&data)?;
    for name in PROBES {
        let n = probes
            .iter()
            .filter(|p| PROBES[p.cookie as usize] == name)
            .count();
        println!("{name:<12} {n}");
    }
    Ok(())
}

fn trace(target: Target, otlp: bool) -> Result<()> {
    let (pid, mut child) = match &target {
        Target::Pid(pid) => (*pid, None),
        Target::Command(command) => {
            let child = start_stopped(command)?;
            (child.id(), Some(child))
        }
    };
    // Whatever happens, leave the process running.
    let _resume = Resume(pid);
    let offset = |o: usize| o as u64;
    let mut ebpf = aya::EbpfLoader::new()
        .override_global(
            layout::PLUGIN_TYPE,
            &offset(core::mem::offset_of!(PntosCommonPlugin, plugin_type)),
            true,
        )
        .override_global(
            layout::IDENTIFIER,
            &offset(core::mem::offset_of!(PntosCommonPlugin, identifier)),
            true,
        )
        .override_global(
            layout::WRAPPED,
            &offset(core::mem::offset_of!(PntosMessage, wrapped_message)),
            true,
        )
        .override_global(
            layout::SOURCE,
            &offset(core::mem::offset_of!(PntosMessage, source_identifier)),
            true,
        )
        .load(aya::include_bytes_aligned!(concat!(
            env!("OUT_DIR"),
            "/boundary"
        )))
        .context("loading the eBPF program")?;
    let mut plugin_functions: Array<_, u8> = ebpf
        .map_mut("PLUGIN_FUNCTIONS")
        .context("no `PLUGIN_FUNCTIONS` map")?
        .try_into()?;
    for span in spans::SPANS.iter().filter(|s| s.plugin) {
        plugin_functions.set(span.id, &1, 0)?;
    }
    let program: &mut UProbe = ebpf
        .program_mut("boundary")
        .context("the eBPF object has no `boundary` program")?
        .try_into()?;
    program
        .load()
        .context("loading `boundary` into the kernel")?;

    let mut attacher = Attacher {
        scope: UProbeScope::OneProcess(NonZeroU32::new(pid).context("the pid can't be 0")?),
        done: BTreeSet::new(),
    };
    match &target {
        Target::Pid(_) => {
            attacher.attach_mapped(program, pid)?;
            if attacher.done.is_empty() {
                bail!("process {pid} has no pntos probes loaded");
            }
        }
        // The command hasn't run yet, so nothing is mapped but the shell.
        Target::Command(command) => {
            attacher.attach(program, &resolve(&command[0])?)?;
            resume(pid)?;
        }
    }

    let mut events = RingBuf::try_from(ebpf.take_map("EVENTS").context("no `EVENTS` map")?)?;
    let mut exporter = otlp.then(|| export::Exporter::new(pid)).transpose()?;
    let mut tracer = trace::Tracer::default();
    let alive = PathBuf::from(format!("/proc/{pid}"));
    let stop = Arc::new(AtomicBool::new(false));
    let on_signal = Arc::clone(&stop);
    ctrlc::set_handler(move || on_signal.store(true, Ordering::Relaxed))
        .context("installing the Ctrl-C handler")?;
    // A command this started is its child, and stays in `/proc` until it is
    // reaped, so ask the child.
    let running = |child: &mut Option<std::process::Child>| match child {
        Some(child) => matches!(child.try_wait(), Ok(None)),
        None => alive.exists(),
    };
    // Until Ctrl-C, or until the process has gone and its last events are
    // read.
    while !stop.load(Ordering::Relaxed) {
        // Read in bounded batches, so a busy process can't keep the loop
        // from checking whether to stop.
        let mut read = 0;
        while read < 65_536
            && let Some(item) = events.next()
        {
            read += 1;
            let (event, text) = if item.len() == Text::SIZE {
                match Text::from_bytes(&item) {
                    Some((event, key, text)) => (event, Some((key, text))),
                    None => continue,
                }
            } else {
                match Event::from_bytes(&item) {
                    Some(event) => (event, None),
                    None => continue,
                }
            };
            if event.probe == LOADED {
                let program: &mut UProbe = ebpf
                    .program_mut("boundary")
                    .context("the eBPF object has no `boundary` program")?
                    .try_into()?;
                attacher.attach_mapped(program, pid)?;
                resume(pid)?;
                continue;
            }
            for span in tracer.push(&event, text) {
                match &mut exporter {
                    Some(e) => e.export(&span, &tracer.plugins),
                    None => print(&span, &tracer.plugins),
                }
            }
        }
        if read == 0 {
            if !running(&mut child) {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    let dropped: PerCpuArray<_, u64> = ebpf
        .map("DROPPED")
        .context("no `DROPPED` map")?
        .try_into()?;
    let dropped: u64 = dropped.get(&0, 0)?.iter().sum();
    if dropped > 0 {
        eprintln!("{dropped} events were dropped because the ring buffer was full");
    }
    // Detach before flushing, so the probes stop while the exporters finish.
    drop(events);
    drop(ebpf);
    if let Some(e) = exporter {
        e.shutdown()?;
    }
    // Stop the command this started, giving it a few seconds to exit.
    if let Some(child) = &mut child {
        if child.try_wait()?.is_none() {
            signal(pid, rustix::process::Signal::INT)?;
        }
        for _ in 0..50 {
            if child.try_wait()?.is_some() {
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        eprintln!("the command is still running after SIGINT");
    }
    Ok(())
}

/// The libraries attached so far, and the process they're attached for.
struct Attacher {
    scope: UProbeScope,
    done: BTreeSet<PathBuf>,
}

impl Attacher {
    /// Attach to every newly mapped file with pntos probes.
    fn attach_mapped(&mut self, program: &mut UProbe, pid: u32) -> Result<()> {
        for path in executable_mappings(pid)? {
            self.attach(program, &path)?;
        }
        Ok(())
    }

    /// Attach to `path` if it has pntos probes and isn't attached yet. The
    /// file needn't be mapped yet.
    fn attach(&mut self, program: &mut UProbe, path: &Path) -> Result<()> {
        if !self.done.insert(path.to_path_buf()) {
            return Ok(());
        }
        let Ok(data) = std::fs::read(path) else {
            return Ok(());
        };
        let probes = notes::probes(&data).with_context(|| format!("reading {}", path.display()))?;
        if probes.is_empty() {
            return Ok(());
        }
        let points = probes.iter().map(|p| UProbeAttachPoint {
            location: UProbeAttachLocation::AbsoluteOffset(p.offset),
            cookie: Some(p.cookie),
        });
        program
            .attach(points, path, self.scope)
            .with_context(|| format!("attaching to {}", path.display()))?;
        eprintln!("attached {} probes in {}", probes.len(), path.display());
        Ok(())
    }
}

/// Start `command` stopped, before it runs any of its own code. A shell stops
/// itself and, once continued, replaces itself with the command, keeping the
/// pid.
fn start_stopped(command: &[String]) -> Result<std::process::Child> {
    let child = std::process::Command::new("/bin/sh")
        .args(["-c", "kill -STOP $$; exec \"$@\"", "sh"])
        .args(command)
        .spawn()
        .context("starting the command")?;
    let stat = PathBuf::from(format!("/proc/{}/stat", child.id()));
    for _ in 0..1000 {
        let state = std::fs::read_to_string(&stat).context("reading the command's state")?;
        // The state follows the parenthesised name.
        if state.rsplit_once(") ").is_some_and(|(_, rest)| rest.starts_with('T')) {
            return Ok(child);
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    bail!("the command didn't stop before starting")
}

/// The executable `name` runs, searching `PATH` if it has no `/`.
fn resolve(name: &str) -> Result<PathBuf> {
    if name.contains('/') {
        return std::fs::canonicalize(name).with_context(|| format!("finding {name}"));
    }
    std::env::var_os("PATH")
        .iter()
        .flat_map(std::env::split_paths)
        .map(|dir| dir.join(name))
        .find(|p| p.is_file())
        .and_then(|p| std::fs::canonicalize(p).ok())
        .with_context(|| format!("{name} is not on PATH"))
}

fn resume(pid: u32) -> Result<()> {
    signal(pid, rustix::process::Signal::CONT)
}

fn signal(pid: u32, signal: rustix::process::Signal) -> Result<()> {
    let pid = rustix::process::Pid::from_raw(pid as i32).context("the pid can't be 0")?;
    rustix::process::kill_process(pid, signal).context("signalling the process")
}

/// Continues the process when dropped, so a failure never leaves it stopped.
struct Resume(u32);

impl Drop for Resume {
    fn drop(&mut self) {
        let _ = resume(self.0);
    }
}

/// The files mapped executable in `pid`: the binary and every loaded library.
fn executable_mappings(pid: u32) -> Result<BTreeSet<PathBuf>> {
    let maps = std::fs::read_to_string(format!("/proc/{pid}/maps"))
        .with_context(|| format!("reading the memory map of process {pid}"))?;
    Ok(maps
        .lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            let perms = fields.nth(1)?;
            let path = fields.nth(3)?;
            (perms.contains('x') && path.starts_with('/')).then(|| PathBuf::from(path))
        })
        .collect())
}

fn print(s: &trace::Span, plugins: &HashMap<u64, trace::Plugin>) {
    let name = spans::SPANS
        .get(s.id as usize)
        .map_or("unknown", |span| span.name);
    let micros = s.end.saturating_sub(s.start) as f64 / 1000.0;
    let status = match s.ok {
        Some(false) => "  failed",
        _ => "",
    };
    let plugin = plugins
        .get(&s.receiver)
        .map(|p| format!("  [{}]", p.id))
        .unwrap_or_default();
    let log = s
        .args
        .log_text
        .as_ref()
        .map(|t| format!("  \"{t}\""))
        .unwrap_or_default();
    println!(
        "{:>7} {:indent$}{name}{plugin}  {micros:.1} µs{status}{log}",
        s.thread & 0xffff_ffff,
        "",
        indent = s.depth * 2
    );
}

#[cfg(test)]
mod tests {
    use super::spans::SPANS;

    #[test]
    fn spans_are_in_probe_order() {
        for (i, span) in SPANS.iter().enumerate() {
            assert_eq!(span.id as usize, i, "{} is out of order", span.name);
        }
    }
}
