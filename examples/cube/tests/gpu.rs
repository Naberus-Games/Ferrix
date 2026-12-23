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

#[test]
#[ignore = "requires compute and a GPU adapter"]
fn character_pose_and_morph_are_independent() {
    use ferrix_render::character::{CHANNELS, Character, CharacterRenderer, Playback};
    let instance =
        wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle_from_env());
    let (_, device, queue) =
        pollster::block_on(ferrix_render::adapter::connect(&instance, None)).unwrap();
    let format = wgpu::TextureFormat::Rgba8UnormSrgb;
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("Character test"),
        size: wgpu::Extent3d {
            width: 768,
            height: 768,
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
    let mut asset = Character::load(include_bytes!("../assets/courier.glb"), None).unwrap();
    let count = asset.cook_meshlets().unwrap();
    let mut renderer = CharacterRenderer::new(&device, format, 128, 128, asset).unwrap();
    let (ranges, indices) = renderer.meshlets().unwrap();
    let spans = download::<[u32; 2]>(&device, &queue, ranges);
    assert_eq!(spans.len(), count);
    let stream = download::<u32>(&device, &queue, indices);
    let mut end = 0;
    for [first, len] in spans {
        assert_eq!(first, end);
        end += len;
        assert!(len <= 124 * 3 && len % 3 == 0);
        assert!(
            stream[first as usize..end as usize]
                .iter()
                .collect::<std::collections::BTreeSet<_>>()
                .len()
                <= 64
        );
    }
    assert_eq!(end as usize, stream.len());
    renderer.resize(&device, 768, 768);
    assert_eq!(renderer.channels(), 52);
    let mut render = |blend, smile| {
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        let mut face = [0.; CHANNELS];
        face[28..30].fill(smile);
        renderer.encode(
            &mut encoder,
            &queue,
            &view,
            &Playback {
                seconds: 0.25,
                blend,
                face,
            },
            None,
        );
        queue.submit([encoder.finish()]);
        read(&device, &queue, &texture, 4)
    };
    let neutral = render(0., 0.);
    let changed = |pixels: Vec<u8>| {
        neutral
            .chunks_exact(4)
            .zip(pixels.chunks_exact(4))
            .filter(|(a, b)| a != b)
            .count()
    };
    let smile = render(0., 1.);
    assert!((50..3000).contains(&changed(smile)));
    assert!(changed(render(1., 0.)) > 5000);
    assert_eq!(changed(render(0., 0.)), 0);
}

fn download<T: bytemuck::Pod>(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    source: &wgpu::Buffer,
) -> Vec<T> {
    let buffer = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("BVH validation"),
        size: source.size(),
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
    encoder.copy_buffer_to_buffer(source, 0, &buffer, 0, source.size());
    queue.submit([encoder.finish()]);
    buffer.map_async(wgpu::MapMode::Read, .., |result| result.unwrap());
    device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
    bytemuck::cast_slice(&buffer.slice(..).get_mapped_range().unwrap()).to_vec()
}

