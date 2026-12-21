use bytemuck::{Pod, Zeroable};
use glam::{Mat4, Quat, Vec3, Vec4};
use gltf::animation::{Interpolation, util::ReadOutputs};

type Result<T> = std::result::Result<T, &'static str>;

#[repr(C)]
#[derive(Pod, Zeroable, Clone, Copy)]
pub(super) struct Vertex {
    pub(super) position: [f32; 4],
    normal: [f32; 4],
    color: [f32; 4],
    joints: [u32; 4],
    weights: [f32; 4],
    range: [u32; 4],
}

#[repr(C)]
#[derive(Pod, Zeroable, Clone, Copy)]
pub(super) struct Delta {
    position: [f32; 3],
    channel: u32,
}

#[derive(Clone, Copy)]
struct Pose {
    t: Vec3,
    r: Quat,
    s: Vec3,
}

struct Track {
    step: bool,
    node: usize,
    time: Vec<f32>,
    values: Values,
}
enum Values {
    Rotation(Vec<Quat>),
    Translation(Vec<Vec3>),
    Scale(Vec<Vec3>),
}
struct Clip {
    tracks: Vec<Track>,
    duration: f32,
}

impl Clip {
    fn sample(&self, time: f32, local: &mut [Pose]) {
        let phase = time.rem_euclid(self.duration);
        for track in &self.tracks {
            let i = track
                .time
                .partition_point(|&key| key <= phase)
                .saturating_sub(1);
            let j = (i + 1).min(track.time.len() - 1);
            let f = if track.step || i == j {
                0.
            } else {
                ((phase - track.time[i]) / (track.time[j] - track.time[i])).max(0.)
            };
            let pose = &mut local[track.node];
            match &track.values {
                Values::Rotation(v) => pose.r = v[i].slerp(v[j], f),
                Values::Translation(v) => pose.t = v[i].lerp(v[j], f),
                Values::Scale(v) => pose.s = v[i].lerp(v[j], f),
            }
        }
    }
}

pub(super) struct Rig {
    rest: Vec<Pose>,
    order: Vec<(usize, Option<usize>)>,
    clips: Vec<Clip>,
    joints: Vec<(usize, Mat4)>,
    a: Vec<Pose>,
    b: Vec<Pose>,
    world: Vec<Mat4>,
    pub palette: Vec<[f32; 16]>,
}

impl Rig {
    pub fn animate(&mut self, time: f32, blend: f32) {
        self.a.copy_from_slice(&self.rest);
        self.b.copy_from_slice(&self.rest);
        if let Some(c) = self.clips.first() {
            c.sample(time, &mut self.a);
        }
        let f = if let Some(c) = self.clips.get(1) {
            c.sample(time, &mut self.b);
            blend.clamp(0., 1.)
        } else {
            0.
        };
        for &(i, parent) in &self.order {
            let (a, b) = (self.a[i], self.b[i]);
            let local = Mat4::from_scale_rotation_translation(
                a.s.lerp(b.s, f),
                a.r.slerp(b.r, f),
                a.t.lerp(b.t, f),
            );
            self.world[i] = parent.map_or(local, |p| self.world[p] * local);
        }
        for (out, &(i, bind)) in self.palette.iter_mut().zip(&self.joints) {
            *out = (self.world[i] * bind).to_cols_array();
        }
    }

