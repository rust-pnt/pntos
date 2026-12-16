//! Rebuilding spans from probe events.
//!
//! A call between two Rust plugins fires `call_enter` in the caller and then
//! `serve_enter` in the callee, for the same function. That pair becomes one
//! span. A call to or from a C plugin only has one side.
//!
//! Each span gets its trace and span ID when it opens and is returned when it
//! closes, so a call that never returns doesn't hold back the calls inside it.
//!
//! `arg` events and their strings fill in the innermost open span's
//! [`Args`].
//!
//! Spans follow messages:
//!
//! - The first span to pass a message is where the message starts. A message
//!   sent with no lineage, such as a sensor reading, starts a new trace,
//!   with a link to the call that sent it.
//! - A later span passing the same message from outside the message's
//!   trace, such as on another thread, becomes a child of that first span,
//!   with a link to its caller. Inside the trace, a span keeps its caller. The runtime copies messages
//!   between threads, so a message is recognised by its content: see
//!   `Text::key`.
//!
//! Data lineage links a message to the messages it was made from. A lineage
//! is a set of message starts. Each open span and each object behind a
//! receiver has one:
//!
//! - A span starts with its caller's lineage, plus the message it passes.
//! - A call passing data into an object adds the call's lineage to the
//!   object's, when it enters and again when it returns.
//! - A call returning data adds the object's lineage and its own to the
//!   caller's.
//! - A message starts with a link to each message in the lineage of the span
//!   passing it.
//!
//! So a filter's state gathers every measurement given to it, and a solution
//! read from it links to all of them. Which functions take or return data
//! comes from their C signatures.

use std::collections::HashMap;

use pntos_otel_common::{
    ARG, ARG_LOG_LEVEL, ARG_LOG_SOURCE, ARG_LOG_SOURCE_TYPE, ARG_LOG_TEXT, ARG_MESSAGE, CALL_ENTER,
    CALL_EXIT, Event, IDENTITY, SERVE_ENTER, SERVE_EXIT,
};

use crate::spans::SPANS;

/// A trace ID and a span ID.
pub type Context = (u128, u64);


/// The most messages a lineage keeps from one stream, the most recent ones.
const PER_STREAM: usize = 4;

/// A message stream: the message type and a hash of its source.
type Stream = (u64, u64);

/// Message starts by stream, oldest first, without repeats.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Lineage(Vec<(Stream, Context)>);

impl Lineage {
    fn add(&mut self, stream: Stream, start: Context) {
        if let Some(at) = self.0.iter().position(|(_, c)| *c == start) {
            self.0.remove(at);
        } else if self.0.iter().filter(|(s, _)| *s == stream).count() == PER_STREAM {
            let oldest = self.0.iter().position(|(s, _)| *s == stream);
            self.0.remove(oldest.expect("the stream is full"));
        }
        self.0.push((stream, start));
    }

    fn extend(&mut self, other: &Lineage) {
        for (stream, c) in &other.0 {
            self.add(*stream, *c);
        }
    }

    fn starts(&self) -> impl Iterator<Item = Context> + '_ {
        self.0.iter().map(|(_, c)| *c)
    }
}

struct Flow {
    first: Context,
    start: u64,
    end: Option<u64>,
}

/// The probe index of the span made for the wait between two hops.
pub fn wait_id() -> u64 {
    SPANS.len() as u64 - 1
}

/// A `PntosMessage` argument.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Message {
    pub kind: u64,
    pub source: String,
    /// The message's identity across copies. See `Text::key`.
    pub key: [u64; 4],
}

/// The arguments the probes passed for one call.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Args {
    pub message: Option<Message>,
    pub log_level: Option<u64>,
    pub log_source_type: Option<u64>,
    pub log_source: Option<String>,
    pub log_text: Option<String>,
}

/// A plugin's type and identifier.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plugin {
    pub kind: u64,
    pub id: String,
}

/// A finished span.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Span {
    /// The function's probe index.
    pub id: u64,
    /// The process ID in the high 32 bits and the thread ID in the low 32.
    pub thread: u64,
    /// How deep the span was on its thread, from 0.
    pub depth: usize,
    /// Nanoseconds since boot.
    pub start: u64,
    pub end: u64,
    /// Whether the call succeeded, if the Rust side handled it.
    pub ok: Option<bool>,
    /// The receiver's address.
    pub receiver: u64,
    pub args: Args,
    /// The call passed its arguments on to the same function: a proxy.
    pub forwarded: bool,
    /// Messages missing from this message's stream just before it, from a
    /// gap in its sequence numbers.
    pub lost: u64,
    pub context: Context,
    pub parent: Option<Context>,
    pub links: Vec<Context>,
}

