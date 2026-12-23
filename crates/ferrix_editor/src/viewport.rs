//! Off-thread viewport rendering worker. Keep all GPU waits off the GPUI event thread.
use crate::surface::{self, DeliveredFrame, RenderTarget, TransportMode};
use ferrix_core::prelude::{Mat4, Vec3};
use ferrix_render::scene::{SceneEnvironment, SceneLight, SceneObject};
use std::sync::{
    Arc,
    mpsc::{self, Receiver, SyncSender},
};

#[derive(Clone, PartialEq)]
pub struct Request {
    pub width: u32,
    pub height: u32,
    pub objects: Arc<[SceneObject]>,
    pub lights: Arc<[SceneLight]>,
    pub env: SceneEnvironment,
    pub camera: Camera,
}

#[derive(Clone, Copy, PartialEq)]
pub struct Camera {
    pub yaw: f32,
    pub center: Vec3,
    pub pitch: f32,
    pub distance: f32,
}

impl Default for Camera {
    fn default() -> Self {
        Self {
            yaw: 0.59,
            center: Vec3::Y,
            pitch: 0.38,
            distance: 4.6,
        }
    }
}

impl Camera {
    pub fn eye(self) -> Vec3 {
        let (s, c) = self.yaw.sin_cos();
        let (y, r) = self.pitch.sin_cos();
        self.center + Vec3::new(s * r, y, c * r) * self.distance
    }

    /// Rotate the camera in-place around `eye` for first-person fly mode,
    /// keeping `eye` fixed and updating `center` in front of the camera.
    pub fn fly_look(&mut self, dyaw: f32, dpitch: f32) {
        let eye = self.eye();
        self.yaw -= dyaw;
        self.pitch = (self.pitch + dpitch).clamp(-1.45, 1.45);
        let (s, c) = self.yaw.sin_cos();
        let (y, r) = self.pitch.sin_cos();
        let offset = Vec3::new(s * r, y, c * r) * self.distance;
        self.center = eye - offset;
    }

    /// Translate both `eye` and `center` along the camera's forward/right/up axes.
    pub fn fly_move(&mut self, forward_amt: f32, right_amt: f32, up_amt: f32, speed: f32) {
        let forward = (self.center - self.eye()).normalize_or_zero();
        let right = forward.cross(Vec3::Y).normalize_or_zero();
        let delta = (forward * forward_amt + right * right_amt + Vec3::Y * up_amt) * speed;
        self.center += delta;
    }

    pub fn pan(&mut self, dx: f32, dy: f32, width: f32, height: f32) {
        let forward = (self.center - self.eye()).normalize_or_zero();
        let right = forward.cross(Vec3::Y).normalize_or_zero();
        let up = right.cross(forward).normalize_or_zero();
        let aspect = (width / height.max(1.0)).max(0.01);
        let world_per_px = (2.0 * self.distance * (0.36 / aspect.min(1.0))) / height.max(1.0);
        self.center += (-right * dx + up * dy) * world_per_px;
    }

    pub fn matrix(self, aspect: f32) -> Mat4 {
        let view = glam::camera::rh::view::look_at_mat4(self.eye(), self.center, Vec3::Y);
        let fov = 2.0 * (0.36 / aspect.min(1.0)).atan();
        glam::camera::rh::proj::directx::perspective(fov, aspect, 0.05, 80.0) * view
    }
}

type RgbaTexture = (Vec<u8>, u32, u32);
type MaterialPreviewUpdate = (Option<String>, Option<RgbaTexture>, bool);
type MaterialSlotUpdate = (String, String, Option<RgbaTexture>);

struct WorkerMessage {
    request: Request,
    replacement: Option<Box<ferrix_render::CubeProgram>>,
    material: Option<MaterialPreviewUpdate>,
    material_slots: Vec<MaterialSlotUpdate>,
}

struct WorkerFrame {
    frame: DeliveredFrame,
    loading: bool,
    material_status: Option<Result<(), String>>,
}

pub struct Viewport {
    tx: SyncSender<WorkerMessage>,
    pub device: wgpu::Device,
    pub replacement: Option<Box<ferrix_render::CubeProgram>>,
    pending_material: Option<MaterialPreviewUpdate>,
    pending_slots: Vec<MaterialSlotUpdate>,
    material_status: Option<Result<(), String>>,
    rx: Receiver<Result<WorkerFrame, String>>,
    pending: bool,
    last: Option<Request>,
    pub mode: TransportMode,
    pub adapter: gpui::SharedString,
}

