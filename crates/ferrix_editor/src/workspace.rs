//! Independent, debounced workspace and shader reloads, outside the frame loop.
use ferrix_render::CubeProgram;
use serde::Deserialize;
use std::{fs, path::Path, time::Duration};

#[derive(Deserialize, Debug, PartialEq, Default)]
#[serde(default, deny_unknown_fields)]
pub struct Workspace {
    pub layout: Layout,
    pub palette: Palette,
    pub keys: Keys,
}

#[derive(Deserialize, Debug, PartialEq, Copy, Clone)]
#[serde(default, deny_unknown_fields)]
#[allow(clippy::struct_excessive_bools)] // Independent visibility switches.
pub struct Layout {
    pub browser: bool,
    pub inspector: bool,
    pub browser_width: u16,
    pub inspector_width: u16,
    pub assets_height: u16,
    pub toolbar: bool,
    pub status: bool,
}

#[derive(Deserialize, Debug, PartialEq, Copy, Clone)]
#[serde(default, deny_unknown_fields)]
pub struct Palette {
    pub panel: u32,
    pub bar: u32,
    pub border: u32,
    pub muted: u32,
    pub accent: u32,
    pub text: u32,
    pub chrome: u32,
}

#[derive(Deserialize, Debug, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct Keys {
    pub move_tool: String,
    pub rotate: String,
    pub scale: String,
    pub grab: String,
    pub play: String,
    pub frame: String,
    pub panels: String,
    pub save: String,
    pub undo: String,
    pub redo: String,
    pub space_mode: String,
}

impl Default for Layout {
    fn default() -> Self {
        Self {
            browser: true,
            inspector: true,
            browser_width: 222,
            inspector_width: 260,
            assets_height: 204,
            toolbar: true,
            status: true,
        }
    }
}
impl Default for Palette {
    fn default() -> Self {
        Self {
            panel: 0x14_14_18,
            bar: 0x1c_1c_22,
            border: 0x27_27_2f,
            muted: 0x8a_8a_96,
            accent: 0x3b_82_f6,
            text: 0xf4_f4_f6,
            chrome: 0x0e_0e_10,
        }
    }
}
impl Default for Keys {
    fn default() -> Self {
        Self {
            move_tool: "w".into(),
            rotate: "e".into(),
            scale: "r".into(),
            grab: "g".into(),
            play: "space".into(),
            frame: "f".into(),
            panels: "tab".into(),
            save: "s".into(),
            undo: "z".into(),
            redo: "y".into(),
            space_mode: "`".into(),
        }
    }
}

impl Keys {
    pub fn labels(&self) -> [gpui::SharedString; 3] {
        [
            ("Move", &self.move_tool),
            ("Rotate", &self.rotate),
            ("Scale", &self.scale),
        ]
        .map(|(action, key)| format!("{action} {}", key.to_ascii_uppercase()).into())
    }
    fn bindings(&self, command: bool) -> impl Iterator<Item = (&str, &'static str)> {
        let commands: [(&str, &str); 4] = [
            (&self.save, "s"),
            (&self.undo, "z"),
            (&self.redo, "y"),
            (&self.space_mode, "`"),
        ];
        let plain: [(&str, &str); 7] = [
            (&self.move_tool, "w"),
            (&self.rotate, "e"),
            (&self.scale, "r"),
            (&self.grab, "g"),
            (&self.play, "space"),
            (&self.frame, "f"),
            (&self.panels, "tab"),
        ];
        commands
            .into_iter()
            .take(if command { 4 } else { 0 })
            .chain(plain.into_iter().take(if command { 0 } else { 7 }))
    }
    pub fn action(&self, key: &str, command: bool) -> Option<&str> {
        self.bindings(command)
            .find(|(k, _)| *k == key || (*k == "`" && key == "~"))
            .map(|(_, a)| a)
    }
}

