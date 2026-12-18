# GPUI Fast WGPU renderer

This is [gpui-fast-wgpu 0.1.22](https://crates.io/crates/gpui-fast-wgpu/0.1.22),
licensed Apache-2.0. The original published archive's SHA-256 is
`37db284770072dbdf8d1647ba26538f2d79b4bc70597b4122f5400e006306957`.

The source is vendored to test localized residency improvements without
upgrading all of GPUI. Keep the vendor import and the RSHELL changes in separate
commits. To update, verify the upstream package and reapply only changes that the
paired benchmark and GPU/UI checks still justify. This copy is not published as
a separate crate.

## Residency changes

- Match immutable render pipelines by target format and premultiplied-alpha
  semantics on the same GPU device. Renderers keep strong references; the
  device context keeps weak references, so unused variants can be reclaimed.
  Bind-group layouts are shared, but buffers holding frame data and texture
  atlases are not. A recovered device gets a fresh cache.
- Start at 256 KiB for instance data instead of 2 MiB. Keep the upstream
  automatic growth and limits on both storage-buffer and texture paths.
- The first packed atlas page in each texture kind/source pool is 512² pixels,
  with the original 1024² on overflow. Oversize dedicated textures, sampling
  and antialiasing are unchanged.

The explicit Vulkan-preferred RSHELL mode probes Vulkan separately before the
ordinary dual-backend initialization. Its initial device blocks are 4 MiB and
can grow to 16 MiB. The ordinary path and fallback use upstream memory hints.
