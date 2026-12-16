//! A controller's stream config functions as [`MessageStreams`]. They take
//! the plugin's mediator as their receiver, so the two go together.

use pntos_api::orchestration::MessageStreams;
use pntos_api::{PntosMessageType, Selection, Stream};

use crate::memory::Bound;
use crate::sys;

/// A stream config table and the mediator its functions take.
pub(crate) struct CStreams(pub(crate) Bound<sys::PntosMessageStreamConfig, sys::PntosMediator>);

impl CStreams {
    fn change(&self, stream: Stream, selection: Selection<'_>, enable: bool) {
        let t = &self.0;
        let kind = |k: PntosMessageType| sys::PntosMessageType::Type::from(k.ordinal());
        // A NUL in the source fails the call. Widening to all sources would
        // subscribe to more than was asked for.
        let _ = match (stream, selection, enable) {
            (Stream::Sequenced, Selection::All, on) => t.sequenced_stream_all(on),
            (Stream::Immediate, Selection::All, on) => t.immediate_stream_all(on),
            (Stream::Sequenced, Selection::Type(k), true) => t.sequenced_stream_add(kind(k), None),
            (Stream::Sequenced, Selection::TypeFrom(k, s), true) => {
                t.sequenced_stream_add(kind(k), Some(s))
            }
            (Stream::Sequenced, Selection::Type(k), false) => {
                t.sequenced_stream_remove(kind(k), None)
            }
            (Stream::Sequenced, Selection::TypeFrom(k, s), false) => {
                t.sequenced_stream_remove(kind(k), Some(s))
            }
            (Stream::Immediate, Selection::Type(k), true) => t.immediate_stream_add(kind(k), None),
            (Stream::Immediate, Selection::TypeFrom(k, s), true) => {
                t.immediate_stream_add(kind(k), Some(s))
            }
            (Stream::Immediate, Selection::Type(k), false) => {
                t.immediate_stream_remove(kind(k), None)
            }
            (Stream::Immediate, Selection::TypeFrom(k, s), false) => {
                t.immediate_stream_remove(kind(k), Some(s))
            }
        };
    }
}

impl MessageStreams for CStreams {
    fn subscribe(&self, stream: Stream, selection: Selection<'_>) {
        self.change(stream, selection, true);
    }

    fn unsubscribe(&self, stream: Stream, selection: Selection<'_>) {
        self.change(stream, selection, false);
    }
}
