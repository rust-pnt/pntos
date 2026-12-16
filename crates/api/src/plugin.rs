//! What all plugins have in common.

use alloc::boxed::Box;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::fmt;

use crate::Mediator;
use crate::error::Result;

/// `PntosPluginTypes`: which struct a `PntosCommonPlugin*` can be cast to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[non_exhaustive]
pub enum PluginType {
    /// A [`ControllerPlugin`](crate::ControllerPlugin).
    Controller,
    /// A [`FusionPlugin`](crate::FusionPlugin).
    Fusion,
    /// A [`FusionStrategyPlugin`](crate::FusionStrategyPlugin).
    FusionStrategy,
    /// A [`PlatformIntegrationPlugin`](crate::PlatformIntegrationPlugin).
    PlatformIntegration,
    /// An [`InitializationPlugin`](crate::InitializationPlugin).
    Initialization,
    /// A database, with [`Plugin`] as its full API.
    Database,
    /// A [`TransportPlugin`](crate::TransportPlugin).
    Transport,
    /// A [`UiPlugin`](crate::UiPlugin).
    Ui,
    /// An [`OrchestrationPlugin`](crate::OrchestrationPlugin).
    Orchestration,
    /// An orchestration strategy, with [`Plugin`] as its full API.
    OrchestrationStrategy,
    /// A [`RegistryPlugin`](crate::RegistryPlugin).
    Registry,
    /// An [`InertialPlugin`](crate::InertialPlugin).
    Inertial,
    /// A [`StateModelingPlugin`](crate::StateModelingPlugin).
    StateModeling,
    /// A [`LoggingPlugin`](crate::LoggingPlugin).
    Logging,
    /// A utility, with [`Plugin`] as its full API.
    Utility,
    /// A [`PreprocessorPlugin`](crate::PreprocessorPlugin).
    Preprocessor,
    /// A type from a newer pntOS revision, with its raw value. Such a plugin
    /// can still be identified and initialised.
    Unrecognized(u32),
}

impl fmt::Display for PluginType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let name = match self {
            Self::Controller => "controller",
            Self::Fusion => "fusion",
            Self::FusionStrategy => "fusion strategy",
            Self::PlatformIntegration => "platform integration",
            Self::Initialization => "initialization",
            Self::Database => "database",
            Self::Transport => "transport",
            Self::Ui => "ui",
            Self::Orchestration => "orchestration",
            Self::OrchestrationStrategy => "orchestration strategy",
            Self::Registry => "registry",
            Self::Inertial => "inertial",
            Self::StateModeling => "state modeling",
            Self::Logging => "logging",
            Self::Utility => "utility",
            Self::Preprocessor => "preprocessor",
            Self::Unrecognized(v) => return write!(f, "unrecognized({v})"),
        };
        f.write_str(name)
    }
}

/// Identifies one plugin instance.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct PluginId {
    /// The plugin's declared type. The C ABI uses [`AnyPlugin::into_kind`]
    /// instead.
    pub plugin_type: PluginType,
    /// Unique among loaded plugins. Also the plugin's section in the system
    /// config.
    pub identifier: String,
}

impl PluginId {
    /// Create an identifier.
    pub fn new(plugin_type: PluginType, identifier: impl Into<String>) -> Self {
        Self {
            plugin_type,
            identifier: identifier.into(),
        }
    }
}

impl fmt::Display for PluginId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} plugin `{}`", self.plugin_type, self.identifier)
    }
}

/// What the controller passes to a plugin when it starts it.
pub struct PluginContext {
    /// Where the plugin's auxiliary data is. The format is up to the
    /// controller, so a plugin with resources must list which controllers it
    /// works with.
    pub resources: Option<String>,

    /// The plugin's link to the system. `None` only for a controller, which is
    /// the other end of it.
    pub mediator: Option<Arc<dyn Mediator>>,
}

impl PluginContext {
    /// The mediator, or an error if the plugin was started without one.
    pub fn mediator(&self) -> Result<&Arc<dyn Mediator>> {
        self.mediator.as_ref().ok_or(crate::Error::NoMediator)
    }
}

