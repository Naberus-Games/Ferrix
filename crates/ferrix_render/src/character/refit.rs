//! Fixed topology, bottom-up four-way BVH. Only bounds change per pose.
use super::Character;
use bytemuck::{Pod, Zeroable};
use glam::Vec3;
use wgpu::{Buffer, BufferUsages as Usage, Device, util::DeviceExt};

const LEAF: u32 = 8;
const FANOUT: u32 = 4;

/// GPU layout. Below the leaf count, first/count address triangles in the
/// spatially ordered index buffer. Otherwise they address child nodes.
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable, Debug)]
pub struct Node {
    pub lo: [f32; 3],
    pub first: u32,
    pub hi: [f32; 3],
    pub count: u32,
}

/// Borrowed storage bindings for software traversal after encoding a pose.
/// Positions are the first float4 in each 48-byte skinned vertex.
pub struct Hierarchy<'a> {
    pub nodes: &'a Buffer,
    pub indices: &'a Buffer,
    pub vertices: &'a Buffer,
    pub root: u32,
    pub leaves: u32,
}

struct Triangle {
    center: Vec3,
    indices: [u32; 3],
}

// Split at leaf boundaries so every subtree remains contiguous.
fn partition(tris: &mut [Triangle]) {
    let leaves = tris.len().div_ceil(LEAF as usize);
    if leaves <= 1 {
        return;
    }
    let (mut lo, mut hi) = (tris[0].center, tris[0].center);
    for t in &tris[1..] {
        lo = lo.min(t.center);
        hi = hi.max(t.center);
    }
    let axis = (hi - lo).max_position();
    let mid = leaves.next_power_of_two() / 2 * LEAF as usize;
    tris.select_nth_unstable_by(mid, |a, b| a.center[axis].total_cmp(&b.center[axis]));
    let (left, right) = tris.split_at_mut(mid);
    partition(left);
    partition(right);
}

fn topology(triangles: u32) -> (Vec<Node>, Vec<[u32; 4]>) {
    let mut nodes = Vec::new();
    let mut levels = Vec::new();
    let (mut base, mut items, mut width) = (0, triangles, LEAF);
    loop {
        let start = base;
        let count = items.div_ceil(width);
        levels.push([start, count, 0, 0]);
        let child = if start == 0 { 0 } else { start - items };
        for i in 0..count {
            nodes.push(Node {
                first: child + i * width,
                count: width.min(items - i * width),
                ..Node::zeroed()
            });
        }
        if count == 1 {
            break;
        }
        base += count;
        items = count;
        width = FANOUT;
    }
    (nodes, levels)
}

pub(super) struct Refit {
    pipeline: wgpu::ComputePipeline,
    levels: Vec<(wgpu::BindGroup, u32)>,
    nodes: Buffer,
    indices: Buffer,
    root: u32,
    leaves: u32,
}

