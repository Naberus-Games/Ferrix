#[cfg(feature = "blend")]
mod blend;
mod character;
mod cursor;
mod hud;
#[cfg(all(target_os = "macos", feature = "metalfx"))]
mod metalfx;
mod pacing;
mod profile;
mod ui;
use ferrix_core::prelude::*;
use ferrix_render::upscale::{
    self, Backend, QualityPreset, SdkProbeEnv, Spatial, UpscalerBackend, UpscalerConfig,
    UpscalerInputs, UpscalerKind, probe_upscalers_with_env,
};
use ferrix_render::{CubeRenderer, visibility::VisibilityRenderer};
use profile::{FRAMES, WARMUP};

use std::{
    error::Error,
    fmt::Write as _,
    sync::Arc,
    time::{Duration, Instant},
};
use wgpu::CurrentSurfaceTexture as Frame;
#[cfg(target_os = "macos")]
use winit::platform::macos::{WindowAttributesExtMacOS, WindowExtMacOS};
#[cfg(not(target_os = "macos"))]
use winit::window::Fullscreen;
use winit::{
    application::ApplicationHandler,
    dpi::{LogicalSize, PhysicalPosition, PhysicalSize},
    event::{DeviceEvent, DeviceId, ElementState, WindowEvent},
    event_loop::{ActiveEventLoop, ControlFlow, EventLoop},
    keyboard::{Key, ModifiersState, NamedKey},
    window::{CursorGrabMode, Window, WindowId},
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum RunMode {
    #[default]
    Interactive,
    SmokeTest,
    BenchFrames,
    ProfileFrames,
    ProbeUpscalers,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum UpscalerRequest {
    #[default]
    None,
    Auto,
    PortableTemporal,
    Kind(UpscalerKind),
}

impl UpscalerRequest {
    const fn label(self) -> &'static str {
        match self {
            Self::None => "native",
            Self::Auto => "auto",
            Self::PortableTemporal => "portable-temporal",
            Self::Kind(kind) => kind.as_str(),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum PresentOption {
    #[default]
    Vsync,
    Uncapped,
    LowLatencyVsync,
    LowLatencyUncapped,
}

impl PresentOption {
    const fn is_uncapped(self) -> bool {
        matches!(self, Self::Uncapped | Self::LowLatencyUncapped)
    }

    const fn is_low_latency(self) -> bool {
        matches!(self, Self::LowLatencyVsync | Self::LowLatencyUncapped)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct CliOptions {
    mode: RunMode,
    upscaler: UpscalerRequest,
    quality: QualityPreset,
    window_size: [u32; 2],
    present: PresentOption,
    temporal_flag: bool,
    json: bool,
    adaptive_pacing: bool,
}

impl Default for CliOptions {
    fn default() -> Self {
        Self {
            mode: RunMode::Interactive,
            upscaler: UpscalerRequest::None,
            quality: QualityPreset::Quality,
            window_size: [960, 640],
            present: PresentOption::Vsync,
            temporal_flag: false,
            json: false,
            adaptive_pacing: false,
        }
    }
}

fn parse_size_arg(raw: &str) -> std::result::Result<[u32; 2], String> {
    let Some((w_str, h_str)) = raw.split_once(['x', 'X']) else {
        return Err(format!(
            "invalid --size '{raw}': expected WxH (e.g. 960x640)"
        ));
    };
    let width: u32 = w_str
        .parse()
        .map_err(|_| format!("invalid --size width '{w_str}'"))?;
    let height: u32 = h_str
        .parse()
        .map_err(|_| format!("invalid --size height '{h_str}'"))?;
    if width == 0 || height == 0 {
        return Err("window --size dimensions must be positive".to_string());
    }
    Ok([width, height])
}

fn parse_cli_args<I, S>(iter: I) -> std::result::Result<CliOptions, String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut opts = CliOptions::default();
    let mut explicit_upscaler: Option<UpscalerRequest> = None;
    let mut legacy_upscale = false;
    let mut legacy_linear = false;
    let mut legacy_metalfx = false;
    let mut uncapped = false;
    let mut low_latency = false;

    let mut args = iter.into_iter();
    while let Some(arg) = args.next() {
        match arg.as_ref() {
            "--probe-upscalers" => opts.mode = RunMode::ProbeUpscalers,
            "--profile-frames" => {
                if opts.mode != RunMode::ProbeUpscalers {
                    opts.mode = RunMode::ProfileFrames;
                }
            }
            "--bench-frames" => {
                if opts.mode == RunMode::Interactive {
                    opts.mode = RunMode::BenchFrames;
                }
            }
            "--smoke-test" => {
                if opts.mode == RunMode::Interactive {
                    opts.mode = RunMode::SmokeTest;
                }
            }
            "--json" => opts.json = true,
            "--uncapped" => uncapped = true,
            "--low-latency" => low_latency = true,
            "--pace" => opts.adaptive_pacing = true,
            "--temporal" => opts.temporal_flag = true,
            "--upscale" => legacy_upscale = true,
            "--upscale-linear" => legacy_linear = true,
            "--metalfx" => legacy_metalfx = true,
            "--upscaler" => {
                let value = args
                    .next()
                    .ok_or_else(|| "missing value after --upscaler".to_string())?;
                let v = value.as_ref();
                if v.eq_ignore_ascii_case("auto") {
                    explicit_upscaler = Some(UpscalerRequest::Auto);
                } else if v.eq_ignore_ascii_case("native") || v.eq_ignore_ascii_case("none") {
                    explicit_upscaler = Some(UpscalerRequest::None);
                } else if v.eq_ignore_ascii_case("temporal")
                    || v.eq_ignore_ascii_case("portable-temporal")
                {
                    explicit_upscaler = Some(UpscalerRequest::PortableTemporal);
                } else {
                    let kind = UpscalerKind::parse(v).ok_or_else(|| {
                        format!(
                            "unknown --upscaler '{v}'; expected auto|native|portable-cubic|portable-linear|portable-temporal|metalfx-spatial|metalfx-temporal|dlss|fsr-redstone|fsr-3.1"
                        )
                    })?;
                    explicit_upscaler = Some(UpscalerRequest::Kind(kind));
                }
            }
            "--quality" => {
                let value = args
                    .next()
                    .ok_or_else(|| "missing value after --quality".to_string())?;
                opts.quality = QualityPreset::parse(value.as_ref()).ok_or_else(|| {
                    format!(
                        "unknown --quality '{}'; expected performance|balanced|quality|ultra-quality|native-aa",
                        value.as_ref()
                    )
                })?;
            }
            "--size" => {
                let value = args
                    .next()
                    .ok_or_else(|| "missing value after --size".to_string())?;
                opts.window_size = parse_size_arg(value.as_ref())?;
            }
            _ => {}
        }
    }

    opts.present = match (uncapped, low_latency) {
        (false, false) => PresentOption::Vsync,
        (true, false) => PresentOption::Uncapped,
        (false, true) => PresentOption::LowLatencyVsync,
        (true, true) => PresentOption::LowLatencyUncapped,
    };

    opts.upscaler = if let Some(req) = explicit_upscaler {
        req
    } else if opts.temporal_flag {
        if legacy_metalfx {
            UpscalerRequest::Kind(UpscalerKind::MetalFxTemporal)
        } else {
            UpscalerRequest::PortableTemporal
        }
    } else if legacy_linear {
        UpscalerRequest::Kind(UpscalerKind::PortableLinear)
    } else if legacy_metalfx {
        UpscalerRequest::Kind(UpscalerKind::MetalFxSpatial)
    } else if legacy_upscale {
        UpscalerRequest::Kind(UpscalerKind::PortableCubic)
    } else {
        UpscalerRequest::None
    };

    Ok(opts)
}

fn json_escape(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() => {
                let _ = write!(out, "\\u{:04x}", u32::from(c));
            }
            c => out.push(c),
        }
    }
    out
}

fn host_probe_env() -> SdkProbeEnv {
    SdkProbeEnv::detect_host(cfg!(all(target_os = "macos", feature = "metalfx")))
}

fn run_probe_upscalers(json: bool) -> Result<()> {
    let mut desc = wgpu::InstanceDescriptor::new_without_display_handle_from_env();
    desc.backends = wgpu::Backends::from_env().unwrap_or(wgpu::Backends::all());
    let instance = wgpu::Instance::new(desc);
    let (adapter, _, _) = pollster::block_on(ferrix_render::adapter::connect(&instance, None))?;
    let info = adapter.get_info();
    let env = host_probe_env();
    let report = probe_upscalers_with_env(&info, &env);
    if json {
        let mut caps_json = String::new();
        for (i, cap) in report.capabilities.iter().enumerate() {
            if i > 0 {
                caps_json.push(',');
            }
            let _ = write!(
                caps_json,
                "{{\"kind\":\"{}\",\"sdk\":\"{}\",\"temporal\":{},\"supported_on_hardware\":{},\"runtime_available\":{},\"verified_on_this_host\":{},\"reason\":\"{}\"}}",
                cap.kind.as_str(),
                json_escape(cap.kind.sdk_name()),
                cap.kind.is_temporal(),
                cap.supported_on_hardware,
                cap.runtime_available,
                cap.verified_on_this_host,
                json_escape(cap.reason),
            );
        }
        println!(
            "{{\"adapter\":\"{}\",\"vendor\":\"{}\",\"graphics_api\":\"{:?}\",\"os\":\"{}\",\"arch\":\"{}\",\"metalfx_feature_compiled\":{},\"preferred_spatial\":\"{}\",\"preferred_temporal\":\"{}\",\"capabilities\":[{}]}}",
            json_escape(&report.adapter_name),
            report.vendor.as_str(),
            report.graphics_api,
            report.os.as_str(),
            report.arch.as_str(),
            cfg!(all(target_os = "macos", feature = "metalfx")),
            report.preferred_spatial.as_str(),
            report.preferred_temporal.as_str(),
            caps_json,
        );
    } else {
        println!(
            "Adapter: {} | vendor={} | api={:?} | os={} | arch={}",
            report.adapter_name,
            report.vendor.as_str(),
            report.graphics_api,
            report.os.as_str(),
            report.arch.as_str(),
        );
        println!(
            "Preferred spatial: {} | Preferred temporal: {}",
            report.preferred_spatial.as_str(),
            report.preferred_temporal.as_str(),
        );
        for cap in &report.capabilities {
            println!(
                "  {:18} | hw={:<5} | avail={:<5} | host_verified={:<5} | {}",
                cap.kind.as_str(),
                cap.supported_on_hardware,
                cap.runtime_available,
                cap.verified_on_this_host,
                cap.reason,
            );
        }
    }
    Ok(())
}

enum Renderer {
    Character(Box<character::Demo>),
    Forward(CubeRenderer),
    Visibility(Box<VisibilityRenderer>),
}

impl Renderer {
    fn new(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        format: wgpu::TextureFormat,
        width: u32,
        height: u32,
        temporal: bool,
    ) -> Result<Self> {
        let lighting = std::env::args().any(|a| a == "--gi");
        let mut args = std::env::args().skip(1);
        let watching = std::env::args().any(|a| a == "--watch-blend");
        if watching || args.any(|arg| matches!(arg.as_str(), "--character" | "--portrait")) {
            if temporal || lighting || std::env::args().any(|a| a == "--visibility") {
                return Err("character requires forward rendering".into());
            }
            let path = (!watching)
                .then(|| args.next())
                .flatten()
                .filter(|p| !p.starts_with("--"));
            return Ok(Self::Character(Box::new(character::Demo::new(
                device,
                format,
                width,
                height,
                path.as_deref(),
            )?)));
        }
        if std::env::args().any(|arg| arg == "--refit") {
            return Err("--refit requires --character or --portrait".into());
        }
        let renderer = if temporal {
            VisibilityRenderer::new_temporal(
                device,
                lighting.then_some(queue),
                format,
                width,
                height,
            )
        } else if lighting {
            VisibilityRenderer::new_gi(device, queue, format, width, height)
        } else if std::env::args().any(|a| a == "--visibility") {
            VisibilityRenderer::new(device, format, width, height)
        } else {
            return Ok(Self::Forward(CubeRenderer::new(
                device, format, width, height,
            )));
        }
        .ok_or("selected preview requires visibility and compatible storage limits")?;
        if lighting {
            println!(
                "Ground GI | {}",
                if renderer.uses_ray_queries() {
                    "hardware ray queries"
                } else {
                    "analytic GPU intersections"
                }
            );
        }
        Ok(Self::Visibility(Box::new(renderer)))
    }
}

type Result<T> = std::result::Result<T, Box<dyn Error>>;

// This preview rotates in place instead of running the sandbox movement system.
#[derive(serde::Serialize, serde::Deserialize)]
struct Velocity(Vec3);

fn prefab() -> Result<Transform> {
    let mut registry = SceneRegistry::default();
    registry.register::<Velocity>("sandbox.velocity")?;
    let mut world = World::new();
    let ids = registry.instantiate(
        &mut world,
        include_str!("../../sandbox/assets/cube.prefab.ron"),
    )?;
    let id = ids.get(&SceneId(1)).ok_or("missing cube")?;
    Ok(*world
        .get::<Transform>(*id)
        .ok_or("missing cube transform")?)
}

fn presentation_config(
    surface: &wgpu::Surface<'_>,
    adapter: &wgpu::Adapter,
    size: PhysicalSize<u32>,
    uncapped: bool,
) -> Result<wgpu::SurfaceConfiguration> {
    let mut config = surface
        .get_default_config(adapter, size.width.max(1), size.height.max(1))
        .ok_or("unsupported surface")?;
    let caps = surface.get_capabilities(adapter);
    config.format = caps
        .formats
        .into_iter()
        .find(|format| {
            matches!(
                format,
                wgpu::TextureFormat::Bgra8UnormSrgb | wgpu::TextureFormat::Rgba8UnormSrgb
            )
        })
        .ok_or("missing sRGB surface format")?;
    config.present_mode = if uncapped {
        wgpu::PresentMode::AutoNoVsync
    } else {
        wgpu::PresentMode::AutoVsync
    };
    if std::env::args().any(|arg| arg == "--low-latency") {
        config.desired_maximum_frame_latency = 1;
    }
    println!(
        "Requested frame latency {} | modes {:?}",
        config.desired_maximum_frame_latency, caps.present_modes
    );
    Ok(config)
}

fn vsync_period(
    monitor: Option<&winit::monitor::MonitorHandle>,
    present_mode: wgpu::PresentMode,
) -> Option<Duration> {
    if matches!(
        present_mode,
        wgpu::PresentMode::AutoNoVsync | wgpu::PresentMode::Immediate | wgpu::PresentMode::Mailbox
    ) {
        return None;
    }
    let mhz = monitor
        .and_then(winit::monitor::MonitorHandle::refresh_rate_millihertz)
        .filter(|&rate| rate >= 10_000)?;
    Some(Duration::from_nanos(1_000_000_000_000 / u64::from(mhz)))
}

struct BuiltScaler {
    scaler: Option<Box<dyn UpscalerBackend>>,
    active: &'static str,
    temporal: bool,
}

struct Preview {
    pacer: Option<pacing::Pacer>,
    monitor: Option<winit::monitor::MonitorHandle>,
    profile: Option<profile::Profile>,
    hud: Option<hud::Hud>,
    ui: Option<ui::Overlay>,
    cursor: cursor::SoftwareCursor,
    window: Arc<Window>,
    instance: wgpu::Instance,
    surface: wgpu::Surface<'static>,
    config: wgpu::SurfaceConfiguration,
    adapter_info: wgpu::AdapterInfo,
    device: wgpu::Device,
    queue: wgpu::Queue,
    renderer: Renderer,
    scaler: Option<Box<dyn UpscalerBackend>>,
    quality: QualityPreset,
    upscaler_requested: &'static str,
    upscaler_active: &'static str,
    present: PresentOption,
    base: Transform,
    start: Instant,
    fullscreen: bool,
    occluded: bool,
    minimized: bool,
    frames: u64,
}

impl Drop for Preview {
    fn drop(&mut self) {
        if self.cursor.is_captured() {
            self.set_cursor_capture(false, false);
        }
    }
}

impl Preview {
    fn set_cursor_capture(&mut self, captured: bool, warp_os_cursor: bool) {
        if !captured && warp_os_cursor {
            if let Some([x, y]) = self.cursor.position() {
                let _ = self.window.set_cursor_position(PhysicalPosition::new(x, y));
            }
        }
        self.window.set_cursor_visible(!captured);
        if captured {
            if self.window.set_cursor_grab(CursorGrabMode::Locked).is_err() {
                let _ = self.window.set_cursor_grab(CursorGrabMode::Confined);
            }
        } else {
            let _ = self.window.set_cursor_grab(CursorGrabMode::None);
        }
        let size = self.window.inner_size();
        self.cursor.set_captured(
            captured,
            size.width.max(self.config.width),
            size.height.max(self.config.height),
        );
    }

    fn set_fullscreen(&mut self, enable: bool) {
        if self.fullscreen == enable {
            return;
        }
        self.fullscreen = enable;
        #[cfg(target_os = "macos")]
        {
            if enable {
                self.window.set_has_shadow(false);
                if !self.window.simple_fullscreen() && self.window.fullscreen().is_none() {
                    let _ = self.window.set_simple_fullscreen(true);
                }
            } else {
                if self.window.simple_fullscreen() {
                    let _ = self.window.set_simple_fullscreen(false);
                }
                if self.window.fullscreen().is_some() {
                    self.window.set_fullscreen(None);
                }
                self.window.set_has_shadow(true);
            }
        }
        #[cfg(not(target_os = "macos"))]
        {
            self.window
                .set_fullscreen(enable.then_some(Fullscreen::Borderless(None)));
        }
        self.sync_monitor();
        self.reset_pacer();
        self.set_cursor_capture(enable, !enable);
    }

    fn create_window(
        events: &ActiveEventLoop,
        fullscreen: bool,
        window_size: [u32; 2],
    ) -> Result<Arc<Window>> {
        let mut attrs = Window::default_attributes()
            .with_title("Ferrix — Cube")
            .with_inner_size(LogicalSize::new(window_size[0], window_size[1]));
        #[cfg(target_os = "macos")]
        {
            // Hide Menu Bar and Dock completely in fullscreen (instead of AutoHide)
            // so mouse motion never pulls system chrome over the game frame.
            attrs = attrs.with_borderless_game(true);
            if fullscreen {
                attrs = attrs.with_has_shadow(false);
            }
        }
        #[cfg(not(target_os = "macos"))]
        if fullscreen {
            attrs = attrs.with_fullscreen(Some(Fullscreen::Borderless(None)));
        }
        let window = Arc::new(events.create_window(attrs)?);
        #[cfg(target_os = "macos")]
        if fullscreen {
            // Instant borderless fullscreen on the current desktop: no slow macOS Spaces
            // transition, instant Cmd+Tab, full-screen coverage without titlebar/dock/menubar.
            let _ = window.set_simple_fullscreen(true);
        }
        if std::env::args().any(|arg| arg == "--always-on-top") {
            window.set_window_level(winit::window::WindowLevel::AlwaysOnTop);
        }
        Ok(window)
    }

    fn instantiate_metalfx(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        scale: UpscalerConfig,
        temporal: bool,
    ) -> Result<BuiltScaler> {
        #[cfg(all(target_os = "macos", feature = "metalfx"))]
        {
            let active = if temporal {
                UpscalerKind::MetalFxTemporal.as_str()
            } else {
                UpscalerKind::MetalFxSpatial.as_str()
            };
            Ok(BuiltScaler {
                scaler: Some(Box::new(metalfx::MetalFxUpscaler::new(
                    device, queue, scale, temporal,
                )?)),
                active,
                temporal,
            })
        }
        #[cfg(not(all(target_os = "macos", feature = "metalfx")))]
        {
            let _ = (queue, temporal);
            Ok(BuiltScaler {
                scaler: Some(Box::new(Spatial::new(device, scale, Backend::Cubic)?)),
                active: UpscalerKind::PortableCubic.as_str(),
                temporal: false,
            })
        }
    }

    fn build_scaler(
        adapter_info: &wgpu::AdapterInfo,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        scale: UpscalerConfig,
        cli: &CliOptions,
    ) -> Result<BuiltScaler> {
        let env = host_probe_env();
        let report = probe_upscalers_with_env(adapter_info, &env);

        match cli.upscaler {
            UpscalerRequest::None => Ok(BuiltScaler {
                scaler: None,
                active: "native",
                temporal: false,
            }),
            UpscalerRequest::PortableTemporal => Ok(BuiltScaler {
                scaler: Some(Box::new(upscale::Temporal::new(device, queue, scale)?)),
                active: "portable-temporal",
                temporal: true,
            }),
            UpscalerRequest::Auto | UpscalerRequest::Kind(_) => {
                let requested = match cli.upscaler {
                    UpscalerRequest::Kind(kind) => kind,
                    UpscalerRequest::Auto => {
                        if cli.temporal_flag {
                            report.preferred_temporal
                        } else {
                            report.preferred_spatial
                        }
                    }
                    UpscalerRequest::None | UpscalerRequest::PortableTemporal => unreachable!(),
                };
                let resolution = report.resolve(requested);
                if resolution.fell_back {
                    println!(
                        "Upscaler fallback: {} -> {} ({})",
                        resolution.requested.as_str(),
                        resolution.resolved.as_str(),
                        resolution.reason
                    );
                }
                match resolution.resolved {
                    UpscalerKind::MetalFxTemporal => {
                        Self::instantiate_metalfx(device, queue, scale, true)
                    }
                    UpscalerKind::MetalFxSpatial => {
                        Self::instantiate_metalfx(device, queue, scale, false)
                    }
                    UpscalerKind::PortableLinear => Ok(BuiltScaler {
                        scaler: Some(Box::new(Spatial::new(device, scale, Backend::Linear)?)),
                        active: UpscalerKind::PortableLinear.as_str(),
                        temporal: false,
                    }),
                    UpscalerKind::PortableCubic
                    | UpscalerKind::Dlss
                    | UpscalerKind::FsrRedstone
                    | UpscalerKind::Fsr31 => {
                        if cli.temporal_flag {
                            Ok(BuiltScaler {
                                scaler: Some(Box::new(upscale::Temporal::new(
                                    device, queue, scale,
                                )?)),
                                active: "portable-temporal",
                                temporal: true,
                            })
                        } else {
                            Ok(BuiltScaler {
                                scaler: Some(Box::new(Spatial::new(
                                    device,
                                    scale,
                                    Backend::Cubic,
                                )?)),
                                active: UpscalerKind::PortableCubic.as_str(),
                                temporal: false,
                            })
                        }
                    }
                }
            }
        }
    }

    async fn new(events: &ActiveEventLoop, cli: &CliOptions) -> Result<Self> {
        let base = prefab()?;
        let fullscreen = std::env::args().any(|arg| arg == "--fullscreen");
        let window = Self::create_window(events, fullscreen, cli.window_size)?;
        let mut desc = wgpu::InstanceDescriptor::new_with_display_handle(Box::new(
            events.owned_display_handle(),
        ));
        desc.backends = wgpu::Backends::from_env().unwrap_or(wgpu::Backends::all());
        let instance = wgpu::Instance::new(desc);
        let surface = instance.create_surface(window.clone())?;
        let profiling = cli.mode == RunMode::ProfileFrames;
        let features = if profiling {
            wgpu::Features::TIMESTAMP_QUERY
        } else {
            wgpu::Features::empty()
        };
        let (adapter, device, queue) = ferrix_render::adapter::connect_with_optional_features(
            &instance,
            Some(&surface),
            features,
        )
        .await?;
        let adapter_info = adapter.get_info();
        let size = window.inner_size();
        let config = presentation_config(&surface, &adapter, size, cli.present.is_uncapped())?;
        surface.configure(&device, &config);
        let output = [config.width, config.height];
        let scale = UpscalerConfig::for_preset(output, config.format, cli.quality);
        let BuiltScaler {
            scaler,
            active: upscaler_active,
            temporal,
        } = Self::build_scaler(&adapter_info, &device, &queue, scale, cli)?;
        let [width, height] = scaler.as_ref().map_or(output, |s| {
            println!(
                "Upscaler {} ({:?}, preset {}) | {:?} -> {:?}",
                upscaler_active,
                s.backend(),
                cli.quality.as_str(),
                s.config().input,
                output
            );
            s.config().input
        });
        let renderer = Renderer::new(&device, &queue, config.format, width, height, temporal)?;
        let hud = (!std::env::args().any(|a| a == "--no-hud"))
            .then(|| hud::Hud::new(&device, config.format));
        let ui = std::env::args()
            .any(|a| a == "--ui")
            .then(|| ui::Overlay::new(&device, config.format));
        let cursor = cursor::SoftwareCursor::new(&device, config.format);
        let monitor = window.current_monitor();
        let vsync = vsync_period(monitor.as_ref(), config.present_mode);
        let mut preview = Self {
            pacer: cli.adaptive_pacing.then(|| pacing::Pacer::new(vsync)),
            monitor,
            profile: profiling.then(|| {
                profile::Profile::new(&device, Self::pass_names(&renderer), scaler.is_some())
            }),
            hud,
            ui,
            cursor,
            window,
            instance,
            surface,
            config,
            adapter_info,
            device,
            queue,
            renderer,
            scaler,
            quality: cli.quality,
            upscaler_requested: cli.upscaler.label(),
            upscaler_active,
            present: cli.present,
            base,
            start: Instant::now(),
            fullscreen,
            occluded: false,
            minimized: size.width == 0 || size.height == 0,
            frames: 0,
        };
        if preview.fullscreen {
            preview.set_cursor_capture(true, false);
        }
        Ok(preview)
    }

    fn pass_names(renderer: &Renderer) -> Vec<&'static str> {
        match renderer {
            Renderer::Forward(_) => vec!["forward"],
            Renderer::Visibility(_) => vec!["visibility", "resolve"],
            Renderer::Character(d) => {
                let mut passes = vec!["skin"];
                if d.renderer.hierarchy().is_some() {
                    passes.push("refit");
                }
                passes.push("character");
                if d.renderer.is_portrait() {
                    passes.push("diffusion");
                }
                passes
            }
        }
    }

    fn reset_pacer(&mut self) {
        if let Some(pacer) = &mut self.pacer {
            pacer.reset(vsync_period(
                self.monitor.as_ref(),
                self.config.present_mode,
            ));
        }
    }

    fn sync_monitor(&mut self) {
        let current = self.window.current_monitor();
        if current != self.monitor {
            self.monitor = current;
            self.reset_pacer();
        }
    }

    fn resize(&mut self, size: PhysicalSize<u32>) -> Result<()> {
        self.minimized = size.width == 0 || size.height == 0;
        if self.minimized || (size.width, size.height) == (self.config.width, self.config.height) {
            return Ok(());
        }
        self.config.width = size.width;
        self.config.height = size.height;
        self.surface.configure(&self.device, &self.config);
        let output = [size.width, size.height];
        let [width, height] = if let Some(s) = &mut self.scaler {
            s.initialize(
                &self.device,
                UpscalerConfig::for_preset(output, self.config.format, self.quality),
            )?;
            s.config().input
        } else {
            output
        };
        match &mut self.renderer {
            Renderer::Character(r) => r.renderer.resize(&self.device, width, height),
            Renderer::Forward(r) => r.resize(&self.device, width, height),
            Renderer::Visibility(r) => r.resize(&self.device, width, height),
        }
        self.cursor.resize(size.width, size.height);
        Ok(())
    }

    fn encode_overlay(
        overlays: (
            Option<&mut ui::Overlay>,
            Option<&mut hud::Hud>,
            &mut cursor::SoftwareCursor,
        ),
        encoder: &mut wgpu::CommandEncoder,
        gpu: (&wgpu::Device, &wgpu::Queue),
        view: &wgpu::TextureView,
        viewport: ([u32; 2], f64),
    ) {
        let (ui, hud, cursor) = overlays;
        let (device, queue) = gpu;
        let ([width, height], scale_factor) = viewport;
        if let Some(ui) = ui {
            ui.encode(device, queue, encoder, view, [width, height], scale_factor);
        }
        let (hud, hud_slot) = match hud {
            Some(hud) => {
                let slot = hud.prepare(queue, width, height, scale_factor);
                (Some(hud), Some(slot))
            }
            None => (None, None),
        };
        let cursor_slot = cursor.prepare(queue, width, height, scale_factor);
        if hud_slot.is_none() && cursor_slot.is_none() {
            return;
        }
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("Overlay"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Load,
                    store: wgpu::StoreOp::Store,
                },
            })],
            ..Default::default()
        });
        if let (Some(hud), Some(slot)) = (hud, hud_slot) {
            hud.draw(&mut pass, slot);
        }
        if let Some(slot) = cursor_slot {
            cursor.draw(&mut pass, slot);
        }
    }

    #[allow(clippy::too_many_lines)]
    fn redraw(&mut self) -> Result<()> {
        let profile = self.profile.as_mut().filter(|_| self.frames >= WARMUP);
        let start = (profile.is_some() || self.pacer.is_some()).then(Instant::now);
        let (frame, suboptimal) = match self.surface.get_current_texture() {
            Frame::Success(frame) => (frame, false),
            Frame::Suboptimal(frame) => (frame, true),
            Frame::Timeout | Frame::Occluded => return Ok(()),
            Frame::Outdated | Frame::Lost => {
                self.surface = self.instance.create_surface(self.window.clone())?;
                self.surface.configure(&self.device, &self.config);
                return Ok(());
            }
            Frame::Validation => return Err("surface validation failed".into()),
        };
        let acquired = start.map(|_| Instant::now());
        let stride = profile.as_ref().map_or(0, |p| p.stride());
        let queries = profile.as_ref().and_then(|p| p.queries());
        let view = frame
            .texture
            .create_view(&wgpu::TextureViewDescriptor::default());
        let mut model = self.base;
        let angle = (self.start.elapsed().as_secs_f64() * 0.75) % std::f64::consts::TAU;
        #[allow(clippy::cast_possible_truncation)]
        let spin = Quat::from_rotation_y(angle as f32);
        model.rotation = spin * model.rotation;
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        let color = self.scaler.as_ref().map_or(&view, |s| s.color());
        #[allow(clippy::cast_precision_loss)]
        let vp = ferrix_render::camera(self.config.width as f32 / self.config.height as f32);
        match &mut self.renderer {
            Renderer::Character(r) => r.draw(&mut encoder, &self.queue, color, queries),
            Renderer::Forward(r) => {
                r.encode_profiled(
                    &mut encoder,
                    &self.queue,
                    color,
                    model.matrix(),
                    vp,
                    queries,
                );
            }
            Renderer::Visibility(r) => {
                r.encode_profiled(
                    &mut encoder,
                    &self.queue,
                    color,
                    model.matrix(),
                    vp,
                    queries,
                );
            }
        }
        if let Some(s) = &mut self.scaler {
            if s.backend() == Backend::MetalFx {
                self.queue.submit([encoder.finish()]);
                encoder = self
                    .device
                    .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
            }
            s.evaluate_profiled(
                &mut encoder,
                UpscalerInputs {
                    output: &view,
                    temporal: match &self.renderer {
                        Renderer::Visibility(r) => r.temporal_inputs(),
                        Renderer::Forward(_) | Renderer::Character(_) => None,
                    },
                },
                queries.map(|(q, i)| wgpu::RenderPassTimestampWrites {
                    query_set: q,
                    beginning_of_pass_write_index: Some(i + stride - 2),
                    end_of_pass_write_index: Some(i + stride - 1),
                }),
            )?;
        }
        Self::encode_overlay(
            (self.ui.as_mut(), self.hud.as_mut(), &mut self.cursor),
            &mut encoder,
            (&self.device, &self.queue),
            &view,
            (
                [self.config.width, self.config.height],
                self.window.scale_factor(),
            ),
        );
        self.queue.submit([encoder.finish()]);
        let submitted = profile.as_ref().map(|_| Instant::now());
        self.window.pre_present_notify();
        self.queue.present(frame);
        let presented = Instant::now();
        if let Some(hud) = &mut self.hud {
            hud.tick(presented);
        }
        if let (Some(p), Some(a), Some(b), Some(c)) = (profile, start, acquired, submitted) {
            p.record(a, b, c);
        }
        if let (Some(pacer), Some(a), Some(b)) = (&mut self.pacer, start, acquired) {
            pacer.presented(b, presented, b - a);
        }
        self.frames += 1;
        if suboptimal {
            self.surface.configure(&self.device, &self.config);
        }
        Ok(())
    }
}

