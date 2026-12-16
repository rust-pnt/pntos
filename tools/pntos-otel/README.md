# pntos-otel

Traces a running pntOS system from outside the process.

`pntos-abi` puts a static probe on every call across the C ABI. With nothing attached each probe is a single `nop`. This tool attaches an eBPF program to all of them, in every loaded plugin, and rebuilds the call tree per thread.

```text
pntos-otel --list <file>        # the probes in a binary or plugin
pntos-otel --pid <pid>          # print span trees
pntos-otel --otlp --pid <pid>   # export spans, metrics and logs over OTLP
pntos-otel --otlp -- <command>  # start a command and trace it from its first call
```

Attaching needs `CAP_BPF` and `CAP_PERFMON`. Grant them to the binary once after each build:

```text
sudo setcap cap_bpf,cap_perfmon=ep pntos-otel
```

The OTLP exporter reads the standard `OTEL_EXPORTER_OTLP_*` variables, `OTEL_EXPORTER_OTLP_PROTOCOL` included (`http/json` or `http/protobuf`). A busy system makes far more spans than most backends take, so sample whole traces with `OTEL_TRACES_SAMPLER=traceidratio` and `OTEL_TRACES_SAMPLER_ARG`. Metrics and logs still count every call.

Two checks, besides the unit tests:

```text
mise run otel-live-check   # Weaver's live check on every kind of telemetry the exporter makes
mise run otel-e2e          # trace a host of the ABI fixture through the kernel; needs the capabilities
```

CI runs the live check. The end-to-end check needs eBPF, which the CI containers can't load.

Span names come from the registry in [`telemetry/registry`](../../telemetry/registry), through Weaver.

Building needs the nightly toolchain and `bpf-linker`, both pinned in the repository's `mise.toml`:

```text
mise run otel
```
