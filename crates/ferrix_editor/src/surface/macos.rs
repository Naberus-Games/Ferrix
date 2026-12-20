//! macOS zero-copy `IOSurface` / `CoreVideo` bridge between wgpu (Metal) and GPUI.
#![allow(unsafe_code)]

use objc2_core_foundation::{CFDictionary, CFRetained, CFString, CFType, kCFBooleanTrue};
use objc2_core_video::{
    CVPixelBuffer, CVPixelBufferCreate, CVPixelBufferGetBaseAddressOfPlane,
    CVPixelBufferGetBytesPerRowOfPlane, CVPixelBufferGetHeightOfPlane, CVPixelBufferGetIOSurface,
    CVPixelBufferGetWidthOfPlane, CVPixelBufferLockBaseAddress, CVPixelBufferLockFlags,
    CVPixelBufferUnlockBaseAddress, kCVPixelBufferIOSurfacePropertiesKey,
    kCVPixelBufferMetalCompatibilityKey, kCVPixelFormatType_420YpCbCr8BiPlanarFullRange,
    kCVReturnSuccess,
};
use objc2_io_surface::IOSurfaceRef;
use objc2_metal::{
    MTLDevice, MTLPixelFormat, MTLStorageMode, MTLTextureDescriptor, MTLTextureType,
    MTLTextureUsage,
};
use std::ptr::{self, NonNull};
use std::time::{Duration, Instant};

/// Triple-buffered `IOSurface` ring so GPU writes never collide with GPUI's
/// currently presented frame or the previous in-flight `CoreAnimation` frame.
const RING_SLOTS: usize = 3;

/// Handle to a GPU-resident `IOSurface`-backed `CVPixelBuffer` ready for GPUI.
#[derive(Clone)]
pub struct SharedSurface {
    buffer: CFRetained<CVPixelBuffer>,
}

// SAFETY: CoreFoundation reference counting (CFRetain/CFRelease) on CVPixelBuffer
// is atomic and thread-safe. The viewport worker waits for Metal GPU completion
// before publishing a SharedSurface, and triple-buffering ensures the producer
// never mutates a buffer while GPUI is presenting it.
unsafe impl Send for SharedSurface {}
// SAFETY: SharedSurface only exposes immutable access to the retained CVPixelBuffer.
unsafe impl Sync for SharedSurface {}

impl SharedSurface {
    #[must_use]
    pub fn pixel_buffer(&self) -> &CFRetained<CVPixelBuffer> {
        &self.buffer
    }

    /// Reads the center luma byte directly from the `IOSurface` Y plane.
    /// Used exclusively by `--smoke-test` pixel verification; never called in interactive rendering.
    pub fn center_luma(&self) -> Result<u8, String> {
        let flags = CVPixelBufferLockFlags::ReadOnly;
        // SAFETY: `self.buffer` is a valid retained CVPixelBuffer; locking read-only
        // allows CPU inspection of plane 0 after GPU writes have completed.
        let lock = unsafe { CVPixelBufferLockBaseAddress(&self.buffer, flags) };
        if lock != kCVReturnSuccess {
            return Err(format!("CVPixelBufferLockBaseAddress failed: {lock}"));
        }
        let result = (|| {
            let width = CVPixelBufferGetWidthOfPlane(&self.buffer, 0);
            let height = CVPixelBufferGetHeightOfPlane(&self.buffer, 0);
            let stride = CVPixelBufferGetBytesPerRowOfPlane(&self.buffer, 0);
            let base = CVPixelBufferGetBaseAddressOfPlane(&self.buffer, 0).cast::<u8>();
            if base.is_null() || width == 0 || height == 0 || stride < width {
                return Err("Invalid Y plane layout on shared IOSurface".into());
            }
            let offset = (height / 2) * stride + (width / 2);
            // SAFETY: `offset` is strictly within `height * stride` of the locked plane 0 buffer.
            let y = unsafe { *base.add(offset) };
            Ok(y)
        })();
        // SAFETY: Pairs with the successful lock above.
        unsafe {
            let _ = CVPixelBufferUnlockBaseAddress(&self.buffer, flags);
        }
        result
    }
}

