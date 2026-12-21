use super::{
    DEPTH, Mat4, SceneEnvironment, SceneLight, SceneObject, Vec3, group, layout, texture_binding,
};
use wgpu::{BindingResource, BindingType, Device};

pub(super) const LAYERS: usize = 2 + 6 * super::MAX_SCENE_LIGHTS;
pub(super) struct Shadows {
    pub pipeline: wgpu::RenderPipeline,
    pub layout: wgpu::BindGroupLayout,
    pub group: wgpu::BindGroup,
    pub layers: Vec<wgpu::TextureView>,
    pub previous: [Mat4; LAYERS],
    pub casters: Vec<SceneObject>,
}
impl Shadows {
    pub fn new(
        device: &Device,
        frame: &wgpu::BindGroupLayout,
        object: &wgpu::BindGroupLayout,
        shader: &wgpu::ShaderModule,
        vertex: &wgpu::VertexBufferLayout<'_>,
    ) -> Self {
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("Sun, spot and point shadows"),
            size: wgpu::Extent3d {
                width: 512,
                height: 512,
                depth_or_array_layers: 50,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: DEPTH,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
            texture_binding_view_dimension: None,
        });
        let layers = (0..texture.depth_or_array_layers())
            .map(|i| {
                texture.create_view(&wgpu::TextureViewDescriptor {
                    dimension: Some(wgpu::TextureViewDimension::D2),
                    base_array_layer: i,
                    array_layer_count: Some(1),
                    ..Default::default()
                })
            })
            .collect();
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            compare: Some(wgpu::CompareFunction::LessEqual),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        let layout = layout(
            device,
            &[
                texture_binding(true),
                BindingType::Sampler(wgpu::SamplerBindingType::Comparison),
            ],
        );
        let group = group(
            device,
            &layout,
            &[
                BindingResource::TextureView(
                    &texture.create_view(&wgpu::TextureViewDescriptor::default()),
                ),
                BindingResource::Sampler(&sampler),
            ],
        );
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("Shadow depth"),
            layout: Some(
                &device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                    label: None,
                    bind_group_layouts: &[Some(frame), Some(object)],
                    immediate_size: 0,
                }),
            ),
            vertex: wgpu::VertexState {
                module: shader,
                entry_point: Some("vs_shadow"),
                buffers: &[Some(vertex.clone())],
                compilation_options: wgpu::PipelineCompilationOptions::default(),
            },
            primitive: wgpu::PrimitiveState::default(),
            fragment: None,
            depth_stencil: Some(wgpu::DepthStencilState {
                format: DEPTH,
                depth_write_enabled: Some(true),
                depth_compare: Some(wgpu::CompareFunction::Less),
                stencil: wgpu::StencilState::default(),
                bias: wgpu::DepthBiasState {
                    constant: 2,
                    slope_scale: 1.5,
                    clamp: 0.,
                },
            }),
            multisample: wgpu::MultisampleState::default(),
            multiview_mask: None,
            cache: None,
        });
        Self {
            pipeline,
            layout,
            group,
            layers,
            previous: [Mat4::ZERO; LAYERS],
            casters: Vec::new(),
        }
    }
}

fn view(pos: Vec3, dir: Vec3) -> Mat4 {
    glam::camera::rh::view::look_at_mat4(
        pos,
        pos + dir,
        if dir.y.abs() > 0.99 { Vec3::Z } else { Vec3::Y },
    )
}
pub(super) fn matrices(
    env: SceneEnvironment,
    lights: &[SceneLight],
    camera: Vec3,
) -> [Mat4; LAYERS] {
    let mut maps = [Mat4::ZERO; LAYERS];
    if env.sun_intensity > 0.001 {
        let dir = Vec3::new(-0.4, 0.85, 0.55).normalize();
        let center = (camera / 8.).round() * 8.;
        maps[0] = glam::camera::rh::proj::directx::orthographic(-24., 24., -24., 24., 0.1, 100.)
            * view(center + dir * 50., -dir);
    }
    if let Some(s) = env.spotlight.filter(|s| s.intensity > 0.001) {
        let dir = Vec3::from(s.direction).normalize_or_zero();
        if dir != Vec3::ZERO {
            maps[1] = glam::camera::rh::proj::directx::perspective(
                2. * s.outer_cos.clamp(0.001, 0.9999).acos(),
                1.,
                0.025,
                s.range.max(0.1),
            ) * view(s.position.into(), dir);
        }
    }
    for (faces, l) in maps[2..].chunks_exact_mut(6).zip(lights) {
        if l.intensity <= 0. {
            continue;
        }
        let projection = glam::camera::rh::proj::directx::perspective(
            std::f32::consts::FRAC_PI_2,
            1.,
            0.025,
            l.range.max(0.1),
        );
        for (face, dir) in
            faces
                .iter_mut()
                .zip([Vec3::X, -Vec3::X, Vec3::Y, -Vec3::Y, Vec3::Z, -Vec3::Z])
        {
            *face = projection * view(l.position.into(), dir);
        }
    }
    maps
}
