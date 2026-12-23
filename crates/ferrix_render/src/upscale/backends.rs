//! Cross-platform upscaler adapter layer, dynamic capability probing, quality presets,
//! and Halton subpixel jitter calculation.
//!
//! All runtime code in `ferrix_render` enforces `#![forbid(unsafe_code)]`. Native vendor
//! SDK bindings (`MetalFX`, NVIDIA `DLSS` Streamline/`NGX`, AMD `FSR` Redstone / `FSR` 3.1.6)
//! are host-injected through [`select_upscaler`] or [`super::select`] while capability probing,
//! deterministic fallback chains, resolution scaling, and Halton jitter stay 100% safe and
//! testable across platforms.
//!
//! # Platform verification matrix
//!
//! | Backend | Target platform / API | Verification status |
//! | --- | --- | --- |
//! | [`UpscalerKind::PortableCubic`] | All (`Metal`, `Vulkan`, `DX12`, `GL`) | Tested on macOS Apple Silicon |
//! | [`UpscalerKind::PortableLinear`] | All (`Metal`, `Vulkan`, `DX12`, `GL`) | Tested on macOS Apple Silicon |
//! | [`UpscalerKind::MetalFxSpatial`] | macOS (`Metal`, `--features metalfx`) | Tested on macOS Apple Silicon |
//! | [`UpscalerKind::MetalFxTemporal`] | macOS (`Metal`, `--features metalfx`) | Tested on macOS Apple Silicon |
//! | [`UpscalerKind::Dlss`] | Windows/Linux `x86_64` (`DX12`/`Vulkan`, NVIDIA) | Runtime-probed only; **untested on macOS host** |
//! | [`UpscalerKind::FsrRedstone`] | Windows/Linux `x86_64` (`DX12`/`Vulkan`, AMD) | Runtime-probed only; **untested on macOS host** |
//! | [`UpscalerKind::Fsr31`] | Windows/Linux (`DX12`/`Vulkan`, AMD/NVIDIA/Intel) | Runtime-probed only; **untested on macOS host** |

use std::path::Path;
use wgpu::{AdapterInfo, Device, TextureFormat};

pub use super::UpscalerBackend;
use super::{Backend, Spatial, UpscalerConfig, UpscalerError, validate};

/// PCI vendor ID for Apple GPUs.
pub const VENDOR_APPLE: u32 = 0x106b;
/// PCI vendor ID for NVIDIA GPUs.
pub const VENDOR_NVIDIA: u32 = 0x10de;
/// Primary PCI vendor ID for AMD GPUs.
pub const VENDOR_AMD: u32 = 0x1002;
/// Secondary PCI vendor ID for AMD GPUs.
pub const VENDOR_AMD_ALT: u32 = 0x1022;
/// PCI vendor ID for Intel GPUs.
pub const VENDOR_INTEL: u32 = 0x8086;

/// Supported upscaler backend kinds across portable WGSL and native vendor SDKs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum UpscalerKind {
    /// Portable WGSL bicubic (Catmull-Rom) spatial upscaler.
    PortableCubic,
    /// Portable WGSL bilinear spatial upscaler.
    PortableLinear,
    /// Apple `MetalFX` spatial scaler (`MTLFXSpatialScaler`).
    MetalFxSpatial,
    /// Apple `MetalFX` temporal scaler (`MTLFXTemporalScaler`).
    MetalFxTemporal,
    /// NVIDIA `DLSS` via Streamline / `NGX` runtime (Windows/Linux `x86_64` `DX12`/`Vulkan`).
    Dlss,
    /// AMD `FidelityFX` `FSR` Redstone ML upscaler (Windows/Linux `x86_64` `DX12`/`Vulkan`).
    FsrRedstone,
    /// AMD `FidelityFX` `FSR` 3.1.6 cross-vendor temporal upscaler (Windows/Linux `DX12`/`Vulkan`).
    Fsr31,
}

impl UpscalerKind {
    /// All known upscaler kinds in deterministic reporting order.
    pub const ALL: [Self; 7] = [
        Self::MetalFxTemporal,
        Self::MetalFxSpatial,
        Self::Dlss,
        Self::FsrRedstone,
        Self::Fsr31,
        Self::PortableCubic,
        Self::PortableLinear,
    ];

    /// Canonical CLI/telemetry identifier.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::PortableCubic => "portable-cubic",
            Self::PortableLinear => "portable-linear",
            Self::MetalFxSpatial => "metalfx-spatial",
            Self::MetalFxTemporal => "metalfx-temporal",
            Self::Dlss => "dlss",
            Self::FsrRedstone => "fsr-redstone",
            Self::Fsr31 => "fsr-3.1",
        }
    }

    /// Human-readable SDK or shader implementation name.
    #[must_use]
    pub const fn sdk_name(self) -> &'static str {
        match self {
            Self::PortableCubic => "Ferrix Portable Cubic (WGSL)",
            Self::PortableLinear => "Ferrix Portable Linear (WGSL)",
            Self::MetalFxSpatial => "Apple MetalFX Spatial",
            Self::MetalFxTemporal => "Apple MetalFX Temporal",
            Self::Dlss => "NVIDIA DLSS (Streamline / NGX)",
            Self::FsrRedstone => "AMD FidelityFX FSR Redstone",
            Self::Fsr31 => "AMD FidelityFX FSR 3.1.6",
        }
    }

    /// Parse a CLI or config string into an [`UpscalerKind`].
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "portable-cubic" | "cubic" => Some(Self::PortableCubic),
            "portable-linear" | "linear" => Some(Self::PortableLinear),
            "metalfx-spatial" | "metalfx" => Some(Self::MetalFxSpatial),
            "metalfx-temporal" => Some(Self::MetalFxTemporal),
            "dlss" | "ngx" | "streamline" => Some(Self::Dlss),
            "fsr-redstone" | "fsr_redstone" | "redstone" => Some(Self::FsrRedstone),
            "fsr-3.1" | "fsr31" | "fsr3.1" | "fsr" => Some(Self::Fsr31),
            _ => None,
        }
    }

    /// Whether this upscaler requires temporal depth, motion vectors, and subpixel jitter.
    #[must_use]
    pub const fn is_temporal(self) -> bool {
        matches!(
            self,
            Self::MetalFxTemporal | Self::Dlss | Self::FsrRedstone | Self::Fsr31
        )
    }

    /// Whether this upscaler is implemented as a built-in portable WGSL pass.
    #[must_use]
    pub const fn is_portable(self) -> bool {
        matches!(self, Self::PortableCubic | Self::PortableLinear)
    }

    /// Map this kind to the legacy [`Backend`] tag used by [`UpscalerBackend::backend`].
    #[must_use]
    pub const fn legacy_backend(self) -> Backend {
        match self {
            Self::PortableCubic => Backend::Cubic,
            Self::PortableLinear => Backend::Linear,
            Self::MetalFxSpatial | Self::MetalFxTemporal => Backend::MetalFx,
            Self::Dlss => Backend::Dlss,
            Self::FsrRedstone | Self::Fsr31 => Backend::Fsr,
        }
    }

    /// Deterministic fallback chain starting with `self` and ending at a portable WGSL backend.
    ///
    /// - `Dlss` -> `Fsr31` -> `PortableCubic`
    /// - `FsrRedstone` -> `Fsr31` -> `PortableCubic`
    /// - `Fsr31` -> `PortableCubic`
    /// - `MetalFxSpatial` -> `PortableCubic`
    /// - `MetalFxTemporal` -> `PortableCubic`
    /// - `PortableCubic` -> `PortableCubic`
    /// - `PortableLinear` -> `PortableLinear`
    #[must_use]
    pub const fn fallback_chain(self) -> &'static [Self] {
        match self {
            Self::Dlss => &[Self::Dlss, Self::Fsr31, Self::PortableCubic],
            Self::FsrRedstone => &[Self::FsrRedstone, Self::Fsr31, Self::PortableCubic],
            Self::Fsr31 => &[Self::Fsr31, Self::PortableCubic],
            Self::MetalFxSpatial => &[Self::MetalFxSpatial, Self::PortableCubic],
            Self::MetalFxTemporal => &[Self::MetalFxTemporal, Self::PortableCubic],
            Self::PortableCubic => &[Self::PortableCubic],
            Self::PortableLinear => &[Self::PortableLinear],
        }
    }
}

