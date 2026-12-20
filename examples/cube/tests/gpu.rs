//! Opt-in GPU readback test. The interactive demo never reads back its frames.
use ferrix_core::prelude::{Mat4, Vec3};
use ferrix_render::CubeRenderer;

#[test]
#[ignore = "requires a GPU adapter"]
fn rotating_cube_changes_pixels() {
    const WIDTH: u32 = 768;
    const HEIGHT: u32 = 512;
    let instance =
        wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle_from_env());
    let (_, device, queue) =
        pollster::block_on(ferrix_render::adapter::connect(&instance, None)).unwrap();
    let format = wgpu::TextureFormat::Rgba8UnormSrgb;
    let size = wgpu::Extent3d {
        width: WIDTH,
        height: HEIGHT,
        depth_or_array_layers: 1,
    };
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("Test frame"),
        size,
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
        texture_binding_view_dimension: None,
    });
    let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
    let renderer = CubeRenderer::new(&device, format, WIDTH, HEIGHT);
    let render = |angle| {
        renderer.draw(
            &device,
            &queue,
            &view,
            Mat4::from_translation(Vec3::Y) * Mat4::from_rotation_y(angle),
        );
        read(&device, &queue, &texture, 4)
    };
    let first = render(0.0);
    let second = render(0.6);
    let center = ((HEIGHT / 2 * WIDTH + WIDTH / 2) * 4) as usize;
    assert!(first[center + 2] > 130);
    let changed = first
        .chunks_exact(4)
        .zip(second.chunks_exact(4))
        .filter(|(a, b)| a != b)
        .count();
    assert!(changed > 5000, "only {changed} pixels changed");

    if device.limits().max_storage_buffers_per_shader_stage < 3 {
        return;
    }
    let mut visibility =
        ferrix_render::visibility::VisibilityRenderer::new(&device, format, 128, 128).unwrap();
    visibility.resize(&device, WIDTH, HEIGHT);
    for (angle, reference) in [(0.0, first), (0.6, second)] {
        visibility.draw(
            &device,
            &queue,
            &view,
            Mat4::from_translation(Vec3::Y) * Mat4::from_rotation_y(angle),
        );
        let resolved = read(&device, &queue, &texture, 4);
        assert!(resolved[center + 2] > 130);
        let different = resolved
            .chunks_exact(4)
            .zip(reference.chunks_exact(4))
            .filter(|(a, b)| a.iter().zip(*b).any(|(x, y)| x.abs_diff(*y) > 8))
            .count();
        assert!(
            different < (WIDTH * HEIGHT / 50) as usize,
            "{different} pixels diverged"
        );
        let ids = read(&device, &queue, visibility.ids(), 8);
        let decode = |pixel: &[u8]| {
            ferrix_render::visibility::decode([
                u32::from_le_bytes(pixel[..4].try_into().unwrap()),
                u32::from_le_bytes(pixel[4..8].try_into().unwrap()),
            ])
        };
        assert!(matches!(
            decode(&ids[center * 2..]),
            Some((0, 0, 0..=11, 0))
        ));
        assert!(
            ids.chunks_exact(8)
                .any(|p| matches!(decode(p), Some((1, 1, 0..=1, 1))))
        );
    }

    visibility.draw_with_camera(
        &device,
        &queue,
        &view,
        Mat4::IDENTITY,
        Mat4::from_translation(Vec3::X * 100.0),
    );
    let empty = read(&device, &queue, visibility.ids(), 8);
    assert!(
        empty
            .chunks_exact(8)
            .all(|id| id == [0, 0, 0, 0, 0, 0, 255, 0])
    );
}

fn read(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    source: &wgpu::Texture,
    stride: u32,
) -> Vec<u8> {
    let size = source.size();
    let buffer = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("Readback"),
        size: u64::from(size.width * size.height * stride),
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
    encoder.copy_texture_to_buffer(
        source.as_image_copy(),
        wgpu::TexelCopyBufferInfo {
            buffer: &buffer,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(size.width * stride),
                rows_per_image: None,
            },
        },
        size,
    );
    queue.submit([encoder.finish()]);
    buffer.map_async(wgpu::MapMode::Read, .., |result| result.unwrap());
    device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
    let pixels = buffer.slice(..).get_mapped_range().unwrap().to_vec();
    buffer.unmap();
    pixels
}

