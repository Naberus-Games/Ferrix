//! Ground receiver lighting for the cube preview.
use super::visibility::Batch;
use glam::Mat4;
use std::cell::Cell;
use wgpu::{Device, Queue, util::DeviceExt};

const BASE: &str = concat!(include_str!("shade.wgsl"), include_str!("visibility.wgsl"));
fn source(hardware: bool) -> String {
    [
        if hardware {
            "enable wgpu_ray_query;\n"
        } else {
            ""
        },
        BASE,
        if hardware {
            include_str!("query.wgsl")
        } else {
            include_str!("analytic.wgsl")
        },
        include_str!("gi.wgsl"),
    ]
    .concat()
}

pub(crate) struct Lighting {
    uniforms: [wgpu::Buffer; crate::FRAME_SLOTS],
    tlas: Option<wgpu::Tlas>,
}

impl Lighting {
    pub fn new(device: &Device, queue: &Queue, batch: &Batch) -> Self {
        let limits = device.limits();
        let hardware = device
            .features()
            .contains(wgpu::Features::EXPERIMENTAL_RAY_QUERY)
            && limits.max_acceleration_structures_per_shader_stage > 0
            && limits.max_buffers_and_acceleration_structures_per_shader_stage >= 6
            && limits.max_blas_geometry_count > 0
            && limits.max_blas_primitive_count >= 12
            && limits.max_tlas_instance_count > 0;
        Self {
            uniforms: std::array::from_fn(|_| {
                device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("GI frame"),
                    size: 144,
                    usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                })
            }),
            tlas: hardware.then(|| build(device, queue, batch)),
        }
    }

    pub fn hardware(&self) -> bool {
        self.tlas.is_some()
    }

    pub fn shader(&self, device: &Device) -> wgpu::ShaderModule {
        device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("Ground ReSTIR"),
            source: wgpu::ShaderSource::Wgsl(source(self.hardware()).into()),
        })
    }
}

// Rays are transformed into cube space. The static BLAS and identity TLAS
// therefore remain valid as the preview spins.
fn build(device: &Device, queue: &Queue, batch: &Batch) -> wgpu::Tlas {
    let points: Vec<_> = batch.cube_triangles().collect();
    let buffer = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
        label: Some("Cube ray geometry"),
        contents: bytemuck::cast_slice(&points),
        usage: wgpu::BufferUsages::BLAS_INPUT,
    });
    let size = wgpu::BlasTriangleGeometrySizeDescriptor {
        vertex_format: wgpu::VertexFormat::Float32x3,
        vertex_count: u32::try_from(points.len()).expect("cube vertex count"),
        index_format: None,
        index_count: None,
        flags: wgpu::AccelerationStructureGeometryFlags::OPAQUE,
    };
    let flags = wgpu::AccelerationStructureFlags::PREFER_FAST_TRACE;
    let update_mode = wgpu::AccelerationStructureUpdateMode::Build;
    let blas = device.create_blas(
        &wgpu::CreateBlasDescriptor {
            label: Some("Cube BLAS"),
            flags,
            update_mode,
        },
        wgpu::BlasGeometrySizeDescriptors::Triangles {
            descriptors: vec![size.clone()],
        },
    );
    let mut tlas = device.create_tlas(&wgpu::CreateTlasDescriptor {
        label: Some("Cube TLAS"),
        max_instances: 1,
        flags,
        update_mode,
    });
    tlas[0] = Some(wgpu::TlasInstance::from_blas_untransformed(&blas));
    let entry = wgpu::BlasBuildEntry {
        blas: &blas,
        geometry: wgpu::BlasGeometries::TriangleGeometries(vec![wgpu::BlasTriangleGeometry {
            size: &size,
            vertex_buffer: &buffer,
            first_vertex: 0,
            vertex_stride: 12,
            index_buffer: None,
            first_index: None,
            transform_buffer: None,
            transform_buffer_offset: None,
        }]),
    };
    let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
    encoder.build_acceleration_structures([&entry], [&tlas]);
    queue.submit([encoder.finish()]);
    tlas
}

pub(crate) struct History {
    groups: [wgpu::BindGroup; crate::FRAME_SLOTS * 2],
    state: Cell<(u32, Mat4)>,
}

impl History {
    pub fn new(
        device: &Device,
        lighting: &Lighting,
        pipeline: &wgpu::RenderPipeline,
        width: u32,
        height: u32,
    ) -> Self {
        let views: [_; 2] = std::array::from_fn(|_| {
            device
                .create_texture(&wgpu::TextureDescriptor {
                    label: Some("GI reservoir"),
                    size: wgpu::Extent3d {
                        width,
                        height,
                        depth_or_array_layers: 1,
                    },
                    dimension: wgpu::TextureDimension::D2,
                    mip_level_count: 1,
                    sample_count: 1,
                    format: wgpu::TextureFormat::Rgba32Uint,
                    usage: wgpu::TextureUsages::TEXTURE_BINDING
                        | wgpu::TextureUsages::STORAGE_BINDING,
                    view_formats: &[],
                    texture_binding_view_dimension: None,
                })
                .create_view(&wgpu::TextureViewDescriptor::default())
        });
        let layout = pipeline.get_bind_group_layout(1);
        let groups = std::array::from_fn(|i| {
            let slot = i / 2;
            let ping = i % 2;
            let mut entries = vec![
                wgpu::BindGroupEntry {
                    binding: 5,
                    resource: lighting.uniforms[slot].as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 6,
                    resource: wgpu::BindingResource::TextureView(&views[ping]),
                },
                wgpu::BindGroupEntry {
                    binding: 7,
                    resource: wgpu::BindingResource::TextureView(&views[1 - ping]),
                },
            ];
            if let Some(tlas) = &lighting.tlas {
                entries.push(wgpu::BindGroupEntry {
                    binding: 8,
                    resource: tlas.as_binding(),
                });
            }
            device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("GI reuse"),
                layout: &layout,
                entries: &entries,
            })
        });
        Self {
            groups,
            state: Cell::new((0, Mat4::IDENTITY)),
        }
    }

    pub fn advance(
        &self,
        lighting: &Lighting,
        queue: &Queue,
        model: Mat4,
        vp: Mat4,
    ) -> &wgpu::BindGroup {
        let (frame, previous) = self.state.get();
        let mut data = [0_u32; 36];
        data[..16].copy_from_slice(&model.inverse().to_cols_array().map(f32::to_bits));
        data[16..32].copy_from_slice(&previous.to_cols_array().map(f32::to_bits));
        data[32] = frame;
        let slot = frame as usize % crate::FRAME_SLOTS;
        let ping = frame as usize % 2;
        queue.write_buffer(&lighting.uniforms[slot], 0, bytemuck::cast_slice(&data));
        self.state.set((frame.wrapping_add(1), vp));
        &self.groups[slot * 2 + ping]
    }
}

#[test]
fn validate_both_backends() {
    for hardware in [false, true] {
        let shader = source(hardware);
        let module = wgpu::naga::front::wgsl::parse_str(&shader)
            .unwrap_or_else(|e| panic!("{}", e.emit_to_string(&shader)));
        wgpu::naga::valid::Validator::new(
            wgpu::naga::valid::ValidationFlags::all(),
            wgpu::naga::valid::Capabilities::all(),
        )
        .validate(&module)
        .unwrap();
    }
}