/// Standard upscaling quality presets shared across portable and vendor backends.
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize,
)]
pub enum QualityPreset {
    /// 2.0x linear upscale (50% render resolution per axis).
    Performance,
    /// 1.7x linear upscale (~58.8% render resolution per axis).
    Balanced,
    /// 1.5x linear upscale (~66.7% render resolution per axis).
    #[default]
    Quality,
    /// 1.3x linear upscale (~76.9% render resolution per axis).
    UltraQuality,
    /// 1.0x linear scale (100% native render resolution AA/reconstruction).
    NativeAA,
}

impl QualityPreset {
    /// All presets ordered from lowest internal render scale to native resolution.
    pub const ALL: [Self; 5] = [
        Self::Performance,
        Self::Balanced,
        Self::Quality,
        Self::UltraQuality,
        Self::NativeAA,
    ];

    /// Canonical CLI/telemetry identifier.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Performance => "performance",
            Self::Balanced => "balanced",
            Self::Quality => "quality",
            Self::UltraQuality => "ultra-quality",
            Self::NativeAA => "native-aa",
        }
    }

    /// Parse a CLI or config string into a [`QualityPreset`].
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "performance" | "perf" => Some(Self::Performance),
            "balanced" | "bal" => Some(Self::Balanced),
            "quality" | "qual" => Some(Self::Quality),
            "ultra-quality" | "ultra_quality" | "ultra" => Some(Self::UltraQuality),
            "native-aa" | "native_aa" | "native" | "dlaa" => Some(Self::NativeAA),
            _ => None,
        }
    }

    /// Display-to-render linear upscale ratio (e.g. `1.5` for [`Self::Quality`]).
    #[must_use]
    pub const fn upscale_ratio(self) -> f32 {
        match self {
            Self::Performance => 2.0,
            Self::Balanced => 1.7,
            Self::Quality => 1.5,
            Self::UltraQuality => 1.3,
            Self::NativeAA => 1.0,
        }
    }

    /// Render-to-display linear scale factor in `(0.0, 1.0]`.
    #[must_use]
    pub const fn scale_factor(self) -> f32 {
        match self {
            Self::Performance => 0.5,
            Self::Balanced => 10.0 / 17.0,
            Self::Quality => 2.0 / 3.0,
            Self::UltraQuality => 10.0 / 13.0,
            Self::NativeAA => 1.0,
        }
    }

    /// Compute the integer internal render resolution for `output`, rounding up so odd or
    /// tiny viewports stay valid (`1 <= render <= output` whenever `output > 0`).
    #[must_use]
    pub fn render_resolution(self, output: [u32; 2]) -> [u32; 2] {
        output.map(|dim| scale_dimension(dim, self))
    }

    /// Build an [`UpscalerConfig`] for this quality preset and output surface.
    #[must_use]
    pub fn config(self, output: [u32; 2], format: TextureFormat) -> UpscalerConfig {
        UpscalerConfig {
            input: self.render_resolution(output),
            output,
            format,
        }
    }
}

fn scale_dimension(dim: u32, preset: QualityPreset) -> u32 {
    if dim == 0 {
        return 0;
    }
    let scaled = match preset {
        QualityPreset::Performance => dim.div_ceil(2),
        QualityPreset::Balanced => u32::try_from((u64::from(dim) * 10).div_ceil(17)).unwrap_or(dim),
        QualityPreset::Quality => dim - dim / 3,
        QualityPreset::UltraQuality => {
            u32::try_from((u64::from(dim) * 10).div_ceil(13)).unwrap_or(dim)
        }
        QualityPreset::NativeAA => dim,
    };
    scaled.clamp(1, dim)
}

/// Compute the 1-indexed radical inverse in `base` (`base >= 2`), returning a value in `[0.0, 1.0)`.
#[must_use]
pub fn halton(mut index: u32, base: u32) -> f32 {
    if base < 2 || index == 0 {
        return 0.0;
    }
    let base_f = f64::from(base);
    let mut factor = 1.0_f64;
    let mut result = 0.0_f64;
    while index > 0 {
        factor /= base_f;
        result += factor * f64::from(index % base);
        index /= base;
    }
    #[allow(clippy::cast_possible_truncation)]
    let value = result as f32;
    value
}

/// Recommended temporal jitter phase count for a render/display width pair.
///
/// Follows the `8 * (display / render)^2` rule used by `FSR` 3.1, `DLSS`, and `MetalFX`
/// Temporal, clamped to `[8, 64]` phases.
#[must_use]
pub fn halton_jitter_phase_count(render_width: u32, display_width: u32) -> u32 {
    if render_width == 0 || display_width == 0 {
        return 8;
    }
    let ratio = f64::from(display_width) / f64::from(render_width);
    let phases = (8.0 * ratio * ratio).round();
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let count = phases.clamp(8.0, 64.0) as u32;
    count
}

