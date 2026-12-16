# pntos

Write a [pntOS](https://www.pntos.com/) plugin in Rust.

```toml
[lib]
crate-type = ["cdylib"]

[dependencies]
pntos = "1"
```

Implement `Plugin`, the trait for your plugin type and `AnyPlugin`, then
export it:

```rust
pntos::pntos_plugins![MyTransport::new()];
```

See the crate docs for a full example.

## Features

| Feature | Adds |
|---|---|
| `std` (default) | `pntos_plugins!`, and the parts of the API that need an OS |

Without `std` it's `no_std` and needs `alloc`.
