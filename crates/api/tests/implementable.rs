//! A miniature system (transport, preprocessor, registry and mediator) with a
//! message passed all the way through.

use std::sync::{Arc, Mutex};

use aspn::{
    MeasurementPosition, MeasurementPositionErrorModel, MeasurementPositionReferenceFrame,
    SquareMatrix, TypeHeader, TypeTimestamp,
};
use pntos_api::*;

#[derive(Default)]
struct MemRegistry {
    groups: Mutex<std::collections::BTreeMap<String, std::collections::BTreeMap<String, Value>>>,
}

/// Holds the registry lock for its whole life, like a C caller that forgets
/// `batch_end`.
struct MemStore<'a> {
    registry: &'a MemRegistry,
    group: String,
}

impl Registry for MemRegistry {
    fn open(&self, group: &str) -> Box<dyn KeyValueStore + '_> {
        Box::new(MemStore {
            registry: self,
            group: group.to_owned(),
        })
    }

    fn groups(&self) -> Vec<String> {
        self.groups.lock().unwrap().keys().cloned().collect()
    }

    fn has_group(&self, group: &str) -> bool {
        self.groups.lock().unwrap().contains_key(group)
    }

    fn on_new_group(&self, _observer: Arc<dyn GroupObserver>) -> Result<()> {
        Err(Error::Unsupported(String::from(
            "not supported by this harness",
        )))
    }
}

impl KeyValueStore for MemStore<'_> {
    fn keys(&self) -> Vec<String> {
        self.registry
            .groups
            .lock()
            .unwrap()
            .get(&self.group)
            .map(|g| g.keys().cloned().collect())
            .unwrap_or_default()
    }

    fn has_key(&self, key: &str) -> bool {
        self.get(key).is_some()
    }

    fn get(&self, key: &str) -> Option<Value> {
        self.registry
            .groups
            .lock()
            .unwrap()
            .get(&self.group)?
            .get(key)
            .cloned()
    }

    fn set(&mut self, key: &str, value: Value) -> Result<()> {
        self.registry
            .groups
            .lock()
            .unwrap()
            .entry(self.group.clone())
            .or_default()
            .insert(key.to_owned(), value);
        Ok(())
    }

    fn remove(&mut self, key: &str) -> bool {
        self.registry
            .groups
            .lock()
            .unwrap()
            .get_mut(&self.group)
            .and_then(|g| g.remove(key))
            .is_some()
    }

    fn set_permanent(&mut self, _permanent: bool) -> Result<()> {
        Err(Error::Unsupported(String::from(
            "not supported by this harness",
        )))
    }

    fn observe(&mut self, _key: &str, _observer: Arc<dyn ValueObserver>) -> Result<()> {
        Err(Error::Unsupported(String::from(
            "not supported by this harness",
        )))
    }

    fn remove_observer(&mut self, _key: &str) -> bool {
        false
    }
}

/// Plays the controller and records what plugins send it.
#[derive(Default)]
struct RecordingMediator {
    registry: MemRegistry,
    processed: Mutex<Vec<Arc<PntosMessage>>>,
    broadcast: Mutex<Vec<(Arc<PntosMessage>, Option<String>)>>,
    logs: Mutex<Vec<(LogLevel, String)>>,
}

impl Mediator for RecordingMediator {
    fn filter_descriptions(&self) -> Vec<String> {
        vec!["MY_BEST_ASPN_MEASUREMENT_POSITION_ESTIMATE".to_owned()]
    }

    fn request_solutions(
        &self,
        times: &[TypeTimestamp],
        filter: Option<&str>,
    ) -> Result<Vec<Option<Arc<PntosMessage>>>> {
        if filter.is_some_and(|f| !self.filter_descriptions().iter().any(|d| d == f)) {
            return Err(Error::NotFound(filter.unwrap_or_default().to_owned()));
        }
        Ok(times.iter().map(|_| None).collect())
    }

    fn process_message(&self, message: Arc<PntosMessage>) {
        self.processed.lock().unwrap().push(message);
    }

    fn broadcast(
        &self,
        message: Arc<PntosMessage>,
        _transport: Option<&str>,
        destination: Option<&str>,
    ) {
        self.broadcast
            .lock()
            .unwrap()
            .push((message, destination.map(str::to_owned)));
    }

    fn log(&self, level: LogLevel, message: &str) {
        self.logs.lock().unwrap().push((level, message.to_owned()));
    }

    fn registry(&self) -> &dyn Registry {
        &self.registry
    }
}

struct FakeTransport {
    id: PluginId,
    state: Mutex<TransportState>,
}

#[derive(Default)]
struct TransportState {
    mediator: Option<Arc<dyn Mediator>>,
    listening: bool,
    sent: Vec<String>,
}

impl FakeTransport {
    fn new(identifier: &str) -> Self {
        Self {
            id: PluginId::new(PluginType::Transport, identifier),
            state: Mutex::new(TransportState::default()),
        }
    }

