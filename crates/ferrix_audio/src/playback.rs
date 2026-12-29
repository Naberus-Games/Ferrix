use super::{Emitter, FootstepSurface, ReverbZone, footsteps::FootstepBank};
use ferrix_core::prelude::{Entity, Quat, SceneId, Transform, Vec3, World};
use kira::{
    AudioManager, AudioManagerSettings, DefaultBackend, Mix, Tween,
    backend::Backend,
    effect::reverb::{ReverbBuilder, ReverbHandle},
    listener::ListenerHandle,
    sound::static_sound::{StaticSoundData, StaticSoundHandle},
    track::{SpatialTrackBuilder, SpatialTrackHandle},
};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::mpsc,
    time::Duration,
};

const MAX: usize = 64;

#[derive(Default, Clone, Copy)]
struct Source {
    position: Vec3,
    command: Option<bool>,
}

#[derive(Clone, Copy)]
struct StepEvent {
    sprinting: bool,
    landing: bool,
    surface: FootstepSurface,
}

#[derive(Clone, Copy)]
struct Update {
    eye: Vec3,
    rotation: Quat,
    wet: f32,
    step: Option<StepEvent>,
    sources: [Source; MAX],
}
impl Default for Update {
    fn default() -> Self {
        Self {
            eye: Vec3::ZERO,
            rotation: Quat::IDENTITY,
            wet: 0.,
            step: None,
            sources: [Source::default(); MAX],
        }
    }
}

#[derive(Default)]
struct Stride {
    previous: Option<Vec3>,
    was_grounded: bool,
    airborne_frames: u32,
    distance: f32,
}
impl Stride {
    fn advance(&mut self, feet: Vec3, grounded: bool, sprinting: bool) -> Option<bool> {
        let previous = self.previous.replace(feet).unwrap_or(feet);
        let landed = grounded && !self.was_grounded && self.airborne_frames >= 8;
        if grounded {
            self.airborne_frames = 0;
        } else {
            self.airborne_frames = self.airborne_frames.saturating_add(1);
        }
        self.was_grounded = grounded;
        if landed {
            self.distance = 0.;
            return Some(true);
        }
        let delta = (feet - previous) * Vec3::new(1., 0., 1.);
        let moved = delta.length();
        if !grounded || moved > 1. {
            self.distance = 0.;
            return None;
        }
        // Natural human cadence at FPS movement speeds (~1.85 steps/s walk, ~2.8 steps/s sprint).
        let length = if sprinting { 2.05 } else { 1.65 };
        self.distance += moved;
        if moved > 0. && self.distance >= length {
            self.distance -= length;
            Some(false)
        } else {
            None
        }
    }
}

fn wetness(zone: ReverbZone, t: Transform, eye: Vec3) -> f32 {
    let local = t.rotation.inverse() * (eye - t.translation);
    let depth = (t.scale.abs() * 0.5 - local.abs()).min_element();
    if depth <= 0. || !depth.is_finite() || !zone.mix.is_finite() {
        return 0.;
    }
    zone.mix.clamp(0., 1.) * (depth / zone.fade.max(0.001)).min(1.)
}

/// Nonblocking producer. The worker owns file decoding, device setup and Kira handles.
pub struct SceneAudio {
    tx: mpsc::SyncSender<Update>,
    sources: Vec<(u64, Entity)>,
    zones: Vec<(u64, Entity, ReverbZone)>,
    stride: Stride,
    update: Update,
}
impl SceneAudio {
    /// Start a mixer for this scene. A missing output device leaves gameplay silent.
    #[must_use]
    pub fn new(world: &World, root: &Path) -> Option<Self> {
        let mut sources = Vec::new();
        let mut zones = Vec::new();
        for (entity, id) in world.query::<SceneId>() {
            if world.get::<Transform>(entity).is_none() {
                continue;
            }
            if let Some(clip) = world.get::<Emitter>(entity) {
                sources.push((id.0, entity, clip.clone()));
            }
            if let Some(zone) = world.get::<ReverbZone>(entity) {
                zones.push((id.0, entity, *zone));
            }
        }
        sources.sort_unstable_by_key(|s| s.0);
        if sources.len() > MAX {
            eprintln!("Audio limit reached, using the first {MAX} emitters by scene ID");
            sources.truncate(MAX);
        }
        let (bindings, clips): (Vec<_>, Vec<_>) =
            sources.into_iter().map(|(id, e, c)| ((id, e), c)).unzip();
        let root = if root.as_os_str().is_empty() {
            PathBuf::from(".")
        } else {
            root.to_owned()
        };
        let (tx, rx) = mpsc::sync_channel(3);
        std::thread::Builder::new()
            .name("Ferrix audio".into())
            .spawn(move || {
                match Mixer::<DefaultBackend>::new(AudioManagerSettings::default(), &root, &clips) {
                    Ok(mut mixer) => {
                        eprintln!(
                            "Ferrix audio | Kira | {} spatial emitters",
                            mixer.voices.iter().flatten().count()
                        );
                        for update in rx {
                            mixer.apply(&update);
                        }
                    }
                    Err(e) => eprintln!("Audio unavailable, continuing silently: {e}"),
                }
            })
            .ok()?;
        let update = Update::default();
        Some(Self {
            tx,
            sources: bindings,
            zones,
            stride: Stride::default(),
            update,
        })
    }

