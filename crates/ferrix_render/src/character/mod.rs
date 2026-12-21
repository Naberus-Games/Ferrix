//! Compute skinning and sparse position morphs for the character preview.
mod asset;
mod portrait;
mod refit;
pub use asset::Character;
pub use portrait::Materials;
pub use refit::{Hierarchy, Node};
pub const CHANNELS: usize = 64;

use crate::Targets;
use glam::{Mat4, Vec3};
use wgpu::{BufferUsages as Usage, util::DeviceExt};

/// Per-frame controls. Weights follow the asset's morph target order.
pub struct Playback {
    pub seconds: f32,
    pub blend: f32,
    pub face: [f32; CHANNELS],
}

/// Persistent compute and raster resources for a single character.
pub struct CharacterRenderer {
    clusters: Option<wgpu::Buffer>,
    portrait: Option<portrait::Portrait>,
    pub materials: Materials,
    refit: Option<refit::Refit>,
    camera_group: wgpu::BindGroup,
    rig: asset::Rig,
    names: Vec<String>,
    compute: wgpu::ComputePipeline,
    group: wgpu::BindGroup,
    pipeline: wgpu::RenderPipeline,
    indices: wgpu::Buffer,
    output: wgpu::Buffer,
    palette: wgpu::Buffer,
    params: wgpu::Buffer,
    groups: u32,
    count: u32,
    format: wgpu::TextureFormat,
    targets: Targets,
}

impl CharacterRenderer {
    /// Full-detail meshlet ranges and their shared u32 index stream, when cooked.
    /// Each range stores the first index and index count as two u32 values.
    #[must_use]
    pub fn meshlets(&self) -> Option<(&wgpu::Buffer, &wgpu::Buffer)> {
        self.clusters.as_ref().map(|b| (b, &self.indices))
    }

