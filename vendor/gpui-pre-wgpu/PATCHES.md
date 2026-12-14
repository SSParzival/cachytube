# gpui-pre-wgpu 0.3.12, patched

Copy of [gpui-pre-wgpu 0.3.12](https://crates.io/crates/gpui-pre-wgpu) (Apache-2.0)
with two changes (marked "Cachytube patch"):
- `src/wgpu_context.rs`: the wgpu instance uses only the Vulkan backend. Upstream
  also enables GL, and probing it loads Mesa's libgallium and libLLVM into the
  process (about 40 MB of RSS) on a machine where Vulkan (RADV) is always used.
- `src/wgpu_atlas.rs`: keeps one emptied polychrome texture as a spare instead of
  releasing it, so a playing video (a new frame image every refresh) reuses two
  Vulkan textures and their bind groups instead of creating and destroying one
  per frame.