struct Benchmark {
    previous: Option<Instant>,
    samples: Vec<f64>,
    json: bool,
}

impl Benchmark {
    fn record(&mut self, preview: &Preview) -> bool {
        if preview.frames < WARMUP {
            return false;
        }
        let now = Instant::now();
        if let Some(last) = self.previous.replace(now) {
            self.samples.push((now - last).as_secs_f64() * 1000.);
        }
        if self.samples.len() < FRAMES as usize {
            return false;
        }
        let input = preview
            .scaler
            .as_ref()
            .map_or([preview.config.width, preview.config.height], |s| {
                s.config().input
            });
        println!(
            "Render {}x{} | adaptive pacing {}",
            input[0],
            input[1],
            preview.pacer.is_some()
        );
        let mut sorted = self.samples.clone();
        sorted.sort_unstable_by(f64::total_cmp);
        let tail = sorted.len().div_ceil(100);
        let split = sorted.len() - tail;
        let total_ms: f64 = self.samples.iter().sum();
        let avg_ms = total_ms / f64::from(FRAMES);
        let fps = f64::from(FRAMES) * 1000. / total_ms;
        let low = f64::from(FRAMES.div_ceil(100)) * 1000. / sorted[split..].iter().sum::<f64>();
        let p50 = sorted[sorted.len() / 2];
        let p95 = sorted[(95 * sorted.len()).div_ceil(100) - 1];
        let p99 = sorted[split - 1];
        let min_ms = sorted[0];
        let max_ms = sorted[sorted.len() - 1];
        println!(
            "{}x{} {:?} | {FRAMES} frames after {WARMUP} warmup | {fps:.1} FPS | 1% low {low:.1} FPS | p99 {p99:.3} ms",
            preview.config.width, preview.config.height, preview.config.present_mode,
        );
        if self.json {
            let vendor = ferrix_render::upscale::GpuVendor::detect(
                preview.adapter_info.vendor,
                &preview.adapter_info.name,
            );
            println!(
                "BENCH_JSON: {{\"adapter\":\"{}\",\"vendor\":\"{}\",\"graphics_api\":\"{:?}\",\"os\":\"{}\",\"arch\":\"{}\",\"metalfx_feature_compiled\":{},\"upscaler_requested\":\"{}\",\"upscaler_active\":\"{}\",\"quality_preset\":\"{}\",\"render_size\":[{},{}],\"display_size\":[{},{}],\"present_mode\":\"{:?}\",\"uncapped\":{},\"low_latency\":{},\"adaptive_pacing\":{},\"warmup_frames\":{WARMUP},\"measured_frames\":{FRAMES},\"avg_fps\":{fps:.3},\"low_1pct_fps\":{low:.3},\"avg_ms\":{avg_ms:.4},\"p50_ms\":{p50:.4},\"p95_ms\":{p95:.4},\"p99_ms\":{p99:.4},\"min_ms\":{min_ms:.4},\"max_ms\":{max_ms:.4}}}",
                json_escape(&preview.adapter_info.name),
                vendor.as_str(),
                preview.adapter_info.backend,
                ferrix_render::upscale::TargetOs::current().as_str(),
                ferrix_render::upscale::TargetArch::current().as_str(),
                cfg!(all(target_os = "macos", feature = "metalfx")),
                preview.upscaler_requested,
                preview.upscaler_active,
                preview.quality.as_str(),
                input[0],
                input[1],
                preview.config.width,
                preview.config.height,
                preview.config.present_mode,
                preview.present.is_uncapped(),
                preview.present.is_low_latency(),
                preview.pacer.is_some(),
            );
        }
        true
    }
}

