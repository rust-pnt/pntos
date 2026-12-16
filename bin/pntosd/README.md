# pntosd

[pntOS](https://www.pntos.com/) runtime.

```text
pntosd system.ini
pntosd --check system.ini
```

## Config

```ini
[pntos]
plugins = /usr/lib/pntos
enabled = my-controller, my-registry
enabled = my-transport
shutdown_timeout_ms = 10000

[my-transport]
port = "/dev/ttyUSB0"
```

| `[pntos]` key | Default |
|---|---|
| `plugins` | `plugins`, relative to the config file |
| `enabled` | every plugin found |
| `shutdown_timeout_ms` | `10000` |

Every other section is a registry group for the plugin of that identifier.
