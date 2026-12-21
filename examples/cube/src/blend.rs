//! Development-only Blender import. The window thread only receives finished uploads.
use ferrix_render::character::{Character, CharacterRenderer};
use std::{
    collections::BTreeMap,
    env, fs, io,
    path::{Path, PathBuf},
    process::Command,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant, SystemTime},
};

const SCRIPT: &str = include_str!("../../../tools/export_glb.py");
const POLL: Duration = Duration::from_millis(180);
type Stamp = (SystemTime, u64);
type Snapshot = BTreeMap<PathBuf, Stamp>;

fn stamp(path: &Path) -> io::Result<Stamp> {
    let meta = fs::symlink_metadata(path)?;
    if !meta.is_file() {
        return Err(io::Error::other("expected regular Blender file"));
    }
    Ok((meta.modified()?, meta.len()))
}

fn scan(path: &Path, files: &mut Snapshot) -> io::Result<()> {
    let kind = fs::symlink_metadata(path)?.file_type();
    if kind.is_dir() {
        for entry in fs::read_dir(path)? {
            let entry = entry?;
            if !matches!(
                entry.file_name().to_str(),
                Some(".git" | "target" | ".ferrix_cache")
            ) {
                scan(&entry.path(), files)?;
            }
        }
    } else if kind.is_file()
        && path
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("blend"))
    {
        files.insert(path.to_owned(), stamp(path)?);
    }
    Ok(())
}

struct Source {
    workspace: PathBuf,
    root: PathBuf,
    portrait: bool,
}

impl Source {
    fn new(path: &str) -> super::Result<Self> {
        let workspace = env::current_dir()?.canonicalize()?;
        let root = Path::new(path).canonicalize()?;
        if !root.starts_with(&workspace)
            || (!root.is_dir()
                && !root
                    .extension()
                    .is_some_and(|e| e.eq_ignore_ascii_case("blend")))
        {
            return Err(
                "expected a .blend file or asset directory under the current directory".into(),
            );
        }
        Ok(Self {
            workspace,
            root,
            portrait: env::args().any(|a| a == "--portrait"),
        })
    }

    fn output(&self, path: &Path) -> super::Result<PathBuf> {
        let relative = path.strip_prefix(&self.workspace)?;
        Ok(self
            .workspace
            .join(".ferrix_cache/cooked")
            .join(relative)
            .with_extension("glb"))
    }

    fn cook<T>(
        &self,
        path: &Path,
        expected: Stamp,
        stop: &AtomicBool,
        prepare: impl FnOnce(Character) -> super::Result<T>,
    ) -> super::Result<T> {
        let output = self.output(path)?;
        let dir = output.parent().ok_or("missing cache directory")?;
        fs::create_dir_all(dir)?;
        if !dir.canonicalize()?.starts_with(&self.workspace) {
            return Err("cache outside workspace".into());
        }
        let temp = tempfile::tempdir_in(dir)?;
        let script = temp.path().join("export_glb.py");
        let glb = temp.path().join("asset.glb");
        fs::write(&script, SCRIPT)?;
        let blender = env::var_os("FERRIX_BLENDER").unwrap_or_else(|| {
            let mac = "/Applications/Blender.app/Contents/MacOS/Blender";
            if cfg!(target_os = "macos") && Path::new(mac).is_file() {
                mac.into()
            } else {
                "blender".into()
            }
        });
        let mut child = Command::new(blender)
            .args(["-b", "--factory-startup", "--disable-autoexec"])
            .arg(path)
            .args(["--python-exit-code", "1", "--python"])
            .arg(script)
            .arg("--")
            .arg(&glb)
            .spawn()
            .map_err(|e| format!("cannot launch Blender ({e}), set FERRIX_BLENDER"))?;
        let start = Instant::now();
        loop {
            if stop.load(Ordering::Relaxed) || start.elapsed() > Duration::from_secs(180) {
                let _ = child.kill();
                let _ = child.wait();
                return Err("Blender cancelled or timed out".into());
            }
            if let Some(status) = child.try_wait()? {
                if !status.success() {
                    return Err(format!("Blender exited with {status}").into());
                }
                break;
            }
            thread::sleep(Duration::from_millis(40));
        }
        let bytes = fs::read(&glb)?;
        let mut asset = if self.portrait {
            Character::portrait(&bytes)?
        } else {
            Character::load(&bytes, None)?
        };
        let clusters = asset.cook_meshlets()?;
        let prepared = prepare(asset)?;
        // A save during export invalidates both the cache candidate and its GPU buffers.
        if stop.load(Ordering::Relaxed) || stamp(path)? != expected {
            return Err("superseded export".into());
        }
        fs::rename(glb, &output)?;
        println!("Cooked {} | {clusters} meshlets", output.display());
        Ok(prepared)
    }
}