#[derive(Default)]
struct App {
    cli: CliOptions,
    benchmark: Option<Benchmark>,
    preview: Option<Preview>,
    error: Option<Box<dyn Error>>,
    modifiers: ModifiersState,
    smoke: bool,
    uncapped: bool,
}

fn is_fullscreen_toggle(key: &Key, modifiers: ModifiersState) -> bool {
    match key {
        Key::Named(NamedKey::F11) => true,
        Key::Named(NamedKey::Enter) => modifiers.alt_key() || modifiers.super_key(),
        Key::Character(c) => {
            c.eq_ignore_ascii_case("f") && modifiers.super_key() && modifiers.control_key()
        }
        _ => false,
    }
}

fn is_quit_shortcut(key: &Key, modifiers: ModifiersState) -> bool {
    match key {
        Key::Named(NamedKey::Escape) => true,
        Key::Character(c) => c.eq_ignore_ascii_case("q") && modifiers.super_key(),
        _ => false,
    }
}

impl App {
    fn handle_redraw(&mut self, events: &ActiveEventLoop) {
        let Some(preview) = &mut self.preview else {
            return;
        };
        #[cfg(feature = "blend")]
        if let Renderer::Character(d) = &mut preview.renderer {
            let size = preview
                .scaler
                .as_ref()
                .map_or([preview.config.width, preview.config.height], |s| {
                    s.config().input
                });
            if d.reload(&preview.device, size) {
                preview.frames = 0;
                if let Some(bench) = &mut self.benchmark {
                    bench.previous = None;
                    bench.samples.clear();
                }
                if let Some(profile) = &mut preview.profile {
                    profile.reset();
                }
            }
            if d.waiting() {
                if (self.smoke || self.benchmark.is_some())
                    && preview.start.elapsed() > Duration::from_secs(60)
                {
                    self.error = Some("timed out waiting for first Blender asset".into());
                    events.exit();
                    return;
                }
                preview.frames = 0;
            }
        }
        let before = preview.frames;
        if let Err(error) = preview.redraw() {
            self.error = Some(error);
            events.exit();
            return;
        }
        if before != preview.frames
            && self
                .benchmark
                .as_mut()
                .is_some_and(|bench| bench.record(preview))
        {
            if let (Some(p), Some(bench)) = (&mut preview.profile, &self.benchmark) {
                self.error = p
                    .report(&preview.device, &preview.queue, &bench.samples)
                    .err();
            }
            events.exit();
            return;
        }
        if self.smoke {
            if preview.frames == 30 {
                let _ = preview
                    .window
                    .request_inner_size(PhysicalSize::new(620, 720));
            }
            if preview.frames >= 120 {
                println!(
                    "Presented {} frames, final size {}x{}",
                    preview.frames, preview.config.width, preview.config.height
                );
                events.exit();
            }
        }
    }
}