    /// Simulate data arriving from the network.
    fn receive(&self, message: PntosMessage) {
        let mediator = self.state.lock().unwrap().mediator.clone();
        if let Some(m) = mediator {
            m.process_message(Arc::new(message));
        }
    }
}

impl Plugin for FakeTransport {
    fn id(&self) -> &PluginId {
        &self.id
    }

    fn init(&self, context: PluginContext) -> Result<()> {
        self.state.lock().unwrap().mediator = Some(context.mediator()?.clone());
        Ok(())
    }

    fn shutdown(&self) {
        self.state.lock().unwrap().mediator = None;
    }
}

impl TransportPlugin for FakeTransport {
    fn start_listening(&self) -> Result<()> {
        self.state.lock().unwrap().listening = true;
        Ok(())
    }

    fn stop_listening(&self) {
        self.state.lock().unwrap().listening = false;
    }

    fn broadcast(&self, message: Arc<PntosMessage>, channel: Option<&str>) -> Result<()> {
        self.state.lock().unwrap().sent.push(format!(
            "{}:{}",
            channel.unwrap_or("<default>"),
            message.source()
        ));
        Ok(())
    }
}

impl AnyPlugin for FakeTransport {
    fn into_kind(self: Arc<Self>) -> PluginKind {
        PluginKind::Transport(self)
    }
}

/// Drops anything but position fixes, and restamps those.
struct PositionOnly;

impl Preprocessor for PositionOnly {
    fn process(&self, message: Arc<PntosMessage>) -> Vec<Arc<PntosMessage>> {
        match message.message_type() {
            PntosMessageType::Aspn(aspn::MessageType::MeasurementPosition) => {
                vec![message]
            }
            _ => Vec::new(),
        }
    }
}

fn position(nsec: i64) -> PntosMessage {
    PntosMessage::new(
        aspn::Message::from(MeasurementPosition {
            header: TypeHeader {
                vendor_id: 0x2353_4143,
                device_id: 1,
                context_id: 0,
                sequence_id: 0,
            },
            time_of_validity: TypeTimestamp { elapsed_nsec: nsec },
            reference_frame: MeasurementPositionReferenceFrame::Geodetic,
            term1: Some(-0.61),
            term2: Some(2.03),
            term3: None,
            covariance: SquareMatrix::zeros(2),
            error_model: MeasurementPositionErrorModel::None,
            error_model_params: Box::new([]),
            integrity: Box::new([]),
        }),
        "/pntos/position",
    )
}

#[test]
fn a_transport_delivers_through_the_mediator() {
    let mediator = Arc::new(RecordingMediator::default());
    let transport = FakeTransport::new("fake0");

    transport
        .init(PluginContext {
            resources: None,
            mediator: Some(mediator.clone()),
        })
        .unwrap();
    transport.start_listening().unwrap();

    transport.receive(position(1_000));
    transport.receive(position(2_000));

    let processed = mediator.processed.lock().unwrap();
    assert_eq!(processed.len(), 2);
    assert_eq!(processed[0].source(), "/pntos/position");
    assert_eq!(processed[1].time_of_validity().elapsed_nsec, 2_000);
}

#[test]
fn a_plugin_without_a_mediator_is_told_why() {
    let transport = FakeTransport::new("fake0");
    let err = transport
        .init(PluginContext {
            resources: None,
            mediator: None,
        })
        .unwrap_err();
    assert_eq!(err, Error::NoMediator);
}

#[test]
fn a_preprocessor_can_drop_and_pass_messages() {
    let pre = PositionOnly;

    let kept = pre.process(Arc::new(position(1)));
    assert_eq!(kept.len(), 1);

    let dropped = pre.process(Arc::new(PntosMessage::new(
        MarkerMessage { elapsed_nsec: 5 },
        "clock",
    )));
    assert!(dropped.is_empty(), "a preprocessor may drop a message");
}

#[test]
fn the_registry_guard_releases_on_drop() {
    let registry = MemRegistry::default();

    {
        let mut store = registry.open("imu0");
        store.set("sample_rate_hz", Value::Double(200.0)).unwrap();
        store
            .set("label", Value::Str("nose IMU".to_owned()))
            .unwrap();
    } // lock released here

    assert!(registry.has_group("imu0"));
    assert_eq!(registry.groups(), vec!["imu0".to_owned()]);

    // Would deadlock if the first open hadn't released.
    let store = registry.open("imu0");
    assert_eq!(store.get("sample_rate_hz"), Some(Value::Double(200.0)));
    assert_eq!(store.get("missing"), None);
    assert_eq!(
        store
            .get("label")
            .and_then(|v| v.as_str().cloned())
            .as_deref(),
        Some("nose IMU")
    );
}

#[test]
fn plugin_kinds_downcast_without_a_cast() {
    let transport: Arc<dyn AnyPlugin> = Arc::new(FakeTransport::new("fake0"));

    match transport.kind() {
        PluginKind::Transport(t) => {
            t.start_listening().unwrap();
            t.stop_listening();
        }
        _ => panic!("a transport should present as one"),
    }

    assert!(!matches!(transport.kind(), PluginKind::Logging(_)));
}

