//! Test plugins exported as a shared library.
//!
//! The transport sends one position fix on `start_listening`, which exercises
//! the struct layouts, vtables, reference counting and ASPN conversion.

use std::sync::{Arc, Mutex};

use aspn::{
    MeasurementPosition, MeasurementPositionErrorModel, MeasurementPositionReferenceFrame, Message,
    SquareMatrix, TypeHeader, TypeTimestamp,
};
use pntos_abi::pntos_plugins;
use pntos_api::{
    LogLevel, Mediator, Plugin, PluginContext, PluginId, PluginType, PntosMessage, Result,
    TransportPlugin,
};

struct DemoTransport {
    id: PluginId,
    mediator: Mutex<Option<Arc<dyn Mediator>>>,
}

impl DemoTransport {
    fn new() -> Self {
        Self {
            id: PluginId::new(PluginType::Transport, "demo0"),
            mediator: Mutex::new(None),
        }
    }
}

impl Plugin for DemoTransport {
    fn id(&self) -> &PluginId {
        &self.id
    }

    fn init(&self, context: PluginContext) -> Result<()> {
        let mediator = context.mediator()?.clone();
        mediator.log(
            LogLevel::Info,
            &format!(
                "demo0 initialised, resources={:?}",
                context.resources.as_deref().unwrap_or("<none>")
            ),
        );
        *self.mediator.lock().unwrap() = Some(mediator);
        Ok(())
    }

    fn shutdown(&self) {
        *self.mediator.lock().unwrap() = None;
    }
}

impl pntos_api::AnyPlugin for DemoTransport {
    fn into_kind(self: Arc<Self>) -> pntos_api::PluginKind {
        pntos_api::PluginKind::Transport(self)
    }
}

impl TransportPlugin for DemoTransport {
    fn start_listening(&self) -> Result<()> {
        // Clone it out of the lock, since the system may call back in.
        let mediator = self.mediator.lock().unwrap().clone();
        let Some(mediator) = mediator else {
            return Ok(());
        };

        let fix = MeasurementPosition {
            header: TypeHeader {
                vendor_id: 0x2353_4143,
                device_id: 7,
                context_id: 1,
                sequence_id: 1,
            },
            time_of_validity: TypeTimestamp {
                elapsed_nsec: 1_718_200_000_123_456_789,
            },
            reference_frame: MeasurementPositionReferenceFrame::Geodetic,
            term1: Some(-0.610_865),
            term2: Some(2.030_444),
            term3: None,
            covariance: SquareMatrix::from_row_major(vec![1.0, 0.0, 0.0, 4.0]).unwrap(),
            error_model: MeasurementPositionErrorModel::None,
            error_model_params: Box::new([]),
            integrity: Box::new([]),
        };

        mediator.process_message(Arc::new(PntosMessage::new(
            Message::from(fix),
            "/demo/position",
        )));
        Ok(())
    }

    fn stop_listening(&self) {}

    fn broadcast(&self, _message: Arc<PntosMessage>, _channel: Option<&str>) -> Result<()> {
        Ok(())
    }
}

/// A logging plugin for a C host to call `log_fmt` on (only C can make a
/// `va_list`). Messages go to stdout for the test to read.
struct DemoLogger {
    id: PluginId,
}

impl Plugin for DemoLogger {
    fn id(&self) -> &PluginId {
        &self.id
    }

    fn init(&self, _context: PluginContext) -> Result<()> {
        Ok(())
    }

    fn shutdown(&self) {}
}

impl pntos_api::AnyPlugin for DemoLogger {
    fn into_kind(self: Arc<Self>) -> pntos_api::PluginKind {
        pntos_api::PluginKind::Logging(self)
    }
}

impl pntos_api::LoggingPlugin for DemoLogger {
    fn log(&self, source: &PluginId, level: LogLevel, message: &str) {
        println!(
            "  [rust] logged level={level} source={} {message}",
            source.identifier
        );
    }
}

/// A registry, so the loader tests don't need another plugin crate.
struct DemoRegistry {
    id: PluginId,
}

impl Plugin for DemoRegistry {
    fn id(&self) -> &PluginId {
        &self.id
    }

    fn init(&self, _context: PluginContext) -> Result<()> {
        Ok(())
    }

    fn shutdown(&self) {}
}

impl pntos_api::AnyPlugin for DemoRegistry {
    fn into_kind(self: Arc<Self>) -> pntos_api::PluginKind {
        pntos_api::PluginKind::Registry(self)
    }
}

impl pntos_api::RegistryPlugin for DemoRegistry {
    fn new_registry(&self, initial_config: Option<&str>) -> Result<Arc<dyn pntos_api::Registry>> {
        let registry = pntos_test_support::MemoryRegistry::new();
        if let Some(text) = initial_config {
            pntos_test_support::seed_from_ini(&registry, text)?;
        }
        Ok(Arc::new(registry))
    }
}

pntos_plugins![
    DemoTransport::new(),
    DemoLogger {
        id: PluginId::new(PluginType::Logging, "demolog0"),
    },
    DemoRegistry {
        id: PluginId::new(PluginType::Registry, "demoreg0"),
    },
];