    /// Upload immutable data once and allocate the deformation buffer.
    /// # Errors
    /// Returns an error if the device lacks compute or the mesh exceeds its limits.
    pub fn new(
        device: &wgpu::Device,
        format: wgpu::TextureFormat,
        width: u32,
        height: u32,
        asset: Character,
    ) -> Result<Self, &'static str> {
        Self::create(device, format, width, height, asset, false)
    }

    /// Enable a portable bottom-level BVH refit on every encoded pose.
    /// # Errors
    /// Rejects devices with insufficient storage or dispatch limits.
    pub fn new_with_refit(
        device: &wgpu::Device,
        format: wgpu::TextureFormat,
        width: u32,
        height: u32,
        asset: Character,
    ) -> Result<Self, &'static str> {
        Self::create(device, format, width, height, asset, true)
    }

    /// Valid after the first pose is encoded. Consume before the next pose.
    #[must_use]
    pub fn hierarchy(&self) -> Option<Hierarchy<'_>> {
        self.refit.as_ref().map(|r| r.hierarchy(&self.output))
    }

    #[allow(clippy::too_many_lines)]
    fn create(
        device: &wgpu::Device,
        format: wgpu::TextureFormat,
        width: u32,
        height: u32,
        asset: Character,
        enable_refit: bool,
    ) -> Result<Self, &'static str> {
        let limits = device.limits();
        let groups = u32::try_from(asset.vertices.len())
            .map_err(|_| "too many vertices")?
            .div_ceil(64);
        let count = u32::try_from(asset.indices.len()).map_err(|_| "too many indices")?;
        let sources = [
            bytemuck::cast_slice::<_, u8>(&asset.vertices),
            bytemuck::cast_slice(&asset.deltas),
            bytemuck::cast_slice(&asset.rig.palette),
        ];
        if limits.max_storage_buffers_per_shader_stage < 4
            || groups > limits.max_compute_workgroups_per_dimension
            || sources
                .iter()
                .any(|s| s.len() as u64 > limits.max_storage_buffer_binding_size)
            || u64::from(count) * 4 > limits.max_buffer_size
        {
            return Err("character exceeds compute/storage limits");
        }
        let is_portrait = asset.surface.is_some();
        let raster_format = if is_portrait {
            portrait::FORMAT
        } else {
            format
        };
        let source = if is_portrait {
            concat!(
                include_str!("skin.wgsl"),
                "\n",
                include_str!("portrait.wgsl")
            )
        } else {
            include_str!("skin.wgsl")
        };
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("Four-weight skinning"),
            source: wgpu::ShaderSource::Wgsl(source.into()),
        });
        let compute = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("Skin"),
            layout: None,
            module: &shader,
            entry_point: Some("skin"),
            compilation_options: wgpu::PipelineCompilationOptions::default(),
            cache: None,
        });
        let upload = |label, contents: &[u8], usage| {
            device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some(label),
                contents,
                usage,
            })
        };
        let vertices = upload("Bind pose", sources[0], Usage::STORAGE);
        let deltas = upload("Sparse morphs", sources[1], Usage::STORAGE);
        let palette = upload(
            "Joint matrices",
            sources[2],
            Usage::STORAGE | Usage::COPY_DST,
        );
        let mut usage = Usage::INDEX;
        let clusters = if asset.clusters.is_empty() {
            None
        } else {
            let ranges = bytemuck::cast_slice(&asset.clusters);
            if u64::from(count) * 4 > limits.max_storage_buffer_binding_size
                || ranges.len() as u64 > limits.max_storage_buffer_binding_size
            {
                return Err("meshlet storage limit exceeded");
            }
            usage |= Usage::STORAGE | Usage::COPY_SRC;
            Some(upload(
                "Character meshlet ranges",
                ranges,
                Usage::STORAGE | Usage::COPY_SRC,
            ))
        };
        let indices = upload("Triangles", bytemuck::cast_slice(&asset.indices), usage);
        let params = upload(
            "Camera and weights",
            &[0; 336],
            Usage::UNIFORM | Usage::COPY_DST,
        );
        let output = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("Skinned vertices"),
            size: asset.vertices.len() as u64 * 48,
            usage: Usage::STORAGE | Usage::VERTEX | Usage::COPY_SRC,
            mapped_at_creation: false,
        });
        let buffers = [&vertices, &deltas, &palette, &output, &params];
        let group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("Skin"),
            layout: &compute.get_bind_group_layout(0),
            entries: &std::array::from_fn::<_, 5, _>(|i| wgpu::BindGroupEntry {
                binding: [0, 1, 2, 3, 4][i],
                resource: buffers[i].as_entire_binding(),
            }),
        });
        let skinned = wgpu::vertex_attr_array![0=>Float32x4,1=>Float32x4,2=>Float32x4];
        let surface = wgpu::vertex_attr_array![3=>Float32x3];
        let layouts = [
            Some(wgpu::VertexBufferLayout {
                array_stride: 48,
                step_mode: wgpu::VertexStepMode::Vertex,
                attributes: &skinned,
            }),
            Some(wgpu::VertexBufferLayout {
                array_stride: 12,
                step_mode: wgpu::VertexStepMode::Vertex,
                attributes: &surface,
            }),
        ];
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("Character"),
            layout: None,
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some(if is_portrait { "portrait" } else { "vertex" }),
                buffers: &layouts[..if is_portrait { 2 } else { 1 }],
                compilation_options: wgpu::PipelineCompilationOptions::default(),
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some(if is_portrait { "shade" } else { "fragment" }),
                targets: &[Some(raster_format.into())],
                compilation_options: wgpu::PipelineCompilationOptions::default(),
            }),
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: Some(wgpu::DepthStencilState {
                format: crate::DEPTH,
                depth_write_enabled: Some(true),
                depth_compare: Some(wgpu::CompareFunction::Less),
                stencil: wgpu::StencilState::default(),
                bias: wgpu::DepthBiasState::default(),
            }),
            multisample: wgpu::MultisampleState {
                count: crate::SAMPLES,
                ..Default::default()
            },
            multiview_mask: None,
            cache: None,
        });
        let camera_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("Character projection"),
            layout: &pipeline.get_bind_group_layout(0),
            entries: &[wgpu::BindGroupEntry {
                binding: 4,
                resource: params.as_entire_binding(),
            }],
        });
        let refit = enable_refit
            .then(|| refit::Refit::new(device, &asset, &output))
            .transpose()?;
        let portrait = asset
            .surface
            .as_ref()
            .map(|data| portrait::Portrait::new(device, format, width, height, &params, data));
        Ok(Self {
            clusters,
            portrait,
            materials: Materials::default(),
            refit,
            camera_group,
            rig: asset.rig,
            names: asset.names,
            compute,
            group,
            pipeline,
            indices,
            output,
            palette,
            params,
            groups,
            count,
            format: raster_format,
            targets: Targets::new(device, raster_format, width, height),
        })
    }

    #[must_use]
    pub fn channels(&self) -> usize {
        self.names.len()
    }

    /// Names from mesh extras.targetNames, empty strings for unnamed channels.
    #[must_use]
    pub fn morph_names(&self) -> &[String] {
        &self.names
    }

    pub fn resize(&mut self, device: &wgpu::Device, width: u32, height: u32) {
        if width > 0 && height > 0 {
            if let Some(p) = &mut self.portrait {
                p.resize(device, width, height, &self.params);
            }
            self.targets = Targets::new(device, self.format, width, height);
        }
    }

    #[must_use]
    pub fn is_portrait(&self) -> bool {
        self.portrait.is_some()
    }

    /// Portrait diffusion uses two additional timestamp slots.
    /// Submit before encoding the next pose. Optional queries require four slots, six with refit.
    pub fn encode(
        &mut self,
        encoder: &mut wgpu::CommandEncoder,
        queue: &wgpu::Queue,
        target: &wgpu::TextureView,
        play: &Playback,
        queries: Option<(&wgpu::QuerySet, u32)>,
    ) {
        self.rig.animate(play.seconds, play.blend);
        queue.write_buffer(&self.palette, 0, bytemuck::cast_slice(&self.rig.palette));
        let mut data = [0_f32; 84];
        data[..16]
            .copy_from_slice(&camera(self.targets.aspect, self.is_portrait()).to_cols_array());
        data[16..80].copy_from_slice(&play.face);
        data[80..].copy_from_slice(&[
            self.materials.pupil.clamp(0.12, 0.72),
            self.materials.diffusion.clamp(0., 3.),
            self.materials.sheen.clamp(0., 2.),
            0.,
        ]);
        queue.write_buffer(&self.params, 0, bytemuck::cast_slice(&data));
        {
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("Morph and skin"),
                timestamp_writes: queries.map(|(q, i)| wgpu::ComputePassTimestampWrites {
                    query_set: q,
                    beginning_of_pass_write_index: Some(i),
                    end_of_pass_write_index: Some(i + 1),
                }),
            });
            pass.set_pipeline(&self.compute);
            pass.set_bind_group(0, &self.group, &[]);
            pass.dispatch_workgroups(self.groups, 1, 1);
        }
        let mut raster_offset = 2;
        if let Some(refit) = &self.refit {
            refit.encode(
                encoder,
                queries.map(|(q, i)| wgpu::ComputePassTimestampWrites {
                    query_set: q,
                    beginning_of_pass_write_index: Some(i + 2),
                    end_of_pass_write_index: Some(i + 3),
                }),
            );
            raster_offset = 4;
        }
        let mut pass = self.targets.begin(
            encoder,
            self.portrait.as_ref().map_or(target, |p| &p.scene),
            wgpu::StoreOp::Discard,
            queries.map(|(q, i)| (q, i + raster_offset)),
        );
        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(0, &self.camera_group, &[]);
        pass.set_vertex_buffer(0, self.output.slice(..));
        if let Some(p) = &self.portrait {
            pass.set_vertex_buffer(1, p.attributes.slice(..));
        }
        pass.set_index_buffer(self.indices.slice(..), wgpu::IndexFormat::Uint32);
        pass.draw_indexed(0..self.count, 0, 0..1);
        drop(pass);
        if let Some(p) = &self.portrait {
            p.encode(
                encoder,
                target,
                queries.map(|(q, i)| (q, i + raster_offset + 2)),
            );
        }
    }
}

fn camera(aspect: f32, portrait: bool) -> Mat4 {
    let center = Vec3::new(0., 1.14, 0.);
    let eye = if portrait {
        Vec3::new(0.27, 1.31, 4.06)
    } else {
        center + Vec3::new(0.95, 0.24, 4.)
    };
    let view = glam::camera::rh::view::look_at_mat4(eye, center, Vec3::Y);
    let fov = 2. * (0.33 / aspect.min(1.)).atan();
    glam::camera::rh::proj::directx::perspective(fov, aspect, 0.05, 80.) * view
}