    fn load(doc: &gltf::Document, skin: &gltf::Skin<'_>, bin: &[u8]) -> Result<Self> {
        let rest: Vec<_> = doc
            .nodes()
            .map(|node| {
                let (t, r, s) = node.transform().decomposed();
                Pose {
                    t: t.into(),
                    r: Quat::from_array(r),
                    s: s.into(),
                }
            })
            .collect();
        let mut parents = vec![None; rest.len()];
        for node in doc.nodes() {
            for child in node.children() {
                if parents[child.index()].replace(node.index()).is_some() {
                    return Err("multiple parents");
                }
            }
        }
        let mut order: Vec<_> = parents
            .iter()
            .enumerate()
            .filter(|(_, p)| p.is_none())
            .map(|(i, _)| (i, None))
            .collect();
        let nodes: Vec<_> = doc.nodes().collect();
        let mut cursor = 0;
        while cursor < order.len() {
            let i = order[cursor].0;
            order.extend(nodes[i].children().map(|c| (c.index(), Some(i))));
            cursor += 1;
        }
        if order.len() != rest.len() {
            return Err("cyclic skeleton");
        }
        let count = skin.joints().count();
        let bind = skin
            .reader(|_| Some(bin))
            .read_inverse_bind_matrices()
            .map_or_else(
                || vec![Mat4::IDENTITY; count],
                |it| it.map(|m| Mat4::from_cols_array_2d(&m)).collect(),
            );
        if count == 0 || bind.len() != count {
            return Err("invalid bind matrices");
        }
        let joints = skin.joints().map(|n| n.index()).zip(bind).collect();
        let mut clips = Vec::new();
        for animation in doc.animations().take(2) {
            let mut duration = 0_f32;
            let mut tracks = Vec::new();
            for channel in animation.channels() {
                let interpolation = channel.sampler().interpolation();
                if interpolation == Interpolation::CubicSpline {
                    return Err("expected LINEAR or STEP animation");
                }
                let reader = channel.reader(|_| Some(bin));
                let time: Vec<_> = reader.read_inputs().ok_or("missing times")?.collect();
                if time.is_empty()
                    || time.iter().any(|t| !t.is_finite() || *t < 0.)
                    || time.windows(2).any(|w| w[0] >= w[1])
                {
                    return Err("invalid key times");
                }
                duration = duration.max(time[time.len() - 1]);
                let values = match reader.read_outputs().ok_or("missing keys")? {
                    ReadOutputs::Rotations(v) if v.clone().into_f32().count() == time.len() => {
                        Values::Rotation(v.into_f32().map(Quat::from_array).collect())
                    }
                    ReadOutputs::Translations(v) if v.len() == time.len() => {
                        Values::Translation(v.map(Vec3::from_array).collect())
                    }
                    ReadOutputs::Scales(v) if v.len() == time.len() => {
                        Values::Scale(v.map(Vec3::from_array).collect())
                    }
                    _ => return Err("expected one TRS value per key"),
                };
                tracks.push(Track {
                    step: interpolation == Interpolation::Step,
                    node: channel.target().node().index(),
                    time,
                    values,
                });
            }
            clips.push(Clip {
                tracks,
                duration: duration.max(f32::EPSILON),
            });
        }
        Ok(Self {
            world: vec![Mat4::IDENTITY; rest.len()],
            a: rest.clone(),
            b: rest.clone(),
            rest,
            order,
            clips,
            joints,
            palette: vec![[0.; 16]; count],
        })
    }
}

/// Cooked CPU data for one skinned triangle primitive.
pub struct Character {
    pub(super) clusters: Vec<[u32; 2]>,
    pub(super) surface: Option<Vec<[f32; 3]>>,
    pub(super) vertices: Vec<Vertex>,
    pub(super) indices: Vec<u32>,
    pub(super) deltas: Vec<Delta>,
    pub(super) rig: Rig,
    pub(super) names: Vec<String>,
}
impl Character {
    /// Pack full-detail meshlets contiguously for a single indexed GPU draw.
    /// Returns the cluster count. Run on an asset worker before upload.
    /// # Errors
    /// Rejects invalid geometry before invoking the mesh optimizer.
    pub fn cook_meshlets(&mut self) -> Result<usize> {
        let positions: Vec<_> = self
            .vertices
            .iter()
            .map(|v| [v.position[0], v.position[1], v.position[2]])
            .collect();
        let mesh = crate::geometry::full_detail(&positions, &self.indices)
            .map_err(|_| "invalid meshlet input")?;
        let mut packed = Vec::with_capacity(self.indices.len());
        let mut ranges = Vec::with_capacity(mesh.meshlets.len());
        for id in 0..mesh.meshlets.len() {
            let first = u32::try_from(packed.len()).map_err(|_| "meshlet offset overflow")?;
            packed.extend(mesh.indices(id));
            ranges.push([
                first,
                u32::try_from(packed.len()).map_err(|_| "meshlet offset overflow")? - first,
            ]);
        }
        if packed.len() != self.indices.len() {
            return Err("meshlet coverage changed");
        }
        self.clusters = ranges;
        self.indices = packed;
        Ok(mesh.meshlets.len())
    }

    /// Load the portrait material layout from a self-contained GLB.
    /// # Errors
    /// Requires UVs and a uniform material tag per triangle in `TEXCOORD_1.x`.
    pub fn portrait(bytes: &[u8]) -> Result<Self> {
        let doc = gltf::Gltf::from_slice(bytes).map_err(|_| "invalid portrait")?;
        let mut asset = Self::decode(&doc, None)?;
        let mesh = doc
            .nodes()
            .find_map(|n| n.mesh().zip(n.skin()))
            .ok_or("missing mesh")?
            .0;
        let primitive = mesh.primitives().next().ok_or("empty mesh")?;
        let reader = primitive.reader(|_| doc.blob.as_deref());
        let uv = reader.read_tex_coords(0).ok_or("missing UVs")?.into_f32();
        let tags = reader
            .read_tex_coords(1)
            .ok_or("missing material tags")?
            .into_f32();
        let data: Vec<_> = uv.zip(tags).map(|([u, v], [tag, _])| [u, v, tag]).collect();
        if data.len() != asset.vertices.len()
            || data.iter().any(|[u, v, t]| {
                !u.is_finite() || !v.is_finite() || !matches!(*t, 0. | 1. | 2. | 3.)
            })
            || asset.indices.chunks_exact(3).any(|tri| {
                tri.iter()
                    .any(|&i| data[i as usize][2].to_bits() != data[tri[0] as usize][2].to_bits())
            })
        {
            return Err("invalid portrait material layout");
        }
        asset.surface = Some(data);
        Ok(asset)
    }