impl Workspace {
    fn parse(source: &str, ron_format: bool) -> Result<Self, String> {
        let config: Self = if ron_format {
            ron::from_str(source).map_err(|e| e.to_string())?
        } else {
            toml::from_str(source).map_err(|e| e.to_string())?
        };
        let l = config.layout;
        if !(190..=320).contains(&l.browser_width)
            || !(250..=360).contains(&l.inspector_width)
            || !(160..=300).contains(&l.assets_height)
        {
            return Err("dock dimensions outside supported range".into());
        }
        let p = config.palette;
        if [
            p.panel, p.bar, p.border, p.muted, p.accent, p.text, p.chrome,
        ]
        .iter()
        .any(|c| *c > 0xff_ff_ff)
        {
            return Err("expected 24-bit RGB colors".into());
        }
        for command in [false, true] {
            let mut used = std::collections::BTreeSet::new();
            for (k, _) in config.keys.bindings(command) {
                if !(matches!(k, "space" | "tab" | "`")
                    || k.len() == 1 && k.as_bytes()[0].is_ascii_lowercase())
                    || !used.insert(k)
                {
                    return Err(format!("invalid or duplicate shortcut {k:?}"));
                }
            }
        }
        Ok(config)
    }
}

pub enum Update {
    Config(Result<Box<Workspace>, String>),
    Shader(Result<CubeProgram, String>),
    Hud(Result<Box<ferrix_ui::UiTree>, String>),
}

fn read(path: &Path) -> Result<Option<String>, String> {
    match fs::read_to_string(path) {
        Ok(s) => Ok(Some(s)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("{} {e}", path.display())),
    }
}

type Source = Result<Option<(bool, String)>, String>;
fn config(root: &Path) -> Source {
    match (
        read(&root.join("editor.toml"))?,
        read(&root.join("editor.ron"))?,
    ) {
        (Some(_), Some(_)) => Err("choose either editor.toml or editor.ron".into()),
        (Some(s), None) => Ok(Some((false, s))),
        (None, Some(s)) => Ok(Some((true, s))),
        _ => Ok(None),
    }
}

fn hud_source(root: &Path) -> Source {
    match (read(&root.join("hud.ron"))?, read(&root.join("hud.json"))?) {
        (Some(s), _) => Ok(Some((false, s))),
        (None, Some(s)) => Ok(Some((true, s))),
        _ => Ok(None),
    }
}

#[derive(Default)]
struct Changes {
    observed: Option<Source>,
    delivered: Option<Source>,
}
impl Changes {
    fn stable(&mut self, value: Source) -> bool {
        if self.observed.as_ref() != Some(&value) {
            self.observed = Some(value);
            return false;
        }
        if self.delivered.as_ref() == Some(&value) {
            return false;
        }
        let initial_empty = self.delivered.is_none() && matches!(value, Ok(None));
        self.delivered = Some(value);
        !initial_empty
    }
}

pub fn watch(
    device: wgpu::Device,
    root: std::path::PathBuf,
) -> Result<async_channel::Receiver<Update>, String> {
    let (tx, rx) = async_channel::bounded(2);
    std::thread::Builder::new()
        .name("Ferrix workspace".into())
        .spawn(move || {
            let mut layout = Changes::default();
            let mut shader = Changes::default();
            let mut hud = Changes::default();
            let read_shader = || read(&root.join("viewport.wgsl")).map(|v| v.map(|s| (false, s)));
            while !tx.is_closed() {
                let input = config(&root);
                if layout.stable(input.clone()) {
                    let result = input.and_then(|v| {
                        v.map_or_else(
                            || Ok(Workspace::default()),
                            |(ron, s)| Workspace::parse(&s, ron),
                        )
                    });
                    if tx
                        .send_blocking(Update::Config(result.map(Box::new)))
                        .is_err()
                    {
                        break;
                    }
                }
                let source = read_shader();
                if shader.stable(source.clone()) {
                    let result = source.as_ref().map_err(Clone::clone).and_then(|v| {
                        pollster::block_on(CubeProgram::compile(
                            &device,
                            wgpu::TextureFormat::Bgra8UnormSrgb,
                            v.as_ref().map(|(_, s)| s.as_str()),
                        ))
                    });
                    if source != read_shader() {
                        shader.delivered = None;
                    } else if tx.send_blocking(Update::Shader(result)).is_err() {
                        break;
                    }
                }
                let hud_in = hud_source(&root);
                if hud.stable(hud_in.clone()) {
                    let result = hud_in.and_then(|v| {
                        v.map_or_else(
                            || Ok(crate::canvas::default_hud_tree()),
                            |(is_json, s)| crate::canvas::parse_tree(&s, is_json),
                        )
                    });
                    if tx.send_blocking(Update::Hud(result.map(Box::new))).is_err() {
                        break;
                    }
                }
                std::thread::sleep(Duration::from_millis(150));
            }
        })
        .map_err(|e| e.to_string())?;
    Ok(rx)
}