struct Open {
    span: Span,
    /// The caller's span, with the callee's `serve_enter` merged into it.
    call: bool,
    serving: bool,
    lineage: Lineage,
}

#[derive(Default)]
struct Thread {
    open: Vec<Open>,
}

/// Spans, built thread by thread.
pub struct Tracer {
    threads: HashMap<u64, Thread>,
    /// The plugins seen so far, by address.
    pub plugins: HashMap<u64, Plugin>,
    /// Each message's first span, its start, and its end once it closed, by
    /// message key.
    flows: HashMap<[u64; 4], Flow>,
    /// When `flows` was last pruned.
    pruned: u64,
    /// The longest a message has gone from its first span to a later one.
    /// `flows` keeps each message for twice this.
    slowest: u64,
    /// The last sequence number of each ASPN stream.
    sequences: HashMap<Numbered, u16>,
    /// Spans made from the gaps between hops, ready to return.
    ready: Vec<Span>,
    /// The lineage of each object, by address.
    objects: HashMap<u64, Lineage>,
    ids: Ids,
}

impl Default for Tracer {
    fn default() -> Self {
        Self {
            threads: HashMap::new(),
            plugins: HashMap::new(),
            flows: HashMap::new(),
            pruned: 0,
            slowest: 0,
            sequences: HashMap::new(),
            ready: Vec::new(),
            objects: HashMap::new(),
            ids: Ids::new(),
        }
    }
}

impl Tracer {
    /// Add an event, with its key and string if it came as a `Text`. Returns
    /// the spans it closed, innermost first.
    pub fn push(&mut self, event: &Event, text: Option<([u64; 4], &[u8])>) -> Vec<Span> {
        let key = text.map(|(k, _)| k).unwrap_or_default();
        let text = || String::from_utf8_lossy(text.map(|(_, t)| t).unwrap_or_default()).into_owned();
        if event.probe == IDENTITY {
            self.plugins.insert(
                event.value,
                Plugin {
                    kind: event.id,
                    id: text(),
                },
            );
            return Vec::new();
        }
        let thread = self.threads.entry(event.thread).or_default();
        match event.probe {
            CALL_ENTER => {
                let open = Self::open(&mut self.ids, &mut self.objects, thread, event, true);
                thread.open.push(open);
            }
            SERVE_ENTER => match thread.open.last_mut() {
                Some(top) if top.call && !top.serving && top.span.id == event.id => {
                    top.serving = true;
                }
                _ => {
                    let open = Self::open(&mut self.ids, &mut self.objects, thread, event, false);
                    thread.open.push(open);
                }
            },
            SERVE_EXIT => match thread.open.last_mut() {
                Some(top) if top.call && top.serving && top.span.id == event.id => {
                    top.serving = false;
                    top.span.ok = Some(event.value != 0);
                }
                _ => {
                    let closed =
                        thread.close(&mut self.objects, event, false, Some(event.value != 0));
                    return self.closed(closed);
                }
            },
            CALL_EXIT => {
                let closed = thread.close(&mut self.objects, event, true, None);
                return self.closed(closed);
            }
            ARG => {
                let Some(top) = thread.open.last_mut() else {
                    return Vec::new();
                };
                let args = &mut top.span.args;
                let mut flow = None;
                match event.id {
                    ARG_LOG_LEVEL => args.log_level = Some(event.value),
                    ARG_LOG_SOURCE_TYPE => args.log_source_type = Some(event.value),
                    ARG_LOG_SOURCE => args.log_source = Some(text()),
                    ARG_LOG_TEXT => args.log_text = Some(text()),
                    ARG_MESSAGE if args.message.is_none() => {
                        let source = text();
                        let stream = (event.value, hash(&source));
                        args.message = Some(Message {
                            kind: event.value,
                            source,
                            key,
                        });
                        flow = Some(stream);
                    }
                    _ => {}
                }
                if let [.., outer, top] = thread.open.as_mut_slice()
                    && outer.span.id == top.span.id
                    && outer.span.args == top.span.args
                {
                    top.span.forwarded = true;
                }
                if let Some(stream) = flow {
                    self.flow(event.thread, key, stream);
                }
            }
            _ => {}
        }
        core::mem::take(&mut self.ready)
    }

