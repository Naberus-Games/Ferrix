use crate::state::Panel;
use ferrix_core::prelude::Mat4;
use wgpu::{BufferUsages, TextureFormat};

fn composite(pixels: &mut [u8], panels: &[Panel], left: usize, top: usize) {
    for p in panels {
        let [x, y, w, h] = p.rect.map(usize::from);
        let x = left + x;
        let y = top + y;
        for row in y..y + h {
            let start = (row * 768 + x) * 4;
            for pixel in pixels[start..start + w * 4].chunks_exact_mut(4) {
                pixel[..3].copy_from_slice(&p.rgb);
            }
        }
        composite(pixels, &p.children, x, y);
    }
}

// Explicit inspection only. No readback in the editor or game loop.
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
    let buffer = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("Inspection readback"),
        size: 768 * 512 * 4,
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
                bytes_per_row: Some(768 * 4),
                rows_per_image: None,
            },
        },
        size,
    );
    queue.submit([encoder.finish()]);
    let (send, recv) = std::sync::mpsc::channel();
    buffer.map_async(wgpu::MapMode::Read, .., move |r| {
        let _ = send.send(r);
    });
    device.poll(wgpu::PollType::wait_indefinitely())?;
    recv.recv()??;
    let mut pixels = buffer.slice(..).get_mapped_range()?.to_vec();
    buffer.unmap();
    composite(&mut pixels, panels, 0, 0);
    let mut bytes = Vec::new();
    let mut encoder = png::Encoder::new(&mut bytes, 768, 512);
    encoder.set_color(png::ColorType::Rgba);
    let mut writer = encoder.write_header()?;
    writer.write_image_data(&pixels)?;
    writer.finish()?;
    Ok(bytes)
}
