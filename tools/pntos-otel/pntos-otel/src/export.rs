//! OTLP export of the spans, metrics and logs.
//!
//! The endpoint, headers and protocol (`http/json`, `http/protobuf`) come from
//! the standard `OTEL_EXPORTER_OTLP_*` environment variables, and trace sampling from `OTEL_TRACES_SAMPLER` and
//! `OTEL_TRACES_SAMPLER_ARG`. A sampled-out trace is dropped whole. Metrics
//! and logs count every call.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::time::{Duration, SystemTime};

use anyhow::{Context, Result};
use opentelemetry::logs::{AnyValue, LogRecord as _, Logger as _, LoggerProvider as _, Severity};
use opentelemetry::metrics::{Counter, Histogram, MeterProvider as _};
use opentelemetry::trace::{
    Link, SpanContext, SpanId, SpanKind, Status, TraceFlags, TraceId, TraceState,
};
use opentelemetry::{InstrumentationScope, KeyValue};
use opentelemetry_otlp::{LogExporter, MetricExporter, SpanExporter};
use opentelemetry_sdk::Resource;
use opentelemetry_sdk::logs::{SdkLogger, SdkLoggerProvider};
use opentelemetry_sdk::metrics::SdkMeterProvider;
use opentelemetry_sdk::trace::{
    BatchSpanProcessor, SpanData, SpanEvents, SpanLinks, SpanProcessor as _,
};
use pntos_abi::sys::PntosLoggingLevel;

use crate::spans::{MESSAGE_TYPES, PLUGIN_TYPES, SPANS};
use crate::trace::{self, Plugin, Span};

/// Where messages enter the system, for the message metrics.
const MEDIATOR_MESSAGE: &str = "PntosMediator.process_pntos_message";

/// Histogram buckets in seconds, from 1 µs to 1 s.
const BOUNDARIES: [f64; 19] = [
    1e-6, 2.5e-6, 5e-6, 1e-5, 2.5e-5, 5e-5, 1e-4, 2.5e-4, 5e-4, 1e-3, 2.5e-3, 5e-3, 1e-2, 2.5e-2,
    5e-2, 0.1, 0.25, 0.5, 1.0,
];

/// Sends spans, metrics and logs over OTLP.
pub struct Exporter {
    /// Traces whose ID, read as a fraction, is below this are kept.
    ratio: f64,
    spans: BatchSpanProcessor,
    metrics: SdkMeterProvider,
    logs: SdkLoggerProvider,
    scope: InstrumentationScope,
    logger: SdkLogger,
    duration: Histogram<f64>,
    // Counted in doubles: Parseable keeps no value for an integer sum.
    messages: Counter<f64>,
    dropped: Counter<f64>,
    lost: Counter<f64>,
    waited: Histogram<f64>,
    /// The wall-clock time of the monotonic clock's zero.
    boot: SystemTime,
    pid: u32,
    /// Thread names, by thread ID.
    threads: HashMap<u32, String>,
    /// The lines logged recently, to log each once. The runtime gives each
    /// line to every logging plugin, in calls with the same parent.
    logged: HashSet<Line>,
}

/// A log line: its call's parent, level, source and text.
type Line = (Option<trace::Context>, Option<u64>, Option<String>, String);

impl Exporter {
    pub fn new(pid: u32) -> Result<Self> {
        let resource = Resource::builder()
            .with_service_name("pntosd")
            .with_attributes([KeyValue::new("process.pid", i64::from(pid))])
            .build();
        let spans = SpanExporter::builder()
            .build()
            .context("building the OTLP span exporter")?;
        let mut spans = BatchSpanProcessor::builder(spans).build();
        spans.set_resource(&resource);
        let metrics = MetricExporter::builder()
            .build()
            .context("building the OTLP metric exporter")?;
        let metrics = SdkMeterProvider::builder()
            .with_periodic_exporter(metrics)
            .with_resource(resource.clone())
            .build();
        let logs = LogExporter::builder()
            .build()
            .context("building the OTLP log exporter")?;
        let logs = SdkLoggerProvider::builder()
            .with_batch_exporter(logs)
            .with_resource(resource)
            .build();
        let logger = logs.logger("pntos-otel");
        let meter = metrics.meter("pntos-otel");
        let messages = meter
            .f64_counter("pntos.message.count")
            .with_unit("{message}")
            .with_description("Messages given to a mediator.")
            .build();
        let dropped = meter
            .f64_counter("pntos.message.dropped")
            .with_unit("{message}")
            .with_description("Messages a mediator failed to take.")
            .build();
        let lost = meter
            .f64_counter("pntos.message.lost")
            .with_unit("{message}")
            .with_description("Messages missing from a stream, from gaps in its ASPN sequence numbers.")
            .build();
        let waited = meter
            .f64_histogram("pntos.message.wait.duration")
            .with_unit("s")
            .with_description("How long a message waited between two threads.")
            .with_boundaries(BOUNDARIES.to_vec())
            .build();
        let duration = meter
            .f64_histogram("pntos.call.duration")
            .with_unit("s")
            .with_description("How long a vtable call took.")
            .with_boundaries(BOUNDARIES.to_vec())
            .build();
        Ok(Self {
            ratio: sampling_ratio()?,
            spans,
            metrics,
            logs,
            scope: InstrumentationScope::builder("pntos-otel").build(),
            logger,
            duration,
            messages,
            dropped,
            lost,
            waited,
            boot: boot_time(),
            pid,
            threads: HashMap::new(),
            logged: HashSet::new(),
        })
    }