impl ApplicationHandler for App {
    fn resumed(&mut self, events: &ActiveEventLoop) {
        if self.preview.is_some() {
            return;
        }
        match pollster::block_on(Preview::new(events, &self.cli)) {
            Ok(preview) => {
                preview.window.request_redraw();
                self.preview = Some(preview);
            }
            Err(e) => {
                self.error = Some(e);
                events.exit();
            }
        }
    }

    fn about_to_wait(&mut self, events: &ActiveEventLoop) {
        let Some(preview) = &mut self.preview else {
            return;
        };
        if events.exiting() || preview.occluded || preview.minimized {
            events.set_control_flow(ControlFlow::Wait);
            return;
        }
        if let Some(pacer) = &mut preview.pacer {
            if let Some(deadline) = pacer.deadline.filter(|&d| d > Instant::now()) {
                events.set_control_flow(ControlFlow::WaitUntil(deadline));
            } else {
                events.set_control_flow(if self.uncapped {
                    ControlFlow::Poll
                } else {
                    ControlFlow::Wait
                });
                preview.window.request_redraw();
            }
        } else if self.uncapped {
            events.set_control_flow(ControlFlow::Poll);
            preview.window.request_redraw();
        }
    }

    fn device_event(&mut self, events: &ActiveEventLoop, _: DeviceId, event: DeviceEvent) {
        if events.exiting() {
            return;
        }
        let Some(preview) = &mut self.preview else {
            return;
        };
        if let DeviceEvent::MouseMotion { delta: (dx, dy) } = event {
            preview.cursor.apply_delta(
                dx,
                dy,
                preview.window.scale_factor(),
                preview.config.width,
                preview.config.height,
            );
        }
    }

