//! Generates `pntos-abi`'s bindings to the pntOS-C headers, the safe vtable
//! layer, and the ASPN conversions in [`aspn_conv`].

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

pub mod aspn_conv;
mod fields;
pub mod generated;
mod headers;
mod signatures;
mod telemetry;
mod types;
mod vtables;

/// Derive `Copy, Clone` on every struct, including ones bindgen would skip.
#[derive(Debug)]
struct AlwaysCopy;

impl bindgen::callbacks::ParseCallbacks for AlwaysCopy {
    fn add_derives(&self, info: &bindgen::callbacks::DeriveInfo<'_>) -> Vec<String> {
        match info.kind {
            bindgen::callbacks::TypeKind::Struct => {
                vec![String::from("Copy"), String::from("Clone")]
            }
            // Leave unions and enums to bindgen.
            _ => Vec::new(),
        }
    }
}

/// Bindings for the pntOS and ASPN C headers, in one bindgen run since
/// `pntos.h` includes `<aspn23/aspn.h>`. `aspn_headers` is where
/// `<aspn23/...>` is found.
pub fn pntos_structs(
    pntos_headers: &Path,
    aspn_headers: &Path,
    icd: &aspn_icd::Icd,
    out: &Path,
) -> Result<()> {
    let arrays = fields::Arrays::new(icd)?;
    let (plugin, loader) = api_versions(pntos_headers)?;
    let provenance = format!("// pntOS plugin API version {plugin}, loader API version {loader}.");

    generate_many(
        Request {
            headers: &[pntos_headers.join("pntos.h")],
            // pntOS's own messages, which nothing else includes.
            extra_includes: &["pntos/extended_messages.h"],
            includes: &[pntos_headers.to_path_buf(), aspn_headers.to_path_buf()],
            allow: &["(Pntos|PNTOS|pntos).*", "(Aspn|ASPN|aspn).*"],
            block: &[],
            reexport: None,
            provenance: &provenance,
            arrays: Some(&arrays),
        },
        out,
    )
}

/// The safe vtable layer over [`pntos_structs`]'s output.
pub fn pntos_vtables(
    pntos_headers: &Path,
    aspn_headers: &Path,
    sys: &Path,
    out: &Path,
) -> Result<()> {
    let source =
        std::fs::read_to_string(sys).with_context(|| format!("reading {}", sys.display()))?;
    let headers = headers::read(pntos_headers, aspn_headers)?;
    let layer = vtables::emit(&source, &headers)?;
    std::fs::write(out, layer).with_context(|| format!("writing {}", out.display()))
}

/// The OpenTelemetry registry, in `dir`: `manifest.yaml` and `pntos.yaml`.
pub fn pntos_telemetry(
    pntos_headers: &Path,
    aspn_headers: &Path,
    sys: &Path,
    icd: &aspn_icd::Icd,
    dir: &Path,
) -> Result<()> {
    let source =
        std::fs::read_to_string(sys).with_context(|| format!("reading {}", sys.display()))?;
    let headers = headers::read(pntos_headers, aspn_headers)?;
    let functions = vtables::functions(&source, &headers)?;
    let registry = telemetry::emit(&source, &functions, icd)?;
    std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    for (name, text) in [
        ("manifest.yaml", &registry.manifest),
        ("pntos.yaml", &registry.definitions),
    ] {
        let path = dir.join(name);
        std::fs::write(&path, text).with_context(|| format!("writing {}", path.display()))?;
    }
    Ok(())
}

/// The `PNTOS_*_API_VERSION` values, read from the headers.
fn api_versions(pntos_headers: &Path) -> Result<(u32, u32)> {
    fn define(path: &Path, name: &str) -> Result<u32> {
        let text =
            std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
        text.lines()
            .find_map(|l| l.strip_prefix(&format!("#define {name} ")))
            .and_then(|v| v.trim().parse().ok())
            .with_context(|| format!("no `#define {name} <n>` in {}", path.display()))
    }

    Ok((
        define(
            &pntos_headers.join("pntos/plugins/common.h"),
            "PNTOS_PLUGIN_API_VERSION",
        )?,
        define(
            &pntos_headers.join("pntos/loader.h"),
            "PNTOS_LOADER_API_VERSION",
        )?,
    ))
}