#[test]
#[ignore = "requires compute and a GPU adapter"]
fn refit_tracks_skinned_triangles_in_place() {
    use ferrix_render::character::{CHANNELS, Character, CharacterRenderer, Node, Playback};
    let instance =
        wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle_from_env());
    let (_, device, queue) =
        pollster::block_on(ferrix_render::adapter::connect(&instance, None)).unwrap();
    let format = wgpu::TextureFormat::Rgba8UnormSrgb;
    let asset = Character::load(include_bytes!("../assets/courier.glb"), None).unwrap();
    let mut renderer = CharacterRenderer::new_with_refit(&device, format, 64, 64, asset).unwrap();
    let storage = renderer.hierarchy().unwrap().nodes.clone();
    let smile = renderer
        .morph_names()
        .iter()
        .position(|s| s == "mouthSmileRight")
        .unwrap();
    let mut pose = |blend, weight, width| {
        renderer.resize(&device, width, 64);
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("Refit test"),
            size: wgpu::Extent3d {
                width,
                height: 64,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
            texture_binding_view_dimension: None,
        });
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        let mut face = [0.; CHANNELS];
        face[smile] = weight;
        renderer.encode(
            &mut encoder,
            &queue,
            &texture.create_view(&wgpu::TextureViewDescriptor::default()),
            &Playback {
                seconds: 0.25,
                blend,
                face,
            },
            None,
        );
        queue.submit([encoder.finish()]);
        let tree = renderer.hierarchy().unwrap();
        assert_eq!(&storage, tree.nodes);
        let nodes = download::<Node>(&device, &queue, tree.nodes);
        let indices = download::<u32>(&device, &queue, tree.indices);
        let vertices = download::<[f32; 12]>(&device, &queue, tree.vertices);
        assert_eq!(tree.root as usize + 1, nodes.len());
        for (id, node) in nodes.iter().enumerate() {
            let mut lo = Vec3::splat(f32::INFINITY);
            let mut hi = -lo;
            let range = node.first as usize..(node.first + node.count) as usize;
            if id < tree.leaves as usize {
                for &v in &indices[range.start * 3..range.end * 3] {
                    let p = Vec3::from_slice(&vertices[v as usize]);
                    lo = lo.min(p);
                    hi = hi.max(p);
                }
            } else {
                assert!(range.end <= id);
                for child in &nodes[range] {
                    lo = lo.min(child.lo.into());
                    hi = hi.max(child.hi.into());
                }
            }
            assert_eq!(lo, Vec3::from_array(node.lo));
            assert_eq!(hi, Vec3::from_array(node.hi));
        }
        bytemuck::cast_slice::<_, u8>(&nodes).to_vec()
    };
    let idle = pose(0., 0., 64);
    assert_ne!(idle, pose(0., 1., 64));
    assert_ne!(idle, pose(1., 0., 64));
    assert_eq!(idle, pose(0., 0., 128));
}

#[test]
#[ignore = "requires compute and a GPU adapter"]
fn portrait_materials() {
    use ferrix_render::character::{CHANNELS, Character, CharacterRenderer, Materials, Playback};
    let instance =
        wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle_from_env());
    let (_, device, queue) =
        pollster::block_on(ferrix_render::adapter::connect(&instance, None)).unwrap();
    let format = wgpu::TextureFormat::Rgba8UnormSrgb;
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("Character test"),
        size: wgpu::Extent3d {
            width: 768,
            height: 768,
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

    let asset = Character::portrait(include_bytes!("../assets/iris.glb")).unwrap();
    let mut renderer = CharacterRenderer::new_with_refit(&device, format, 64, 64, asset).unwrap();
    renderer.resize(&device, 768, 768);
    let mut render = |materials: Materials| {
        renderer.materials = materials;
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        renderer.encode(
            &mut encoder,
            &queue,
            &view,
            &Playback {
                seconds: 0.,
                blend: 0.,
                face: [0.; CHANNELS],
            },
            None,
        );
        queue.submit([encoder.finish()]);
        read(&device, &queue, &texture, 4)
    };
    let normal = Materials::default();
    let first = render(normal);

    for (settings, x, y) in [
        (
            Materials {
                pupil: 0.7,
                ..normal
            },
            380,
            93,
        ),
        (
            Materials {
                diffusion: 0.,
                ..normal
            },
            295,
            292,
        ),
        (
            Materials {
                sheen: 0.,
                ..normal
            },
            362,
            215,
        ),
    ] {
        let next = render(settings);
        let changed = first
            .chunks_exact(4)
            .zip(next.chunks_exact(4))
            .filter(|(a, b)| a != b)
            .count();
        assert!(
            (100..150_000).contains(&changed),
            "unexpected affected area: {changed}"
        );
        // Each control must leave a patch of a different material intact.
        for row in y..y + 8 {
            let offset: usize = (row * 768 + x) * 4;
            assert_eq!(&first[offset..offset + 32], &next[offset..offset + 32]);
        }
    }
    assert_eq!(first, render(normal));
}

