# gpui-pre-wgpu 0.3.12, patched

Copy of [gpui-pre-wgpu 0.3.12](https://crates.io/crates/gpui-pre-wgpu) (Apache-2.0)
with one change in `src/wgpu_context.rs` (marked "Cachytube patch"): the wgpu instance
uses only the Vulkan backend. Upstream also enables GL, and probing it loads Mesa's
libgallium and libLLVM into the process (about 40 MB of RSS) on a machine where Vulkan
(RADV) is always used.
