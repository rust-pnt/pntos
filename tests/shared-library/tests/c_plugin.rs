//! Load a C plugin into a Rust host, the reverse of `c_interop.rs`: build a
//! transport plugin in C, load it with [`Loader`], and drive it through the
//! [`pntos_api`] traits.
//!
//! Miri can't run this, since it can't call native code.
#![cfg(not(miri))]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};

use aspn::{MessageType, TypeTimestamp};
use pntos_abi::{LoadError, Loader};
use pntos_api::{
    Error, GroupObserver, KeyValueStore, LogLevel, Mediator, Payload, PluginContext, PluginKind,
    PluginType, PntosMessage, Registry, Result, Value, ValueObserver,
};

#[derive(Default)]
struct Host {
    registry: NoRegistry,
    received: Mutex<Vec<PntosMessage>>,
    logs: Mutex<Vec<(LogLevel, String)>>,
}

impl Mediator for Host {
    fn filter_descriptions(&self) -> Vec<String> {
        vec!["BEST_ASPN_MEASUREMENT_POSITION_ESTIMATE".to_owned()]
    }

    fn request_solutions(
        &self,
        times: &[TypeTimestamp],
        _filter: Option<&str>,
    ) -> pntos_api::Result<Vec<Option<Arc<PntosMessage>>>> {
        Ok(times.iter().map(|_| None).collect())
    }

    fn process_message(&self, message: Arc<PntosMessage>) {
        self.received.lock().unwrap().push((*message).clone());
    }

    fn broadcast(&self, _m: Arc<PntosMessage>, _t: Option<&str>, _d: Option<&str>) {}

    fn log(&self, level: LogLevel, message: &str) {
        self.logs.lock().unwrap().push((level, message.to_owned()));
    }

    fn registry(&self) -> &dyn Registry {
        &self.registry
    }
}

#[derive(Default)]
struct NoRegistry;

impl Registry for NoRegistry {
    fn open(&self, _group: &str) -> Box<dyn KeyValueStore + '_> {
        Box::new(NoStore)
    }
    fn groups(&self) -> Vec<String> {
        Vec::new()
    }
    fn has_group(&self, _group: &str) -> bool {
        false
    }
    fn on_new_group(&self, _observer: Arc<dyn GroupObserver>) -> Result<()> {
        Err(Error::Unsupported(String::from(
            "not supported by this harness",
        )))
    }
}

struct NoStore;