#[test]
#[ignore = "requires a GPU adapter"]
fn viewport_shader_replacement_and_recovery() {
    use ferrix_render::CubeProgram;
    let instance =
        wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle_from_env());
    let (_, device, queue) =
        pollster::block_on(ferrix_render::adapter::connect(&instance, None)).unwrap();
    let format = wgpu::TextureFormat::Bgra8UnormSrgb;
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("Reload test"),
        size: wgpu::Extent3d {
            width: 256,
            height: 256,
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
    let draw = |renderer: &CubeRenderer| {
        renderer.draw(&device, &queue, &view, Mat4::from_translation(Vec3::Y));
        read(&device, &queue, &texture, 4)
    };
    let mut renderer = CubeRenderer::new(&device, format, 256, 256);
    let original = draw(&renderer);
    let source = include_str!("../../../crates/ferrix_render/src/cube.wgsl").replace(
        "shade(v.world, v.local, v.face == 6u, scene.model)",
        "vec4f(1,0,0,1)",
    );
    let compile =
        |source: Option<&str>| pollster::block_on(CubeProgram::compile(&device, format, source));
    renderer.install(compile(Some(&source)).unwrap());
    renderer.resize(&device, 128, 128);
    renderer.resize(&device, 256, 256);
    let red = draw(&renderer);
    let center = (128 * 256 + 128) * 4;
    assert_eq!(&red[center..center + 4], &[0, 0, 255, 255]);
    assert_ne!(red, original);
    for invalid in [
        "bad wgsl".to_string(),
        source.replace("@binding(0)", "@binding(1)"),
    ] {
        assert!(compile(Some(&invalid)).is_err());
        assert_eq!(draw(&renderer), red);
    }
    renderer.install(compile(None).unwrap());
    assert_eq!(draw(&renderer), original);
}

fn sample_post_upscale_ui() -> ferrix_ui::UiTree {
    use ferrix_ui::{Dim, Direction, Edges, LayoutStyle, PaintStyle, Position, UiNode, UiTree};
    UiTree::new(
        UiNode::new("root")
            .with_layout(LayoutStyle {
                direction: Direction::Column,
                width: Dim::Percent(100.0),
                height: Dim::Percent(100.0),
                padding: Edges::all(16.0),
                ..LayoutStyle::default()
            })
            .with_children(vec![
                UiNode::new("label")
                    .with_widget(ferrix_ui::Widget::Label("LL".into()))
                    .with_layout(LayoutStyle {
                        position: Position::Absolute,
                        inset: Edges {
                            left: Some(128.),
                            top: Some(16.),
                            ..Edges::default()
                        },
                        width: Dim::Px(64.),
                        height: Dim::Px(32.),
                        ..LayoutStyle::default()
                    })
                    .with_style(PaintStyle {
                        fill: Some([0., 0., 0., 1.]),
                        ..PaintStyle::default()
                    }),
                UiNode::new("panel")
                    .with_layout(LayoutStyle {
                        width: Dim::Px(80.0),
                        height: Dim::Px(40.0),
                        clip: true,
                        ..LayoutStyle::default()
                    })
                    .with_style(PaintStyle {
                        fill: Some([0.0, 0.0, 1.0, 1.0]),
                        border_color: Some([0.0, 1.0, 0.0, 1.0]),
                        border_width: 2.0,
                        radius: 0.0,
                        opacity: 1.0,
                    })
                    .with_children(vec![
                        UiNode::new("overflow")
                            .with_layout(LayoutStyle {
                                position: Position::Absolute,
                                width: Dim::Px(140.0),
                                height: Dim::Px(10.0),
                                inset: Edges {
                                    left: Some(4.0),
                                    top: Some(15.0),
                                    right: None,
                                    bottom: None,
                                },
                                ..LayoutStyle::default()
                            })
                            .with_style(PaintStyle {
                                fill: Some([1.0, 0.0, 0.0, 1.0]),
                                ..PaintStyle::default()
                            }),
                    ]),
            ]),
    )
}