    /// Export a closed span, with its metrics and any log line.
    /// `plugins` gives each receiver's plugin.
    pub fn export(&mut self, s: &Span, plugins: &HashMap<u64, Plugin>) {
        let Some(def) = SPANS.get(s.id as usize) else {
            return;
        };
        let tid = (s.thread & 0xffff_ffff) as u32;
        let mut attributes = vec![
            KeyValue::new("thread.id", i64::from(tid)),
            KeyValue::new("thread.name", self.thread_name(tid)),
        ];
        if s.receiver != 0 {
            attributes.push(KeyValue::new("pntos.object.id", format!("{:#x}", s.receiver)));
        }
        let plugin = def.plugin.then(|| plugins.get(&s.receiver)).flatten();
        if let Some(p) = plugin {
            attributes.push(KeyValue::new("pntos.plugin.id", p.id.clone()));
            attributes.push(KeyValue::new("pntos.plugin.type", code(&PLUGIN_TYPES, p.kind)));
        }
        let message = s.args.message.as_ref().map(|m| {
            [
                KeyValue::new("pntos.message.type", code(&MESSAGE_TYPES, m.kind)),
                KeyValue::new("pntos.message.source", m.source.clone()),
            ]
        });
        if let Some(m) = &message {
            attributes.extend(m.iter().cloned());
        }
        let context = span_context(s.context);
        if self.sampled(s.context.0) {
            self.send(s, def.name, attributes, &context);
        }

        let mut call = vec![KeyValue::new("pntos.function", def.name)];
        if let Some(p) = plugin {
            call.push(KeyValue::new("pntos.plugin.id", p.id.clone()));
        }
        let seconds = s.end.saturating_sub(s.start) as f64 / 1e9;
        // A wait is not a call, and has its own histogram below.
        if s.id != crate::trace::wait_id() {
            self.duration.record(seconds, &call);
        }

        if let Some(m) = &message {
            if s.lost > 0 {
                self.lost.add(s.lost as f64, m);
            }
            if s.id == crate::trace::wait_id() {
                self.waited.record(seconds, m);
            }
        }

        // Once for each message: a proxy that passes it on is the same one.
        if def.name == MEDIATOR_MESSAGE
            && !s.forwarded
            && let Some(m) = &message
        {
            self.messages.add(1.0, m);
            if s.ok == Some(false) {
                self.dropped.add(1.0, m);
            }
        }

        if def.log
            && !s.forwarded
            && let Some(text) = &s.args.log_text
        {
            if self.logged.len() > 4096 {
                self.logged.clear();
            }
            let line = (
                s.parent,
                s.args.log_level,
                s.args.log_source.clone(),
                text.clone(),
            );
            if self.logged.insert(line) {
                self.log(s, text, &context);
            }
        }
    }

    /// Whether a trace is kept: the trace ID's low 64 bits, as a fraction,
    /// against the ratio, as OpenTelemetry's `traceidratio` sampler does.
    fn sampled(&self, trace: u128) -> bool {
        (trace as u64 as f64) < self.ratio * u64::MAX as f64
    }

    fn send(&self, s: &Span, name: &'static str, attributes: Vec<KeyValue>, context: &SpanContext) {
        let mut links = SpanLinks::default();
        links.links = s
            .links
            .iter()
            .map(|c| Link::with_context(span_context(*c)))
            .collect();
        self.spans.on_end(SpanData {
            span_context: context.clone(),
            parent_span_id: s.parent.map_or(SpanId::INVALID, |(_, id)| SpanId::from(id)),
            parent_span_is_remote: false,
            span_kind: SpanKind::Internal,
            name: Cow::Borrowed(name),
            start_time: self.at(s.start),
            end_time: self.at(s.end),
            attributes,
            dropped_attributes_count: 0,
            events: SpanEvents::default(),
            links,
            status: match s.ok {
                Some(false) => Status::error("the call failed"),
                _ => Status::Unset,
            },
            instrumentation_scope: self.scope.clone(),
        });
    }