struct SurfaceSlot {
    surface: SharedSurface,
    // Keep the wrapped wgpu textures alive alongside the pre-built bind group.
    _y_texture: wgpu::Texture,
    _cbcr_texture: wgpu::Texture,
    bind_group: wgpu::BindGroup,
}

pub struct Converter {
    pipeline: wgpu::ComputePipeline,
    bind_group_layout: wgpu::BindGroupLayout,
}

impl Converter {
    #[must_use]
    pub fn new(device: &wgpu::Device) -> Self {
        let shader = device.create_shader_module(wgpu::include_wgsl!("nv12.wgsl"));
        let bind_group_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("NV12 compute layout"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: false },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::StorageTexture {
                        access: wgpu::StorageTextureAccess::WriteOnly,
                        format: wgpu::TextureFormat::R8Unorm,
                        view_dimension: wgpu::TextureViewDimension::D2,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::StorageTexture {
                        access: wgpu::StorageTextureAccess::WriteOnly,
                        format: wgpu::TextureFormat::Rg8Unorm,
                        view_dimension: wgpu::TextureViewDimension::D2,
                    },
                    count: None,
                },
            ],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("NV12 compute pipeline layout"),
            bind_group_layouts: &[Some(&bind_group_layout)],
            immediate_size: 0,
        });
        let pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("NV12 single-pass compute"),
            layout: Some(&pipeline_layout),
            module: &shader,
            entry_point: Some("cs_nv12"),
            compilation_options: wgpu::PipelineCompilationOptions::default(),
            cache: None,
        });
        Self {
            pipeline,
            bind_group_layout,
        }
    }

    fn bind_group(
        &self,
        device: &wgpu::Device,
        sample_view: &wgpu::TextureView,
        y_view: &wgpu::TextureView,
        cbcr_view: &wgpu::TextureView,
    ) -> wgpu::BindGroup {
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("NV12 slot bind group"),
            layout: &self.bind_group_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(sample_view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(y_view),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::TextureView(cbcr_view),
                },
            ],
        })
    }
}

pub struct SurfaceRing {
    groups_x: u32,
    groups_y: u32,
    slots: [SurfaceSlot; RING_SLOTS],
    cursor: usize,
}

impl SurfaceRing {
    pub fn new(
        device: &wgpu::Device,
        converter: &Converter,
        sample_view: &wgpu::TextureView,
        width: u32,
        height: u32,
    ) -> Result<Self, String> {
        if width < 2 || height < 2 || !width.is_multiple_of(2) || !height.is_multiple_of(2) {
            return Err(format!(
                "IOSurface NV12 dimensions must be even and >= 2, got {width}x{height}"
            ));
        }
        let s0 = create_slot(device, converter, sample_view, width, height)?;
        let s1 = create_slot(device, converter, sample_view, width, height)?;
        let s2 = create_slot(device, converter, sample_view, width, height)?;
        Ok(Self {
            groups_x: (width / 2).div_ceil(8),
            groups_y: (height / 2).div_ceil(8),
            slots: [s0, s1, s2],
            cursor: 0,
        })
    }

    /// Encodes the single-pass RGB→NV12 compute dispatch into the next `IOSurface`
    /// ring slot and returns a handle to that slot plus CPU handoff duration.
    pub fn encode_and_advance(
        &mut self,
        encoder: &mut wgpu::CommandEncoder,
        converter: &Converter,
    ) -> (SharedSurface, Duration) {
        let slot = &self.slots[self.cursor];
        self.cursor = (self.cursor + 1) % RING_SLOTS;

        {
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("IOSurface NV12 compute"),
                timestamp_writes: None,
            });
            pass.set_pipeline(&converter.pipeline);
            pass.set_bind_group(0, &slot.bind_group, &[]);
            pass.dispatch_workgroups(self.groups_x, self.groups_y, 1);
        }

        let handoff_start = Instant::now();
        let handle = slot.surface.clone();
        (handle, handoff_start.elapsed())
    }
}

