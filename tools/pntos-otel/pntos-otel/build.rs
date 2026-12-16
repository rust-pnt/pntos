fn main() -> anyhow::Result<()> {
    let root = concat!(env!("CARGO_MANIFEST_DIR"), "/../pntos-otel-ebpf");
    aya_build::build_ebpf(
        [aya_build::Package {
            name: "pntos-otel-ebpf",
            root_dir: root,
            ..Default::default()
        }],
        aya_build::Toolchain::Custom("nightly-2026-12-04"),
    )
}