    fn window_event(&mut self, events: &ActiveEventLoop, _: WindowId, event: WindowEvent) {
        if events.exiting() {
            return;
        }
        let Some(preview) = &mut self.preview else {
            return;
        };
        if matches!(
            event,
            WindowEvent::Moved(_)
                | WindowEvent::ScaleFactorChanged { .. }
                | WindowEvent::Resized(_)
        ) {
            preview.sync_monitor();
        }
        let interrupted = match &event {
            WindowEvent::Resized(size) => {
                (size.width, size.height) != (preview.config.width, preview.config.height)
            }
            WindowEvent::Occluded(true) => true,
            _ => false,
        };
        if interrupted {
            preview.reset_pacer();
            if let Some(bench) = &mut self.benchmark {
                preview.frames = 0;
                bench.previous = None;
                bench.samples.clear();
                if let Some(profile) = &mut preview.profile {
                    profile.reset();
                }
            }
        }
        match event {
            WindowEvent::ModifiersChanged(mods) => {
                self.modifiers = mods.state();
                return;
            }
            WindowEvent::CursorMoved { position, .. } => {
                preview.cursor.set_os_position(
                    position.x,
                    position.y,
                    preview.config.width,
                    preview.config.height,
                );
                return;
            }
            WindowEvent::MouseInput {
                state: ElementState::Pressed,
                ..
            } if preview.fullscreen && !preview.cursor.is_captured() => {
                preview.set_cursor_capture(true, false);
            }
            WindowEvent::CloseRequested => {
                preview.set_cursor_capture(false, false);
                events.exit();
            }
            WindowEvent::KeyboardInput { event, .. }
                if event.state == ElementState::Pressed && !event.repeat =>
            {
                if is_quit_shortcut(&event.logical_key, self.modifiers) {
                    preview.set_cursor_capture(false, true);
                    events.exit();
                } else if is_fullscreen_toggle(&event.logical_key, self.modifiers) {
                    preview.set_fullscreen(!preview.fullscreen);
                } else if let Renderer::Character(demo) = &mut preview.renderer {
                    demo.key(&event.logical_key);
                }
            }
            WindowEvent::Focused(focused) => {
                if preview.fullscreen {
                    preview.set_cursor_capture(focused, false);
                } else if !focused && preview.cursor.is_captured() {
                    preview.set_cursor_capture(false, false);
                }
            }
            WindowEvent::Resized(size) => {
                if let Err(e) = preview.resize(size) {
                    self.error = Some(e);
                    events.exit();
                    return;
                }
            }
            WindowEvent::Occluded(value) => preview.occluded = value,
            WindowEvent::RedrawRequested if !preview.occluded && !preview.minimized => {
                self.handle_redraw(events);
                if events.exiting() {
                    return;
                }
            }
            _ => return,
        }
        if let Some(preview) = &self.preview {
            if preview.pacer.is_none() && !self.uncapped && !preview.occluded && !preview.minimized
            {
                preview.window.request_redraw();
            }
        }
    }
}

