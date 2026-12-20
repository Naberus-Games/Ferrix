//! Off-thread viewport rendering worker. Keep all GPU waits off the GPUI event thread.
use crate::surface::{self, DeliveredFrame, RenderTarget, TransportMode};
use ferrix_core::prelude::{Mat4, Vec3};
use std::sync::mpsc::{self, Receiver, SyncSender};

#[derive(Clone, Copy, PartialEq)]
pub struct Request {
    pub width: u32,
    pub height: u32,
    pub model: Mat4,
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

pub struct Viewport {
    tx: SyncSender<Request>,
    rx: Receiver<Result<DeliveredFrame, String>>,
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
        let (tx, requests) = mpsc::sync_channel::<Request>(2);
        let (frames, rx) = mpsc::sync_channel(1);
        std::thread::Builder::new()
            .name("Ferrix viewport".into())
            .spawn(move || {
                let mut target: Option<RenderTarget> = None;
                while let Ok(mut request) = requests.recv() {
                    // Coalesce bursts of camera/gizmo updates to the latest request.
                    while let Ok(newer) = requests.try_recv() {
                        request = newer;
                    }
                    let Request {
                        width,
                        height,
                        model,
                        camera,
                    } = request;
                    if target
                        .as_ref()
                        .is_none_or(|t| t.dimensions() != (width, height))
                    {
                        match RenderTarget::new(&device, mode, width, height, target.take()) {
                            Ok(new_target) => target = Some(new_target),
                            Err(err) => {
                                let _ = frames.send(Err(err));
                                break;
                            }
                        }
                    }
                    if let Some(t) = &mut target {
                        let vp = camera.matrix(width as f32 / height as f32);
                        if frames.send(t.render(&device, &queue, model, vp)).is_err() {
                            break;
                        }
                    }
                }
            })
            .map_err(|e| e.to_string())?;
        Ok(Self {
            tx,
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

    pub fn is_settled(&self, request: Request) -> bool {
        !self.pending && self.last == Some(request)
    }

    pub fn update(&mut self, request: Request) -> Result<(Option<DeliveredFrame>, bool), String> {
        let frame = match self.rx.try_recv() {
            Ok(result) => {
                self.pending = false;
                Some(result?)
            }
            Err(mpsc::TryRecvError::Empty) => None,
            Err(mpsc::TryRecvError::Disconnected) => return Err("Viewport worker stopped".into()),
        };
        if !self.pending && self.last != Some(request) {
            self.tx.try_send(request).map_err(|e| e.to_string())?;
            self.last = Some(request);
            self.pending = true;
        }
        Ok((frame, self.pending))
    }
}
