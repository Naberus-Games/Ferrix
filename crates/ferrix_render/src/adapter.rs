//! Shared device selection for the native preview and its offscreen test.
use std::error::Error;
use wgpu::{Adapter, Backend, DeviceType, Instance, Surface};

fn priority(backend: Backend, kind: DeviceType) -> (bool, u8, bool) {
    let rank = match backend {
        Backend::Dx12 | Backend::Metal => 0,
        Backend::Vulkan => 1,
        _ => 2,
    };
    (
        kind == DeviceType::Cpu,
        rank,
        kind != DeviceType::DiscreteGpu,
    )
}

/// Prefer hardware over software, retrying compatible adapters on device failure.
///
/// # Errors
/// Returns an error if no selected adapter supports the target and device.
pub async fn connect(
    instance: &Instance,
    surface: Option<&Surface<'_>>,
) -> Result<(Adapter, wgpu::Device, wgpu::Queue), Box<dyn Error>> {
    connect_with_optional_features(instance, surface, wgpu::Features::empty()).await
}

/// Prefer hardware over software while opportunistically enabling supported optional features.
///
/// # Errors
/// Returns an error if no selected adapter supports the target and device.
pub async fn connect_with_optional_features(
    instance: &Instance,
    surface: Option<&Surface<'_>>,
    optional_features: wgpu::Features,
) -> Result<(Adapter, wgpu::Device, wgpu::Queue), Box<dyn Error>> {
    let mut adapters = instance.enumerate_adapters(wgpu::Backends::all()).await;
    adapters.sort_by_key(|adapter| {
        let info = adapter.get_info();
        priority(info.backend, info.device_type)
    });
    for adapter in adapters {
        let info = adapter.get_info();
        eprintln!(
            "Candidate | {} | {:?} | {:?}",
            info.name, info.backend, info.device_type
        );
        if surface.is_some_and(|s| !adapter.is_surface_supported(s)) {
            continue;
        }
        let mut desc = wgpu::DeviceDescriptor {
            required_features: optional_features & adapter.features(),
            ..Default::default()
        };
        if info.backend == Backend::Gl {
            desc.required_limits =
                wgpu::Limits::downlevel_webgl2_defaults().using_resolution(adapter.limits());
        }
        match adapter.request_device(&desc).await {
            Ok((device, queue)) => {
                eprintln!(
                    "Ferrix | {} | {:?} | {:?}",
                    info.name, info.backend, info.device_type
                );
                return Ok((adapter, device, queue));
            }
            Err(error) => eprintln!("Device unavailable: {error}"),
        }
    }
    Err("no usable graphics adapter for the selected backends".into())
}

#[test]
fn hardware_precedes_software() {
    let gl = priority(Backend::Gl, DeviceType::VirtualGpu);
    assert!(priority(Backend::Dx12, DeviceType::IntegratedGpu) < gl);
    assert!(gl < priority(Backend::Dx12, DeviceType::Cpu));
}