/// Compute a centered Halton(2, 3) subpixel jitter offset in render-pixel units `(-0.5, 0.5)`.
///
/// The sequence repeats with exact period `phase_count.max(1)`.
#[must_use]
pub fn halton_jitter(frame_index: u64, phase_count: u32) -> [f32; 2] {
    let period = u64::from(phase_count.max(1));
    let phase = u32::try_from(frame_index % period).unwrap_or(0) + 1;
    [halton(phase, 2) - 0.5, halton(phase, 3) - 0.5]
}

/// Convert a Halton(2, 3) render-pixel jitter offset to clip-space (`NDC`) projection offsets.
#[must_use]
pub fn halton_jitter_ndc(frame_index: u64, phase_count: u32, render_size: [u32; 2]) -> [f32; 2] {
    if render_size[0] == 0 || render_size[1] == 0 {
        return [0.0, 0.0];
    }
    let [jx, jy] = halton_jitter(frame_index, phase_count);
    #[allow(clippy::cast_precision_loss)]
    let [w, h] = [render_size[0] as f32, render_size[1] as f32];
    [2.0 * jx / w, -2.0 * jy / h]
}

/// Stateful Halton(2, 3) subpixel jitter generator for temporal upscalers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HaltonJitter {
    phase_count: u32,
    frame_index: u64,
}

impl HaltonJitter {
    /// Create a jitter sequence sized for `render_size` upscaling to `display_size`.
    #[must_use]
    pub fn for_resolution(render_size: [u32; 2], display_size: [u32; 2]) -> Self {
        Self {
            phase_count: halton_jitter_phase_count(render_size[0], display_size[0]),
            frame_index: 0,
        }
    }

    /// Create a jitter sequence with an explicit period (`>= 1`).
    #[must_use]
    pub fn with_phase_count(phase_count: u32) -> Self {
        Self {
            phase_count: phase_count.max(1),
            frame_index: 0,
        }
    }

    /// Period of the repeating jitter pattern.
    #[must_use]
    pub const fn phase_count(self) -> u32 {
        self.phase_count
    }

    /// Current monotonically increasing frame index.
    #[must_use]
    pub const fn frame_index(self) -> u64 {
        self.frame_index
    }

    /// Reset the frame counter (call after camera cuts or resize history resets).
    pub fn reset(&mut self) {
        self.frame_index = 0;
    }

    /// Query the render-pixel jitter at an explicit frame index without advancing state.
    #[must_use]
    pub fn offset_at(self, frame_index: u64) -> [f32; 2] {
        halton_jitter(frame_index, self.phase_count)
    }

    /// Return the current render-pixel jitter offset and advance the frame counter.
    pub fn next_offset(&mut self) -> [f32; 2] {
        let offset = self.offset_at(self.frame_index);
        self.frame_index = self.frame_index.wrapping_add(1);
        offset
    }
}

/// GPU hardware vendor classification derived from PCI vendor ID and adapter name.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum GpuVendor {
    Apple,
    Nvidia,
    Amd,
    Intel,
    Unknown(u32),
}

impl GpuVendor {
    /// Identify a GPU vendor from its PCI ID and adapter name string.
    #[must_use]
    pub fn detect(vendor_id: u32, adapter_name: &str) -> Self {
        match vendor_id {
            VENDOR_APPLE => return Self::Apple,
            VENDOR_NVIDIA => return Self::Nvidia,
            VENDOR_AMD | VENDOR_AMD_ALT => return Self::Amd,
            VENDOR_INTEL => return Self::Intel,
            _ => {}
        }
        let lower = adapter_name.to_ascii_lowercase();
        if lower.contains("apple") {
            Self::Apple
        } else if lower.contains("nvidia") || lower.contains("geforce") || lower.contains("rtx") {
            Self::Nvidia
        } else if lower.contains("amd") || lower.contains("radeon") {
            Self::Amd
        } else if lower.contains("intel") || lower.contains("arc ") || lower.contains("iris") {
            Self::Intel
        } else {
            Self::Unknown(vendor_id)
        }
    }

    /// Canonical lowercase vendor label.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Apple => "apple",
            Self::Nvidia => "nvidia",
            Self::Amd => "amd",
            Self::Intel => "intel",
            Self::Unknown(_) => "unknown",
        }
    }
}

/// Target operating system classification for upscaler capability probing.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum TargetOs {
    MacOs,
    Windows,
    Linux,
    Other,
}

impl TargetOs {
    /// Operating system compiled into the current binary.
    #[must_use]
    pub const fn current() -> Self {
        if cfg!(target_os = "macos") {
            Self::MacOs
        } else if cfg!(target_os = "windows") {
            Self::Windows
        } else if cfg!(target_os = "linux") {
            Self::Linux
        } else {
            Self::Other
        }
    }

    /// Canonical lowercase OS label.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::MacOs => "macos",
            Self::Windows => "windows",
            Self::Linux => "linux",
            Self::Other => "other",
        }
    }
}

/// CPU architecture classification for vendor SDK ABI compatibility.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum TargetArch {
    X86_64,
    Aarch64,
    Other,
}

impl TargetArch {
    /// CPU architecture compiled into the current binary.
    #[must_use]
    pub const fn current() -> Self {
        if cfg!(target_arch = "x86_64") {
            Self::X86_64
        } else if cfg!(target_arch = "aarch64") {
            Self::Aarch64
        } else {
            Self::Other
        }
    }

    /// Canonical architecture label.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::X86_64 => "x86_64",
            Self::Aarch64 => "aarch64",
            Self::Other => "other",
        }
    }
}

/// Runtime availability status for an optional native vendor upscaler SDK.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum SdkRuntimeStatus {
    /// Native runtime is present and host bindings are compiled in.
    Available,
    /// Native SDK/runtime files were discovered, but host bindings are not enabled or compiled.
    RuntimeDetectedUnbound,
    /// Native SDK/runtime was not detected on this host.
    Missing,
}

/// Platform and runtime SDK probe inputs.
///
/// Use [`SdkProbeEnv::detect_host`] for live host detection or construct a synthetic value in
/// unit tests to verify Windows, Linux, and macOS vendor probing deterministically.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SdkProbeEnv {
    pub os: TargetOs,
    pub arch: TargetArch,
    pub metalfx: SdkRuntimeStatus,
    pub dlss_ngx: SdkRuntimeStatus,
    pub fsr_redstone: SdkRuntimeStatus,
    pub fsr31: SdkRuntimeStatus,
}

