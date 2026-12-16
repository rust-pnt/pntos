# pntos-abi

The [pntOS](https://www.pntos.com/) C ABI in Rust.

- Export Rust plugins from a shared library with `pntos_plugins!`.
- Load plugins from shared libraries with `Loader` and use them through the
  [`pntos-api`](https://crates.io/crates/pntos-api) traits.
- Convert ASPN messages, matrices and estimates between Rust and C.

This is the only pntos crate with `unsafe` code, which is kept to a few
modules and checked in CI with Miri, AddressSanitizer and Kani.

To write a plugin, use [`pntos`](https://crates.io/crates/pntos) instead.