    /// Coalesce requests until the worker accepts the next snapshot.
    pub fn command(&mut self, id: u64, play: bool) {
        if let Ok(i) = self.sources.binary_search_by_key(&id, |s| s.0) {
            self.update.sources[i].command = Some(play);
        }
    }
    /// Advance stride cadence using the default [`FootstepSurface::Stone`] acoustics.
    pub fn movement(&mut self, feet: Vec3, grounded: bool, sprinting: bool) {
        self.movement_on_surface(feet, grounded, sprinting, FootstepSurface::Stone);
    }

    /// Advance stride cadence and trigger organic multi-variation footsteps (plus jump landings)
    /// matched to `surface`.
    pub fn movement_on_surface(
        &mut self,
        feet: Vec3,
        grounded: bool,
        sprinting: bool,
        surface: FootstepSurface,
    ) {
        if let Some(landing) = self.stride.advance(feet, grounded, sprinting) {
            self.update.step = Some(StepEvent {
                sprinting,
                landing,
                surface,
            });
        }
    }
    pub fn sync(&mut self, world: &World, eye: Vec3, rotation: Quat, hidden: impl Fn(u64) -> bool) {
        self.update.eye = eye;
        self.update.rotation = rotation;
        self.update.wet = self
            .zones
            .iter()
            .filter(|z| !hidden(z.0))
            .filter_map(|&(_, e, z)| world.get::<Transform>(e).map(|t| wetness(z, *t, eye)))
            .fold(0., f32::max);
        for (&(id, entity), source) in self.sources.iter().zip(&mut self.update.sources) {
            if let Some(t) = world.get::<Transform>(entity) {
                source.position = t.translation;
            }
            if hidden(id) {
                source.command = Some(false);
            }
        }
        if self.tx.try_send(self.update).is_ok() {
            self.update.step = None;
            for source in self.update.sources.iter_mut().take(self.sources.len()) {
                source.command = None;
            }
        }
    }
}

struct Voice {
    track: SpatialTrackHandle,
    data: StaticSoundData,
    handle: Option<StaticSoundHandle>,
    autoplay: bool,
}

struct Mixer<B: Backend> {
    manager: AudioManager<B>,
    listener: ListenerHandle,
    reverb: ReverbHandle,
    wet: f32,
    voices: Vec<Option<Voice>>,
    footsteps: FootstepBank,
    initialized: bool,
}