/// The base trait for every plugin.
///
/// Threading:
///
/// - The controller picks the concurrency model (`controller.h`). How many
///   threads call a plugin, and when, depends on the controller in use.
/// - A plugin can call the [`Mediator`] from any of its threads. The headers
///   require its functions to be thread-safe.
/// - The controller can call back into a plugin while that plugin is inside a
///   [`Mediator`] call.
///
/// Don't hold a lock across a [`Mediator`] call.
pub trait Plugin: core::any::Any + Send + Sync {
    /// This plugin's identifier.
    fn id(&self) -> &PluginId;

    /// Called once, before any other method. Keep the mediator from `context`:
    /// it's the plugin's only link to the system.
    fn init(&self, context: PluginContext) -> Result<()>;

    /// Release everything acquired in [`Plugin::init`]. After this returns,
    /// the plugin mustn't call the mediator or use anything the system gave it.
    fn shutdown(&self);
}

/// The plugins available to a controller. It picks which to use, and can't
/// load more.
pub struct PluginSet {
    entries: Vec<PluginEntry>,
}

/// A plugin and its resource location.
pub struct PluginEntry {
    /// The loaded plugin.
    pub plugin: Arc<dyn AnyPlugin>,
    /// Where the loader put the plugin's resources, if anywhere.
    pub resources: Option<String>,
}

/// A loaded plugin that can be downcast to the trait for its type.
pub trait AnyPlugin: Plugin {
    /// Convert to the trait for this plugin's type, e.g.
    /// `PluginKind::Transport(self)`.
    fn into_kind(self: Arc<Self>) -> PluginKind;
}

impl dyn AnyPlugin {
    /// The plugin as the trait for its type.
    pub fn kind(self: &Arc<Self>) -> PluginKind {
        Arc::clone(self).into_kind()
    }
}

/// The plugin types whose whole API is [`Plugin`]: Database,
/// OrchestrationStrategy and Utility. A plugin exported as one of these can't
/// claim a type that has its own vtable.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum CommonPluginType {
    /// A database.
    Database,
    /// An orchestration strategy.
    OrchestrationStrategy,
    /// A utility.
    Utility,
    /// A type from a newer pntOS revision. Only [`Plugin`] is available for
    /// it.
    Unrecognized(u32),
}

impl CommonPluginType {
    /// The matching [`PluginType`].
    pub fn plugin_type(self) -> PluginType {
        match self {
            Self::Database => PluginType::Database,
            Self::OrchestrationStrategy => PluginType::OrchestrationStrategy,
            Self::Utility => PluginType::Utility,
            Self::Unrecognized(v) => PluginType::Unrecognized(v),
        }
    }

    /// `None` for types with their own header, since those have a vtable to
    /// export.
    pub fn from_plugin_type(value: PluginType) -> Option<Self> {
        match value {
            PluginType::Database => Some(Self::Database),
            PluginType::OrchestrationStrategy => Some(Self::OrchestrationStrategy),
            PluginType::Utility => Some(Self::Utility),
            PluginType::Unrecognized(v) => Some(Self::Unrecognized(v)),
            _ => None,
        }
    }
}

impl fmt::Display for CommonPluginType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.plugin_type().fmt(f)
    }
}

/// A plugin as the trait for its type.
#[non_exhaustive]
pub enum PluginKind {
    /// A transport plugin.
    Transport(Arc<dyn crate::TransportPlugin>),
    /// A preprocessor plugin.
    Preprocessor(Arc<dyn crate::PreprocessorPlugin>),
    /// A logging plugin.
    Logging(Arc<dyn crate::LoggingPlugin>),
    /// A registry plugin.
    Registry(Arc<dyn crate::RegistryPlugin>),
    /// A controller plugin.
    Controller(Arc<dyn crate::ControllerPlugin>),
    /// An orchestration plugin.
    Orchestration(Arc<dyn crate::OrchestrationPlugin>),
    /// A platform-integration plugin.
    PlatformIntegration(Arc<dyn crate::PlatformIntegrationPlugin>),
    /// A UI plugin.
    Ui(Arc<dyn crate::UiPlugin>),
    /// A state modelling plugin.
    StateModeling(Arc<dyn crate::StateModelingPlugin>),
    /// A fusion plugin.
    Fusion(Arc<dyn crate::FusionPlugin>),
    /// A fusion strategy plugin.
    FusionStrategy(Arc<dyn crate::FusionStrategyPlugin>),
    /// An inertial plugin.
    Inertial(Arc<dyn crate::InertialPlugin>),
    /// An initialisation plugin.
    Initialization(Arc<dyn crate::InitializationPlugin>),
    /// A plugin whose whole API is [`Plugin`]. See [`CommonPluginType`].
    Common(CommonPluginType),
}

