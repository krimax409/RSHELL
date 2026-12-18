# GPUI Fast WGPU renderer

This is [gpui-fast-wgpu 0.1.22](https://crates.io/crates/gpui-fast-wgpu/0.1.22),
licensed Apache-2.0. The original published archive's SHA-256 is
`37db284770072dbdf8d1647ba26538f2d79b4bc70597b4122f5400e006306957`.

The source is vendored to test localized residency improvements without
upgrading all of GPUI. Keep the vendor import and the RSHELL changes in separate
commits. To update, verify the upstream package and reapply only changes that the
paired benchmark and GPU/UI checks still justify. This copy is not published as
a separate crate.