impl SdkProbeEnv {
    /// Detect runtime SDK availability on the current machine using safe filesystem and
    /// environment checks only.
    ///
    /// Pass `metalfx_compiled = true` from a host built with `--features metalfx`.
    #[must_use]
    pub fn detect_host(metalfx_compiled: bool) -> Self {
        let os = TargetOs::current();
        let arch = TargetArch::current();
        let metalfx = detect_metalfx_status(os, metalfx_compiled);
        let dlss_ngx = detect_dlss_status(os);
        let fsr_redstone = detect_fsr_redstone_status(os);
        let fsr31 = detect_fsr31_status(os);
        Self {
            os,
            arch,
            metalfx,
            dlss_ngx,
            fsr_redstone,
            fsr31,
        }
    }
}

fn detect_metalfx_status(os: TargetOs, metalfx_compiled: bool) -> SdkRuntimeStatus {
    if os != TargetOs::MacOs {
        return SdkRuntimeStatus::Missing;
    }
    let framework_present = Path::new("/System/Library/Frameworks/MetalFX.framework").exists();
    if !framework_present {
        return SdkRuntimeStatus::Missing;
    }
    if metalfx_compiled {
        SdkRuntimeStatus::Available
    } else {
        SdkRuntimeStatus::RuntimeDetectedUnbound
    }
}

fn env_dir_has_any(env_vars: &[&str], candidates: &[&str]) -> bool {
    for var in env_vars {
        if let Ok(val) = std::env::var(var) {
            let root = Path::new(&val);
            if root.is_file() {
                return true;
            }
            if root.is_dir() && candidates.iter().any(|name| root.join(name).exists()) {
                return true;
            }
        }
    }
    false
}

fn detect_dlss_status(os: TargetOs) -> SdkRuntimeStatus {
    match os {
        TargetOs::Windows => {
            let found = env_dir_has_any(
                &[
                    "FERRIX_DLSS_SDK_DIR",
                    "NVSDK_NGX_PATH",
                    "STREAMLINE_SDK_DIR",
                ],
                &["sl.interposer.dll", "nvngx_dlss.dll", "sl.dlss.dll"],
            ) || Path::new(r"C:\Windows\System32\nvngx_dlss.dll").exists();
            if found {
                SdkRuntimeStatus::RuntimeDetectedUnbound
            } else {
                SdkRuntimeStatus::Missing
            }
        }
        TargetOs::Linux => {
            let found = env_dir_has_any(
                &[
                    "FERRIX_DLSS_SDK_DIR",
                    "NVSDK_NGX_PATH",
                    "STREAMLINE_SDK_DIR",
                ],
                &["libnvidia-ngx-dlss.so", "libnvidia-ngx-dlss.so.1"],
            ) || [
                "/usr/lib/libnvidia-ngx-dlss.so",
                "/usr/lib64/libnvidia-ngx-dlss.so",
                "/usr/lib/x86_64-linux-gnu/libnvidia-ngx-dlss.so",
            ]
            .iter()
            .any(|p| Path::new(p).exists());
            if found {
                SdkRuntimeStatus::RuntimeDetectedUnbound
            } else {
                SdkRuntimeStatus::Missing
            }
        }
        TargetOs::MacOs | TargetOs::Other => SdkRuntimeStatus::Missing,
    }
}

fn detect_fsr_redstone_status(os: TargetOs) -> SdkRuntimeStatus {
    match os {
        TargetOs::Windows => {
            let found = env_dir_has_any(
                &["FERRIX_FSR_REDSTONE_SDK_DIR", "FFX_SDK_PATH"],
                &[
                    "amd_fidelityfx_upscaler_dx12.dll",
                    "amd_fidelityfx_dx12.dll",
                ],
            );
            if found {
                SdkRuntimeStatus::RuntimeDetectedUnbound
            } else {
                SdkRuntimeStatus::Missing
            }
        }
        TargetOs::Linux => {
            let found = env_dir_has_any(
                &["FERRIX_FSR_REDSTONE_SDK_DIR", "FFX_SDK_PATH"],
                &[
                    "libamd_fidelityfx_upscaler_vk.so",
                    "libamd_fidelityfx_vk.so",
                ],
            );
            if found {
                SdkRuntimeStatus::RuntimeDetectedUnbound
            } else {
                SdkRuntimeStatus::Missing
            }
        }
        TargetOs::MacOs | TargetOs::Other => SdkRuntimeStatus::Missing,
    }
}

fn detect_fsr31_status(os: TargetOs) -> SdkRuntimeStatus {
    match os {
        TargetOs::Windows => {
            let found = env_dir_has_any(
                &["FERRIX_FSR31_SDK_DIR", "FFX_SDK_PATH"],
                &[
                    "ffx_fsr3upscaler_x64.dll",
                    "amd_fidelityfx_vk.dll",
                    "amd_fidelityfx_dx12.dll",
                ],
            );
            if found {
                SdkRuntimeStatus::RuntimeDetectedUnbound
            } else {
                SdkRuntimeStatus::Missing
            }
        }
        TargetOs::Linux => {
            let found = env_dir_has_any(
                &["FERRIX_FSR31_SDK_DIR", "FFX_SDK_PATH"],
                &["libffx_fsr3upscaler.so", "libamd_fidelityfx_vk.so"],
            );
            if found {
                SdkRuntimeStatus::RuntimeDetectedUnbound
            } else {
                SdkRuntimeStatus::Missing
            }
        }
        TargetOs::MacOs | TargetOs::Other => SdkRuntimeStatus::Missing,
    }
}

/// Capability probe result for one [`UpscalerKind`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UpscalerCapability {
    pub kind: UpscalerKind,
    /// Whether the detected GPU vendor, OS, CPU arch, and graphics API match this backend.
    pub supported_on_hardware: bool,
    /// Whether the backend can actually be instantiated right now.
    pub runtime_available: bool,
    /// Whether this backend has been directly verified on the macOS Apple Silicon host.
    pub verified_on_this_host: bool,
    /// Human-readable status or unavailability explanation.
    pub reason: &'static str,
}

/// Result of resolving a requested [`UpscalerKind`] through its deterministic fallback chain.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UpscalerResolution {
    pub requested: UpscalerKind,
    pub resolved: UpscalerKind,
    pub fell_back: bool,
    pub chain_attempted: Vec<UpscalerKind>,
    pub reason: &'static str,
}