    /// Note when each message's first span ends, and return the spans with
    /// any made since.
    fn closed(&mut self, closed: Vec<Span>) -> Vec<Span> {
        for span in &closed {
            if let Some(m) = &span.args.message
                && let Some(flow) = self.flows.get_mut(&m.key)
                && flow.first == span.context
            {
                flow.end = Some(span.end);
            }
        }
        let mut out = core::mem::take(&mut self.ready);
        out.extend(closed);
        out
    }

    fn open(
        ids: &mut Ids,
        objects: &mut HashMap<u64, Lineage>,
        thread: &Thread,
        event: &Event,
        call: bool,
    ) -> Open {
        let caller = thread.open.last();
        let parent = caller.map(|o| o.span.context);
        let trace = parent.map_or_else(|| ids.trace(), |(trace, _)| trace);
        let lineage = caller.map(|o| o.lineage.clone()).unwrap_or_default();
        if takes_data(event.id) && event.value != 0 && !lineage.0.is_empty() {
            objects.entry(event.value).or_default().extend(&lineage);
        }
        Open {
            span: Span {
                id: event.id,
                thread: event.thread,
                depth: thread.open.len(),
                start: event.time,
                end: event.time,
                ok: None,
                receiver: event.value,
                args: Args::default(),
                forwarded: false,
                lost: 0,
                context: (trace, ids.span()),
                parent,
                links: Vec::new(),
            },
            call,
            serving: !call,
            lineage,
        }
    }

    /// Place the innermost open span on `thread`, which just passed the
    /// message `key`, in the message's flow.
    fn flow(&mut self, thread: u64, key: [u64; 4], stream: Stream) {
        let Some(thread) = self.threads.get_mut(&thread) else {
            return;
        };
        let Some((top, outer)) = thread.open.split_last_mut() else {
            return;
        };
        let _ = outer;
        let span = &mut top.span;
        let start = match self.flows.get(&key) {
            Some(flow) if flow.start <= span.start && flow.first != span.context => {
                let origin = flow.first;
                if span.context.0 != origin.0 {
                    if let Some(caller) = span.parent {
                        span.links.push(caller);
                    }
                    self.slowest = self.slowest.max(span.start - flow.start);
                    // The time between the hops, as a span of its own.
                    let parent = match flow.end.filter(|end| *end <= span.start) {
                        Some(end) => {
                            let wait = Span {
                                id: wait_id(),
                                thread: span.thread,
                                depth: 0,
                                start: end,
                                end: span.start,
                                ok: None,
                                receiver: 0,
                                args: Args {
                                    message: span.args.message.clone(),
                                    ..Args::default()
                                },
                                forwarded: false,
                                lost: 0,
                                context: (origin.0, self.ids.span()),
                                parent: Some(origin),
                                links: Vec::new(),
                            };
                            let context = wait.context;
                            self.ready.push(wait);
                            context
                        }
                        None => origin,
                    };
                    span.parent = Some(parent);
                    span.context.0 = origin.0;
                }
                origin
            }
            _ => {
                if let Some(numbered) = numbered(key, stream) {
                    span.lost = follow(&mut self.sequences, numbered, sequence(key));
                }
                if top.lineage.0.is_empty() {
                    // Data from outside: a trace of its own.
                    if let Some(caller) = span.parent.take() {
                        span.links.push(caller);
                    }
                    span.context.0 = self.ids.trace();
                } else {
                    let parent = span.parent;
                    span.links
                        .extend(top.lineage.starts().filter(|c| Some(*c) != parent));
                }
                self.flows.insert(
                    key,
                    Flow {
                        first: span.context,
                        start: span.start,
                        end: None,
                    },
                );
                span.context
            }
        };
        top.lineage.add(stream, start);
        if takes_data(span.id) && span.receiver != 0 {
            self.objects
                .entry(span.receiver)
                .or_default()
                .add(stream, start);
        }
        let keep = 2 * self.slowest;
        if keep > 0 && span.start > self.pruned + keep {
            let cutoff = span.start - keep;
            self.flows.retain(|_, flow| flow.start >= cutoff);
            self.pruned = span.start;
        }
    }
}