#[test]
#[ignore = "requires fragment storage on a GPU"]
fn analytic_gi_reuses_and_resets_history() {
    use ferrix_render::visibility::VisibilityRenderer;
    let instance =
        wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle_from_env());
    let (_, device, queue) =
        pollster::block_on(ferrix_render::adapter::connect(&instance, None)).unwrap();
    let format = wgpu::TextureFormat::Rgba8UnormSrgb;
    let (width, height) = (512, 384);
    let Some(mut gi) = VisibilityRenderer::new_gi(&device, &queue, format, width, height) else {
        eprintln!("Skipping GI on downlevel device");
        return;
    };
    assert!(!gi.uses_ray_queries());
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("Ground lighting"),
        size: wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
        texture_binding_view_dimension: None,
    });
    let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
    let model = Mat4::from_translation(Vec3::Y);
    let render = |renderer: &VisibilityRenderer| {
        renderer.draw(&device, &queue, &view, model);
        read(&device, &queue, &texture, 4)
    };
    let reference = render(&VisibilityRenderer::new(&device, format, width, height).unwrap());
    let first = render(&gi);
    let reused = render(&gi);
    let ids = read(&device, &queue, gi.ids(), 8);
    let mut shadows = 0;
    let mut bounce = 0;
    for ((before, after), id) in reference
        .chunks_exact(4)
        .zip(first.chunks_exact(4))
        .zip(ids.chunks_exact(8))
    {
        if id[7] == 1 {
            shadows += usize::from(before[2].saturating_sub(after[2]) > 12);
            bounce += usize::from(after[2].saturating_sub(before[2]) > 12);
        } else {
            assert_eq!(before, after);
        }
    }
    assert!(
        shadows > 100 && bounce > 100,
        "{shadows} darker, {bounce} brighter"
    );
    gi.resize(&device, width, height);
    assert_eq!(first, render(&gi));
    gi.resize(&device, width, height);
    // Same second-frame random sequence, but no eligible previous receivers.
    gi.draw_with_camera(
        &device,
        &queue,
        &view,
        model,
        Mat4::from_translation(Vec3::X * 100.),
    );
    let cold = render(&gi);
    assert!(cold.iter().zip(reused).filter(|(a, b)| **a != *b).count() > 1000);
}

#[test]
#[ignore = "requires a GPU adapter"]
fn spatial_reconstruction_preserves_orientation_and_rebinds() {
    use ferrix_render::upscale::{
        self, Backend, Spatial, UpscalerBackend, UpscalerConfig, UpscalerInputs,
    };
    let instance =
        wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle_from_env());
    let (_, device, queue) =
        pollster::block_on(ferrix_render::adapter::connect(&instance, None)).unwrap();
    let format = wgpu::TextureFormat::Rgba8UnormSrgb;
    let config = UpscalerConfig::quality([512, 384], format);
    let mut cubic = upscale::select(&device, config, |_| None).unwrap();
    assert_eq!(cubic.backend(), Backend::Cubic);
    let mut linear = Spatial::new(&device, config, Backend::Linear).unwrap();
    for scaler in [cubic.as_mut(), &mut linear as &mut dyn UpscalerBackend] {
        let mut invalid = config;
        invalid.input[0] = 0;
        assert!(scaler.initialize(&device, invalid).is_err());
        assert_eq!(scaler.config(), config);
        for [width, height] in [[512, 384], [256, 511]] {
            let next = UpscalerConfig::quality([width, height], format);
            scaler.initialize(&device, next).unwrap();
            let [w, h] = next.input;
            assert_eq!(scaler.color().texture().width(), w);
            assert_eq!(scaler.color().texture().height(), h);
            let output = device.create_texture(&wgpu::TextureDescriptor {
                label: Some("Reconstruction test"),
                size: wgpu::Extent3d {
                    width,
                    height,
                    depth_or_array_layers: 1,
                },
                format,
                dimension: wgpu::TextureDimension::D2,
                mip_level_count: 1,
                sample_count: 1,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
                view_formats: &[],
                texture_binding_view_dimension: None,
            });
            let target = output.create_view(&wgpu::TextureViewDescriptor::default());
            let renderer = CubeRenderer::new(&device, format, w, h);
            let mut encoder =
                device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
            #[allow(clippy::cast_precision_loss)]
            let vp = ferrix_render::camera(width as f32 / height as f32);
            renderer.encode_with_camera(
                &mut encoder,
                &queue,
                scaler.color(),
                Mat4::from_translation(Vec3::Y),
                vp,
            );
            scaler
                .evaluate(
                    &mut encoder,
                    UpscalerInputs {
                        output: &target,
                        temporal: None,
                    },
                )
                .unwrap();
            queue.submit([encoder.finish()]);
            let pixels = read(&device, &queue, &output, 4);
            let blue = |y: u32| pixels[((y * width + width / 2) * 4 + 2) as usize];
            assert!(blue(height / 2) > 130);
            assert!(pixels.chunks_exact(4).all(|p| p[3] == 255));
            CubeRenderer::new(&device, format, width, height).draw(
                &device,
                &queue,
                &target,
                Mat4::from_translation(Vec3::Y),
            );
            let reference = read(&device, &queue, &output, 4);
            let errors = pixels
                .chunks_exact(4)
                .zip(reference.chunks_exact(4))
                .filter(|(a, b)| a.iter().zip(*b).any(|(x, y)| x.abs_diff(*y) > 20))
                .count();
            assert!(
                errors < pixels.len() / 100,
                "{errors} pixels differ from native"
            );
        }
    }
}

