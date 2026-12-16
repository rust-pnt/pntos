//! Error reporting for exported objects other than plugins.
//!
//! Functions like `set_time`, `propagate` and `update` return `void`, so
//! failures are logged through the owning plugin's mediator instead. The C
//! constructors don't take a mediator, so the plugin hands over its own;
//! objects created before `init_plugin` don't have one.

use alloc::sync::Arc;
use std::sync::Mutex;

use pntos_api::{LogLevel, Mediator};

use crate::boundary::{Failure, Report};

/// A Rust object exported to C, with somewhere to report errors.
pub(crate) struct Bound<T: ?Sized> {
    pub(crate) value: Arc<T>,
    /// The owning plugin's mediator, if it's been given one.
    mediator: Mutex<Option<Arc<dyn Mediator>>>,
    /// What to call the object in logs, e.g. "fusion engine".
    what: &'static str,
}

impl<T: ?Sized> Bound<T> {
    pub(crate) fn new(
        value: Arc<T>,
        what: &'static str,
        mediator: Option<Arc<dyn Mediator>>,
    ) -> Self {
        Self {
            value,
            mediator: Mutex::new(mediator),
            what,
        }
    }

    /// The mediator, for objects this one creates.
    pub(crate) fn mediator(&self) -> Option<Arc<dyn Mediator>> {
        self.mediator.lock().ok().and_then(|m| m.clone())
    }
}

/// Without a mediator, failures go to stderr.
impl<T: ?Sized> Report for Bound<T> {
    fn report(&self, method: &'static str, failure: Failure) {
        let message = alloc::format!("{}: {method} {failure}", self.what);
        // Release the lock first, since the mediator may call back in.
        match self.mediator() {
            Some(m) => m.log(LogLevel::Error, &message),
            None => eprintln!("pntos-abi: {message}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex as StdMutex;

    #[derive(Default)]
    struct Recording {
        lines: StdMutex<Vec<String>>,
    }

    impl Mediator for Recording {
        fn log(&self, _level: LogLevel, message: &str) {
            self.lines.lock().unwrap().push(message.to_owned());
        }
        fn registry(&self) -> &dyn pntos_api::Registry {
            unimplemented!("not reached by these tests")
        }
        fn filter_descriptions(&self) -> alloc::vec::Vec<String> {
            alloc::vec::Vec::new()
        }
        fn request_solutions(
            &self,
            _times: &[aspn::TypeTimestamp],
            _filter: Option<&str>,
        ) -> pntos_api::Result<alloc::vec::Vec<Option<Arc<pntos_api::PntosMessage>>>> {
            Err(pntos_api::Error::Unsupported("request_solutions".into()))
        }
        fn process_message(&self, _message: Arc<pntos_api::PntosMessage>) {}
        fn broadcast(
            &self,
            _message: Arc<pntos_api::PntosMessage>,
            _transport: Option<&str>,
            _destination: Option<&str>,
        ) {
        }
    }

    fn bound(mediator: Option<Arc<dyn Mediator>>) -> Bound<()> {
        Bound::new(Arc::new(()), "fusion engine", mediator)
    }

    fn refuse(b: &Bound<()>, method: &'static str, why: &str) {
        b.report(
            method,
            Failure::Error(pntos_api::Error::Unsupported(why.into())),
        );
    }

    #[test]
    fn an_error_is_reported_and_names_what_failed() {
        let log = Arc::new(Recording::default());
        let b = bound(Some(log.clone() as Arc<dyn Mediator>));

        refuse(&b, "propagate", "no strategy");

        let lines = log.lines.lock().unwrap();
        assert_eq!(lines.len(), 1);
        assert!(lines[0].contains("fusion engine"), "{}", lines[0]);
        assert!(lines[0].contains("propagate"), "{}", lines[0]);
        assert!(lines[0].contains("no strategy"), "{}", lines[0]);
    }

    #[test]
    fn a_panic_is_reported() {
        let log = Arc::new(Recording::default());
        let b = bound(Some(log.clone() as Arc<dyn Mediator>));

        b.report("update", Failure::Panic);

        let lines = log.lines.lock().unwrap();
        assert_eq!(lines.len(), 1);
        assert!(lines[0].contains("update"), "{}", lines[0]);
    }
}