impl PluginKind {
    /// The type sent across the C ABI. [`PluginId::plugin_type`] is only
    /// informational.
    pub fn plugin_type(&self) -> PluginType {
        match self {
            Self::Transport(_) => PluginType::Transport,
            Self::Preprocessor(_) => PluginType::Preprocessor,
            Self::Logging(_) => PluginType::Logging,
            Self::Registry(_) => PluginType::Registry,
            Self::Controller(_) => PluginType::Controller,
            Self::Orchestration(_) => PluginType::Orchestration,
            Self::PlatformIntegration(_) => PluginType::PlatformIntegration,
            Self::Ui(_) => PluginType::Ui,
            Self::StateModeling(_) => PluginType::StateModeling,
            Self::Fusion(_) => PluginType::Fusion,
            Self::FusionStrategy(_) => PluginType::FusionStrategy,
            Self::Inertial(_) => PluginType::Inertial,
            Self::Initialization(_) => PluginType::Initialization,
            Self::Common(t) => t.plugin_type(),
        }
    }
}

impl PluginSet {
    /// A set of plugins, in load order.
    pub fn new(entries: Vec<PluginEntry>) -> Self {
        Self { entries }
    }

    /// Whether the set has no plugins.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// The number of plugins.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// The plugins, in load order.
    pub fn iter(&self) -> impl Iterator<Item = &PluginEntry> {
        self.entries.iter()
    }

    /// The plugins of one type, in load order.
    pub fn of_type(&self, plugin_type: PluginType) -> impl Iterator<Item = &PluginEntry> {
        self.entries
            .iter()
            .filter(move |e| e.plugin.id().plugin_type == plugin_type)
    }

    /// The plugin with this identifier.
    pub fn get(&self, identifier: &str) -> Option<&PluginEntry> {
        self.entries
            .iter()
            .find(|e| e.plugin.id().identifier == identifier)
    }
}

impl fmt::Debug for PluginSet {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_list()
            .entries(self.entries.iter().map(|e| e.plugin.id()))
            .finish()
    }
}

/// A boxed plugin, as returned by a loader.
pub type BoxedPlugin = Box<dyn AnyPlugin>;

/// Implement [`Plugin`] and [`AnyPlugin`] for a plugin with no resources.
/// Needs `Plugin`, `AnyPlugin`, `PluginContext`, `PluginId`, `PluginKind` and
/// `Result` in scope.
///
/// ```ignore
/// pub struct ConsoleLogger { id: PluginId }
/// stateless_plugin!(ConsoleLogger, Logging);
/// ```
#[macro_export]
macro_rules! stateless_plugin {
    ($ty:ty, $kind:ident) => {
        impl Plugin for $ty {
            fn id(&self) -> &PluginId {
                &self.id
            }

            fn init(&self, _context: PluginContext) -> Result<()> {
                Ok(())
            }

            fn shutdown(&self) {}
        }

        impl AnyPlugin for $ty {
            fn into_kind(self: $crate::__Arc<Self>) -> PluginKind {
                PluginKind::$kind(self)
            }
        }
    };
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::string::ToString;

    #[test]
    fn ids_render_readably() {
        let id = PluginId::new(PluginType::Transport, "lcm0");
        assert_eq!(id.to_string(), "transport plugin `lcm0`");
    }

    #[test]
    fn a_controller_context_has_no_mediator() {
        let ctx = PluginContext {
            resources: None,
            mediator: None,
        };
        assert!(matches!(ctx.mediator(), Err(crate::Error::NoMediator)));
    }
}