pub fn once(path: &str) -> super::Result<()> {
    let source = Source::new(path)?;
    let mut files = Snapshot::new();
    scan(&source.root, &mut files)?;
    if files.is_empty() {
        return Err("no .blend files found".into());
    }
    let mut failures = 0;
    for (path, version) in files {
        if let Err(e) = source.cook(&path, version, &AtomicBool::new(false), |_| Ok(())) {
            eprintln!("{}: {e}", path.display());
            failures += 1;
        }
    }
    if failures > 0 {
        return Err(format!("{failures} Blender exports failed").into());
    }
    Ok(())
}

/// Require two identical observations, including after deletion and atomic replacement.
#[derive(Default)]
struct Changes {
    previous: Snapshot,
    attempted: Snapshot,
}
impl Changes {
    fn stable(&mut self, current: Snapshot) -> Vec<(PathBuf, Stamp)> {
        self.attempted.retain(|p, _| current.contains_key(p));
        let mut changed = Vec::new();
        for (p, v) in &current {
            if self.previous.get(p) == Some(v) && self.attempted.get(p) != Some(v) {
                self.attempted.insert(p.clone(), *v);
                changed.push((p.clone(), *v));
            }
        }
        self.previous = current;
        changed.sort_by_key(|(_, v)| *v);
        changed
    }
}

pub struct Watch {
    pub ready: mpsc::Receiver<CharacterRenderer>,
    stop: Arc<AtomicBool>,
    worker: Option<thread::JoinHandle<()>>,
    pub size: [u32; 2],
    pub loaded: bool,
}

impl Watch {
    pub fn start(
        path: &str,
        device: wgpu::Device,
        format: wgpu::TextureFormat,
        size: [u32; 2],
    ) -> super::Result<Self> {
        let source = Source::new(path)?;
        let (send, ready) = mpsc::sync_channel(1);
        let stop = Arc::new(AtomicBool::new(false));
        let cancel = stop.clone();
        let worker = thread::Builder::new()
            .name("blend-cook".into())
            .spawn(move || {
                let mut changes = Changes::default();
                while !cancel.load(Ordering::Relaxed) {
                    let mut files = Snapshot::new();
                    match scan(&source.root, &mut files) {
                        Ok(()) => {}
                        Err(e) if e.kind() == io::ErrorKind::NotFound => files.clear(),
                        Err(e) => {
                            eprintln!("Blender scan: {e}");
                            thread::sleep(POLL);
                            continue;
                        }
                    }
                    for (p, v) in changes.stable(files) {
                        if cancel.load(Ordering::Relaxed) {
                            return;
                        }
                        if stamp(&p).ok() != Some(v) {
                            continue;
                        }
                        let cooked = source.cook(&p, v, &cancel, |asset| {
                            Ok(CharacterRenderer::new_with_refit(
                                &device, format, size[0], size[1], asset,
                            )?)
                        });
                        match cooked {
                            Ok(mut renderer) => loop {
                                match send.try_send(renderer) {
                                    Ok(()) => break,
                                    Err(mpsc::TrySendError::Full(r))
                                        if !cancel.load(Ordering::Relaxed) =>
                                    {
                                        renderer = r;
                                        thread::sleep(Duration::from_millis(16));
                                    }
                                    Err(_) => return,
                                }
                            },
                            Err(e) if !cancel.load(Ordering::Relaxed) => {
                                eprintln!("Keeping previous model, {}: {e}", p.display());
                            }
                            Err(_) => return,
                        }
                    }
                    thread::sleep(POLL);
                }
            })?;
        Ok(Self {
            ready,
            stop,
            worker: Some(worker),
            size,
            loaded: false,
        })
    }
}
impl Drop for Watch {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn debounce_replacement_and_recreation() {
        let mut changes = Changes::default();
        let snapshot =
            |size| BTreeMap::from([(PathBuf::from("hero.blend"), (SystemTime::UNIX_EPOCH, size))]);
        assert_eq!(changes.stable(snapshot(1)).len(), 0);
        assert_eq!(changes.stable(snapshot(2)).len(), 0);
        assert_eq!(changes.stable(snapshot(2)).len(), 1);
        assert_eq!(changes.stable(snapshot(2)).len(), 0);
        assert_eq!(changes.stable(Snapshot::new()).len(), 0);
        assert_eq!(changes.stable(snapshot(2)).len(), 0);
        assert_eq!(changes.stable(snapshot(2)).len(), 1);
    }
    #[test]
    fn recursive_sources_keep_distinct_paths() {
        let dir = tempfile::tempdir().unwrap();
        let source = Source {
            workspace: dir.path().into(),
            root: dir.path().into(),
            portrait: false,
        };
        for folder in ["a", "b", ".ferrix_cache"] {
            let root = dir.path().join(folder);
            fs::create_dir(&root).unwrap();
            for file in ["Hero.BLEND", "Hero.blend1", "Hero.glb"] {
                fs::write(root.join(file), []).unwrap();
            }
        }
        let mut files = Snapshot::new();
        scan(dir.path(), &mut files).unwrap();
        assert_eq!(files.len(), 2);
        let paths: Vec<_> = files.keys().map(|p| source.output(p).unwrap()).collect();
        assert_ne!(paths[0], paths[1]);
        assert!(paths[0].ends_with(".ferrix_cache/cooked/a/Hero.glb"));
    }
}