/// Full capability probe report for a `wgpu` adapter and runtime environment.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UpscalerProbeReport {
    pub adapter_name: String,
    pub vendor: GpuVendor,
    pub graphics_api: wgpu::Backend,
    pub os: TargetOs,
    pub arch: TargetArch,
    pub capabilities: Vec<UpscalerCapability>,
    pub preferred_spatial: UpscalerKind,
    pub preferred_temporal: UpscalerKind,
}

impl UpscalerProbeReport {
    /// Look up the capability entry for `kind`.
    #[must_use]
    pub fn capability(&self, kind: UpscalerKind) -> Option<&UpscalerCapability> {
        self.capabilities.iter().find(|cap| cap.kind == kind)
    }

    /// Returns `true` when `kind` is both hardware-supported and runtime-available.
    #[must_use]
    pub fn is_available(&self, kind: UpscalerKind) -> bool {
        self.capability(kind)
            .is_some_and(|cap| cap.supported_on_hardware && cap.runtime_available)
    }

    /// Resolve `requested` along its deterministic fallback chain, returning the first
    /// available backend (guaranteed to terminate at a portable WGSL backend).
    #[must_use]
    pub fn resolve(&self, requested: UpscalerKind) -> UpscalerResolution {
        let mut attempted = Vec::new();
        for &candidate in requested.fallback_chain() {
            attempted.push(candidate);
            if self.is_available(candidate) {
                let fell_back = candidate != requested;
                let reason = if fell_back {
                    self.capability(requested)
                        .map_or("requested backend unavailable", |cap| cap.reason)
                } else {
                    self.capability(candidate)
                        .map_or("available", |cap| cap.reason)
                };
                return UpscalerResolution {
                    requested,
                    resolved: candidate,
                    fell_back,
                    chain_attempted: attempted,
                    reason,
                };
            }
        }
        UpscalerResolution {
            requested,
            resolved: UpscalerKind::PortableCubic,
            fell_back: requested != UpscalerKind::PortableCubic,
            chain_attempted: attempted,
            reason: "fallback to portable WGSL cubic reconstruction",
        }
    }
}

/// Probe upscaler capabilities for `adapter_info` on the current host (assuming no compiled
/// optional host-only SDK features unless probed with [`probe_upscalers_with_env`]).
#[must_use]
pub fn probe_upscalers(adapter_info: &AdapterInfo) -> UpscalerProbeReport {
    let env = SdkProbeEnv::detect_host(false);
    probe_upscalers_with_env(adapter_info, &env)
}

/// Probe upscaler capabilities for `adapter_info` against an explicit [`SdkProbeEnv`].
#[must_use]
pub fn probe_upscalers_with_env(
    adapter_info: &AdapterInfo,
    env: &SdkProbeEnv,
) -> UpscalerProbeReport {
    let vendor = GpuVendor::detect(adapter_info.vendor, &adapter_info.name);
    let api = adapter_info.backend;
    let capabilities: Vec<UpscalerCapability> = UpscalerKind::ALL
        .iter()
        .copied()
        .map(|kind| evaluate_capability(kind, vendor, api, *env))
        .collect();

    let is_avail = |kind: UpscalerKind| {
        capabilities
            .iter()
            .find(|c| c.kind == kind)
            .is_some_and(|c| c.supported_on_hardware && c.runtime_available)
    };

    let preferred_spatial = if is_avail(UpscalerKind::MetalFxSpatial) {
        UpscalerKind::MetalFxSpatial
    } else {
        UpscalerKind::PortableCubic
    };

    let preferred_temporal = match (env.os, vendor) {
        (TargetOs::MacOs, _) if is_avail(UpscalerKind::MetalFxTemporal) => {
            UpscalerKind::MetalFxTemporal
        }
        (TargetOs::Windows | TargetOs::Linux, GpuVendor::Nvidia)
            if is_avail(UpscalerKind::Dlss) =>
        {
            UpscalerKind::Dlss
        }
        (TargetOs::Windows | TargetOs::Linux, GpuVendor::Amd)
            if is_avail(UpscalerKind::FsrRedstone) =>
        {
            UpscalerKind::FsrRedstone
        }
        (TargetOs::Windows | TargetOs::Linux, _) if is_avail(UpscalerKind::Fsr31) => {
            UpscalerKind::Fsr31
        }
        _ => UpscalerKind::PortableCubic,
    };

    UpscalerProbeReport {
        adapter_name: adapter_info.name.clone(),
        vendor,
        graphics_api: api,
        os: env.os,
        arch: env.arch,
        capabilities,
        preferred_spatial,
        preferred_temporal,
    }
}

#[derive(Clone, Copy)]
struct NativeCapSpec {
    hw: bool,
    status: SdkRuntimeStatus,
    verified_on_macos: bool,
    avail_msg: &'static str,
    unbound_msg: &'static str,
    missing_msg: &'static str,
    no_hw_msg: &'static str,
}

fn native_capability(kind: UpscalerKind, spec: NativeCapSpec) -> UpscalerCapability {
    let (avail, reason) = if spec.hw {
        match spec.status {
            SdkRuntimeStatus::Available => (true, spec.avail_msg),
            SdkRuntimeStatus::RuntimeDetectedUnbound => (false, spec.unbound_msg),
            SdkRuntimeStatus::Missing => (false, spec.missing_msg),
        }
    } else {
        (false, spec.no_hw_msg)
    };
    UpscalerCapability {
        kind,
        supported_on_hardware: spec.hw,
        runtime_available: avail,
        verified_on_this_host: spec.verified_on_macos && spec.hw && avail,
        reason,
    }
}

