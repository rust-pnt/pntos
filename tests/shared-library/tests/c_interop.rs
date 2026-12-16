//! Load a Rust plugin from a small C host and check what it reads back.
//!
//! Covers:
//!
//! - the exported symbol and its versions
//! - the layout of `PntosPluginArray` and `PntosCommonPlugin`
//! - base-first inheritance
//! - the plugin type
//! - the mediator vtable
//! - reference counting
//! - ASPN struct conversion
//!
//! Miri can't run this, since it can't call native code.
#![cfg(not(miri))]

use std::path::{Path, PathBuf};
use std::process::Command;

/// `target/<profile>/`, worked out from the test binary's path.
fn artifact_dir() -> PathBuf {
    let exe = std::env::current_exe().expect("test binary path");
    // .../target/<profile>/deps/<test>-<hash>
    exe.parent()
        .and_then(Path::parent)
        .expect("deps/ sits under the profile directory")
        .to_path_buf()
}

/// This crate's directory, where the C harness is.
fn crate_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

/// The repository root, for the header submodules.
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

#[test]
fn a_c_host_can_load_and_drive_a_rust_plugin() {
    let root = workspace_root();
    let plugin = PathBuf::from(env!(
        "CARGO_CDYLIB_FILE_PNTOS_ABI_FIXTURE_pntos_abi_fixture"
    ));
    // Cargo builds it as an `artifact` dependency, so it's always there.

    let Some(cc) = c_compiler() else {
        eprintln!("SKIPPED: no C compiler found, so the ABI is unverified against C");
        return;
    };

    let harness = artifact_dir().join("pntos_c_harness");
    let build = Command::new(cc)
        .args(["-std=c99", "-Wall", "-Wextra", "-Werror"])
        .args(c_flags())
        .arg(format!("-I{}", root.join("pntOS-C/api/include").display()))
        .arg(format!(
            "-I{}",
            root.join("aspn-generated/aspn-c/src").display()
        ))
        .arg("-o")
        .arg(&harness)
        .arg(crate_dir().join("tests/c-harness/harness.c"))
        .arg("-ldl")
        .output()
        .expect("running the C compiler");

    assert!(
        build.status.success(),
        "the C harness did not compile:\n{}",
        String::from_utf8_lossy(&build.stderr)
    );

    let run = Command::new(&harness)
        .arg(&plugin)
        .output()
        .expect("running the C harness");

    let stdout = String::from_utf8_lossy(&run.stdout);
    let stderr = String::from_utf8_lossy(&run.stderr);
    assert!(
        run.status.success(),
        "the C harness failed:\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );

    // The host found and identified the plugins.
    assert!(stdout.contains("loader_api=2 plugin_api=2"), "{stdout}");
    assert!(stdout.contains("3 plugin(s)"), "{stdout}");
    assert!(
        stdout.contains("plugin[0] type=7 identifier=demo0"),
        "type 7 is PNTOS_TRANSPORT_PLUGIN:\n{stdout}"
    );
    // Make sure it didn't stop at the first one.
    assert!(
        stdout.contains("plugin[2] type=11 identifier=demoreg0"),
        "type 11 is PNTOS_REGISTRY_PLUGIN:\n{stdout}"
    );

    // C calls the Rust logging plugin both ways. Only C can make the
    // `va_list` for `log_fmt`.
    assert!(
        stdout.contains("[rust] logged level=INFO source=c-host plain from C"),
        "the plain form must reach the Rust plugin with its source:\n{stdout}"
    );
    assert!(
        stdout.contains("[rust] logged level=WARN source=c-host fmt from C: n=7 1.50 x%"),
        "and the printf form must arrive formatted by the platform's own \
         vsnprintf, every specifier included:\n{stdout}"
    );

    // The plugin logged through the C mediator during init.
    assert!(
        stdout.contains("demo0 initialised, resources=\"/tmp/resources\""),
        "{stdout}"
    );

    // The plugin's message arrived and was downcast by its type.
    let result = stdout
        .lines()
        .find(|l| l.starts_with("RESULT "))
        .unwrap_or_else(|| panic!("no RESULT line:\n{stdout}"));

    assert_eq!(
        result,
        // Type 35 is measurement_position, and term1 is the latitude the
        // fixture sends.
        "RESULT messages=1 type=35 term1=-0.610865 source=/demo/position",
        "full output:\n{stdout}"
    );

    // The count was set from the 2x2 covariance, and the vendor ID came back
    // as a `uint32_t`.
    assert!(
        stdout.contains("num_meas=2 vendor=592658755"),
        "592658755 is 0x23534143:\n{stdout}"
    );
}

/// bindgen doesn't generate `PNTOS_PLUGIN_MAGIC_SYMBOL_STR`, so check
/// `DEFAULT_SYMBOL` against the header here.
#[test]
fn our_symbol_name_is_the_one_the_header_asks_for() {
    let Some(cc) = c_compiler() else {
        eprintln!("SKIPPED: no C compiler, so the symbol name is unverified");
        return;
    };

    let root = workspace_root();
    let src = artifact_dir().join("pntos_symbol_probe.c");
    std::fs::write(
        &src,
        "#include <stdio.h>\n#include <pntos/loader.h>\n\
         int main(void){ printf(\"%s\", PNTOS_PLUGIN_MAGIC_SYMBOL_STR); return 0; }\n",
    )
    .expect("write probe");

    let bin = artifact_dir().join("pntos_symbol_probe");
    let build = Command::new(cc)
        .arg(format!("-I{}", root.join("pntOS-C/api/include").display()))
        .arg("-o")
        .arg(&bin)
        .arg(&src)
        .output()
        .expect("compile probe");
    assert!(
        build.status.success(),
        "probe did not compile:\n{}",
        String::from_utf8_lossy(&build.stderr)
    );

    let out = Command::new(&bin).output().expect("run probe");
    let wanted = String::from_utf8_lossy(&out.stdout).trim().to_string();

    assert_eq!(
        pntos_abi::DEFAULT_SYMBOL,
        wanted,
        "the header says a host looks for `{wanted}`, and we use \
         `{}`; a conforming plugin would not be found and ours would not be \
         loadable",
        pntos_abi::DEFAULT_SYMBOL
    );
}