impl Refit {
    pub fn new(
        device: &Device,
        asset: &Character,
        vertices: &Buffer,
    ) -> Result<Self, &'static str> {
        let limits = device.limits();
        let count = u32::try_from(asset.indices.len() / 3).map_err(|_| "too many triangles")?;
        if u64::from(count) * 12 > limits.max_storage_buffer_binding_size
            || count.div_ceil(LEAF).div_ceil(64) > limits.max_compute_workgroups_per_dimension
        {
            return Err("character exceeds refit limits");
        }
        let mut tris: Vec<_> = asset
            .indices
            .chunks_exact(3)
            .map(|t| {
                let indices = [t[0], t[1], t[2]];
                let center = indices
                    .iter()
                    .map(|&i| Vec3::from_slice(&asset.vertices[i as usize].position))
                    .sum::<Vec3>()
                    / 3.;
                Triangle { center, indices }
            })
            .collect();
        partition(&mut tris);
        let sorted: Vec<_> = tris.iter().map(|t| t.indices).collect();
        let (tree, ranges) = topology(count);
        let upload = |label, contents: &[u8], usage| {
            device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some(label),
                contents,
                usage,
            })
        };
        let indices = upload(
            "BVH triangles",
            bytemuck::cast_slice(&sorted),
            Usage::STORAGE | Usage::COPY_SRC,
        );
        let nodes = upload(
            "BLAS bounds",
            bytemuck::cast_slice(&tree),
            Usage::STORAGE | Usage::COPY_SRC,
        );
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("BLAS refit"),
            source: wgpu::ShaderSource::Wgsl(include_str!("refit.wgsl").into()),
        });
        let pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("BLAS refit"),
            layout: None,
            module: &shader,
            entry_point: Some("refit"),
            compilation_options: wgpu::PipelineCompilationOptions::default(),
            cache: None,
        });
        let layout = pipeline.get_bind_group_layout(0);
        // A 64-lane group owns 64 adjacent nodes and all three tiers of
        // their four-way parents. Only the next tier crosses group boundaries.
        let levels = ranges
            .chunks(4)
            .map(|batch| {
                let [base, count, _, _] = batch[0];
                let range = [
                    base,
                    count,
                    u32::try_from(batch.len()).expect("four levels"),
                    0,
                ];
                let level = upload("BVH levels", bytemuck::bytes_of(&range), Usage::UNIFORM);
                let entries =
                    [(0, vertices), (1, &indices), (2, &nodes), (3, &level)].map(|(binding, b)| {
                        wgpu::BindGroupEntry {
                            binding,
                            resource: b.as_entire_binding(),
                        }
                    });
                let group = device.create_bind_group(&wgpu::BindGroupDescriptor {
                    label: Some("Refit level"),
                    layout: &layout,
                    entries: &entries,
                });
                (group, range[1].div_ceil(64))
            })
            .collect();
        Ok(Self {
            pipeline,
            levels,
            nodes,
            indices,
            root: ranges[ranges.len() - 1][0],
            leaves: ranges[0][1],
        })
    }

    pub fn hierarchy<'a>(&'a self, vertices: &'a Buffer) -> Hierarchy<'a> {
        Hierarchy {
            nodes: &self.nodes,
            indices: &self.indices,
            vertices,
            root: self.root,
            leaves: self.leaves,
        }
    }

    pub fn encode(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        timestamp_writes: Option<wgpu::ComputePassTimestampWrites<'_>>,
    ) {
        let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
            label: Some("Refit BLAS"),
            timestamp_writes,
        });
        pass.set_pipeline(&self.pipeline);
        // Dispatch boundaries synchronize writes across workgroups.
        for (group, x) in &self.levels {
            pass.set_bind_group(0, group, &[]);
            pass.dispatch_workgroups(*x, 1, 1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_level_exactly_covers_children() {
        assert_eq!(size_of::<Node>(), 32);
        for n in [1, 8, 9, 32, 33, 127, 128, 129, 13760] {
            let (nodes, ranges) = topology(n);
            let mut children = 0..n;
            for [base, len, _, _] in ranges {
                let mut next = children.start;
                for i in base..base + len {
                    let node = nodes[i as usize];
                    assert_eq!(node.first, next);
                    assert!((1..=if base == 0 { LEAF } else { FANOUT }).contains(&node.count));
                    next += node.count;
                }
                assert_eq!(next, children.end);
                children = base..base + len;
            }
            assert_eq!(children.len(), 1);
            assert_eq!(children.end as usize, nodes.len());
        }
    }

    #[test]
    fn spatial_order_preserves_winding_and_coincident_triangles() {
        let mut tris: Vec<_> = (0..129)
            .rev()
            .map(|i| Triangle {
                center: Vec3::Y * f32::from(u8::try_from(i).unwrap() / 2),
                indices: [i, i + 1, i + 2],
            })
            .collect();
        partition(&mut tris);
        let mut ordered: Vec<_> = tris.iter().map(|t| t.indices).collect();
        ordered.sort_unstable();
        assert!(
            ordered
                .into_iter()
                .zip(0..129)
                .all(|(t, i)| t == [i, i + 1, i + 2])
        );
        for pair in tris.chunks(8).collect::<Vec<_>>().windows(2) {
            assert!(
                pair[0]
                    .iter()
                    .all(|a| pair[1].iter().all(|b| a.center.y <= b.center.y))
            );
        }
    }
}