#[test]
fn a_plugin_set_is_addressable_by_type_and_identifier() {
    let plugins = PluginSet::new(vec![
        PluginEntry {
            plugin: Arc::new(FakeTransport::new("lcm0")),
            resources: None,
        },
        PluginEntry {
            plugin: Arc::new(FakeTransport::new("serial0")),
            resources: Some("/var/lib/pntos/serial0".to_owned()),
        },
    ]);

    assert_eq!(plugins.len(), 2);
    assert_eq!(plugins.of_type(PluginType::Transport).count(), 2);
    assert_eq!(plugins.of_type(PluginType::Logging).count(), 0);

    let serial = plugins.get("serial0").expect("present");
    assert_eq!(serial.resources.as_deref(), Some("/var/lib/pntos/serial0"));
    assert!(plugins.get("nonexistent").is_none());
}

#[test]
fn solutions_are_requested_per_time_and_report_an_unknown_filter() {
    let mediator = RecordingMediator::default();
    let times = [
        TypeTimestamp { elapsed_nsec: 1 },
        TypeTimestamp { elapsed_nsec: 2 },
    ];

    let solutions = mediator.request_solutions(&times, None).expect("no filter");
    assert_eq!(solutions.len(), times.len(), "one entry per requested time");

    assert!(
        mediator
            .request_solutions(&times, Some("NOT_A_FILTER"))
            .is_err(),
        "an unknown filter is reported, not silently defaulted"
    );
}

/// The traits must work as trait objects, since a controller has plugins of
/// many types.
#[test]
fn everything_is_object_safe() {
    let mediator: Arc<dyn Mediator> = Arc::new(RecordingMediator::default());
    let transport: Arc<dyn TransportPlugin> = Arc::new(FakeTransport::new("t"));
    let preprocessor: Box<dyn Preprocessor> = Box::new(PositionOnly);
    let registry: Arc<dyn Registry> = Arc::new(MemRegistry::default());

    mediator.log(LogLevel::Info, "up");
    transport.start_listening().unwrap();
    assert!(preprocessor.process(Arc::new(position(1))).len() == 1);
    assert!(registry.groups().is_empty());
}

/// A mediator that calls back into the plugin that called it, on the same
/// thread, which pntOS allows.
struct ReentrantMediator {
    registry: MemRegistry,
    plugin: Mutex<Option<Arc<FakeTransport>>>,
    depth: Mutex<u32>,
}

impl Mediator for ReentrantMediator {
    fn filter_descriptions(&self) -> Vec<String> {
        Vec::new()
    }

    fn request_solutions(
        &self,
        _times: &[TypeTimestamp],
        _filter: Option<&str>,
    ) -> Result<Vec<Option<Arc<PntosMessage>>>> {
        Err(Error::Unsupported("request_solutions".to_owned()))
    }

    fn process_message(&self, _message: Arc<PntosMessage>) {
        *self.depth.lock().unwrap() += 1;

        let plugin = self.plugin.lock().unwrap().clone();
        if let Some(p) = plugin
            && *self.depth.lock().unwrap() < 3
        {
            p.broadcast(Arc::new(position(0)), None).unwrap();
        }
    }

    fn broadcast(&self, _m: Arc<PntosMessage>, _t: Option<&str>, _d: Option<&str>) {}
    fn log(&self, _level: LogLevel, _message: &str) {}

    fn registry(&self) -> &dyn Registry {
        &self.registry
    }
}

/// The system may call a plugin back during that plugin's own mediator call,
/// so plugins mustn't hold a lock across one.
#[test]
fn reentrant_calls_do_not_deadlock() {
    let transport = Arc::new(FakeTransport::new("reentrant"));
    let mediator = Arc::new(ReentrantMediator {
        registry: MemRegistry::default(),
        plugin: Mutex::new(Some(transport.clone())),
        depth: Mutex::new(0),
    });

    transport
        .init(PluginContext {
            resources: None,
            mediator: Some(mediator.clone()),
        })
        .unwrap();

    // `FakeTransport::receive` drops its guard first.
    transport.receive(position(1));

    assert!(*mediator.depth.lock().unwrap() >= 1);
    assert!(
        !transport.state.lock().unwrap().sent.is_empty(),
        "the re-entrant broadcast should have been recorded"
    );
}

/// New pntOS revisions can add plugin types without a version bump, so
/// unknown types are normal.
#[test]
fn unknown_plugin_kinds_are_representable() {
    let id = PluginId::new(PluginType::Unrecognized(99), "future0");
    assert_eq!(id.to_string(), "unrecognized(99) plugin `future0`");
    assert_ne!(PluginType::Unrecognized(99), PluginType::Unrecognized(100));
    assert_ne!(PluginType::Unrecognized(1), PluginType::Transport);
}