impl KeyValueStore for NoStore {
    fn keys(&self) -> Vec<String> {
        Vec::new()
    }
    fn has_key(&self, _key: &str) -> bool {
        false
    }
    fn get(&self, _key: &str) -> Option<Value> {
        None
    }
    fn set(&mut self, _key: &str, _value: Value) -> pntos_api::Result<()> {
        Ok(())
    }
    fn remove(&mut self, _key: &str) -> bool {
        false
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

fn artifact_dir() -> PathBuf {
    let exe = std::env::current_exe().expect("test binary path");
    exe.parent()
        .and_then(Path::parent)
        .expect("deps/ sits under the profile directory")
        .to_path_buf()
}

/// This crate's directory, where the C plugin source is.
fn crate_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

/// The workspace root, for the header submodules.
fn workspace_root() -> PathBuf {
    let mut dir = crate_dir();
    while !dir.join("pntOS-C").is_dir() {
        assert!(dir.pop(), "no ancestor of this crate contains `pntOS-C/`");
    }
    dir
}

/// `$CC`, or the first of `cc`, `clang` and `gcc` that runs.
fn c_compiler() -> Option<String> {
    let given = std::env::var("CC").ok();
    given
        .into_iter()
        .chain(["cc", "clang", "gcc"].map(String::from))
        .find(|c| {
            Command::new(c)
                .arg("--version")
                .output()
                .is_ok_and(|o| o.status.success())
        })
}

/// `$CFLAGS`, e.g. `-fsanitize=address` under ASan.
fn c_flags() -> Vec<String> {
    std::env::var("CFLAGS")
        .map(|f| f.split_whitespace().map(String::from).collect())
        .unwrap_or_default()
}

/// Compile the C plugin, or `None` without a compiler. Only once per process,
/// since parallel tests would race on the output file.
fn build_c_plugin() -> Option<PathBuf> {
    static BUILT: std::sync::OnceLock<Option<PathBuf>> = std::sync::OnceLock::new();
    BUILT
        .get_or_init(|| compile_c_library("plugin.c", "libpntos_c_plugin.so"))
        .clone()
}

/// Compile `tests/c-harness/{source}` to a shared library, or `None` without
/// a compiler.
fn compile_c_library(source: &str, name: &str) -> Option<PathBuf> {
    let root = workspace_root();
    let cc = c_compiler()?;
    let out = artifact_dir().join(name);

    let build = Command::new(cc)
        .args([
            "-std=c99", "-Wall", "-Wextra", "-Werror", "-fPIC", "-shared",
        ])
        .args(c_flags())
        .arg(format!("-I{}", root.join("pntOS-C/api/include").display()))
        .arg(format!(
            "-I{}",
            root.join("aspn-generated/aspn-c/src").display()
        ))
        .arg("-o")
        .arg(&out)
        .arg(crate_dir().join("tests/c-harness").join(source))
        .output()
        .expect("running the C compiler");

    assert!(
        build.status.success(),
        "{source} did not compile:\n{}",
        String::from_utf8_lossy(&build.stderr)
    );
    Some(out)
}

#[test]
fn a_rust_host_can_load_and_drive_a_c_plugin() {
    let Some(library) = build_c_plugin() else {
        eprintln!("SKIPPED: no C compiler found, so the ABI is unverified against C");
        return;
    };

    let plugins = Loader::new().load(&library).expect("the C plugin loads");
    assert_eq!(plugins.len(), 1, "the library provides one plugin");

    let plugin = &plugins[0];
    assert_eq!(plugin.id().plugin_type, PluginType::Transport);
    assert_eq!(plugin.id().identifier, "c-transport0");

    let host = Arc::new(Host::default());
    plugin
        .init(PluginContext {
            resources: Some("/tmp/c-resources".to_owned()),
            mediator: Some(host.clone()),
        })
        .expect("init");

    // The plugin logged through the mediator.
    let logs = host.logs.lock().unwrap().clone();
    assert!(
        logs.iter()
            .any(|(_, m)| m == "c-plugin initialised, resources=/tmp/c-resources"),
        "{logs:?}"
    );

    // And through `log_message_fmt`, which needs a C compiler to build the
    // varargs.
    assert!(
        logs.iter()
            .any(|(level, m)| *level == LogLevel::Warn && m == "formatted: n=7 1.50 x%"),
        "the C plugin's printf-style log must arrive formatted, at its own level: {logs:?}"
    );

    // Drive it through the trait, as a controller would.
    let PluginKind::Transport(transport) = plugin.kind() else {
        panic!("a transport should present as one");
    };
    transport.start_listening().expect("start");

    let received = host.received.lock().unwrap();
    assert_eq!(received.len(), 1, "the plugin sent one message");

    let message = &received[0];
    assert_eq!(message.source(), "/c-plugin/position");
    assert_eq!(
        message.message_type(),
        pntos_api::PntosMessageType::Aspn(MessageType::MeasurementPosition)
    );
    assert_eq!(
        message.time_of_validity().elapsed_nsec,
        1_234_567_890_123_456_789
    );

    let Payload::Aspn(aspn::Message::MeasurementPosition(fix)) = message.payload() else {
        panic!("expected a position fix, got {:?}", message.message_type());
    };

    assert_eq!(fix.header.vendor_id, 0x4343_4343);
    assert_eq!(fix.header.device_id, 99);
    assert_eq!(fix.term1, Some(0.5));
    assert_eq!(fix.term2, Some(-1.25));
    // C wrote NaN, meaning missing.
    assert_eq!(fix.term3, None, "NaN reads back as absence");
    // `num_meas` is the covariance size, which Rust doesn't store separately.
    assert_eq!(fix.covariance.dim(), 2);
    assert_eq!(fix.covariance[(0, 0)], 9.0);
    assert_eq!(fix.covariance[(1, 1)], 16.0);

    drop(received);
    transport.stop_listening();
    plugin.shutdown();
}

#[test]
fn a_library_with_no_description_is_reported_clearly() {
    let Some(library) = build_c_plugin() else {
        return;
    };

    let err = match Loader::with_symbol("some_other_name").load(&library) {
        Err(e) => e,
        Ok(_) => panic!("a symbol that does not exist should not load"),
    };

    assert!(
        matches!(err, LoadError::NoDescription { .. }),
        "got {err:?}"
    );
    // pntOS doesn't fix the symbol name, so it varies between builds.
    assert!(err.to_string().contains("distribution"), "{err}");
}

#[test]
fn a_missing_library_is_reported_clearly() {
    let err = match Loader::new().load("/nonexistent/definitely-not-a-plugin.so") {
        Err(e) => e,
        Ok(_) => panic!("a missing file should not load"),
    };
    assert!(matches!(err, LoadError::Open { .. }), "got {err:?}");
}

/// Whether `library` is loaded in this process, without loading it.
fn is_loaded(library: &Path) -> bool {
    use std::ffi::{CString, c_char, c_int, c_void};
    use std::os::unix::ffi::OsStrExt;

    const RTLD_LAZY: c_int = 1;
    const RTLD_NOLOAD: c_int = 4;
    unsafe extern "C" {
        fn dlopen(filename: *const c_char, flags: c_int) -> *mut c_void;
        fn dlclose(handle: *mut c_void) -> c_int;
    }

    let path = CString::new(library.as_os_str().as_bytes()).expect("a path with no NUL");
    // SAFETY: `RTLD_NOLOAD` only looks the library up, and a handle it returns
    // is closed again.
    let handle = unsafe { dlopen(path.as_ptr(), RTLD_LAZY | RTLD_NOLOAD) };
    if handle.is_null() {
        return false;
    }
    // SAFETY: `handle` came from `dlopen` above.
    unsafe { dlclose(handle) };
    true
}

/// The loader function ran, so the library stays mapped even though it
/// returned nothing.
#[test]
fn a_library_whose_loader_ran_stays_mapped_when_it_returns_null() {
    let Some(library) = compile_c_library("null_loader.c", "libpntos_null_loader.so") else {
        return;
    };

    let err = match Loader::new().load(&library) {
        Err(e) => e,
        Ok(_) => panic!("a NULL plugin array should not load"),
    };
    assert!(matches!(err, LoadError::NoPlugins { .. }), "got {err:?}");
    assert!(
        is_loaded(&library),
        "the library was unloaded after its loader function ran"
    );
}