#[test]
#[ignore = "requires a GPU adapter"]
fn ui_renders_crisp_post_upscale_at_native_resolution() {
    use ferrix_render::upscale::{
        Backend, Spatial, UpscalerBackend, UpscalerConfig, UpscalerInputs,
    };
    use ferrix_ui::{LayoutEngine, UiRenderer};

    const WIDTH: u32 = 384;
    const HEIGHT: u32 = 256;
    let instance =
        wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle_from_env());
    let (_, device, queue) =
        pollster::block_on(ferrix_render::adapter::connect(&instance, None)).unwrap();
    let format = wgpu::TextureFormat::Rgba8UnormSrgb;
    let output = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("UI post-upscale test"),
        size: wgpu::Extent3d {
            width: WIDTH,
            height: HEIGHT,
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
    let view = output.create_view(&wgpu::TextureViewDescriptor::default());

    let mut scaler = Spatial::new(
        &device,
        UpscalerConfig::quality([WIDTH, HEIGHT], format),
        Backend::Cubic,
    )
    .unwrap();
    let [in_w, in_h] = scaler.config().input;
    assert!(in_w < WIDTH && in_h < HEIGHT);
    let cube = CubeRenderer::new(&device, format, in_w, in_h);

    let tree = sample_post_upscale_ui();
    let mut engine = LayoutEngine::new();
    engine.solve(&tree, WIDTH, HEIGHT, 1.0).unwrap();
    let mut ui = UiRenderer::new(&device, format);
    ui.prepare(&device, &queue, WIDTH, HEIGHT, engine.instances());

    let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
    cube.encode_with_camera(
        &mut encoder,
        &queue,
        scaler.color(),
        Mat4::from_translation(Vec3::Y),
        ferrix_render::camera(384.0 / 256.0),
    );
    scaler
        .evaluate(
            &mut encoder,
            UpscalerInputs {
                output: &view,
                temporal: None,
            },
        )
        .unwrap();
    ui.encode(&mut encoder, &view);
    queue.submit([encoder.finish()]);

    let pixels = read(&device, &queue, &output, 4);
    let px = |x: u32, y: u32| -> [u8; 4] {
        let i = ((y * WIDTH + x) * 4) as usize;
        [pixels[i], pixels[i + 1], pixels[i + 2], pixels[i + 3]]
    };

    let ink = (128..192)
        .flat_map(|x| (16..48).map(move |y| px(x, y)[0]))
        .filter(|v| *v > 180)
        .count();
    assert!((30..180).contains(&ink), "unexpected glyph coverage {ink}");
    // The feet of both Ls should be below their stems (top-down atlas).
    let row_ink = |y| (128..192).filter(|&x| px(x, y)[0] > 128).count();
    assert!(row_ink(37) > row_ink(28));
    assert_eq!(px(130, 20), [0, 0, 0, 255]);
    // Panel occupies x: 16..96, y: 16..56.
    // Top border pixel (1px inside top edge) must be pure green (crisp native resolution).
    assert_eq!(px(50, 17), [0, 255, 0, 255]);
    // Interior fill pixel above the red bar must be pure blue.
    assert_eq!(px(50, 24), [0, 0, 255, 255]);
    // Red bar inside panel must be pure red.
    assert_eq!(px(50, 35), [255, 0, 0, 255]);
    // Red bar extends past panel right edge (x=96), so x=110 must be clipped (not red).
    assert!(
        px(110, 35)[0] < 64,
        "clipped pixel leaked red: {:?}",
        px(110, 35)
    );
}

