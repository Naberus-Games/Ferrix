//! GPUI desktop launcher (`ferrix_hub`) matching Ferrix's floating-card charcoal UI,
//! with project creation, Finder/Explorer reveal, safe two-step deletion, and engine pinning.
use ferrix_hub::{
    AuthStatus, BlenderAddonStatus, CacheSummary, DiscoveredProject, ProjectTemplate,
    create_project, delete_project, detect_blender_addon, detect_gh_auth, discover_projects,
    pin_engine_version, project::DEFAULT_ENGINE_VERSION, rename_project, reveal_in_file_manager,
    summarize_cache,
};
use ferrix_storage::AssetCache;
use gpui::{
    App, Bounds, Context, Div, FocusHandle, FontWeight, KeyDownEvent, MouseButton, MouseDownEvent,
    Pixels, Point, Render, Window, WindowBounds, WindowOptions, div, prelude::*, px, rgb, size,
    svg,
};
use std::{
    env,
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};

const BG: u32 = 0x0e_0e_10;
const PANEL: u32 = 0x14_14_18;
const CARD: u32 = 0x1a_1a_20;
const ELEVATED: u32 = 0x23_23_2b;
const BORDER: u32 = 0x27_27_2f;
const MUTED: u32 = 0x8a_8a_96;
const ACCENT: u32 = 0x3b_82_f6;
const ACCENT_BG: u32 = 0x18_24_3a;
const ACCENT_BORDER: u32 = 0x2b_43_6e;
const DANGER: u32 = 0xe1_1d_48;
const TEXT: u32 = 0xf4_f4_f6;

macro_rules! svg_icon {
    ($path:literal) => {
        concat!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><path d=""#,
            $path,
            r#"" fill="none" stroke="white" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"/></svg>"#
        )
        .as_bytes()
    };
}

const LOGO_SVG: &[u8] = svg_icon!("M3 5h18l-3 4H7l-4-4M7 12h10l-3 4H7v5l-4-4v-5z");
const FOLDER_SVG: &[u8] =
    svg_icon!("M3 7a2 2 0 0 1 2-2h5l2 2h7a2 2 0 0 1 2 2v9a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2z");
const CACHE_SVG: &[u8] = svg_icon!(
    "M4 7c0-1.66 3.58-3 8-3s8 1.34 8 3-3.58 3-8 3-8-1.34-8-3zm0 5c0 1.66 3.58 3 8 3s8-1.34 8-3m-16 5c0 1.66 3.58 3 8 3s8-1.34 8-3"
);
const TOOLS_SVG: &[u8] =
    svg_icon!("M14.7 6.3a4 4 0 0 0-5.4 5.4l-5.6 5.6 2 2 5.6-5.6a4 4 0 0 0 5.4-5.4l-2.2 2.2-2-2z");

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    Projects,
    Cache,
    Toolchains,
}

struct HubApp {
    focus: FocusHandle,
    tab: Tab,
    selected_template: ProjectTemplate,
    confirm_delete: Option<PathBuf>,
    renaming: Option<(PathBuf, String)>,
    open_menu: Option<(PathBuf, Point<Pixels>)>,
    workspace_root: PathBuf,
    projects: Vec<DiscoveredProject>,
    cache: CacheSummary,
    auth: AuthStatus,
    blender: BlenderAddonStatus,
    notice: String,
    smoke_frames: Option<u32>,
}

fn find_workspace_bin(workspace_root: &Path, name: &str) -> Option<PathBuf> {
    if let Ok(exe) = env::current_exe()
        && let Some(dir) = exe.parent()
    {
        let sibling = dir.join(name);
        if sibling.exists() {
            return Some(sibling);
        }
    }
    for profile in ["release", "debug"] {
        let candidate = workspace_root.join("target").join(profile).join(name);
        if candidate.exists() {
            return Some(candidate);
        }
    }
    None
}

fn badge(text: String, bg_col: u32, fg_col: u32, border_col: u32) -> Div {
    div()
        .rounded(px(999.))
        .px(px(8.))
        .py(px(2.))
        .bg(rgb(bg_col))
        .border_1()
        .border_color(rgb(border_col))
        .text_size(px(11.))
        .text_color(rgb(fg_col))
        .child(text)
}