    fn log(&self, s: &Span, text: &str, context: &SpanContext) {
        let mut record = self.logger.create_log_record();
        record.set_event_name("pntos.log");
        record.set_timestamp(self.at(s.start));
        record.set_observed_timestamp(SystemTime::now());
        let (number, label) = severity(s.args.log_level);
        record.set_severity_number(number);
        record.set_severity_text(label);
        record.set_body(AnyValue::from(text.to_string()));
        if let Some(source) = &s.args.log_source {
            record.add_attribute("pntos.plugin.id", source.clone());
        }
        if let Some(kind) = s.args.log_source_type {
            record.add_attribute("pntos.plugin.type", code(&PLUGIN_TYPES, kind));
        }
        record.set_trace_context(
            context.trace_id(),
            context.span_id(),
            Some(context.trace_flags()),
        );
        self.logger.emit(record);
    }

    /// Flush and stop the exporters.
    pub fn shutdown(&self) -> Result<()> {
        self.spans.shutdown().context("flushing the spans")?;
        self.logs.shutdown().context("flushing the logs")?;
        self.metrics.shutdown().context("flushing the metrics")?;
        Ok(())
    }

    fn at(&self, nanos: u64) -> SystemTime {
        self.boot + Duration::from_nanos(nanos)
    }

    /// The thread's name, as the kernel has it.
    fn thread_name(&mut self, tid: u32) -> String {
        let pid = self.pid;
        self.threads
            .entry(tid)
            .or_insert_with(|| {
                std::fs::read_to_string(format!("/proc/{pid}/task/{tid}/comm"))
                    .map(|n| n.trim_end().to_string())
                    .unwrap_or_default()
            })
            .clone()
    }
}

/// The sampling ratio from `OTEL_TRACES_SAMPLER` and
/// `OTEL_TRACES_SAMPLER_ARG`. Every trace is its own root, so the
/// `parentbased_` samplers act as the plain ones.
fn sampling_ratio() -> Result<f64> {
    let sampler = std::env::var("OTEL_TRACES_SAMPLER").unwrap_or_default();
    let ratio = || -> Result<f64> {
        let arg = std::env::var("OTEL_TRACES_SAMPLER_ARG").unwrap_or_else(|_| "1".into());
        let r: f64 = arg
            .parse()
            .with_context(|| format!("OTEL_TRACES_SAMPLER_ARG `{arg}` is not a number"))?;
        Ok(r.clamp(0.0, 1.0))
    };
    match sampler.strip_prefix("parentbased_").unwrap_or(&sampler) {
        "" | "always_on" => Ok(1.0),
        "always_off" => Ok(0.0),
        "traceidratio" => ratio(),
        other => anyhow::bail!("OTEL_TRACES_SAMPLER `{other}` is not supported"),
    }
}

fn span_context((trace, span): trace::Context) -> SpanContext {
    SpanContext::new(
        TraceId::from(trace),
        SpanId::from(span),
        TraceFlags::SAMPLED,
        false,
        TraceState::NONE,
    )
}