fn create_slot(
    device: &wgpu::Device,
    converter: &Converter,
    sample_view: &wgpu::TextureView,
    width: u32,
    height: u32,
) -> Result<SurfaceSlot, String> {
    let buffer = create_nv12_pixel_buffer(width, height)?;
    let iosurface = CVPixelBufferGetIOSurface(Some(&buffer))
        .ok_or_else(|| "CVPixelBuffer is not backed by an IOSurface".to_string())?;

    let (y_texture, cbcr_texture) = wrap_iosurface_planes(device, &iosurface, width, height)?;
    let y_view = y_texture.create_view(&wgpu::TextureViewDescriptor::default());
    let cbcr_view = cbcr_texture.create_view(&wgpu::TextureViewDescriptor::default());
    let bind_group = converter.bind_group(device, sample_view, &y_view, &cbcr_view);

    Ok(SurfaceSlot {
        surface: SharedSurface { buffer },
        _y_texture: y_texture,
        _cbcr_texture: cbcr_texture,
        bind_group,
    })
}

fn create_nv12_pixel_buffer(width: u32, height: u32) -> Result<CFRetained<CVPixelBuffer>, String> {
    // SAFETY: Apple framework static CFString/CFBoolean globals are immutable and valid for process lifetime.
    let (io_props_key, metal_key, cf_true) = unsafe {
        (
            kCVPixelBufferIOSurfacePropertiesKey,
            kCVPixelBufferMetalCompatibilityKey,
            kCFBooleanTrue.ok_or("Missing kCFBooleanTrue")?,
        )
    };
    let empty_dict = CFDictionary::<CFType, CFType>::empty();
    let keys: [&CFString; 2] = [io_props_key, metal_key];
    let values: [&CFType; 2] = [empty_dict.as_opaque(), cf_true.as_ref()];
    let attributes = CFDictionary::from_slices(&keys, &values);

    let mut raw_buffer = ptr::null_mut();
    // SAFETY: `attributes` is a valid CoreFoundation dictionary and `raw_buffer` is a valid out-pointer.
    let status = unsafe {
        CVPixelBufferCreate(
            None,
            width as usize,
            height as usize,
            kCVPixelFormatType_420YpCbCr8BiPlanarFullRange,
            Some(attributes.as_opaque()),
            NonNull::from(&mut raw_buffer),
        )
    };
    if status != kCVReturnSuccess {
        return Err(format!("CVPixelBufferCreate failed with status {status}"));
    }
    let non_null = NonNull::new(raw_buffer)
        .ok_or_else(|| "CVPixelBufferCreate succeeded with null buffer".to_string())?;
    // SAFETY: `CVPixelBufferCreate` transfers an owned +1 retained CVPixelBuffer on success.
    Ok(unsafe { CFRetained::from_raw(non_null) })
}

#[derive(Clone, Copy)]
struct PlaneSpec {
    index: usize,
    width: u32,
    height: u32,
    mtl_format: MTLPixelFormat,
    wgpu_format: wgpu::TextureFormat,
}