fn metric_card(label: &'static str, value: String) -> Div {
    div()
        .flex_1()
        .p(px(16.))
        .rounded(px(12.))
        .bg(rgb(CARD))
        .border_1()
        .border_color(rgb(BORDER))
        .flex()
        .flex_col()
        .gap(px(6.))
        .child(div().text_size(px(11.)).text_color(rgb(MUTED)).child(label))
        .child(
            div()
                .text_size(px(20.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(rgb(TEXT))
                .child(value),
        )
}

const fn reveal_label() -> &'static str {
    #[cfg(target_os = "macos")]
    {
        "Finder"
    }
    #[cfg(target_os = "windows")]
    {
        "Explorer"
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        "Files"
    }
}

impl HubApp {
    fn search_roots(&self) -> Vec<PathBuf> {
        vec![
            self.workspace_root.clone(),
            self.workspace_root.join(".ferrix/projects"),
        ]
    }

    fn new(focus: FocusHandle, smoke: bool) -> Self {
        let workspace_root = env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        let cache_store = AssetCache::default_user_cache();
        let roots = vec![
            workspace_root.clone(),
            workspace_root.join(".ferrix/projects"),
        ];
        let projects = discover_projects(&roots);
        let cache = summarize_cache(&cache_store);
        let auth = if smoke {
            AuthStatus::NotAuthenticated
        } else {
            detect_gh_auth()
        };
        let blender = detect_blender_addon(&workspace_root, None);
        Self {
            focus,
            tab: Tab::Projects,
            selected_template: ProjectTemplate::Starter,
            confirm_delete: None,
            renaming: None,
            open_menu: None,
            workspace_root,
            projects,
            cache,
            auth,
            blender,
            notice: "Ready".into(),
            smoke_frames: smoke.then_some(0),
        }
    }

    fn poll_external_changes(&mut self) -> bool {
        let roots = self.search_roots();
        let next_projects = discover_projects(&roots);
        let next_cache = summarize_cache(&AssetCache::default_user_cache());
        if next_projects != self.projects || next_cache != self.cache {
            self.projects = next_projects;
            self.cache = next_cache;
            if let Some(target) = &self.confirm_delete
                && !target.exists()
            {
                self.confirm_delete = None;
            }
            if let Some((target, _)) = &self.renaming
                && !target.exists()
            {
                self.renaming = None;
            }
            if let Some((target, _)) = &self.open_menu
                && !target.exists()
            {
                self.open_menu = None;
            }
            return true;
        }
        false
    }

    fn commit_rename(&mut self) {
        let Some((root, draft)) = self.renaming.take() else {
            return;
        };
        match rename_project(&root, &draft) {
            Ok(m) => {
                self.refresh();
                self.notice = format!("Renamed project to {:?}", m.name);
            }
            Err(err) => self.notice = format!("Rename failed: {err}"),
        }
    }

    fn handle_key(&mut self, event: &KeyDownEvent) -> bool {
        let Some((_, draft)) = &mut self.renaming else {
            return false;
        };
        let key = event.keystroke.key.as_str();
        match key {
            "escape" => {
                self.renaming = None;
                self.notice = "Rename cancelled".into();
                true
            }
            "enter" | "return" => {
                self.commit_rename();
                true
            }
            "backspace" => {
                draft.pop();
                true
            }
            "space" => {
                if draft.len() < 80 {
                    draft.push(' ');
                }
                true
            }
            _ => {
                if let Some(text) = &event.keystroke.key_char {
                    for ch in text.chars() {
                        if (ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | ' '))
                            && draft.len() < 80
                        {
                            draft.push(ch);
                        }
                    }
                    true
                } else {
                    false
                }
            }
        }
    }

    fn refresh(&mut self) {
        let roots = self.search_roots();
        self.projects = discover_projects(&roots);
        self.cache = summarize_cache(&AssetCache::default_user_cache());
        self.blender = detect_blender_addon(&self.workspace_root, None);
        self.confirm_delete = None;
        self.notice = format!("Found {} local project(s)", self.projects.len());
    }

    fn create_new_project(&mut self) {
        let slug = match self.selected_template {
            ProjectTemplate::Starter => "starter",
            ProjectTemplate::HorrorSlice => "horror",
            ProjectTemplate::Empty => "project",
        };
        let mut idx = 1u32;
        let dir = loop {
            let candidate = self
                .workspace_root
                .join(".ferrix/projects")
                .join(format!("{slug}_{idx}"));
            if !candidate.join(".ferrix/project.ron").exists() {
                break candidate;
            }
            idx += 1;
        };
        let name = format!("{} {idx}", self.selected_template.label());
        match create_project(&dir, &name, self.selected_template, DEFAULT_ENGINE_VERSION) {
            Ok(_) => {
                self.refresh();
                self.notice = format!("Created {name}");
            }
            Err(err) => self.notice = format!("Create failed: {err}"),
        }
    }

    fn delete_or_confirm(&mut self, root: &Path) {
        if self.confirm_delete.as_deref() == Some(root) {
            match delete_project(root) {
                Ok(()) => {
                    self.refresh();
                    self.notice = format!("Deleted {}", root.display());
                }
                Err(err) => self.notice = format!("Delete failed: {err}"),
            }
        } else {
            self.confirm_delete = Some(root.to_path_buf());
            self.notice = "Click Confirm? to permanently delete this project".into();
        }
    }

    fn open_project_in_editor(&mut self, project_dir: Option<&Path>) {
        self.open_project_in_editor_mode(project_dir, false);
    }

    fn open_project_in_editor_mode(&mut self, project_dir: Option<&Path>, play: bool) {
        let res = if let Some(bin) = find_workspace_bin(&self.workspace_root, "ferrix_editor") {
            let mut cmd = Command::new(bin);
            cmd.current_dir(&self.workspace_root);
            if let Some(dir) = project_dir {
                cmd.arg("--project").arg(dir);
            }
            if play {
                cmd.arg("--play");
            }
            cmd.spawn()
        } else {
            let mut cmd = Command::new("cargo");
            cmd.current_dir(&self.workspace_root).args([
                "run",
                "--release",
                "-p",
                "ferrix_editor",
                "--features",
                "editor",
            ]);
            if project_dir.is_some() || play {
                cmd.arg("--");
            }
            if let Some(dir) = project_dir {
                cmd.arg("--project").arg(dir);
            }
            if play {
                cmd.arg("--play");
            }
            cmd.spawn()
        };
        self.notice = match res {
            Ok(_) => {
                if play {
                    project_dir.map_or_else(
                        || "Launched Editor Play Mode".into(),
                        |d| format!("Launched {} in Play Mode", d.display()),
                    )
                } else {
                    project_dir.map_or_else(
                        || "Launched Ferrix Editor (Sandbox)".into(),
                        |d| format!("Opened {} in Ferrix Editor", d.display()),
                    )
                }
            }
            Err(err) => format!("Failed to launch editor: {err}"),
        };
    }

    fn launch_game(&mut self, template: ProjectTemplate, project_dir: &Path) {
        let scene_path = project_dir.join(".ferrix/sandbox.ron");
        let horror = template == ProjectTemplate::HorrorSlice;
        let res = if let Some(bin) = find_workspace_bin(&self.workspace_root, "horror_kit") {
            let mut cmd = Command::new(bin);
            cmd.current_dir(&self.workspace_root)
                .arg("--upscale")
                .arg("--scene")
                .arg(&scene_path);
            if horror {
                cmd.arg("--horror");
            }
            cmd.spawn()
        } else {
            let mut cmd = Command::new("cargo");
            cmd.current_dir(&self.workspace_root).args([
                "run",
                "--release",
                "--no-default-features",
                "-p",
                "horror_kit",
                "--",
                "--upscale",
                "--scene",
            ]);
            cmd.arg(&scene_path);
            if horror {
                cmd.arg("--horror");
            }
            cmd.spawn()
        };
        self.notice = match res {
            Ok(_) => format!("Playing {} (live scene)", project_dir.display()),
            Err(err) => format!("Failed to launch game: {err}"),
        };
    }

    fn top_bar(cx: &mut Context<Self>) -> Div {
        div()
            .flex()
            .items_center()
            .h(px(52.))
            .flex_none()
            .bg(rgb(BG))
            .px(px(16.))
            .border_b_1()
            .border_color(rgb(0x1b_1b_21))
            .gap(px(10.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_center()
                    .size(px(28.))
                    .rounded(px(8.))
                    .bg(rgb(ACCENT_BG))
                    .border_1()
                    .border_color(rgb(ACCENT_BORDER))
                    .child(
                        svg()
                            .data(LOGO_SVG)
                            .size(px(16.))
                            .text_color(rgb(0x38_bd_f8)),
                    ),
            )
            .child(
                div()
                    .font_weight(FontWeight::BOLD)
                    .text_size(px(15.))
                    .child("Ferrix Hub"),
            )
            .child(badge(
                format!("v{DEFAULT_ENGINE_VERSION}"),
                PANEL,
                MUTED,
                BORDER,
            ))
            .child(div().flex_1())
            .child(
                div()
                    .id("refresh-btn")
                    .cursor_pointer()
                    .rounded(px(8.))
                    .px(px(10.))
                    .py(px(5.))
                    .bg(rgb(PANEL))
                    .border_1()
                    .border_color(rgb(BORDER))
                    .text_size(px(12.))
                    .text_color(rgb(MUTED))
                    .hover(|s| s.bg(rgb(ELEVATED)).text_color(rgb(TEXT)))
                    .child("Refresh")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.refresh();
                        cx.notify();
                    })),
            )
    }

    fn rail(&self, cx: &mut Context<Self>) -> Div {
        let btn = |id: &'static str, data: &'static [u8], tab: Tab| {
            let active = self.tab == tab;
            div()
                .id(id)
                .flex()
                .items_center()
                .justify_center()
                .size(px(36.))
                .rounded_full()
                .cursor_pointer()
                .when(active, |s| {
                    s.bg(rgb(0x28_28_30))
                        .border_1()
                        .border_color(rgb(0x3a_3a_46))
                })
                .when(!active, |s| s.hover(|s| s.bg(rgb(CARD))))
                .child(svg().data(data).size(px(16.)).text_color(rgb(if active {
                    TEXT
                } else {
                    MUTED
                })))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.tab = tab;
                    this.confirm_delete = None;
                    cx.notify();
                }))
        };
        div()
            .flex()
            .flex_col()
            .items_center()
            .flex_none()
            .w(px(48.))
            .my(px(10.))
            .ml(px(10.))
            .py(px(8.))
            .gap(px(8.))
            .rounded(px(16.))
            .bg(rgb(PANEL))
            .border_1()
            .border_color(rgb(BORDER))
            .child(btn("rail-projects", FOLDER_SVG, Tab::Projects))
            .child(btn("rail-cache", CACHE_SVG, Tab::Cache))
            .child(btn("rail-tools", TOOLS_SVG, Tab::Toolchains))
    }

    fn menu_row(id: &'static str, label: String, danger: bool) -> gpui::Stateful<Div> {
        div()
            .id(id)
            .cursor_pointer()
            .rounded(px(6.))
            .px(px(10.))
            .py(px(6.))
            .text_size(px(12.))
            .text_color(rgb(if danger { 0xf8_71_71 } else { TEXT }))
            .hover(move |s| s.bg(rgb(if danger { 0x3a_18_20 } else { ELEVATED })))
            .child(label)
    }

    fn project_actions(&self, i: usize, proj: &DiscoveredProject, cx: &mut Context<Self>) -> Div {
        let open_root = proj.root.clone();
        let menu_root = proj.root.clone();
        let menu_open = self
            .open_menu
            .as_ref()
            .is_some_and(|(p, _)| p == &proj.root);
        div()
            .flex()
            .items_center()
            .gap(px(6.))
            .child(
                div()
                    .id(("open-btn", i))
                    .cursor_pointer()
                    .rounded(px(7.))
                    .px(px(12.))
                    .py(px(6.))
                    .bg(rgb(ACCENT))
                    .text_color(rgb(0xff_ff_ff))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_size(px(12.))
                    .hover(|s| s.bg(rgb(0x60_a5_fa)))
                    .child("Open")
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.open_menu = None;
                        this.open_project_in_editor(Some(&open_root));
                        cx.notify();
                    })),
            )
            .child(
                div()
                    .id(("more-btn", i))
                    .cursor_pointer()
                    .rounded(px(7.))
                    .px(px(10.))
                    .py(px(6.))
                    .bg(rgb(if menu_open { BORDER } else { ELEVATED }))
                    .border_1()
                    .border_color(rgb(BORDER))
                    .text_color(rgb(if menu_open { TEXT } else { MUTED }))
                    .text_size(px(12.))
                    .font_weight(FontWeight::BOLD)
                    .hover(|s| s.bg(rgb(BORDER)).text_color(rgb(TEXT)))
                    .child("···")
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, e: &MouseDownEvent, _, cx| {
                            if this
                                .open_menu
                                .as_ref()
                                .is_some_and(|(p, _)| p == &menu_root)
                            {
                                this.open_menu = None;
                            } else {
                                this.confirm_delete = None;
                                this.open_menu = Some((menu_root.clone(), e.position));
                            }
                            cx.stop_propagation();
                            cx.notify();
                        }),
                    ),
            )
    }

    #[allow(clippy::too_many_lines)]
    fn project_menu_overlay(&self, root: &Path, pos: Point<Pixels>, cx: &mut Context<Self>) -> Div {
        let Some(proj) = self.projects.iter().find(|p| p.root == root) else {
            return div();
        };
        let template = proj.manifest.template;
        let cur_name = proj.manifest.name.clone();
        let next_ver = if proj.manifest.engine_version == "0.1.0" {
            "0.1.0-nightly"
        } else {
            "0.1.0"
        };
        let confirming = self.confirm_delete.as_deref() == Some(root);
        let play_root = root.to_path_buf();
        let rename_root = root.to_path_buf();
        let reveal_root = root.to_path_buf();
        let pin_root = root.to_path_buf();
        let del_root = root.to_path_buf();

        let menu_x = (f32::from(pos.x) - 168.0).max(16.0);
        let menu_y = f32::from(pos.y) + 12.0;

        let menu = div()
            .absolute()
            .left(px(menu_x))
            .top(px(menu_y))
            .w(px(188.))
            .p(px(5.))
            .rounded(px(10.))
            .bg(rgb(0x18_18_1e))
            .border_1()
            .border_color(rgb(0x2f_2f_3a))
            .flex()
            .flex_col()
            .gap(px(2.))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|_, _, _, cx| cx.stop_propagation()),
            )
            .child(
                Self::menu_row("pm-play", "Play".into(), false).on_click(cx.listener(
                    move |this, _, _, cx| {
                        this.open_menu = None;
                        this.launch_game(template, &play_root);
                        cx.notify();
                    },
                )),
            )
            .child(
                Self::menu_row("pm-rename", "Rename".into(), false).on_click(cx.listener(
                    move |this, _, _, cx| {
                        this.open_menu = None;
                        this.renaming = Some((rename_root.clone(), cur_name.clone()));
                        this.notice = "Type new name, Enter to save, Esc to cancel".into();
                        cx.notify();
                    },
                )),
            )
            .child(
                Self::menu_row("pm-reveal", format!("Show in {}", reveal_label()), false).on_click(
                    cx.listener(move |this, _, _, cx| {
                        this.open_menu = None;
                        match reveal_in_file_manager(&reveal_root) {
                            Ok(()) => {
                                this.notice = format!("Revealed {}", reveal_root.display());
                            }
                            Err(e) => this.notice = format!("Reveal failed: {e}"),
                        }
                        cx.notify();
                    }),
                ),
            )
            .child(
                Self::menu_row("pm-pin", format!("Pin Engine {next_ver}"), false).on_click(
                    cx.listener(move |this, _, _, cx| {
                        this.open_menu = None;
                        match pin_engine_version(&pin_root, next_ver) {
                            Ok(_) => this.refresh(),
                            Err(e) => this.notice = format!("Pin failed: {e}"),
                        }
                        cx.notify();
                    }),
                ),
            )
            .child(div().h(px(1.)).my(px(3.)).bg(rgb(BORDER)))
            .child(
                div()
                    .id("pm-del")
                    .cursor_pointer()
                    .rounded(px(6.))
                    .px(px(10.))
                    .py(px(6.))
                    .text_size(px(12.))
                    .when(confirming, |s| {
                        s.bg(rgb(DANGER))
                            .text_color(rgb(0xff_ff_ff))
                            .font_weight(FontWeight::SEMIBOLD)
                    })
                    .when(!confirming, |s| {
                        s.text_color(rgb(0xf8_71_71))
                            .hover(|s| s.bg(rgb(0x3a_18_20)))
                    })
                    .child(if confirming {
                        "Confirm Delete?"
                    } else {
                        "Delete Project"
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let was_confirming =
                            this.confirm_delete.as_deref() == Some(del_root.as_path());
                        this.delete_or_confirm(&del_root);
                        if was_confirming {
                            this.open_menu = None;
                        }
                        cx.notify();
                    })),
            );

        div()
            .absolute()
            .inset_0()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.open_menu = None;
                    this.confirm_delete = None;
                    cx.notify();
                }),
            )
            .child(menu)
    }

    fn project_row(&self, i: usize, proj: &DiscoveredProject, cx: &mut Context<Self>) -> Div {
        let renaming_here = self
            .renaming
            .as_ref()
            .filter(|(p, _)| p == &proj.root)
            .map(|(_, draft)| draft.as_str());
        div()
            .flex()
            .items_center()
            .justify_between()
            .p(px(14.))
            .rounded(px(12.))
            .bg(rgb(CARD))
            .border_1()
            .border_color(rgb(if renaming_here.is_some() {
                ACCENT
            } else {
                BORDER
            }))
            .hover(|s| s.border_color(rgb(0x38_38_46)))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(5.))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .child(
                                div()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_size(px(14.))
                                    .when(renaming_here.is_some(), |s| {
                                        s.px(px(6.))
                                            .py(px(2.))
                                            .rounded(px(5.))
                                            .bg(rgb(BG))
                                            .border_1()
                                            .border_color(rgb(ACCENT))
                                    })
                                    .child(renaming_here.map_or_else(
                                        || proj.manifest.name.clone(),
                                        |d| format!("{d}|"),
                                    )),
                            )
                            .child(badge(
                                format!("v{}", proj.manifest.engine_version),
                                ACCENT_BG,
                                0x60_a5_fa,
                                ACCENT_BORDER,
                            ))
                            .child(badge(
                                proj.manifest.template.label().into(),
                                ELEVATED,
                                MUTED,
                                BORDER,
                            )),
                    )
                    .child(
                        div()
                            .text_size(px(11.))
                            .text_color(rgb(MUTED))
                            .child(format!(
                                "{}  ·  {} asset(s) ({} B)",
                                proj.root.display(),
                                proj.locked_assets,
                                proj.locked_bytes
                            )),
                    ),
            )
            .child(self.project_actions(i, proj, cx))
    }

    fn template_selector(&self, cx: &mut Context<Self>) -> Div {
        let mut bar = div()
            .flex()
            .items_center()
            .gap(px(3.))
            .p(px(3.))
            .rounded(px(9.))
            .bg(rgb(BG))
            .border_1()
            .border_color(rgb(BORDER));
        for (id, tpl) in [
            ("tpl-starter", ProjectTemplate::Starter),
            ("tpl-horror", ProjectTemplate::HorrorSlice),
            ("tpl-empty", ProjectTemplate::Empty),
        ] {
            let active = self.selected_template == tpl;
            bar = bar.child(
                div()
                    .id(id)
                    .cursor_pointer()
                    .rounded(px(6.))
                    .px(px(10.))
                    .py(px(5.))
                    .text_size(px(12.))
                    .when(active, |s| {
                        s.bg(rgb(ELEVATED))
                            .text_color(rgb(TEXT))
                            .font_weight(FontWeight::MEDIUM)
                    })
                    .when(!active, |s| {
                        s.text_color(rgb(MUTED)).hover(|s| s.text_color(rgb(TEXT)))
                    })
                    .child(tpl.label())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.selected_template = tpl;
                        cx.notify();
                    })),
            );
        }
        div().flex().child(bar)
    }

    fn projects_view(&self, cx: &mut Context<Self>) -> Div {
        let mut list = div().flex().flex_col().gap(px(10.));
        if self.projects.is_empty() {
            list = list.child(
                div()
                    .p(px(22.))
                    .rounded(px(12.))
                    .bg(rgb(CARD))
                    .border_1()
                    .border_color(rgb(BORDER))
                    .text_color(rgb(MUTED))
                    .child(
                        "No local workspaces yet. Pick a template above and click + New Project.",
                    ),
            );
        } else {
            for (i, proj) in self.projects.iter().enumerate() {
                list = list.child(self.project_row(i, proj, cx));
            }
        }

        div()
            .flex()
            .flex_col()
            .flex_1()
            .p(px(22.))
            .gap(px(16.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(2.))
                            .child(
                                div()
                                    .font_weight(FontWeight::BOLD)
                                    .text_size(px(18.))
                                    .child("Projects"),
                            )
                            .child(
                                div()
                                    .text_size(px(12.))
                                    .text_color(rgb(MUTED))
                                    .child("Create, reveal in Finder/Explorer, open, or delete local Ferrix projects"),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .gap(px(8.))
                            .child(
                                div()
                                    .id("new-proj")
                                    .cursor_pointer()
                                    .rounded(px(8.))
                                    .px(px(14.))
                                    .py(px(7.))
                                    .bg(rgb(ACCENT))
                                    .text_color(rgb(0xff_ff_ff))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_size(px(12.))
                                    .hover(|s| s.bg(rgb(0x60_a5_fa)))
                                    .child("+ New Project")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.create_new_project();
                                        cx.notify();
                                    })),
                            )
                            .child(
                                div()
                                    .id("launch-ed")
                                    .cursor_pointer()
                                    .rounded(px(8.))
                                    .px(px(12.))
                                    .py(px(7.))
                                    .bg(rgb(CARD))
                                    .border_1()
                                    .border_color(rgb(BORDER))
                                    .text_size(px(12.))
                                    .hover(|s| s.bg(rgb(ELEVATED)))
                                    .child("Open Sandbox")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.open_project_in_editor(None);
                                        cx.notify();
                                    })),
                            ),
                    ),
            )
            .child(self.template_selector(cx))
            .child(list)
    }

    fn cache_view(&self) -> Div {
        div()
            .flex()
            .flex_col()
            .flex_1()
            .p(px(22.))
            .gap(px(16.))
            .child(
                div()
                    .font_weight(FontWeight::BOLD)
                    .text_size(px(18.))
                    .child("Asset Cache"),
            )
            .child(
                div()
                    .flex()
                    .gap(px(12.))
                    .child(metric_card(
                        "CACHED BLOBS",
                        self.cache.object_count.to_string(),
                    ))
                    .child(metric_card(
                        "DEDUPLICATED SIZE",
                        format!("{} B", self.cache.total_bytes),
                    )),
            )
            .child(
                div()
                    .p(px(14.))
                    .rounded(px(12.))
                    .bg(rgb(CARD))
                    .border_1()
                    .border_color(rgb(BORDER))
                    .text_size(px(12.))
                    .text_color(rgb(MUTED))
                    .child(format!("Cache Root: {}", self.cache.root.display())),
            )
    }

    fn toolchains_view(&self) -> Div {
        let status_row = |title: &'static str, detail: String, ok: bool| {
            div()
                .flex()
                .items_center()
                .justify_between()
                .p(px(14.))
                .rounded(px(12.))
                .bg(rgb(CARD))
                .border_1()
                .border_color(rgb(BORDER))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(2.))
                        .child(div().font_weight(FontWeight::MEDIUM).child(title))
                        .child(
                            div()
                                .text_size(px(11.))
                                .text_color(rgb(MUTED))
                                .child(detail),
                        ),
                )
                .child(badge(
                    if ok { "Ready" } else { "Optional" }.into(),
                    if ok { ACCENT_BG } else { ELEVATED },
                    if ok { 0x60_a5_fa } else { MUTED },
                    if ok { ACCENT_BORDER } else { BORDER },
                ))
        };
        div()
            .flex()
            .flex_col()
            .flex_1()
            .p(px(22.))
            .gap(px(12.))
            .child(
                div()
                    .font_weight(FontWeight::BOLD)
                    .text_size(px(18.))
                    .mb(px(4.))
                    .child("Toolchains & Integrations"),
            )
            .child(status_row(
                "Ferrix Engine Pin",
                format!("Default version {DEFAULT_ENGINE_VERSION}"),
                true,
            ))
            .child(status_row(
                "GitHub CLI Auth",
                self.auth.label(),
                matches!(self.auth, AuthStatus::Authenticated { .. }),
            ))
            .child(status_row(
                "Blender AI MCP Add-on",
                if self.blender.source_dir.is_some() {
                    "tools/blender/ferrix_blender available".into()
                } else {
                    "Not found in current workspace".into()
                },
                self.blender.source_dir.is_some(),
            ))
    }
}

