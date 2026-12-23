use crate::state::Panel;
use ferrix_core::prelude::{Mat4, SceneId, Transform, Vec3, World, propagate_transforms};
use ferrix_render::scene::{
    MeshAsset, PrimitiveShape, SceneEnvironment, SceneLight, SceneObject, SceneRenderer,
    SceneSpotlight,
};
use ferrix_scene::{PointLight, Visual};
use ferrix_ui::{LayoutEngine, UiRenderer, UiTree};
use std::{
    path::Path,
    time::{Duration, Instant},
};
use wgpu::{BufferUsages, TextureFormat};

/// Offscreen camera and render options for full-scene PNG capture.
#[derive(Clone, Debug)]
pub struct SceneCaptureOptions {
    pub width: u32,
    pub height: u32,
    pub eye: Vec3,
    pub target: Vec3,
    pub fov_deg: f32,
    pub show_grid: bool,
    pub include_hud: bool,
    pub spotlight: Option<SceneSpotlight>,
}

impl Default for SceneCaptureOptions {
    fn default() -> Self {
        Self {
            width: 768,
            height: 512,
            eye: Vec3::new(6.0, 4.5, 8.0),
            target: Vec3::new(0.0, 0.8, 0.0),
            fov_deg: 54.0,
            show_grid: true,
            include_hud: true,
            spotlight: None,
        }
    }
}

fn composite(pixels: &mut [u8], width: usize, panels: &[Panel], left: usize, top: usize) {
    for p in panels {
        let [x, y, w, h] = p.rect.map(usize::from);
        let x = left + x;
        let y = top + y;
        for row in y..y + h {
            let start = (row * width + x) * 4;
            for pixel in pixels[start..start + w * 4].chunks_exact_mut(4) {
                pixel[..3].copy_from_slice(&p.rgb);
            }
        }
        composite(pixels, width, &p.children, x, y);
    }
}

fn build_scene_drawables(
    world: &World,
    project_root: &Path,
) -> (Vec<SceneObject>, Vec<SceneLight>) {
    let world_tfs = propagate_transforms(world);
    let mut ordered: Vec<_> = world
        .query::<SceneId>()
        .map(|(e, sid)| (sid.0, e))
        .collect();
    ordered.sort_unstable_by_key(|&(sid, _)| sid);

    let mut objects = Vec::new();
    let mut lights = Vec::new();
    for (_, e) in ordered {
        let tf = world_tfs
            .get(&e)
            .copied()
            .or_else(|| world.get::<Transform>(e).copied())
            .unwrap_or_default();
        let model = tf.matrix();
        if let Some(light) = world.get::<PointLight>(e) {
            lights.push(SceneLight {
                position: tf.translation.to_array(),
                range: light.range,
                color: light.color,
                intensity: light.intensity,
            });
        }
        let mesh = world.get::<MeshAsset>(e).and_then(|asset| {
            let valid = asset.file.components().all(|c| {
                matches!(
                    c,
                    std::path::Component::Normal(_) | std::path::Component::CurDir
                )
            });
            valid.then(|| std::sync::Arc::new(project_root.join(&asset.file)))
        });
        let visual = world.get::<Visual>(e).copied();
        if mesh.is_some() || visual.is_some() || world.get::<Transform>(e).is_some() {
            // Skip pure light entities that have neither mesh nor visual.
            if mesh.is_none() && visual.is_none() && world.get::<PointLight>(e).is_some() {
                continue;
            }
            let vis = visual.unwrap_or(Visual {
                shape: ferrix_scene::MeshShape::Box,
                color: [0.22, 0.62, 0.88],
                roughness: 0.42,
                emissive: 0.0,
            });
            let material = world
                .get::<ferrix_scene::MaterialSlots>(e)
                .and_then(|m| m.slot(0))
                .map(|s| std::sync::Arc::new(s.to_owned()));
            objects.push(SceneObject {
                mesh,
                material,
                model,
                color: vis.color,
                roughness: vis.roughness,
                emissive: vis.emissive,
                shape: if visual.is_some() {
                    vis.shape.to_primitive()
                } else {
                    PrimitiveShape::Box
                },
                selected: false,
            });
        }
    }
    (objects, lights)
}

#[allow(clippy::cast_precision_loss)]
fn readback_png(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    texture: &wgpu::Texture,
    width: u32,
    height: u32,
    panels: &[Panel],
) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
    let unpadded_bpr = width * 4;
    let align = wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
    let padded_bpr = unpadded_bpr.div_ceil(align) * align;
    let buffer = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("Inspection readback"),
        size: u64::from(padded_bpr) * u64::from(height),
        usage: BufferUsages::COPY_DST | BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
    encoder.copy_texture_to_buffer(
        texture.as_image_copy(),
        wgpu::TexelCopyBufferInfo {
            buffer: &buffer,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(padded_bpr),
                rows_per_image: Some(height),
            },
        },
        wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
    );
    queue.submit([encoder.finish()]);
    let (send, recv) = std::sync::mpsc::channel();
    buffer.map_async(wgpu::MapMode::Read, .., move |r| {
        let _ = send.send(r);
    });
    device.poll(wgpu::PollType::wait_indefinitely())?;
    recv.recv()??;
    let mapped = buffer.slice(..).get_mapped_range()?;
    let mut pixels = vec![0u8; (unpadded_bpr * height) as usize];
    for row in 0..height as usize {
        let src = row * padded_bpr as usize;
        let dst = row * unpadded_bpr as usize;
        pixels[dst..dst + unpadded_bpr as usize]
            .copy_from_slice(&mapped[src..src + unpadded_bpr as usize]);
    }
    drop(mapped);
    buffer.unmap();
    if !panels.is_empty() && width == 768 && height == 512 {
        composite(&mut pixels, width as usize, panels, 0, 0);
    }
    let mut bytes = Vec::new();
    let mut png_enc = png::Encoder::new(&mut bytes, width, height);
    png_enc.set_color(png::ColorType::Rgba);
    let mut writer = png_enc.write_header()?;
    writer.write_image_data(&pixels)?;
    writer.finish()?;
    Ok(bytes)
}