fn create_plane_hal_texture(
    mtl_device: &objc2::runtime::ProtocolObject<dyn MTLDevice>,
    storage_mode: MTLStorageMode,
    iosurface: &IOSurfaceRef,
    spec: PlaneSpec,
) -> Result<wgpu::hal::metal::Texture, String> {
    let desc = MTLTextureDescriptor::new();
    desc.setTextureType(MTLTextureType::Type2D);
    desc.setPixelFormat(spec.mtl_format);
    // SAFETY: Positive 2D dimensions matching the NV12 plane geometry.
    unsafe {
        desc.setWidth(spec.width as usize);
        desc.setHeight(spec.height as usize);
        desc.setDepth(1);
        desc.setMipmapLevelCount(1);
        desc.setSampleCount(1);
        desc.setArrayLength(1);
    }
    desc.setStorageMode(storage_mode);
    desc.setUsage(MTLTextureUsage::ShaderWrite | MTLTextureUsage::ShaderRead);

    let mtl_texture = mtl_device
        .newTextureWithDescriptor_iosurface_plane(&desc, iosurface, spec.index)
        .ok_or_else(|| {
            format!(
                "Failed to create Metal texture for IOSurface plane {} ({}x{})",
                spec.index, spec.width, spec.height
            )
        })?;

    // SAFETY: `mtl_texture` was created from this Metal device with exact matching format,
    // dimensions, 2D type, 1 mip level, and 1 array layer.
    Ok(unsafe {
        wgpu::hal::metal::Device::texture_from_raw(
            mtl_texture,
            spec.wgpu_format,
            MTLTextureType::Type2D,
            1,
            1,
            wgpu::hal::CopyExtent {
                width: spec.width,
                height: spec.height,
                depth: 1,
            },
            None,
        )
    })
}

fn wrap_hal_plane(
    device: &wgpu::Device,
    label: &str,
    hal_tex: wgpu::hal::metal::Texture,
    plane_w: u32,
    plane_h: u32,
    format: wgpu::TextureFormat,
) -> wgpu::Texture {
    // SAFETY: `hal_tex` belongs to `device` and matches `desc` in size, format, and usage.
    // The single-pass NV12 compute shader writes every texel of both planes before GPUI reads them.
    unsafe {
        device.create_texture_from_hal::<wgpu::hal::api::Metal>(
            hal_tex,
            &wgpu::TextureDescriptor {
                label: Some(label),
                size: wgpu::Extent3d {
                    width: plane_w,
                    height: plane_h,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format,
                usage: wgpu::TextureUsages::STORAGE_BINDING,
                view_formats: &[],
                texture_binding_view_dimension: None,
            },
            wgpu::wgt::TextureUses::STORAGE_WRITE_ONLY,
            true,
        )
    }
}

fn wrap_iosurface_planes(
    device: &wgpu::Device,
    iosurface: &IOSurfaceRef,
    width: u32,
    height: u32,
) -> Result<(wgpu::Texture, wgpu::Texture), String> {
    // SAFETY: `as_hal` borrows the Metal HAL device without destroying it; we drop the guard
    // immediately after creating the Metal textures.
    let (y_hal, cbcr_hal) = {
        let hal_device = unsafe { device.as_hal::<wgpu::hal::api::Metal>() }
            .ok_or_else(|| "Viewport device is not running on the Metal backend".to_string())?;
        let mtl_device = hal_device.raw_device();
        let storage_mode = if mtl_device.hasUnifiedMemory() {
            MTLStorageMode::Shared
        } else {
            MTLStorageMode::Managed
        };
        let y_hal = create_plane_hal_texture(
            mtl_device,
            storage_mode,
            iosurface,
            PlaneSpec {
                index: 0,
                width,
                height,
                mtl_format: MTLPixelFormat::R8Unorm,
                wgpu_format: wgpu::TextureFormat::R8Unorm,
            },
        )?;
        let cbcr_hal = create_plane_hal_texture(
            mtl_device,
            storage_mode,
            iosurface,
            PlaneSpec {
                index: 1,
                width: width / 2,
                height: height / 2,
                mtl_format: MTLPixelFormat::RG8Unorm,
                wgpu_format: wgpu::TextureFormat::Rg8Unorm,
            },
        )?;
        (y_hal, cbcr_hal)
    };

    let y_texture = wrap_hal_plane(
        device,
        "IOSurface Y plane",
        y_hal,
        width,
        height,
        wgpu::TextureFormat::R8Unorm,
    );
    let cbcr_texture = wrap_hal_plane(
        device,
        "IOSurface CbCr plane",
        cbcr_hal,
        width / 2,
        height / 2,
        wgpu::TextureFormat::Rg8Unorm,
    );
    Ok((y_texture, cbcr_texture))
}