#[test]
#[ignore = "requires a GPU adapter"]
#[allow(clippy::too_many_lines)]
fn scene_glb_and_shadow_receivers() {
    use ferrix_render::scene::{
        PrimitiveShape, SceneEnvironment, SceneLight, SceneObject, SceneRenderer, SceneSpotlight,
    };
    let instance =
        wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle_from_env());
    let (_, device, queue) =
        pollster::block_on(ferrix_render::adapter::connect(&instance, None)).unwrap();
    let format = wgpu::TextureFormat::Rgba8UnormSrgb;
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("Shadow receiver"),
        size: wgpu::Extent3d {
            width: 128,
            height: 128,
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
    let mut renderer = SceneRenderer::new(&device, &queue, format, 64, 64);
    renderer.resize(&device, 128, 128);
    let eye = Vec3::Y * 6.;
    // Top-down camera, looking at the receiver. The blocker never covers the center pixel.
    let vp = Mat4::from_cols_array(&[
        0.5, 0., 0., 0., 0., 0., -0.1, 0., 0., -0.5, 0., 0., 0., 0., 0.6, 1.,
    ]);
    let mut pixel = |objects: &[SceneObject], lights: &[SceneLight], env| {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            let mut encoder =
                device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
            renderer.encode(&mut encoder, &queue, &view, objects, lights, env, eye, vp);
            queue.submit([encoder.finish()]);
            if !renderer.assets_pending() {
                break;
            }
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        let bytes = read(&device, &queue, &texture, 4);
        let i = (64 * 128 + 64) * 4;
        [bytes[i], bytes[i + 1], bytes[i + 2]]
    };
    let floor = SceneObject {
        mesh: None,
        material: None,
        model: Mat4::from_scale(Vec3::splat(4.)),
        color: [1.; 3],
        roughness: 1.,
        emissive: 0.,
        shape: PrimitiveShape::Plane,
        selected: false,
    };
    let direction = Vec3::new(-0.4, 0.85, 0.55).normalize();
    let blocker = SceneObject {
        model: Mat4::from_translation(direction * 1.8),
        shape: PrimitiveShape::Box,
        ..floor.clone()
    };
    let objects = [floor, blocker];
    let sun = SceneEnvironment {
        show_grid: false,
        ambient_color: [0.; 3],
        fog_density: 0.,
        ..SceneEnvironment::default()
    };
    let dark = SceneEnvironment {
        sun_intensity: 0.,
        ..sun
    };
    let point = SceneLight {
        position: (direction * 4.).to_array(),
        intensity: 12.,
        range: 12.,
        color: [1.; 3],
    };
    let spot = SceneSpotlight {
        position: point.position,
        direction: (-direction).to_array(),
        color: point.color,
        intensity: point.intensity,
        range: point.range,
        inner_cos: 0.95,
        outer_cos: 0.7,
    };
    for (env, lights) in [
        (sun, &[][..]),
        (dark, std::slice::from_ref(&point)),
        (
            SceneEnvironment {
                spotlight: Some(spot),
                ..dark
            },
            &[],
        ),
    ] {
        let lit = pixel(&objects[..1], lights, env);
        let shadow = pixel(&objects, lights, env);
        assert!(
            lit[0] > shadow[0].saturating_add(60),
            "{env:?} {lit:?} {shadow:?}"
        );
        assert_eq!(shadow, pixel(&objects, lights, env));
        assert_eq!(lit, pixel(&objects[..1], lights, env));
    }
    let triangle = SceneObject {
        mesh: Some(std::sync::Arc::new(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/pbr_triangle.glb"),
        )),
        model: Mat4::IDENTITY,
        ..objects[0].clone()
    };
    let rgb = pixel(&[triangle], &[], sun);
    assert!(rgb[0] > 100 && rgb[1] < 70 && rgb[2] < 70, "{rgb:?}");
}
