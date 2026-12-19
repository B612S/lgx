//! Runtime GPU capability detection for the lgx client.
//!
//! The client has to pick a decoder from what the machine can actually do
//! instead of guessing from a GPU name, because hybrid laptops and driver
//! updates break every hardcoded list:
//!
//! - [`vulkan`] enumerates Vulkan physical devices together with their
//!   Vulkan Video extensions and — on Linux with `VK_EXT_physical_device_drm` —
//!   the DRM node they belong to. The node is what lets the Linux client match
//!   a decoder to the renderer.
//! - On Linux, [`drm`] lists the render/card nodes and their kernel driver,
//!   [`vaapi`] probes a render node for VAAPI profiles and entry points by
//!   dlopen'ing libva, and [`cuda`] probes the NVIDIA driver library.
//! - [`select`] (Linux) turns those facts into an ordered decode plan; it is
//!   pure and unit tested, so the policy can change without touching the
//!   probes.
//!
//! The Linux server was removed; the remaining server is macOS-only and uses
//! ScreenCaptureKit/VideoToolbox directly, so this crate is client-only now.

#[cfg(target_os = "linux")]
pub mod cuda;
#[cfg(target_os = "linux")]
pub mod drm;
#[cfg(target_os = "linux")]
pub mod select;
#[cfg(target_os = "linux")]
pub mod vaapi;
pub mod vulkan;

#[cfg(target_os = "linux")]
pub use drm::{drm_nodes, DrmNode};
#[cfg(target_os = "linux")]
pub use select::{decode_plan, DecodeBackend};
#[cfg(target_os = "linux")]
pub use vaapi::{probe as probe_vaapi, VaCaps};
pub use vulkan::{devices as vulkan_devices, VkDeviceInfo};