#[test]
#[ignore = "requires a GPU with visibility support"]
fn temporal_motion_history_and_cut() {
    use ferrix_render::upscale::{Temporal, UpscalerBackend, UpscalerConfig, UpscalerInputs};
    use ferrix_render::visibility::VisibilityRenderer;
    let instance =
        wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle_from_env());
    let (_, device, queue) =
        pollster::block_on(ferrix_render::adapter::connect(&instance, None)).unwrap();
    let format = wgpu::TextureFormat::Rgba8UnormSrgb;
    let config = UpscalerConfig::quality([384, 288], format);
    let [w, h] = config.input;
    let Some(renderer) = VisibilityRenderer::new_temporal(&device, None, format, w, h) else {
        return;
    };
    let mut scaler = Temporal::new(&device, &queue, config).unwrap();
    let output = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("Temporal test"),
        size: wgpu::Extent3d {
            width: 384,
            height: 288,
            depth_or_array_layers: 1,
        },
        format,
        dimension: wgpu::TextureDimension::D2,
        mip_level_count: 1,
        sample_count: 1,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
        texture_binding_view_dimension: None,
    });
    let view = output.create_view(&wgpu::TextureViewDescriptor::default());
    let mut render = |offset: f32, reset: bool| {
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        renderer.encode_with_camera(
            &mut encoder,
            &queue,
            scaler.color(),
            Mat4::from_translation(Vec3::new(offset, 1., 0.)),
            ferrix_render::camera(4. / 3.),
        );
        let inputs = renderer.temporal_inputs().unwrap();
        assert_eq!(inputs.reset, reset);
        scaler
            .evaluate(
                &mut encoder,
                UpscalerInputs {
                    output: &view,
                    temporal: Some(inputs),
                },
            )
            .unwrap();
        queue.submit([encoder.finish()]);
    };
    render(0., true);
    let first = read(&device, &queue, &output, 4);
    assert!(first[(144 * 384 + 192) * 4 + 2] > 130);
    for _ in 0..8 {
        render(0., false);
    }
    let accumulated = read(&device, &queue, &output, 4);
    assert!(
        first
            .iter()
            .zip(&accumulated)
            .filter(|(a, b)| a != b)
            .count()
            > 100
    );
    let motion = || {
        let data = read(
            &device,
            &queue,
            renderer.temporal_inputs().unwrap().motion.texture(),
            8,
        );
        let center = ((h / 2 * w + w / 2) * 8) as usize;
        u16::from_le_bytes([data[center], data[center + 1]])
    };
    // FP16: stationary jitter cancels below 0.01 px. A rightward move
    // should produce a negative current-to-previous displacement > 1 px.
    assert!(motion() & 0x7fff < 0x211f);
    render(0.1, false);
    assert!((0xbc00..0xfc00).contains(&motion()));
    renderer.reset_motion();
    assert!(renderer.temporal_inputs().is_none());
    render(0., true);
    assert_eq!(first, read(&device, &queue, &output, 4));
}
