# pntos-api

The [pntOS](https://www.pntos.com/) plugin API as Rust traits.

A plugin implements `Plugin` plus the trait for its type, such as
`TransportPlugin`, and talks to the system through a `Mediator`.

Most plugins should use [`pntos`](https://crates.io/crates/pntos), which
re-exports this along with the export macro.

No `unsafe` code. Without the `std` feature it's `no_std` and needs `alloc`.