/// An enum member's name by its C value, or the number if it has none.
fn code(table: &[(u64, &'static str)], value: u64) -> String {
    table
        .iter()
        .find(|(c, _)| *c == value)
        .map_or_else(|| value.to_string(), |(_, name)| (*name).to_string())
}

/// A `PntosLoggingLevel` as an OpenTelemetry severity.
fn severity(level: Option<u64>) -> (Severity, &'static str) {
    use PntosLoggingLevel::*;
    match level.and_then(|l| u32::try_from(l).ok()) {
        Some(PNTOS_LOG_LEVEL_ERROR) => (Severity::Error, "ERROR"),
        Some(PNTOS_LOG_LEVEL_WARN) => (Severity::Warn, "WARN"),
        Some(PNTOS_LOG_LEVEL_DEBUG) => (Severity::Debug, "DEBUG"),
        _ => (Severity::Info, "INFO"),
    }
}

/// `bpf_ktime_get_ns` counts from the monotonic clock's zero.
fn boot_time() -> SystemTime {
    let now = SystemTime::now();
    let mono = rustix::time::clock_gettime(rustix::time::ClockId::Monotonic);
    now - Duration::new(mono.tv_sec as u64, mono.tv_nsec as u32)
}

#[cfg(test)]
mod tests {
    use super::*;
    use pntos_otel_common::{
        ARG, ARG_LOG_LEVEL, ARG_LOG_SOURCE, ARG_LOG_SOURCE_TYPE, ARG_LOG_TEXT, ARG_MESSAGE,
        CALL_ENTER, CALL_EXIT, Event, IDENTITY, SERVE_ENTER, SERVE_EXIT,
    };

    fn now() -> u64 {
        let t = rustix::time::clock_gettime(rustix::time::ClockId::Monotonic);
        t.tv_sec as u64 * 1_000_000_000 + t.tv_nsec as u64
    }

    fn id(name: &str) -> u64 {
        SPANS
            .iter()
            .position(|s| s.name == name)
            .expect("the span is in the registry") as u64
    }

    /// A message key: type 12 on stream (vendor 7, device 9, context 1),
    /// with this sequence number and time of validity.
    fn key(sequence: u64, valid_at: u64) -> [u64; 4] {
        [12 | (7 << 32), 9, 1 | (sequence << 32), valid_at]
    }

    /// Every kind of telemetry the collector makes, from probe events, sent
    /// to whatever the `OTEL_EXPORTER_OTLP_*` variables point at: spans with
    /// a plugin and a message, a wait between threads, a refused call, a log
    /// line, and each metric. `mise run otel-live-check` checks it against
    /// the registry with Weaver.
    #[test]
    #[ignore = "needs an OTLP endpoint"]
    fn emits_every_kind_of_telemetry() {
        let mut exporter = Exporter::new(std::process::id()).expect("the exporter builds");
        let mut tracer = trace::Tracer::default();
        let t = now();
        let send = id(MEDIATOR_MESSAGE);
        let handle = id("PntosOrchestrationPlugin.process_pntos_message");
        let update = id("PntosStandardFusionEngine.update");
        let log = id("PntosLoggingPlugin.log");
        let (navigator, logger) = (0x1000, 0x2000);

        let text = |kind: u64, value: &'static [u8], k: [u64; 4]| {
            (kind == ARG).then_some((k, value))
        };
        let mut spans = Vec::new();
        let mut push = |probe, function, value, thread, offset, with: Option<([u64; 4], &'static [u8])>| {
            let event = Event {
                probe,
                id: function,
                value,
                thread,
                time: t + offset,
            };
            spans.extend(tracer.push(&event, with));
        };
        let first = key(1, 1);
        let fourth = key(4, 2);

        // The plugins, as the eBPF program reads them, with their types.
        let code = |name: &str| {
            PLUGIN_TYPES
                .iter()
                .find(|(_, n)| *n == name)
                .expect("a plugin type")
                .0
        };
        push(IDENTITY, code("orchestration"), navigator, 2, 0, Some(([0; 4], b"orchestration-navigator")));
        push(IDENTITY, code("logging"), logger, 2, 0, Some(([0; 4], b"logging-console")));

        // A message sent on thread 1, and delivered on thread 2 to the
        // navigator, which updates the filter and logs.
        push(CALL_ENTER, send, 0, 1, 0, None);
        push(ARG, ARG_MESSAGE, 12, 1, 1_000, text(ARG, b"/pntos/gnss", first));
        push(CALL_EXIT, send, 0, 1, 20_000, None);
        push(SERVE_ENTER, handle, navigator, 2, 50_000, None);
        push(ARG, ARG_MESSAGE, 12, 2, 51_000, text(ARG, b"/pntos/gnss", first));
        push(CALL_ENTER, update, 0, 2, 60_000, None);
        push(CALL_EXIT, update, 0, 2, 300_000, None);
        push(CALL_ENTER, log, logger, 2, 310_000, None);
        push(ARG, ARG_LOG_LEVEL, 2, 2, 311_000, None);
        push(ARG, ARG_LOG_SOURCE_TYPE, code("orchestration"), 2, 311_000, None);
        push(ARG, ARG_LOG_SOURCE, 0, 2, 311_000, text(ARG, b"orchestration-navigator", [0; 4]));
        push(ARG, ARG_LOG_TEXT, 0, 2, 311_000, text(ARG, b"aligned", [0; 4]));
        push(CALL_EXIT, log, 0, 2, 320_000, None);
        push(SERVE_EXIT, handle, 1, 2, 330_000, None);

        // The next message on the stream is the fourth: two were lost. The
        // mediator refuses it.
        push(CALL_ENTER, send, 0, 1, 400_000, None);
        push(ARG, ARG_MESSAGE, 12, 1, 401_000, text(ARG, b"/pntos/gnss", fourth));
        push(SERVE_ENTER, send, 0, 1, 402_000, None);
        push(SERVE_EXIT, send, 0, 1, 410_000, None);
        push(CALL_EXIT, send, 0, 1, 420_000, None);

        assert!(spans.iter().any(|s| s.id == trace::wait_id()), "a wait");
        assert!(spans.iter().any(|s| s.lost == 2), "two lost");
        assert!(spans.iter().any(|s| s.ok == Some(false)), "a refusal");
        for s in &spans {
            exporter.export(s, &tracer.plugins);
        }
        exporter.shutdown().expect("the export succeeds");
    }
}