/// One bindgen run. A struct, so two `&[&str]` arguments can't be swapped by
/// mistake.
struct Request<'a> {
    headers: &'a [PathBuf],
    /// The top-level headers, by `#include` name.
    extra_includes: &'a [&'a str],
    includes: &'a [PathBuf],
    allow: &'a [&'a str],
    block: &'a [&'a str],
    /// A re-export for a sibling crate's types.
    reexport: Option<&'a str>,
    /// A banner line naming the upstream revision.
    provenance: &'a str,
    /// Retype function pointers and pointer fields (see [`signatures`] and
    /// [`fields`]).
    arrays: Option<&'a fields::Arrays>,
}

fn generate_many(request: Request<'_>, out: &std::path::Path) -> Result<()> {
    let Request {
        headers,
        extra_includes,
        includes,
        allow,
        block,
        reexport,
        provenance,
        arrays,
    } = request;

    let mut builder = bindgen::Builder::default()
        // The ABI targets C89.
        .clang_arg("-std=c89")
        .use_core()
        .ctypes_prefix("::core::ffi")
        // C enums can grow, and an unknown value in a Rust enum is UB, so use
        // integer constants.
        .default_enum_style(bindgen::EnumVariation::ModuleConsts)
        .derive_debug(true)
        .derive_default(false)
        // Off, or bindgen derives `Copy, Clone` twice alongside `AlwaysCopy`.
        .derive_copy(false)
        // Every header type is plain data, so `Copy` is always right.
        .parse_callbacks(Box::new(AlwaysCopy))
        .layout_tests(true)
        .generate_comments(false)
        .raw_line("// @generated by pntos-gen from the pntOS headers.")
        .raw_line(provenance)
        // The output is `include!`d, so it can't have inner attributes. The
        // `allow`s go on the module instead.
        ;

    for header in headers {
        builder = builder.header(header.to_string_lossy());
    }
    for extra in extra_includes {
        // Include by `#include <..>`.
        // `#pragma once` uses the path, so a header that two different paths
        // include gets two definitions.
        builder = builder.header_contents(
            &format!("pntos_gen_{}.h", extra.replace(['/', '.'], "_")),
            &format!("#include <{extra}>"),
        );
    }
    for dir in includes {
        builder = builder.clang_arg(format!("-I{}", dir.display()));
    }
    // Types and constants only. Functions would need the C library at link
    // time.
    for pattern in allow {
        builder = builder.allowlist_type(pattern).allowlist_var(pattern);
    }
    for pattern in block {
        builder = builder.blocklist_type(pattern).blocklist_var(pattern);
    }
    if let Some(line) = reexport {
        builder = builder.raw_line(line);
    }

    let bindings = builder
        .generate()
        .with_context(|| format!("bindgen failed over {headers:?}"))?
        .to_string();

    let bindings = match arrays {
        Some(arrays) => retype(&bindings, arrays)?,
        None => bindings,
    };

    std::fs::write(out, gate_layout_assertions(&bindings))
        .with_context(|| format!("writing {}", out.display()))?;

    Ok(())
}

/// Retype function pointers and pointer fields in bindgen's output.
fn retype(source: &str, arrays: &fields::Arrays) -> Result<String> {
    // Strip bindgen's leading comments, which `syn` would drop anyway.
    let body_at: usize = source
        .lines()
        .take_while(|l| l.is_empty() || l.starts_with("//") || l.starts_with("/*"))
        .map(|l| l.len() + 1)
        .sum();
    let (banner, body) = source.split_at(body_at.min(source.len()));

    let mut file = syn::parse_file(body).context("parsing bindgen's output")?;
    signatures::retype_file(&mut file);
    fields::retype_file(&mut file, arrays)?;
    Ok(format!("{banner}{}", prettyplease::unparse(&file)))
}

/// Only check bindgen's layout assertions on 64-bit targets, since they hard
/// code this machine's sizes and offsets.
fn gate_layout_assertions(source: &str) -> String {
    source.replace(
        "const _: () = {",
        "#[cfg(target_pointer_width = \"64\")]\nconst _: () = {",
    )
}