fn evaluate_capability(
    kind: UpscalerKind,
    vendor: GpuVendor,
    api: wgpu::Backend,
    env: SdkProbeEnv,
) -> UpscalerCapability {
    let dx12_or_vk = matches!(api, wgpu::Backend::Dx12 | wgpu::Backend::Vulkan);
    let win_or_linux = matches!(env.os, TargetOs::Windows | TargetOs::Linux);
    let is_x64 = env.arch == TargetArch::X86_64;

    match kind {
        UpscalerKind::PortableCubic => UpscalerCapability {
            kind,
            supported_on_hardware: true,
            runtime_available: true,
            verified_on_this_host: true,
            reason: "built-in portable WGSL bicubic reconstruction",
        },
        UpscalerKind::PortableLinear => UpscalerCapability {
            kind,
            supported_on_hardware: true,
            runtime_available: true,
            verified_on_this_host: true,
            reason: "built-in portable WGSL bilinear reconstruction",
        },
        UpscalerKind::MetalFxSpatial => native_capability(
            kind,
            NativeCapSpec {
                hw: env.os == TargetOs::MacOs
                    && api == wgpu::Backend::Metal
                    && matches!(vendor, GpuVendor::Apple | GpuVendor::Amd),
                status: env.metalfx,
                verified_on_macos: cfg!(target_os = "macos"),
                avail_msg: "Apple MetalFX Spatial active (macOS Metal, --features metalfx)",
                unbound_msg: "MetalFX.framework detected; rebuild host with --features metalfx",
                missing_msg: "MetalFX.framework not found",
                no_hw_msg: "requires macOS Metal on Apple Silicon or AMD GPU",
            },
        ),
        UpscalerKind::MetalFxTemporal => native_capability(
            kind,
            NativeCapSpec {
                hw: env.os == TargetOs::MacOs
                    && api == wgpu::Backend::Metal
                    && vendor == GpuVendor::Apple,
                status: env.metalfx,
                verified_on_macos: cfg!(target_os = "macos"),
                avail_msg: "Apple MetalFX Temporal active (macOS Metal, --features metalfx)",
                unbound_msg: "MetalFX.framework detected; rebuild host with --features metalfx",
                missing_msg: "MetalFX.framework not found",
                no_hw_msg: "requires macOS Metal on Apple Silicon GPU",
            },
        ),
        UpscalerKind::Dlss => native_capability(
            kind,
            NativeCapSpec {
                hw: win_or_linux && is_x64 && dx12_or_vk && vendor == GpuVendor::Nvidia,
                status: env.dlss_ngx,
                verified_on_macos: false,
                avail_msg: "NVIDIA DLSS Streamline/NGX runtime bound by host (untested on macOS host)",
                unbound_msg: "NVIDIA Streamline/NGX runtime detected; host DLSS FFI provider not compiled (untested on macOS host)",
                missing_msg: "NVIDIA Streamline/NGX runtime not found (untested on macOS host)",
                no_hw_msg: "requires NVIDIA GPU on Windows/Linux x86_64 DX12/Vulkan (untested on macOS host)",
            },
        ),
        UpscalerKind::FsrRedstone => native_capability(
            kind,
            NativeCapSpec {
                hw: win_or_linux && is_x64 && dx12_or_vk && vendor == GpuVendor::Amd,
                status: env.fsr_redstone,
                verified_on_macos: false,
                avail_msg: "AMD FSR Redstone ML runtime bound by host (untested on macOS host)",
                unbound_msg: "AMD FSR Redstone runtime detected; host FidelityFX FFI provider not compiled (untested on macOS host)",
                missing_msg: "AMD FSR Redstone runtime not found (untested on macOS host)",
                no_hw_msg: "requires AMD GPU on Windows/Linux x86_64 DX12/Vulkan (untested on macOS host)",
            },
        ),
        UpscalerKind::Fsr31 => native_capability(
            kind,
            NativeCapSpec {
                hw: win_or_linux && dx12_or_vk,
                status: env.fsr31,
                verified_on_macos: false,
                avail_msg: "AMD FSR 3.1.6 runtime bound by host (untested on macOS host)",
                unbound_msg: "AMD FSR 3.1.6 runtime detected; host FidelityFX FFI provider not compiled (untested on macOS host)",
                missing_msg: "AMD FSR 3.1.6 runtime not found (untested on macOS host)",
                no_hw_msg: "requires Windows/Linux DX12 or Vulkan adapter (untested on macOS host)",
            },
        ),
    }
}