    /// Load trusted glTF JSON with one supplied BIN buffer, or a self-contained GLB.
    /// # Errors
    /// Rejects unsupported layouts, invalid indices and incomplete animation tracks.
    pub fn load(bytes: &[u8], external: Option<&[u8]>) -> Result<Self> {
        let doc = gltf::Gltf::from_slice(bytes).map_err(|_| "invalid glTF")?;
        Self::decode(&doc, external)
    }

    #[allow(clippy::too_many_lines)]
    fn decode(doc: &gltf::Gltf, external: Option<&[u8]>) -> Result<Self> {
        let bin = doc.blob.as_deref().or(external).ok_or("missing BIN")?;
        if doc.buffers().len() != 1 || doc.buffers().any(|b| b.length() > bin.len()) {
            return Err("expected one complete buffer");
        }
        let mut meshes = doc.nodes().filter_map(|n| n.mesh().zip(n.skin()));
        let (mesh, skin) = meshes.next().ok_or("missing skinned mesh")?;
        if meshes.next().is_some() || mesh.primitives().len() != 1 {
            return Err("expected one skinned primitive");
        }
        let p = mesh.primitives().next().ok_or("empty mesh")?;
        if p.mode() != gltf::mesh::Mode::Triangles || p.get(&gltf::Semantic::Joints(1)).is_some() {
            return Err("expected four-weight triangles");
        }
        let rig = Rig::load(doc, &skin, bin)?;
        let r = p.reader(|_| Some(bin));
        let mut normals = r.read_normals().ok_or("missing normals")?;
        let mut colors = r
            .read_colors(0)
            .map(gltf::mesh::util::ReadColors::into_rgba_f32);
        let mut joints = r.read_joints(0).ok_or("missing joints")?.into_u16();
        let mut weights = r.read_weights(0).ok_or("missing weights")?.into_f32();
        let mut vertices = Vec::new();
        for position in r.read_positions().ok_or("missing positions")? {
            let joint = joints.next().ok_or("short joints")?;
            let w = Vec4::from_array(weights.next().ok_or("short weights")?);
            let sum = w.element_sum();
            if !sum.is_finite()
                || sum <= 0.
                || w.min_element() < 0.
                || joint.iter().any(|&i| usize::from(i) >= rig.joints.len())
            {
                return Err("invalid joint influence");
            }
            vertices.push(Vertex {
                position: Vec3::from_array(position).extend(1.).to_array(),
                normal: Vec3::from_array(normals.next().ok_or("short normals")?)
                    .extend(0.)
                    .to_array(),
                color: colors.as_mut().and_then(Iterator::next).unwrap_or([1.; 4]),
                joints: joint.map(u32::from),
                weights: (w / sum).to_array(),
                range: [0; 4],
            });
        }
        let indices: Vec<_> = r
            .read_indices()
            .ok_or("expected indices")?
            .into_u32()
            .collect();
        if indices.is_empty()
            || indices.len() % 3 != 0
            || indices.iter().any(|&i| i as usize >= vertices.len())
        {
            return Err("invalid triangle indices");
        }
        let channels = p.morph_targets().len();
        if channels > super::CHANNELS {
            return Err("more than 64 morphs");
        }
        let mut names = mesh
            .extras()
            .as_ref()
            .and_then(|raw| serde_json::from_str::<serde_json::Value>(raw.get()).ok())
            .and_then(|mut extras| {
                serde_json::from_value::<Vec<String>>(extras["targetNames"].take()).ok()
            })
            .unwrap_or_default();
        names.resize_with(channels, String::new);
        let mut sparse = vec![Vec::new(); vertices.len()];
        for (channel, (positions, _, _)) in (0u32..).zip(r.read_morph_targets()) {
            let positions = positions.ok_or("missing morph positions")?;
            if positions.len() != vertices.len() {
                return Err("invalid morph length");
            }
            for (row, position) in sparse.iter_mut().zip(positions) {
                if position.iter().any(|v| *v != 0.) {
                    row.push(Delta { position, channel });
                }
            }
        }
        let mut deltas = Vec::new();
        for (vertex, row) in vertices.iter_mut().zip(sparse) {
            vertex.range[0] = u32::try_from(deltas.len()).map_err(|_| "too many deltas")?;
            deltas.extend(row);
            vertex.range[1] = u32::try_from(deltas.len()).map_err(|_| "too many deltas")?;
        }
        if deltas.is_empty() {
            deltas.push(Delta::zeroed());
        }
        Ok(Self {
            clusters: Vec::new(),
            surface: None,
            vertices,
            indices,
            deltas,
            rig,
            names,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GLB: &[u8] = include_bytes!("../../../../examples/cube/assets/courier.glb");

    #[test]
    fn step_holds_until_the_next_key() {
        let clip = Clip {
            duration: 2.,
            tracks: vec![Track {
                node: 0,
                step: true,
                time: vec![0., 1.],
                values: Values::Translation(vec![Vec3::ZERO, Vec3::Y]),
            }],
        };
        let mut pose = [Pose {
            t: Vec3::X,
            r: Quat::IDENTITY,
            s: Vec3::ONE,
        }];
        for (time, value) in [
            (0.99, Vec3::ZERO),
            (1., Vec3::Y),
            (1.99, Vec3::Y),
            (2., Vec3::ZERO),
        ] {
            clip.sample(time, &mut pose);
            assert_eq!(pose[0].t, value);
        }
    }

    #[test]
    fn meshlet_draw_preserves_oriented_triangles() {
        let mut asset = Character::load(GLB, None).unwrap();
        let triangles = |indices: &[u32]| {
            let mut tris: Vec<_> = indices
                .chunks_exact(3)
                .map(|t| [t[0], t[1], t[2]])
                .collect();
            tris.sort_unstable();
            tris
        };
        let original = triangles(&asset.indices);
        assert!(asset.cook_meshlets().unwrap() > 1);
        assert_eq!(original, triangles(&asset.indices));
    }

    #[test]
    fn portrait_requires_explicit_materials() {
        assert!(Character::portrait(GLB).is_err());
        let portrait =
            Character::portrait(include_bytes!("../../../../examples/cube/assets/iris.glb"))
                .unwrap();
        let mut tags = [false; 4];
        for [_, _, tag] in portrait.surface.unwrap() {
            for (i, t) in [0_f32, 1., 2., 3.].iter().enumerate() {
                tags[i] |= tag.to_bits() == t.to_bits();
            }
        }
        assert!(tags.into_iter().all(|v| v));
    }

    #[test]
    fn courier_sparse_ranges_and_names() {
        let asset = Character::load(GLB, None).unwrap();
        assert_eq!(asset.names.len(), 52);
        assert_eq!(asset.names[28], "mouthSmileRight");
        let mut seen = [false; 52];
        let mut end = 0;
        for v in asset.vertices {
            assert_eq!(v.range[0], end);
            end = v.range[1];
            assert!((v.weights.iter().sum::<f32>() - 1.).abs() < 1e-5);
            for d in &asset.deltas[v.range[0] as usize..end as usize] {
                seen[d.channel as usize] = true;
            }
        }
        assert_eq!(end as usize, asset.deltas.len());
        assert!(seen.into_iter().all(|v| v));
    }

    #[test]
    fn clip_blends_loop_and_reuse_storage() {
        let mut rig = Character::load(GLB, None).unwrap().rig;
        let ptr = rig.palette.as_ptr();
        rig.animate(0.25, 0.);
        let idle = rig.palette.clone();
        rig.animate(0.25, 1.);
        let walk = rig.palette.clone();
        rig.animate(0.25, 0.5);
        assert_ne!(rig.palette, idle);
        assert_ne!(rig.palette, walk);
        rig.animate(0.25 + rig.clips[1].duration, 1.);
        for (a, b) in rig.palette.iter().flatten().zip(walk.iter().flatten()) {
            assert!((a - b).abs() < 1e-5);
        }
        assert_eq!(ptr, rig.palette.as_ptr());
    }

    #[test]
    fn external_buffer_and_truncation() {
        let len = u32::from_le_bytes(GLB[12..16].try_into().unwrap()) as usize;
        let json = &GLB[20..20 + len];
        let bin = &GLB[28 + len..];
        assert!(Character::load(json, Some(bin)).is_ok());
        assert!(Character::load(json, Some(&bin[..10])).is_err());
        assert!(Character::load(&GLB[..12], None).is_err());
    }
}