impl Thread {
    /// Close the span `event` exits, and any left open above it by a dropped
    /// event.
    fn close(
        &mut self,
        objects: &mut HashMap<u64, Lineage>,
        event: &Event,
        call: bool,
        ok: Option<bool>,
    ) -> Vec<Span> {
        let Some(at) = self
            .open
            .iter()
            .rposition(|o| o.span.id == event.id && o.call == call)
        else {
            return Vec::new();
        };
        let mut closed = Vec::new();
        // Spans above `at` lost their exit. End them here too.
        while self.open.len() > at {
            let mut open = self.open.pop().expect("the stack is above `at`");
            let (id, receiver) = (open.span.id, open.span.receiver);
            if receiver != 0 {
                if takes_data(id) && !open.lineage.0.is_empty() {
                    objects.entry(receiver).or_default().extend(&open.lineage);
                }
                if returns_data(id)
                    && let Some(object) = objects.get(&receiver)
                {
                    open.lineage.extend(object);
                }
            }
            if returns_data(id)
                && let Some(caller) = self.open.last_mut()
            {
                caller.lineage.extend(&open.lineage);
            }
            open.span.end = event.time;
            closed.push(open.span);
        }
        let last = closed.last_mut().expect("`at` is in range");
        last.ok = ok.or(last.ok);
        closed
    }
}

/// An ASPN stream, which numbers its messages: the header's vendor, device
/// and context, and the source it came from.
type Numbered = (u64, u64, u64, u64);

/// The ASPN stream of a message, from its key, or `None` for a message with
/// no numbering: a header and sequence that are all zero.
fn numbered(key: [u64; 4], stream: Stream) -> Option<Numbered> {
    let vendor = key[0] >> 32;
    let context = key[2] & 0xffff_ffff;
    let unnumbered = vendor == 0 && key[1] == 0 && context == 0 && sequence(key) == 0;
    (!unnumbered).then_some((vendor, key[1], context, stream.1))
}

/// A message's ASPN sequence number, from its key: header bytes 20 and 21.
fn sequence(key: [u64; 4]) -> u16 {
    (key[2] >> 32) as u16
}

/// Messages missing from `stream` before the one numbered `sequence`, given
/// each stream's last number. An old message seen again leaves the stream
/// where it was.
fn follow(sequences: &mut HashMap<Numbered, u16>, stream: Numbered, sequence: u16) -> u64 {
    match sequences.get(&stream) {
        None => {
            sequences.insert(stream, sequence);
            0
        }
        Some(&last) => match gap(last, sequence) {
            Some(missing) => {
                sequences.insert(stream, sequence);
                missing
            }
            None => 0,
        },
    }
}

/// Messages missing between two sequence numbers, or `None` where `next`
/// is a repeat or further back than forward: an old message, seen again.
fn gap(last: u16, next: u16) -> Option<u64> {
    let ahead = next.wrapping_sub(last);
    (ahead != 0 && ahead <= u16::MAX / 2).then(|| u64::from(ahead - 1))
}

fn hash(text: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    text.hash(&mut h);
    h.finish()
}

fn takes_data(id: u64) -> bool {
    SPANS.get(id as usize).is_some_and(|s| s.takes_data)
}

fn returns_data(id: u64) -> bool {
    SPANS.get(id as usize).is_some_and(|s| s.returns_data)
}

/// Random IDs, from a xorshift generator seeded by the clock.
struct Ids(u64);

impl Ids {
    fn new() -> Self {
        let seed = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(1, |d| d.as_nanos() as u64);
        Self(seed | 1)
    }

    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn span(&mut self) -> u64 {
        self.next()
    }