fn load(
    root: &Path,
    clip: &Emitter,
    cache: &mut HashMap<PathBuf, StaticSoundData>,
) -> Result<StaticSoundData, String> {
    if clip.file.is_absolute()
        || clip.file.components().any(|part| {
            matches!(
                part,
                std::path::Component::ParentDir | std::path::Component::Prefix(_)
            )
        })
    {
        return Err("expected a project-relative audio file".into());
    }
    let file = root
        .join(&clip.file)
        .canonicalize()
        .map_err(|e| e.to_string())?;
    if !file.starts_with(root) || !file.is_file() {
        return Err("expected a project audio file".into());
    }
    if let Some(data) = cache.get(&file) {
        return Ok(data.clone());
    }
    let data = StaticSoundData::from_file(&file).map_err(|e| e.to_string())?;
    if data.frames.is_empty() {
        return Err("empty clip".into());
    }
    cache.insert(file, data.clone());
    Ok(data)
}
impl<B: Backend> Mixer<B>
where
    B::Error: std::fmt::Debug,
{
    fn new(
        mut settings: AudioManagerSettings<B>,
        root: &Path,
        clips: &[Emitter],
    ) -> Result<Self, String> {
        let reverb = settings
            .main_track_builder
            .add_effect(ReverbBuilder::new().mix(Mix::DRY).feedback(0.78));
        let mut manager = AudioManager::new(settings).map_err(|e| format!("{e:?}"))?;
        let listener = manager
            .add_listener([0.; 3], [0., 0., 0., 1.])
            .map_err(|e| e.to_string())?;
        let root = root.canonicalize().map_err(|e| e.to_string())?;
        let footsteps = FootstepBank::new(&root)?;
        let mut cache = HashMap::new();
        let mut voices = Vec::with_capacity(clips.len());
        for clip in clips {
            let result = (|| {
                if !clip.range.is_finite() || clip.range <= 0. || !clip.volume_db.is_finite() {
                    return Err("invalid range or gain".to_string());
                }
                let mut data = load(&root, clip, &mut cache)?;
                if clip.looping {
                    data = data.loop_region(..);
                }
                let builder = SpatialTrackBuilder::new()
                    .distances((clip.range.min(2.) * 0.5, clip.range))
                    .volume(clip.volume_db.clamp(-60., 0.))
                    .sound_capacity(8)
                    .sub_track_capacity(1);
                let track = manager
                    .add_spatial_sub_track(&listener, [0.; 3], builder)
                    .map_err(|e| e.to_string())?;
                Ok(Voice {
                    track,
                    data,
                    handle: None,
                    autoplay: clip.autoplay,
                })
            })();
            voices.push(
                result
                    .map_err(|e| eprintln!("Audio {}: {e}", clip.file.display()))
                    .ok(),
            );
        }
        Ok(Self {
            manager,
            listener,
            reverb,
            wet: 0.,
            voices,
            footsteps,
            initialized: false,
        })
    }
    fn apply(&mut self, update: &Update) {
        let tween = Tween {
            duration: if self.initialized {
                Duration::from_millis(8)
            } else {
                Duration::ZERO
            },
            ..Tween::default()
        };
        self.initialized = true;
        self.listener.set_position(update.eye.to_array(), tween);
        self.listener
            .set_orientation(update.rotation.to_array(), tween);
        if (update.wet - self.wet).abs() > 0.001 {
            self.reverb.set_mix(
                Mix(update.wet),
                Tween {
                    duration: Duration::from_millis(75),
                    ..Tween::default()
                },
            );
            self.wet = update.wet;
        }
        for (voice, source) in self.voices.iter_mut().zip(&update.sources) {
            let Some(v) = voice else {
                continue;
            };
            v.track.set_position(source.position.to_array(), tween);
            let start = std::mem::take(&mut v.autoplay);
            if let Some(play) = source.command.or(start.then_some(true)) {
                if let Some(mut handle) = v.handle.take() {
                    handle.stop(tween);
                }
                if play {
                    v.handle = v.track.play(v.data.clone()).ok();
                }
            }
        }
        if let Some(step) = update.step {
            let sound = self
                .footsteps
                .next_clip(step.surface, step.sprinting, step.landing);
            let _ = self.manager.play(sound);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kira::backend::Renderer;
    struct Capture(Option<Renderer>);
    impl Backend for Capture {
        type Settings = bool;
        type Error = ();
        fn setup(fail: bool, _: usize) -> Result<(Self, u32), ()> {
            if fail {
                return Err(());
            }
            Ok((Self(None), 24000))
        }
        fn start(&mut self, renderer: Renderer) -> Result<(), ()> {
            self.0 = Some(renderer);
            Ok(())
        }
    }

    fn demo() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/physics")
    }
    fn energy(m: &mut Mixer<Capture>) -> [f32; 2] {
        let renderer = m.manager.backend_mut().0.as_mut().unwrap();
        renderer.on_start_processing();
        let mut samples = [0.; 4096];
        renderer.process(&mut samples, 2);
        let mut power = [0.; 2];
        for pair in samples[2048..].chunks_exact(2) {
            for i in 0..2 {
                power[i] += pair[i] * pair[i];
            }
        }
        power
    }
    fn mixer() -> Mixer<Capture> {
        let clip = Emitter {
            file: "assets/hum.wav".into(),
            looping: true,
            autoplay: false,
            ..Emitter::default()
        };
        Mixer::new(AudioManagerSettings::default(), &demo(), &[clip]).unwrap()
    }

    #[test]
    fn spatial_audio_follows_listener_emitter_and_commands() {
        let mut m = mixer();
        let mut u = Update::default();
        u.sources[0].position = Vec3::X;
        m.apply(&u);
        assert!(energy(&mut m).iter().all(|x| *x < 1e-8));
        u.sources[0].command = Some(true);
        m.apply(&u);
        let [l, r] = energy(&mut m);
        assert!(r > l * 2. && r > 0.001, "right {l} {r}");
        u.sources[0].command = None;
        u.rotation = Quat::from_rotation_y(std::f32::consts::PI);
        m.apply(&u);
        let [l, r] = energy(&mut m);
        assert!(l > r * 2., "left {l} {r}");
        u.sources[0].position = Vec3::X * 30.;
        m.apply(&u);
        assert!(energy(&mut m).iter().all(|x| *x < 1e-8));
        u.eye = Vec3::X * 29.;
        m.apply(&u);
        assert!(energy(&mut m)[0] > 0.001);
        u.sources[0].command = Some(false);
        m.apply(&u);
        assert!(energy(&mut m).iter().all(|x| *x < 1e-8));
    }

    #[test]
    fn reverb_leaves_a_tail_after_footstep() {
        let tail = |wet| {
            let mut m = mixer();
            m.apply(&Update {
                wet,
                step: Some(StepEvent {
                    sprinting: false,
                    landing: false,
                    surface: FootstepSurface::Grass,
                }),
                ..Update::default()
            });
            assert!(energy(&mut m)[0] > 0.001);
            for _ in 0..3 {
                energy(&mut m);
            }
            energy(&mut m)[0]
        };
        assert!(tail(0.) < 1e-8);
        assert!(tail(0.5) > 1e-6);
    }

    #[test]
    fn oriented_zone_fades_and_steps_require_ground_travel() {
        let t = Transform {
            scale: Vec3::new(6., 4., 2.),
            rotation: Quat::from_rotation_y(std::f32::consts::FRAC_PI_2),
            ..Transform::IDENTITY
        };
        let zone = ReverbZone { mix: 0.6, fade: 1. };
        assert!((wetness(zone, t, Vec3::X * 0.5) - 0.3).abs() < 0.001);
        assert!(wetness(zone, t, Vec3::X * 2.) < 0.001);
        assert!(wetness(zone, t, Vec3::Z * 2.) > 0.59);
        let mut stride = Stride::default();
        assert!(stride.advance(Vec3::ZERO, true, false).is_none());
        assert!(stride.advance(Vec3::X, true, false).is_none());
        assert_eq!(stride.advance(Vec3::X * 1.7, true, false), Some(false));
        assert!(stride.advance(Vec3::X * 2., false, false).is_none());
        assert!(stride.advance(Vec3::X * 3., true, true).is_none());
        assert!(stride.advance(Vec3::X * 3., true, true).is_none());
        assert!(stride.advance(Vec3::X * 4., true, true).is_none());
        assert_eq!(stride.advance(Vec3::X * 4.2, true, true), Some(false));
        // Airborne for >= 8 ticks followed by touchdown triggers a soft landing thud.
        for _ in 0..8 {
            assert!(stride.advance(Vec3::X * 4.2, false, false).is_none());
        }
        assert_eq!(stride.advance(Vec3::X * 4.2, true, false), Some(true));
    }

    #[test]
    fn queue_pressure_preserves_pending_commands_and_live_transforms() {
        let mut world = World::default();
        let id = world.spawn((SceneId(77), Transform::IDENTITY));
        let (tx, rx) = mpsc::sync_channel(1);
        let mut audio = SceneAudio {
            tx,
            sources: vec![(77, id)],
            zones: vec![(77, id, ReverbZone::default())],
            stride: Stride::default(),
            update: Update::default(),
        };
        audio.sync(&world, Vec3::ZERO, Quat::IDENTITY, |_| false);
        audio.command(77, true);
        audio.sync(&world, Vec3::ZERO, Quat::IDENTITY, |_| false);
        let first = rx.try_recv().unwrap();
        assert!(first.wet > 0.3 && first.sources[0].command.is_none());
        world.get_mut::<Transform>(id).unwrap().translation = Vec3::X;
        audio.sync(&world, Vec3::ZERO, Quat::IDENTITY, |_| false);
        let second = rx.try_recv().unwrap();
        assert_eq!(second.sources[0].command, Some(true));
        assert_eq!(second.sources[0].position, Vec3::X);
        assert!(second.wet < 0.001);
        audio.sync(&world, Vec3::ZERO, Quat::IDENTITY, |_| true);
        assert_eq!(rx.try_recv().unwrap().sources[0].command, Some(false));
    }

    #[test]
    fn failed_device_and_bad_files_are_nonfatal() {
        let settings = AudioManagerSettings {
            backend_settings: true,
            ..AudioManagerSettings::default()
        };
        assert!(Mixer::<Capture>::new(settings, &demo(), &[]).is_err());
        let clips =
            ["missing.wav", "../physics/assets/hum.wav", "assets/hum.wav"].map(|p| Emitter {
                file: p.into(),
                ..Emitter::default()
            });
        let m = Mixer::<Capture>::new(AudioManagerSettings::default(), &demo(), &clips).unwrap();
        assert!(m.voices[0].is_none() && m.voices[1].is_none() && m.voices[2].is_some());
    }
}
