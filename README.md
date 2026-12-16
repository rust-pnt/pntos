# pntos

A [pntOS](https://www.pntos.com/) runtime in Rust, with tooling for writing pntOS plugins.

| Crate | |
|---|---|
| [`pntosd`](bin/pntosd) | The runtime |
| [`pntos`](crates/pntos) | Write a plugin in Rust |
| [`pntos-api`](crates/api) | The plugin API as Rust traits, `no_std` |
| [`pntos-abi`](crates/abi) | The C ABI |
| [`pntos-otel`](tools/pntos-otel) | eBPF OpenTelemetry collector |

[MPL-2.0](LICENSE)