impl Render for HubApp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some(frames) = &mut self.smoke_frames {
            *frames += 1;
            if *frames >= 5 {
                println!("Ferrix Hub smoke passed | {} frames", *frames);
                cx.quit();
            } else {
                window.request_animation_frame();
            }
        }
        let body = match self.tab {
            Tab::Projects => self.projects_view(cx),
            Tab::Cache => self.cache_view(),
            Tab::Toolchains => self.toolchains_view(),
        };
        div()
            .flex()
            .flex_col()
            .size_full()
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                if this.handle_key(event) {
                    cx.stop_propagation();
                    cx.notify();
                }
            }))
            .bg(rgb(BG))
            .text_color(rgb(TEXT))
            .text_size(px(13.))
            .child(Self::top_bar(cx))
            .child(
                div().flex().flex_1().min_h_0().child(self.rail(cx)).child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_w_0()
                        .m(px(10.))
                        .rounded(px(14.))
                        .overflow_hidden()
                        .bg(rgb(PANEL))
                        .border_1()
                        .border_color(rgb(BORDER))
                        .child(body),
                ),
            )
            .child(
                div()
                    .h(px(28.))
                    .px(px(16.))
                    .flex()
                    .items_center()
                    .bg(rgb(BG))
                    .border_t_1()
                    .border_color(rgb(0x1b_1b_21))
                    .text_size(px(11.))
                    .text_color(rgb(MUTED))
                    .child(self.notice.clone()),
            )
            .when_some(self.open_menu.as_ref(), |s, (root, pos)| {
                s.child(self.project_menu_overlay(root, *pos, cx))
            })
    }
}

fn main() {
    let smoke = env::args().any(|a| a == "--smoke-test");
    gpui_platform::application().run(move |cx: &mut App| {
        cx.on_window_closed(|cx, _| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();
        let bounds = Bounds::centered(None, size(px(1020.), px(640.)), cx);
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                window_min_size: Some(size(px(780.), px(480.))),
                ..WindowOptions::default()
            },
            move |window, cx| {
                window.set_window_title("Ferrix Hub");
                let focus = cx.focus_handle();
                window.focus(&focus, cx);
                cx.new(|cx| {
                    if !smoke {
                        cx.spawn(async move |this, cx| {
                            loop {
                                cx.background_executor().timer(Duration::from_secs(1)).await;
                                if this
                                    .update(cx, |hub: &mut HubApp, cx| {
                                        if hub.poll_external_changes() {
                                            cx.notify();
                                        }
                                    })
                                    .is_err()
                                {
                                    break;
                                }
                            }
                        })
                        .detach();
                    }
                    HubApp::new(focus, smoke)
                })
            },
        )
        .detach_and_log_err(cx);
        cx.activate(true);
    });
}