fn main() -> Result<()> {
    for flag in ["--cook-blend", "--watch-blend"] {
        let mut args = std::env::args();
        if args.any(|a| a == flag) {
            let path = args
                .next()
                .filter(|p| !p.starts_with("--"))
                .ok_or("missing Blender source path")?;
            #[cfg(not(feature = "blend"))]
            return Err(format!("enable --features blend to use {flag} {path}").into());
            #[cfg(feature = "blend")]
            if flag == "--cook-blend" {
                return blend::once(&path);
            }
        }
    }
    let cli = parse_cli_args(std::env::args().skip(1))?;
    if cli.mode == RunMode::ProbeUpscalers {
        return run_probe_upscalers(cli.json);
    }
    let mut app = App {
        benchmark: matches!(cli.mode, RunMode::BenchFrames | RunMode::ProfileFrames).then(|| {
            Benchmark {
                previous: None,
                samples: Vec::with_capacity(FRAMES as usize),
                json: cli.json,
            }
        }),
        smoke: cli.mode == RunMode::SmokeTest,
        uncapped: cli.present.is_uncapped(),
        cli,
        ..App::default()
    };
    EventLoop::new()?.run_app(&mut app)?;
    if let Some(err) = app.error {
        return Err(err);
    }
    Ok(())
}