impl Viewport {
    #[allow(clippy::cast_precision_loss)]
    pub fn new(force_portable: bool) -> Result<Self, String> {
        let instance =
            wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle_from_env());
        let (adapter, device, queue) =
            pollster::block_on(ferrix_render::adapter::connect_with_optional_features(
                &instance,
                None,
                wgpu::Features::TEXTURE_ADAPTER_SPECIFIC_FORMAT_FEATURES,
            ))
            .map_err(|e| e.to_string())?;
        let info = adapter.get_info();
        let mode = surface::select_mode(info.backend, device.features(), force_portable);
        let compiler_device = device.clone();
        let (tx, requests) = mpsc::sync_channel::<WorkerMessage>(1);
        let (frames, rx) = mpsc::sync_channel::<Result<WorkerFrame, String>>(1);
        std::thread::Builder::new()
            .name("Ferrix viewport".into())
            .spawn(move || {
                let mut target: Option<RenderTarget> = None;
                while let Ok(WorkerMessage {
                    request,
                    replacement,
                    material,
                    material_slots,
                }) = requests.recv()
                {
                    let Request {
                        width,
                        height,
                        objects,
                        lights,
                        env,
                        camera,
                    } = request;
                    if target
                        .as_ref()
                        .is_none_or(|t| t.dimensions() != (width, height))
                    {
                        match RenderTarget::new(&device, &queue, mode, width, height, target.take())
                        {
                            Ok(new_target) => target = Some(new_target),
                            Err(err) => {
                                let _ = frames.send(Err(err));
                                break;
                            }
                        }
                    }
                    if let Some(t) = &mut target {
                        if let Some(program) = replacement {
                            t.renderer.install(*program);
                            t.custom_shader = true;
                        }
                        for (key, wgsl, tex) in material_slots {
                            let tex_ref = tex.as_ref().map(|(d, w, h)| (d.as_slice(), *w, *h));
                            let _ = t.scene_renderer.set_material_slot(&key, &wgsl, tex_ref);
                        }
                        let material_status = material.map(|(wgsl, tex, selected_only)| {
                            t.scene_renderer
                                .set_material_preview_selected_only(selected_only);
                            let tex_ref = tex.as_ref().map(|(d, w, h)| (d.as_slice(), *w, *h));
                            t.scene_renderer
                                .set_material_graph_wgsl_with_texture(wgsl.as_deref(), tex_ref)
                        });
                        let vp = camera.matrix(width as f32 / height as f32);
                        if frames
                            .send(
                                t.render(&device, &queue, &objects, &lights, env, camera.eye(), vp)
                                    .map(|frame| WorkerFrame {
                                        frame,
                                        loading: !t.custom_shader
                                            && t.scene_renderer.assets_pending(),
                                        material_status,
                                    }),
                            )
                            .is_err()
                        {
                            break;
                        }
                    }
                }
            })
            .map_err(|e| e.to_string())?;
        Ok(Self {
            tx,
            device: compiler_device,
            replacement: None,
            pending_material: None,
            pending_slots: Vec::new(),
            material_status: None,
            rx,
            pending: false,
            last: None,
            mode,
            adapter: gpui::SharedString::from(format!(
                "{}  ·  {:?}  ·  {}",
                info.name,
                info.backend,
                mode.label()
            )),
        })
    }

    /// Queue a non-blocking custom material-graph WGSL hot-swap on the viewport worker thread.
    /// Pass `None` to restore the default PBR scene pipeline.
    pub fn set_material_wgsl(
        &mut self,
        wgsl: Option<String>,
        albedo_rgba: Option<(Vec<u8>, u32, u32)>,
        selected_only: bool,
    ) {
        self.pending_material = Some((wgsl, albedo_rgba, selected_only));
        self.last = None;
    }

    /// Queue a per-object material slot compilation/upload on the viewport worker thread.
    pub fn set_material_slot(
        &mut self,
        key: String,
        wgsl: String,
        albedo_rgba: Option<(Vec<u8>, u32, u32)>,
    ) {
        self.pending_slots.retain(|(k, _, _)| k != &key);
        self.pending_slots.push((key, wgsl, albedo_rgba));
        self.last = None;
    }

    /// Poll the latest GPU material compilation status reported by the viewport worker.
    pub fn take_material_status(&mut self) -> Option<Result<(), String>> {
        self.material_status.take()
    }

    pub fn is_settled(&self, request: &Request) -> bool {
        !self.pending
            && self.pending_material.is_none()
            && self.pending_slots.is_empty()
            && self.replacement.is_none()
            && self.last.as_ref() == Some(request)
    }

    pub fn update(&mut self, request: Request) -> Result<(Option<DeliveredFrame>, bool), String> {
        let frame = match self.rx.try_recv() {
            Ok(result) => {
                self.pending = false;
                let WorkerFrame {
                    frame,
                    loading,
                    material_status,
                } = result?;
                if let Some(status) = material_status {
                    self.material_status = Some(status);
                }
                if loading {
                    self.last = None;
                }
                Some(frame)
            }
            Err(mpsc::TryRecvError::Empty) => None,
            Err(mpsc::TryRecvError::Disconnected) => return Err("Viewport worker stopped".into()),
        };
        if !self.pending
            && (self.last.as_ref() != Some(&request)
                || self.replacement.is_some()
                || self.pending_material.is_some()
                || !self.pending_slots.is_empty())
        {
            self.tx
                .try_send(WorkerMessage {
                    request: request.clone(),
                    replacement: self.replacement.take(),
                    material: self.pending_material.take(),
                    material_slots: std::mem::take(&mut self.pending_slots),
                })
                .map_err(|e| e.to_string())?;
            self.last = Some(request);
            self.pending = true;
        }
        Ok((frame, self.pending))
    }
}