impl crate::Editor {
    pub fn reload(&mut self, update: Update) {
        match update {
            Update::Config(Ok(next)) => {
                if next.layout != self.workspace.layout {
                    self.cancel();
                    self.drag = None;
                    self.resizing = None;
                    self.panels = !self.scene_preview;
                    self.left = f32::from(next.layout.browser_width);
                    self.right = f32::from(next.layout.inspector_width);
                    self.bottom_height = f32::from(next.layout.assets_height);
                }
                self.tool_labels = next.keys.labels();
                self.workspace = *next;
                self.log_console(crate::LogLevel::Info, "Workspace reloaded");
                eprintln!("Workspace reloaded");
            }
            Update::Shader(Ok(program)) => {
                self.viewport.replacement = Some(Box::new(program));
                self.log_console(crate::LogLevel::Info, "Viewport shader compiled");
                eprintln!("Viewport shader compiled");
            }
            Update::Hud(Ok(tree)) => {
                self.canvas.apply_external(*tree);
                self.log_console(crate::LogLevel::Info, "HUD layout reloaded");
                eprintln!("HUD layout reloaded");
            }
            Update::Config(Err(e)) => {
                self.log_console(
                    crate::LogLevel::Error,
                    format!("Workspace reload rejected: {e}"),
                );
                eprintln!("Workspace reload rejected: {e}");
            }
            Update::Shader(Err(e)) => {
                self.log_console(
                    crate::LogLevel::Error,
                    format!("Shader reload rejected: {e}"),
                );
                eprintln!("Shader reload rejected: {e}");
            }
            Update::Hud(Err(e)) => {
                self.log_console(crate::LogLevel::Error, format!("HUD reload rejected: {e}"));
                eprintln!("HUD reload rejected: {e}");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn partial_formats_match_and_defaults_preserve_shortcuts() {
        assert_eq!(
            Workspace::parse(include_str!("../editor.toml"), false).unwrap(),
            Workspace::default()
        );
        let a = Workspace::parse(
            "[layout]\nbrowser=false\n[palette]\naccent=0xff8000\n[keys]\nmove_tool='s'",
            false,
        )
        .unwrap();
        let b = Workspace::parse(
            r#"(layout:(browser:false),palette:(accent:0xff8000),keys:(move_tool:"s"))"#,
            true,
        )
        .unwrap();
        assert_eq!(a, b);
        assert!(!a.layout.browser);
        assert_eq!(a.keys.action("s", false), Some("w"));
        assert_eq!(a.keys.action("s", true), Some("s"));
        assert_eq!(a.keys.action("w", false), None);
    }

    #[test]
    fn invalid_workspace_is_rejected_as_a_unit() {
        for source in [
            "[layout]\nbrowser_width=0",
            "[palette]\naccent=0x1000000",
            "[keys]\nrotate='w'",
            "[keys]\nsave='escape'",
            "[keys]\nunknown='d'",
            "[layout",
        ] {
            assert!(Workspace::parse(source, false).is_err(), "{source}");
        }
    }

    #[test]
    fn stable_saves_coalesce_and_deletion_restores_defaults() {
        let mut changes = Changes::default();
        let apply = |s: &str| Ok(Some((false, s.to_owned())));
        assert!(!changes.stable(Ok(None)));
        assert!(!changes.stable(Ok(None)));
        assert!(!changes.stable(apply("partial")));
        assert!(!changes.stable(apply("complete")));
        assert!(changes.stable(apply("complete")));
        assert!(!changes.stable(apply("complete")));
        assert!(!changes.stable(Ok(None)));
        assert!(changes.stable(Ok(None)));
    }
}