#[test]
fn loads_cube_from_sandbox() {
    assert_eq!(prefab().unwrap(), Transform::from_xyz(0.0, 1.0, 0.0));
}

#[test]
fn cli_parser_supports_legacy_and_cross_platform_upscaler_flags() {
    let default = parse_cli_args(std::iter::empty::<&str>()).unwrap();
    assert_eq!(default.mode, RunMode::Interactive);
    assert_eq!(default.upscaler, UpscalerRequest::None);
    assert_eq!(default.quality, QualityPreset::Quality);
    assert_eq!(default.window_size, [960, 640]);

    let legacy_cubic = parse_cli_args(["--upscale", "--bench-frames", "--uncapped"]).unwrap();
    assert_eq!(legacy_cubic.mode, RunMode::BenchFrames);
    assert_eq!(
        legacy_cubic.upscaler,
        UpscalerRequest::Kind(UpscalerKind::PortableCubic)
    );
    assert!(legacy_cubic.present.is_uncapped());

    let legacy_linear = parse_cli_args(["--upscale-linear"]).unwrap();
    assert_eq!(
        legacy_linear.upscaler,
        UpscalerRequest::Kind(UpscalerKind::PortableLinear)
    );

    let legacy_temporal = parse_cli_args(["--temporal"]).unwrap();
    assert_eq!(legacy_temporal.upscaler, UpscalerRequest::PortableTemporal);

    let legacy_mfx_temporal = parse_cli_args(["--temporal", "--metalfx"]).unwrap();
    assert_eq!(
        legacy_mfx_temporal.upscaler,
        UpscalerRequest::Kind(UpscalerKind::MetalFxTemporal)
    );

    let explicit = parse_cli_args([
        "--upscaler",
        "dlss",
        "--quality",
        "performance",
        "--size",
        "1280x720",
        "--bench-frames",
        "--json",
        "--low-latency",
        "--pace",
    ])
    .unwrap();
    assert_eq!(explicit.mode, RunMode::BenchFrames);
    assert_eq!(explicit.upscaler, UpscalerRequest::Kind(UpscalerKind::Dlss));
    assert_eq!(explicit.quality, QualityPreset::Performance);
    assert_eq!(explicit.window_size, [1280, 720]);
    assert!(explicit.json);
    assert!(explicit.present.is_low_latency());
    assert!(explicit.adaptive_pacing);

    let probe = parse_cli_args(["--probe-upscalers", "--json"]).unwrap();
    assert_eq!(probe.mode, RunMode::ProbeUpscalers);
    assert!(probe.json);

    assert!(parse_cli_args(["--upscaler", "nonexistent"]).is_err());
    assert!(parse_cli_args(["--quality", "bogus"]).is_err());
    assert!(parse_cli_args(["--size", "0x720"]).is_err());
    assert!(parse_cli_args(["--size", "not-a-size"]).is_err());
    assert!(parse_cli_args(["--upscaler"]).is_err());
}
