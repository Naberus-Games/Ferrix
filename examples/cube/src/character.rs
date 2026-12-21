use ferrix_render::character::{CHANNELS, Character, CharacterRenderer, Playback};
use std::time::Instant;
use winit::keyboard::{Key, NamedKey};

pub struct Demo {
    #[cfg(feature = "blend")]
    watch: Option<crate::blend::Watch>,
    pub renderer: CharacterRenderer,
    last: Instant,
    play: Playback,
    paused: bool,
    pupil: Option<f32>,
    walking: bool,
    smile: bool,
    blink: [Option<usize>; 2],
    smiles: [Option<usize>; 2],
    selected: usize,
}

impl Demo {
    pub fn new(
        device: &wgpu::Device,
        format: wgpu::TextureFormat,
        width: u32,
        height: u32,
        path: Option<&str>,
    ) -> super::Result<Self> {
        let asset = if std::env::args().any(|arg| arg == "--portrait") {
            if let Some(path) = path {
                Character::portrait(&std::fs::read(path)?)?
            } else {
                Character::portrait(include_bytes!("../assets/iris.glb"))?
            }
        } else if let Some(path) = path {
            Character::load(&std::fs::read(path)?, None)?
        } else {
            Character::load(include_bytes!("../assets/courier.glb"), None)?
        };
        let create =
            if std::env::args().any(|arg| matches!(arg.as_str(), "--refit" | "--watch-blend")) {
                CharacterRenderer::new_with_refit
            } else {
                CharacterRenderer::new
            };
        let renderer = create(device, format, width, height, asset)?;
        if let Some(tree) = renderer.hierarchy() {
            println!(
                "Portable BLAS | {} leaves | {} nodes",
                tree.leaves,
                tree.root + 1
            );
        }
        if renderer.is_portrait() {
            println!(
                "Portrait | Space pause, D skin diffusion, H hair sheen, Up/Down pupil, P auto"
            );
        } else {
            println!(
                "Character | {} morphs | Space pause, W walk/idle, S smile, arrows select/adjust",
                renderer.channels()
            );
        }
        let demo = Self::from_renderer(renderer);
        #[cfg(feature = "blend")]
        let mut demo = demo;
        #[cfg(feature = "blend")]
        {
            let mut args = std::env::args();
            if args.any(|arg| arg == "--watch-blend") {
                demo.watch = Some(crate::blend::Watch::start(
                    &args.next().ok_or("missing Blender path")?,
                    device.clone(),
                    format,
                    [width, height],
                )?);
            }
        }
        Ok(demo)
    }

    fn from_renderer(renderer: CharacterRenderer) -> Self {
        let find = |name: &str| renderer.morph_names().iter().position(|n| n == name);
        let blink = ["eyeBlinkLeft", "eyeBlinkRight"].map(find);
        let smiles = ["mouthSmileLeft", "mouthSmileRight"].map(find);
        Self {
            #[cfg(feature = "blend")]
            watch: None,
            renderer,
            last: Instant::now(),
            play: Playback {
                seconds: 0.,
                blend: 1.,
                face: [0.; CHANNELS],
            },
            paused: false,
            pupil: None,
            walking: true,
            smile: true,
            blink,
            smiles,
            selected: 0,
        }
    }

    #[cfg(feature = "blend")]
    pub fn waiting(&self) -> bool {
        self.watch.as_ref().is_some_and(|w| !w.loaded)
    }

    #[cfg(feature = "blend")]
    pub fn reload(&mut self, device: &wgpu::Device, size: [u32; 2]) -> bool {
        let Some(watch) = self.watch.as_mut() else {
            return false;
        };
        let Ok(mut renderer) = watch.ready.try_recv() else {
            return false;
        };
        if size != watch.size {
            renderer.resize(device, size[0], size[1]);
        }
        watch.loaded = true;
        renderer.materials = self.renderer.materials;
        let mut next = Self::from_renderer(renderer);
        next.watch = self.watch.take();
        next.paused = self.paused;
        next.walking = self.walking;
        next.smile = self.smile;
        next.pupil = self.pupil;
        next.play.seconds = self.play.seconds;
        next.play.blend = self.play.blend;
        for (i, name) in self.renderer.morph_names().iter().enumerate() {
            if !name.is_empty() {
                if let Some(j) = next.renderer.morph_names().iter().position(|n| n == name) {
                    next.play.face[j] = self.play.face[i];
                }
            }
        }
        *self = next;
        if let Some(tree) = self.renderer.hierarchy() {
            println!(
                "Reloaded | {} BVH leaves | {} nodes",
                tree.leaves,
                tree.root + 1
            );
        }
        true
    }

    pub fn key(&mut self, key: &Key) {
        let count = self.renderer.channels();
        match key.as_ref() {
            Key::Named(NamedKey::Space) => self.paused = !self.paused,
            Key::Character("d" | "D") if self.renderer.is_portrait() => {
                self.renderer.materials.diffusion = 1. - self.renderer.materials.diffusion;
            }
            Key::Character("h" | "H") if self.renderer.is_portrait() => {
                self.renderer.materials.sheen = 1. - self.renderer.materials.sheen;
            }
            Key::Named(k @ (NamedKey::ArrowUp | NamedKey::ArrowDown))
                if self.renderer.is_portrait() =>
            {
                self.pupil = Some(
                    (self.renderer.materials.pupil
                        + if k == NamedKey::ArrowUp { 0.08 } else { -0.08 })
                    .clamp(0.12, 0.72),
                );
            }
            Key::Character("p" | "P") => self.pupil = None,
            Key::Character("w" | "W") => self.walking = !self.walking,
            Key::Character("s" | "S") => self.smile = !self.smile,
            Key::Named(k) if count > 0 => {
                match k {
                    NamedKey::ArrowLeft => self.selected = (self.selected + count - 1) % count,
                    NamedKey::ArrowRight => self.selected = (self.selected + 1) % count,
                    NamedKey::ArrowUp | NamedKey::ArrowDown => {
                        let w = &mut self.play.face[self.selected];
                        *w = (*w + if k == NamedKey::ArrowUp { 0.25 } else { -0.25 }).clamp(0., 1.);
                    }
                    _ => return,
                }
                println!(
                    "Morph {} ({}) = {}",
                    self.selected,
                    self.renderer.morph_names()[self.selected],
                    self.play.face[self.selected]
                );
            }
            _ => {}
        }
    }

    pub fn draw(
        &mut self,
        encoder: &mut wgpu::CommandEncoder,
        queue: &wgpu::Queue,
        target: &wgpu::TextureView,
        queries: Option<(&wgpu::QuerySet, u32)>,
    ) {
        let now = Instant::now();
        let dt = (now - self.last).as_secs_f32();
        self.last = now;
        if !self.paused {
            self.play.seconds += dt;
            self.play.blend =
                (self.play.blend + if self.walking { dt * 3. } else { -dt * 3. }).clamp(0., 1.);
        }
        let mut face = self.play.face;
        let blink = (1. - (self.play.seconds % 3.2 - 1.6).abs() * 12.).max(0.);
        for i in self.blink.into_iter().flatten() {
            face[i] = face[i].max(blink);
        }
        if self.smile {
            for i in self.smiles.into_iter().flatten() {
                face[i] = face[i].max(0.85);
            }
        }
        if self.renderer.is_portrait() {
            self.renderer.materials.pupil = self
                .pupil
                .unwrap_or_else(|| 0.41 + 0.13 * (self.play.seconds * 1.7).sin());
        }
        self.renderer.encode(
            encoder,
            queue,
            target,
            &Playback { face, ..self.play },
            queries,
        );
    }
}