/// Select and initialize an [`UpscalerBackend`] by walking `requested.fallback_chain()` against
/// `report`.
///
/// For native backends (`MetalFxSpatial`, `MetalFxTemporal`, `Dlss`, `FsrRedstone`, `Fsr31`),
/// `provider` is invoked only when `report.is_available(candidate)` is `true`; if the host
/// declines or returns [`UpscalerError::Unsupported`], resolution continues along the fallback
/// chain until a portable WGSL backend succeeds.
///
/// # Errors
/// Returns configuration errors or fatal initialization errors from the selected backend.
pub fn select_upscaler(
    device: &Device,
    config: UpscalerConfig,
    requested: UpscalerKind,
    report: &UpscalerProbeReport,
    mut provider: impl FnMut(UpscalerKind) -> Option<Box<dyn UpscalerBackend>>,
) -> Result<(UpscalerKind, Box<dyn UpscalerBackend>), UpscalerError> {
    validate(device, config)?;
    for &candidate in requested.fallback_chain() {
        if candidate.is_portable() {
            let backend = match candidate {
                UpscalerKind::PortableLinear => Backend::Linear,
                _ => Backend::Cubic,
            };
            return Ok((candidate, Box::new(Spatial::new(device, config, backend)?)));
        }
        if !report.is_available(candidate) {
            continue;
        }
        if let Some(mut instance) = provider(candidate) {
            match instance.initialize(device, config) {
                Ok(()) => return Ok((candidate, instance)),
                Err(UpscalerError::Unsupported) => {}
                Err(err) => return Err(err),
            }
        }
    }
    Ok((
        UpscalerKind::PortableCubic,
        Box::new(Spatial::new(device, config, Backend::Cubic)?),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fake_adapter(name: &str, vendor: u32, backend: wgpu::Backend) -> AdapterInfo {
        AdapterInfo {
            name: name.to_string(),
            vendor,
            device: 0,
            device_type: wgpu::DeviceType::DiscreteGpu,
            device_pci_bus_id: String::new(),
            driver: String::new(),
            driver_info: String::new(),
            backend,
            subgroup_min_size: 32,
            subgroup_max_size: 32,
            transient_saves_memory: Some(false),
            limit_bucket: None,
        }
    }

    #[test]
    fn vendor_detection_covers_pci_ids_and_name_fallbacks() {
        assert_eq!(
            GpuVendor::detect(VENDOR_APPLE, "Apple M5 Pro"),
            GpuVendor::Apple
        );
        assert_eq!(
            GpuVendor::detect(VENDOR_NVIDIA, "NVIDIA GeForce RTX 4090"),
            GpuVendor::Nvidia
        );
        assert_eq!(
            GpuVendor::detect(VENDOR_AMD, "AMD Radeon RX 9070 XT"),
            GpuVendor::Amd
        );
        assert_eq!(GpuVendor::detect(VENDOR_AMD_ALT, "AMD"), GpuVendor::Amd);
        assert_eq!(
            GpuVendor::detect(VENDOR_INTEL, "Intel Arc B580"),
            GpuVendor::Intel
        );
        assert_eq!(GpuVendor::detect(0, "Apple M3 Max"), GpuVendor::Apple);
        assert_eq!(GpuVendor::detect(0, "GeForce RTX 5080"), GpuVendor::Nvidia);
        assert_eq!(GpuVendor::detect(0, "Radeon RX 7900 XTX"), GpuVendor::Amd);
        assert_eq!(GpuVendor::detect(0, "Intel Iris Xe"), GpuVendor::Intel);
        assert_eq!(
            GpuVendor::detect(0x9999, "Software"),
            GpuVendor::Unknown(0x9999)
        );
    }

    #[test]
    fn macos_apple_silicon_probing_and_metalfx_fallback() {
        let adapter = fake_adapter("Apple M5 Pro", VENDOR_APPLE, wgpu::Backend::Metal);

        let with_metalfx = SdkProbeEnv {
            os: TargetOs::MacOs,
            arch: TargetArch::Aarch64,
            metalfx: SdkRuntimeStatus::Available,
            dlss_ngx: SdkRuntimeStatus::Missing,
            fsr_redstone: SdkRuntimeStatus::Missing,
            fsr31: SdkRuntimeStatus::Missing,
        };
        let report = probe_upscalers_with_env(&adapter, &with_metalfx);
        assert_eq!(report.vendor, GpuVendor::Apple);
        assert_eq!(report.preferred_spatial, UpscalerKind::MetalFxSpatial);
        assert_eq!(report.preferred_temporal, UpscalerKind::MetalFxTemporal);
        assert!(report.is_available(UpscalerKind::MetalFxSpatial));
        assert!(report.is_available(UpscalerKind::MetalFxTemporal));
        assert!(!report.is_available(UpscalerKind::Dlss));
        assert!(!report.is_available(UpscalerKind::FsrRedstone));
        assert!(!report.is_available(UpscalerKind::Fsr31));

        // Requesting DLSS on macOS deterministically falls back Dlss -> Fsr31 -> PortableCubic.
        let dlss_res = report.resolve(UpscalerKind::Dlss);
        assert_eq!(dlss_res.resolved, UpscalerKind::PortableCubic);
        assert!(dlss_res.fell_back);
        assert_eq!(
            dlss_res.chain_attempted,
            vec![
                UpscalerKind::Dlss,
                UpscalerKind::Fsr31,
                UpscalerKind::PortableCubic
            ]
        );

        // Without `--features metalfx` (unbound), MetalFX falls back to PortableCubic.
        let unbound = SdkProbeEnv {
            metalfx: SdkRuntimeStatus::RuntimeDetectedUnbound,
            ..with_metalfx
        };
        let unbound_report = probe_upscalers_with_env(&adapter, &unbound);
        assert_eq!(
            unbound_report.preferred_spatial,
            UpscalerKind::PortableCubic
        );
        assert_eq!(
            unbound_report.preferred_temporal,
            UpscalerKind::PortableCubic
        );
        let mfx_res = unbound_report.resolve(UpscalerKind::MetalFxTemporal);
        assert_eq!(mfx_res.resolved, UpscalerKind::PortableCubic);
        assert!(mfx_res.fell_back);
        assert_eq!(
            mfx_res.chain_attempted,
            vec![UpscalerKind::MetalFxTemporal, UpscalerKind::PortableCubic]
        );
    }

    #[test]
    fn windows_nvidia_dlss_to_fsr31_to_cubic_fallback_chain() {
        let adapter = fake_adapter(
            "NVIDIA GeForce RTX 4090",
            VENDOR_NVIDIA,
            wgpu::Backend::Dx12,
        );

        // Case 1: DLSS + FSR 3.1 both available -> prefers DLSS.
        let full_env = SdkProbeEnv {
            os: TargetOs::Windows,
            arch: TargetArch::X86_64,
            metalfx: SdkRuntimeStatus::Missing,
            dlss_ngx: SdkRuntimeStatus::Available,
            fsr_redstone: SdkRuntimeStatus::Missing,
            fsr31: SdkRuntimeStatus::Available,
        };
        let report = probe_upscalers_with_env(&adapter, &full_env);
        assert_eq!(report.preferred_temporal, UpscalerKind::Dlss);
        let res = report.resolve(UpscalerKind::Dlss);
        assert_eq!(res.resolved, UpscalerKind::Dlss);
        assert!(!res.fell_back);
        assert!(
            !report
                .capability(UpscalerKind::Dlss)
                .unwrap()
                .verified_on_this_host
        );

        // Case 2: DLSS missing, FSR 3.1 available -> Dlss falls back to Fsr31.
        let fsr_only_env = SdkProbeEnv {
            dlss_ngx: SdkRuntimeStatus::Missing,
            ..full_env
        };
        let fsr_report = probe_upscalers_with_env(&adapter, &fsr_only_env);
        assert_eq!(fsr_report.preferred_temporal, UpscalerKind::Fsr31);
        let res = fsr_report.resolve(UpscalerKind::Dlss);
        assert_eq!(res.resolved, UpscalerKind::Fsr31);
        assert!(res.fell_back);
        assert_eq!(
            res.chain_attempted,
            vec![UpscalerKind::Dlss, UpscalerKind::Fsr31]
        );

        // Case 3: Neither DLSS nor FSR 3.1 available -> falls back to PortableCubic.
        let no_sdk = SdkProbeEnv {
            dlss_ngx: SdkRuntimeStatus::RuntimeDetectedUnbound,
            fsr31: SdkRuntimeStatus::Missing,
            ..full_env
        };
        let fallback_report = probe_upscalers_with_env(&adapter, &no_sdk);
        let res = fallback_report.resolve(UpscalerKind::Dlss);
        assert_eq!(res.resolved, UpscalerKind::PortableCubic);
        assert!(res.fell_back);
        assert_eq!(
            res.chain_attempted,
            vec![
                UpscalerKind::Dlss,
                UpscalerKind::Fsr31,
                UpscalerKind::PortableCubic
            ]
        );
    }

    #[test]
    fn linux_amd_redstone_to_fsr31_to_cubic_and_intel_fsr31() {
        let amd = fake_adapter("AMD Radeon RX 9070 XT", VENDOR_AMD, wgpu::Backend::Vulkan);
        let amd_env = SdkProbeEnv {
            os: TargetOs::Linux,
            arch: TargetArch::X86_64,
            metalfx: SdkRuntimeStatus::Missing,
            dlss_ngx: SdkRuntimeStatus::Available, // must be rejected on AMD
            fsr_redstone: SdkRuntimeStatus::Available,
            fsr31: SdkRuntimeStatus::Available,
        };
        let report = probe_upscalers_with_env(&amd, &amd_env);
        assert!(!report.is_available(UpscalerKind::Dlss));
        assert!(report.is_available(UpscalerKind::FsrRedstone));
        assert_eq!(report.preferred_temporal, UpscalerKind::FsrRedstone);

        // Redstone missing -> falls back to FSR 3.1.
        let no_redstone = SdkProbeEnv {
            fsr_redstone: SdkRuntimeStatus::Missing,
            ..amd_env
        };
        let report_fsr = probe_upscalers_with_env(&amd, &no_redstone);
        let res = report_fsr.resolve(UpscalerKind::FsrRedstone);
        assert_eq!(res.resolved, UpscalerKind::Fsr31);
        assert!(res.fell_back);
        assert_eq!(
            res.chain_attempted,
            vec![UpscalerKind::FsrRedstone, UpscalerKind::Fsr31]
        );

        // Intel Vulkan supports cross-vendor FSR 3.1, not DLSS or Redstone.
        let intel = fake_adapter("Intel Arc B580", VENDOR_INTEL, wgpu::Backend::Vulkan);
        let intel_report = probe_upscalers_with_env(&intel, &amd_env);
        assert!(!intel_report.is_available(UpscalerKind::Dlss));
        assert!(!intel_report.is_available(UpscalerKind::FsrRedstone));
        assert!(intel_report.is_available(UpscalerKind::Fsr31));
        assert_eq!(intel_report.preferred_temporal, UpscalerKind::Fsr31);
    }

    #[test]
    fn quality_presets_are_monotonic_and_match_expected_ratios() {
        let display = [3840, 2160];
        let expected = [
            (QualityPreset::Performance, [1920, 1080], 2.0_f32),
            (QualityPreset::Balanced, [2259, 1271], 1.7_f32),
            (QualityPreset::Quality, [2560, 1440], 1.5_f32),
            (QualityPreset::UltraQuality, [2954, 1662], 1.3_f32),
            (QualityPreset::NativeAA, [3840, 2160], 1.0_f32),
        ];

        let mut prev = [0_u32, 0];
        for (preset, dims, ratio) in expected {
            assert_eq!(preset.render_resolution(display), dims);
            assert!((preset.upscale_ratio() - ratio).abs() < 1e-6);
            assert!((preset.scale_factor() * preset.upscale_ratio() - 1.0).abs() < 1e-5);
            assert!(dims[0] >= prev[0] && dims[1] >= prev[1]);
            assert!(dims[0] <= display[0] && dims[1] <= display[1]);
            prev = dims;
        }

        // Tiny / odd dimensions round up safely without producing zero.
        for preset in QualityPreset::ALL {
            let tiny = preset.render_resolution([1, 1]);
            assert_eq!(tiny, [1, 1]);
            assert_eq!(preset.render_resolution([0, 0]), [0, 0]);
        }

        // Quality preset matches `UpscalerConfig::quality` exactly.
        assert_eq!(
            QualityPreset::Quality.config([1920, 1280], TextureFormat::Bgra8UnormSrgb),
            UpscalerConfig::quality([1920, 1280], TextureFormat::Bgra8UnormSrgb)
        );
    }

    #[test]
    fn halton_jitter_sequence_bounds_periodicity_and_ndc_conversion() {
        // Known Halton(2) and Halton(3) values.
        assert!((halton(1, 2) - 0.5).abs() < 1e-6);
        assert!((halton(2, 2) - 0.25).abs() < 1e-6);
        assert!((halton(3, 2) - 0.75).abs() < 1e-6);
        assert!((halton(1, 3) - (1.0 / 3.0)).abs() < 1e-6);
        assert!((halton(2, 3) - (2.0 / 3.0)).abs() < 1e-6);
        assert!((halton(0, 2) - 0.0).abs() < 1e-6);

        // Phase counts scale quadratically with upscale ratio and stay in [8, 64].
        assert_eq!(halton_jitter_phase_count(1920, 1920), 8);
        assert_eq!(halton_jitter_phase_count(1280, 1920), 18);
        assert_eq!(halton_jitter_phase_count(960, 1920), 32);
        assert_eq!(halton_jitter_phase_count(100, 4000), 64);

        let mut jitter = HaltonJitter::for_resolution([1280, 720], [1920, 1080]);
        assert_eq!(jitter.phase_count(), 18);
        let first_cycle: Vec<[f32; 2]> = (0..18).map(|_| jitter.next_offset()).collect();
        for &[jx, jy] in &first_cycle {
            assert!((-0.5..0.5).contains(&jx), "jx out of bounds: {jx}");
            assert!((-0.5..0.5).contains(&jy), "jy out of bounds: {jy}");
        }
        // Second cycle repeats identically.
        for (i, expected) in first_cycle.iter().enumerate() {
            let actual = jitter.next_offset();
            assert_eq!(&actual, expected, "mismatch at phase {i}");
        }
        // Reset restarts from frame 0.
        jitter.reset();
        assert_eq!(jitter.frame_index(), 0);
        assert_eq!(jitter.next_offset(), first_cycle[0]);

        // NDC conversion maps render-pixel offsets into half-texel clip offsets.
        let ndc = halton_jitter_ndc(1, 16, [1000, 500]);
        let px = halton_jitter(1, 16);
        assert!((ndc[0] - 2.0 * px[0] / 1000.0).abs() < 1e-6);
        assert!((ndc[1] + 2.0 * px[1] / 500.0).abs() < 1e-6);
        assert_eq!(halton_jitter_ndc(1, 16, [0, 500]), [0.0, 0.0]);
    }

    #[test]
    fn cli_parsers_round_trip_all_kinds_and_presets() {
        for kind in UpscalerKind::ALL {
            assert_eq!(UpscalerKind::parse(kind.as_str()), Some(kind));
        }
        assert_eq!(UpscalerKind::parse("DLSS"), Some(UpscalerKind::Dlss));
        assert_eq!(UpscalerKind::parse("fsr"), Some(UpscalerKind::Fsr31));
        assert_eq!(
            UpscalerKind::parse("redstone"),
            Some(UpscalerKind::FsrRedstone)
        );
        assert_eq!(UpscalerKind::parse("unknown"), None);

        for preset in QualityPreset::ALL {
            assert_eq!(QualityPreset::parse(preset.as_str()), Some(preset));
        }
        assert_eq!(QualityPreset::parse("DLAA"), Some(QualityPreset::NativeAA));
        assert_eq!(QualityPreset::parse("invalid"), None);
    }
}
