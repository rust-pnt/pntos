//! Loaded libraries are never unloaded.

use pntos_api::Value;

/// The `Arc<dyn Registry>` from `new_registry` points into the plugin's
/// library, so the library must stay loaded after the plugin is dropped.
#[test]
fn a_registry_outlives_the_plugin_that_built_it() {
    let library = env!("CARGO_CDYLIB_FILE_PNTOS_ABI_FIXTURE_pntos_abi_fixture");
    let registry = {
        // Pick by type, since the fixture exports several plugins.
        let plugin = pntos_abi::Loader::new()
            .load(library)
            .expect("the fixture library loads")
            .into_iter()
            .find(|p| matches!(p.kind(), pntos_api::PluginKind::Registry(_)))
            .expect("the fixture exports a registry plugin");
        plugin
            .init(pntos_api::PluginContext {
                mediator: None,
                resources: None,
            })
            .expect("a registry plugin needs no mediator");
        let pntos_api::PluginKind::Registry(r) = plugin.kind() else {
            panic!("not a registry plugin");
        };
        r.new_registry(Some("[vessel]\nname = Ferry\n"))
            .expect("a registry")
        // Every handle to the plugin is dropped here.
    };

    assert_eq!(
        registry.open("vessel").get("name"),
        Some(Value::Str(String::from("Ferry"))),
        "the registry must still be callable after its plugin has gone"
    );

    // `dec_ref` is in the library too, so this would crash if it were unloaded.
    drop(registry);
}