/// Render a full PBR scene (primitives, GLB `ferrix.mesh`, point lights, shadows, fog)
/// plus optional `.ferrix/hud.ron` UI overlay to PNG bytes offscreen.
///
/// # Errors
/// Returns GPU initialization, rendering, or PNG encoding errors.
pub fn scene_png(
    world: &World,
    project_root: &Path,
    opts: &SceneCaptureOptions,
    panels: &[Panel],
) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
    let (objects, lights) = build_scene_drawables(world, project_root);
    let env = SceneEnvironment {
        show_grid: opts.show_grid,
        spotlight: opts.spotlight,
        ..SceneEnvironment::default()
    };
    drawables_png(&objects, &lights, env, project_root, opts, panels)
}

/// Render prebuilt [`SceneObject`]s and [`SceneLight`]s (e.g., from a live 120 Hz gameplay
/// session) plus optional `.ferrix/hud.ron` UI overlay to PNG bytes offscreen.
///
/// # Errors
/// Returns GPU initialization, rendering, or PNG encoding errors.
#[allow(clippy::cast_precision_loss)]
pub fn drawables_png(
    objects: &[SceneObject],
    lights: &[SceneLight],
    env: SceneEnvironment,
    project_root: &Path,
    opts: &SceneCaptureOptions,
    panels: &[Panel],
) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
    let width = opts.width.clamp(64, 2048);
    let height = opts.height.clamp(64, 2048);

    let instance =
        wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle_from_env());
    let (_, device, queue) = pollster::block_on(ferrix_render::adapter::connect(&instance, None))?;
    let format = TextureFormat::Rgba8UnormSrgb;
    let size = wgpu::Extent3d {
        width,
        height,
        depth_or_array_layers: 1,
    };
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("MCP scene inspection"),
        size,
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
        texture_binding_view_dimension: None,
    });
    let target_view = texture.create_view(&wgpu::TextureViewDescriptor::default());
    let mut renderer = SceneRenderer::new(&device, &queue, format, width, height);

    let aspect = (width as f32 / height as f32).max(0.1);
    let eye = opts.eye;
    let target = if (opts.target - eye).length_squared() < 1e-6 {
        eye + Vec3::NEG_Z
    } else {
        opts.target
    };
    let view = glam::camera::rh::view::look_at_mat4(eye, target, Vec3::Y);
    let vp = glam::camera::rh::proj::directx::perspective(
        opts.fov_deg.clamp(15.0, 120.0).to_radians(),
        aspect,
        0.05,
        120.0,
    ) * view;

    // First encode kicks off background GLB loads; wait briefly until they finish.
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        renderer.encode(
            &mut encoder,
            &queue,
            &target_view,
            objects,
            lights,
            env,
            eye,
            vp,
        );
        queue.submit([encoder.finish()]);
        let _ = device.poll(wgpu::PollType::Poll);
        if !renderer.assets_pending() || Instant::now() >= deadline {
            break;
        }
        std::thread::sleep(Duration::from_millis(8));
    }

    // Re-render final frame + composite project HUD if present and requested.
    let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
    renderer.encode(
        &mut encoder,
        &queue,
        &target_view,
        objects,
        lights,
        env,
        eye,
        vp,
    );

    if opts.include_hud {
        let hud_path = project_root.join(".ferrix/hud.ron");
        if let Ok(src) = std::fs::read_to_string(&hud_path) {
            if let Ok(tree) = UiTree::from_ron(&src) {
                let mut layout = LayoutEngine::new();
                if layout.solve(&tree, width, height, 1.0).is_ok() {
                    let mut ui = UiRenderer::new(&device, format);
                    ui.prepare(&device, &queue, width, height, layout.instances());
                    ui.encode(&mut encoder, &target_view);
                }
            }
        }
    }
    queue.submit([encoder.finish()]);

    readback_png(&device, &queue, &texture, width, height, panels)
}

// Explicit legacy sandbox cube inspection. No readback in the editor or game loop.
pub fn png(model: Mat4, panels: &[Panel]) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
    let instance =
        wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle_from_env());
    let (_, device, queue) = pollster::block_on(ferrix_render::adapter::connect(&instance, None))?;
    let format = TextureFormat::Rgba8UnormSrgb;
    let size = wgpu::Extent3d {
        width: 768,
        height: 512,
        depth_or_array_layers: 1,
    };
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("MCP inspection"),
        size,
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
        texture_binding_view_dimension: None,
    });
    let renderer = ferrix_render::CubeRenderer::new(&device, format, size.width, size.height);
    renderer.draw(
        &device,
        &queue,
        &texture.create_view(&wgpu::TextureViewDescriptor::default()),
        model,
    );
    readback_png(&device, &queue, &texture, 768, 512, panels)
}