    fn trace(&mut self) -> u128 {
        (u128::from(self.next()) << 64) | u128::from(self.next())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(probe: u64, id: u64, value: u64, time: u64) -> Event {
        Event {
            probe,
            id,
            value,
            thread: 7,
            time,
        }
    }

    fn on(thread: u64, mut e: Event) -> Event {
        e.thread = thread;
        e
    }

    /// The index of the first function matching `pick`.
    fn function(pick: impl Fn(&crate::spans::Span) -> bool) -> u64 {
        SPANS.iter().position(pick).expect("one exists") as u64
    }

    #[test]
    fn a_rust_to_rust_call_is_one_span() {
        let mut t = Tracer::default();
        assert!(t.push(&event(CALL_ENTER, 94, 0, 10), None).is_empty());
        assert!(t.push(&event(SERVE_ENTER, 94, 0, 11), None).is_empty());
        assert!(t.push(&event(SERVE_EXIT, 94, 1, 19), None).is_empty());
        let spans = t.push(&event(CALL_EXIT, 94, 0, 20), None);
        assert_eq!(spans.len(), 1);
        assert_eq!((spans[0].start, spans[0].end, spans[0].ok), (10, 20, Some(true)));
    }

    #[test]
    fn a_span_closes_before_its_caller() {
        let mut t = Tracer::default();
        t.push(&event(CALL_ENTER, 1, 0, 0), None);
        t.push(&event(CALL_ENTER, 2, 0, 1), None);
        let inner = t.push(&event(CALL_EXIT, 2, 0, 2), None);
        assert_eq!(inner.len(), 1);
        assert_eq!(inner[0].depth, 1);
        let outer = t.push(&event(CALL_EXIT, 1, 0, 3), None);
        assert_eq!(inner[0].parent, Some(outer[0].context));
        assert_eq!(inner[0].context.0, outer[0].context.0);
    }

    #[test]
    fn a_call_from_c_has_only_the_serving_side() {
        let mut t = Tracer::default();
        t.push(&event(SERVE_ENTER, 5, 0, 0), None);
        let spans = t.push(&event(SERVE_EXIT, 5, 1, 9), None);
        assert_eq!(spans.len(), 1);
        assert_eq!(spans[0].ok, Some(true));
    }

    #[test]
    fn args_fill_the_innermost_span() {
        let mut t = Tracer::default();
        t.push(&event(SERVE_ENTER, 1, 0, 0), None);
        t.push(&event(ARG, ARG_LOG_LEVEL, 2, 1), None);
        t.push(&event(ARG, ARG_LOG_TEXT, 0, 1), Some(([0; 4], b"aligned")));
        t.push(&event(ARG, ARG_MESSAGE, 12, 1), Some(([12, 0, 0, 0], b"gnss")));
        let spans = t.push(&event(SERVE_EXIT, 1, 1, 2), None);
        let args = &spans[0].args;
        assert_eq!(args.log_level, Some(2));
        assert_eq!(args.log_text.as_deref(), Some("aligned"));
        assert_eq!(args.message.as_ref().map(|m| m.kind), Some(12));
    }

    #[test]
    fn a_message_on_another_thread_joins_its_trace() {
        let mut t = Tracer::default();
        let key = [1, 2, 3, 4];
        t.push(&on(1, event(CALL_ENTER, 31, 0, 0)), None);
        t.push(&on(1, event(ARG, ARG_MESSAGE, 12, 0)), Some((key, b"imu")));
        let sent = t.push(&on(1, event(CALL_EXIT, 31, 0, 1)), None);

        t.push(&on(2, event(CALL_ENTER, 50, 0, 2)), None);
        t.push(&on(2, event(CALL_ENTER, 31, 0, 3)), None);
        let waited = t.push(&on(2, event(ARG, ARG_MESSAGE, 12, 3)), Some((key, b"imu")));
        let delivered = t.push(&on(2, event(CALL_EXIT, 31, 0, 4)), None);
        let pump = t.push(&on(2, event(CALL_EXIT, 50, 0, 5)), None);

        // The delivery hangs off the wait, which hangs off the send.
        let wait = &waited[0];
        assert_eq!(wait.id, wait_id());
        let delivery = &delivered[0];
        assert_eq!(wait.parent, Some(sent[0].context));
        assert_eq!((wait.start, wait.end), (1, 3));
        assert_eq!(delivery.parent, Some(wait.context));
        assert_eq!(delivery.context.0, sent[0].context.0);
        assert_eq!(delivery.links, [pump[0].context]);
    }

    #[test]
    fn a_message_links_the_messages_merged_into_it() {
        let mut t = Tracer::default();
        let handle = function(|s| s.message && s.takes_data);
        let give = function(|s| s.takes_data && !s.returns_data && !s.message);
        let read = function(|s| s.returns_data && !s.takes_data && !s.message);
        let send = function(|s| s.message && s.name.starts_with("PntosMediator"));
        let filter = 0xf0;

        // Two inputs, each handled by giving data to the same filter.
        let mut inputs = Vec::new();
        for (i, key) in [[1, 0, 0, 0], [2, 0, 0, 0]].into_iter().enumerate() {
            let at = i as u64 * 100;
            t.push(&event(SERVE_ENTER, handle, 0xa0, at), None);
            t.push(&event(ARG, ARG_MESSAGE, 1, at), Some((key, b"in")));
            t.push(&event(CALL_ENTER, give, filter, at + 1), None);
            t.push(&event(CALL_EXIT, give, 0, at + 2), None);
            let handled = t.push(&event(SERVE_EXIT, handle, 1, at + 3), None);
            inputs.push(handled[0].context);
        }

        // A third call reads the filter and sends what it read.
        t.push(&event(SERVE_ENTER, handle, 0xa0, 300), None);
        t.push(&event(CALL_ENTER, read, filter, 301), None);
        t.push(&event(CALL_EXIT, read, 0, 302), None);
        t.push(&event(CALL_ENTER, send, 0xb0, 303), None);
        t.push(&event(ARG, ARG_MESSAGE, 2, 303), Some(([9, 0, 0, 0], b"out")));
        let sent = t.push(&event(CALL_EXIT, send, 0, 304), None);
        assert_eq!(sent[0].links, inputs);
    }

    #[test]
    fn a_message_passed_on_within_its_trace_keeps_its_caller() {
        let mut t = Tracer::default();
        let key = [1, 2, 3, 4];
        t.push(&on(1, event(CALL_ENTER, 31, 0, 0)), None);
        t.push(&on(1, event(ARG, ARG_MESSAGE, 12, 0)), Some((key, b"imu")));
        t.push(&on(1, event(CALL_EXIT, 31, 0, 1)), None);

        // Delivered on thread 2, then passed on to a nested call.
        t.push(&on(2, event(CALL_ENTER, 31, 0, 2)), None);
        t.push(&on(2, event(ARG, ARG_MESSAGE, 12, 2)), Some((key, b"imu")));
        t.push(&on(2, event(CALL_ENTER, 40, 0, 3)), None);
        t.push(&on(2, event(ARG, ARG_MESSAGE, 12, 3)), Some((key, b"imu")));
        let nested = t.push(&on(2, event(CALL_EXIT, 40, 0, 4)), None);
        let delivered = t.push(&on(2, event(CALL_EXIT, 31, 0, 5)), None);
        assert_eq!(nested[0].parent, Some(delivered[0].context));
        assert!(nested[0].links.is_empty());
    }

    #[test]
    fn a_gap_in_sequence_numbers_counts_as_lost() {
        assert_eq!(gap(4, 5), Some(0));
        assert_eq!(gap(4, 8), Some(3));
        assert_eq!(gap(u16::MAX, 1), Some(1));
        assert_eq!(gap(9, 9), None);
        assert_eq!(gap(9, 3), None);
    }

    #[test]
    fn types_on_one_aspn_stream_share_its_numbering() {
        // Vendor 7, device 9, context 1, two message types, one source.
        let imu = [12 | (7 << 32), 9, 1 | (5 << 32), 0];
        let fix = [30 | (7 << 32), 9, 1 | (6 << 32), 0];
        assert_eq!(numbered(imu, (12, 1)), numbered(fix, (30, 1)));
        // A header and sequence of zeros is no numbering.
        assert_eq!(numbered([30, 0, 0, 77], (30, 1)), None);
    }

    #[test]
    fn an_old_message_seen_again_is_not_a_loss() {
        let mut seen = HashMap::new();
        let stream = (1, 2, 3, 4);
        assert_eq!(follow(&mut seen, stream, 10), 0);
        assert_eq!(follow(&mut seen, stream, 11), 0);
        // Number 3 again, long after it was first seen.
        assert_eq!(follow(&mut seen, stream, 3), 0);
        assert_eq!(follow(&mut seen, stream, 12), 0);
        assert_eq!(follow(&mut seen, stream, 15), 2);
    }

    #[test]
    fn an_identity_names_a_plugin() {
        let mut t = Tracer::default();
        let e = event(IDENTITY, 3, 0x1000, 0);
        assert!(t.push(&e, Some(([0; 4], b"transport-lcm"))).is_empty());
        assert_eq!(t.plugins[&0x1000].id, "transport-lcm");
        assert_eq!(t.plugins[&0x1000].kind, 3);
    }

    #[test]
    fn a_dropped_exit_closes_with_its_caller() {
        let mut t = Tracer::default();
        t.push(&event(CALL_ENTER, 1, 0, 0), None);
        // The exit of call 2 was dropped.
        t.push(&event(CALL_ENTER, 2, 0, 1), None);
        let spans = t.push(&event(CALL_EXIT, 1, 0, 5), None);
        let ids: Vec<u64> = spans.iter().map(|s| s.id).collect();
        assert_eq!(ids, [2, 1]);
    }
}
