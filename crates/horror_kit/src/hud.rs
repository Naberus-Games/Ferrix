//! Post-upscale `ferrix_ui` horror HUD (flashlight battery, sprint stamina, reticle).
use crate::sim::FrameSnapshot;
use ferrix_ui::{
    Align, Dim, Direction, Edges, Justify, LayoutEngine, LayoutStyle, PaintStyle, Position, UiNode,
    UiRenderer, UiTree, Widget,
};
use std::{
    path::PathBuf,
    time::{Duration, Instant, SystemTime},
};

/// Build the declarative `ferrix_ui::UiTree` for the current horror frame snapshot.
#[must_use]
pub fn build_hud_tree(snap: FrameSnapshot) -> UiTree {
    let battery_pct = (snap.battery.clamp(0.0, 1.0) * 100.0).round();
    let stamina_pct = (snap.stamina.clamp(0.0, 1.0) * 100.0).round();
    let battery_color = if snap.battery < 0.22 {
        [0.95, 0.24, 0.26, 1.0]
    } else if snap.battery < 0.5 {
        [0.95, 0.72, 0.22, 1.0]
    } else {
        [0.42, 0.87, 0.80, 1.0]
    };
    let reticle_size = if snap.can_interact { 12.0 } else { 6.0 };
    let reticle_color = if snap.can_interact {
        [0.95, 0.78, 0.28, 0.95]
    } else {
        [0.85, 0.90, 0.95, 0.55]
    };

    UiTree::new(
        UiNode::new("horror_hud")
            .with_layout(LayoutStyle {
                direction: Direction::Column,
                width: Dim::Percent(100.0),
                height: Dim::Percent(100.0),
                padding: Edges::all(20.0),
                justify: Justify::End,
                ..LayoutStyle::default()
            })
            .with_children(vec![
                // Center crosshair / interact reticle (absolute positioned).
                UiNode::new("reticle_wrap")
                    .with_layout(LayoutStyle {
                        position: Position::Absolute,
                        width: Dim::Percent(100.0),
                        height: Dim::Percent(100.0),
                        inset: Edges::all(0.0),
                        justify: Justify::Center,
                        align: Align::Center,
                        ..LayoutStyle::default()
                    })
                    .with_children(vec![
                        UiNode::new("reticle")
                            .with_layout(LayoutStyle {
                                width: Dim::Px(reticle_size),
                                height: Dim::Px(reticle_size),
                                ..LayoutStyle::default()
                            })
                            .with_style(PaintStyle {
                                fill: (!snap.can_interact).then_some(reticle_color),
                                border_color: Some(reticle_color),
                                border_width: if snap.can_interact { 2.0 } else { 1.0 },
                                radius: reticle_size * 0.5,
                                opacity: 1.0,
                            }),
                    ]),
                // Bottom-left vitals card (battery + stamina).
                UiNode::new("vitals")
                    .with_layout(LayoutStyle {
                        direction: Direction::Column,
                        width: Dim::Px(216.0),
                        padding: Edges::xy(12.0, 10.0),
                        gap: [0.0, 8.0],
                        ..LayoutStyle::default()
                    })
                    .with_style(PaintStyle {
                        fill: Some([0.05, 0.06, 0.09, 0.82]),
                        border_color: Some([0.28, 0.32, 0.40, 0.9]),
                        border_width: 1.0,
                        radius: 6.0,
                        opacity: 1.0,
                    })
                    .with_children(vec![
                        meter("battery_track", "battery_fill", battery_pct, battery_color),
                        meter(
                            "stamina_track",
                            "stamina_fill",
                            stamina_pct,
                            [0.45, 0.68, 0.94, 0.95],
                        ),
                    ]),
            ]),
    )
}

fn meter(track_id: &str, fill_id: &str, percent: f32, color: [f32; 4]) -> UiNode {
    UiNode::new(track_id)
        .with_layout(LayoutStyle {
            width: Dim::Percent(100.0),
            height: Dim::Px(8.0),
            clip: true,
            ..LayoutStyle::default()
        })
        .with_style(PaintStyle {
            fill: Some([0.12, 0.14, 0.18, 1.0]),
            radius: 4.0,
            ..PaintStyle::default()
        })
        .with_children(vec![
            UiNode::new(fill_id)
                .with_layout(LayoutStyle {
                    position: Position::Absolute,
                    width: Dim::Percent(percent),
                    height: Dim::Percent(100.0),
                    inset: Edges {
                        left: Some(0.0),
                        top: Some(0.0),
                        right: None,
                        bottom: None,
                    },
                    ..LayoutStyle::default()
                })
                .with_style(PaintStyle {
                    fill: Some(color),
                    radius: 4.0,
                    ..PaintStyle::default()
                }),
        ])
}

/// Reusable post-upscale HUD compositor for `horror_kit`.
pub struct HorrorHud {
    state: ferrix_ui::UiState,
    look: [f32; 2],
    live_meters: bool,
    engine: LayoutEngine,
    renderer: UiRenderer,
    overlay_engine: LayoutEngine,
    overlay_renderer: UiRenderer,
    last_loading_key: Option<(u32, u32, u32, usize, usize)>,
    last_fade_key: Option<(u32, u32, u32, u8)>,
    custom_path: Option<PathBuf>,
    custom_mtime: Option<SystemTime>,
    custom_tree: Option<UiTree>,
    custom_rev: u64,
    last_poll: Instant,
    last_key: Option<(u32, u32, u32, u8, u8, bool, u64)>,
}

impl HorrorHud {
    /// Create a `ferrix_ui` HUD renderer for the swapchain `format`.
    #[must_use]
    pub fn new(device: &wgpu::Device, format: wgpu::TextureFormat) -> Self {
        Self::with_custom_path(device, format, None)
    }

    /// Create a `ferrix_ui` HUD renderer that hot-reloads `<project>/.ferrix/hud.ron` when present.
    #[must_use]
    pub fn with_custom_path(
        device: &wgpu::Device,
        format: wgpu::TextureFormat,
        custom_path: Option<PathBuf>,
    ) -> Self {
        let mut hud = Self {
            state: ferrix_ui::UiState::default(),
            look: [1.; 2],
            live_meters: true,
            engine: LayoutEngine::new(),
            renderer: UiRenderer::new(device, format),
            overlay_engine: LayoutEngine::new(),
            overlay_renderer: UiRenderer::new(device, format),
            last_loading_key: None,
            last_fade_key: None,
            custom_path,
            custom_mtime: None,
            custom_tree: None,
            custom_rev: 0,
            last_poll: Instant::now(),
            last_key: None,
        };
        hud.poll_custom_hud(true);
        hud
    }

    /// Route a physical pointer event to the live HUD before camera handling.
    pub fn pointer(
        &mut self,
        event: ferrix_ui::Pointer,
    ) -> (bool, Option<ferrix_ui::UiAction<'_>>) {
        let result = self.state.pointer(&self.engine, event);
        match result.1 {
            Some(ferrix_ui::UiAction::Changed("sensitivity", value)) => {
                self.look[0] = 0.25 + 1.5 * value;
            }
            Some(ferrix_ui::UiAction::Selected("vertical_look", index)) => {
                self.look[1] = if index == 1 { -1. } else { 1. }
            }
            _ => {}
        }
        result
    }

    /// Current look multiplier and vertical direction.
    #[must_use]
    pub fn look(&self) -> [f32; 2] {
        self.look
    }

    fn poll_custom_hud(&mut self, force: bool) {
        let Some(path) = &self.custom_path else {
            return;
        };
        if !force && self.last_poll.elapsed() < Duration::from_secs(1) {
            return;
        }
        self.last_poll = Instant::now();
        let mtime = std::fs::metadata(path).ok().and_then(|m| m.modified().ok());
        if mtime != self.custom_mtime {
            self.custom_mtime = mtime;
            if let Ok(src) = std::fs::read_to_string(path) {
                if let Ok(tree) = UiTree::from_ron(&src) {
                    self.live_meters = has_meter(&tree.root);
                    self.look = [initial_sensitivity(&tree.root).unwrap_or(1.), 1.];
                    self.custom_tree = Some(tree);
                    self.custom_rev = self.custom_rev.wrapping_add(1);
                }
            } else {
                self.custom_tree = None;
                self.live_meters = true;
                self.look = [1.; 2];
                self.custom_rev = self.custom_rev.wrapping_add(1);
            }
        }
    }

    /// Re-solve layout only when dimensions, scale, or HUD state change, then composite post-upscale.
    ///
    /// # Panics
    /// Panics only if the internal built-in HUD tree fails validation.
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    pub fn encode(
        &mut self,
        gpu: (&wgpu::Device, &wgpu::Queue),
        encoder: &mut wgpu::CommandEncoder,
        target: &wgpu::TextureView,
        size: [u32; 2],
        scale_factor: f64,
        snap: FrameSnapshot,
    ) {
        let rev = self.custom_rev;
        self.poll_custom_hud(false);
        if rev != self.custom_rev {
            self.state = ferrix_ui::UiState::default();
        }
        let dirty = self.state.take_dirty();
        let [width, height] = size;
        let scale = scale_factor as f32;
        let bat_q = (snap.battery.clamp(0.0, 1.0) * 100.0).round() as u8;
        let sta_q = (snap.stamina.clamp(0.0, 1.0) * 100.0).round() as u8;
        let key = (
            width,
            height,
            scale.to_bits(),
            if self.live_meters { bat_q } else { 0 },
            if self.live_meters { sta_q } else { 0 },
            self.custom_tree.is_none() && snap.can_interact,
            self.custom_rev,
        );
        if self.last_key != Some(key) {
            let built_in;
            let tree = if let Some(custom) = &mut self.custom_tree {
                if self.live_meters {
                    bind_live_vitals(&mut custom.root, f32::from(bat_q), f32::from(sta_q));
                }
                &*custom
            } else {
                built_in = build_hud_tree(snap);
                &built_in
            };
            if self
                .engine
                .solve_with_state(tree, width, height, scale, &self.state)
                .is_ok()
            {
                self.renderer
                    .prepare(gpu.0, gpu.1, width, height, self.engine.instances());
            }
            self.last_key = Some(key);
        } else if dirty {
            self.engine.repaint(&self.state);
            self.renderer
                .prepare(gpu.0, gpu.1, width, height, self.engine.instances());
        }
        self.renderer.encode(encoder, target);
    }

    /// Render a clean full-screen scene loading screen with progress bar while parallel GLB
    /// workers finish decoding and uploading assets (prevents load-time pop-in).
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_precision_loss,
        clippy::cast_sign_loss
    )]
    pub fn encode_loading(
        &mut self,
        gpu: (&wgpu::Device, &wgpu::Queue),
        encoder: &mut wgpu::CommandEncoder,
        target: &wgpu::TextureView,
        size: [u32; 2],
        scale_factor: f64,
        progress: (usize, usize),
    ) {
        let (loaded, total) = progress;
        {
            let _clear_pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("Horror loading clear"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: target,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color {
                            r: 0.012,
                            g: 0.015,
                            b: 0.022,
                            a: 1.0,
                        }),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
        }
        let [width, height] = size;
        let scale = scale_factor as f32;
        let key = (width, height, scale.to_bits(), loaded, total);
        if self.last_loading_key != Some(key) {
            let pct = if total > 0 {
                ((loaded.min(total) as f32 / total as f32) * 100.0).clamp(4.0, 100.0)
            } else {
                100.0
            };
            let tree = build_loading_tree(loaded, total, pct);
            if self
                .overlay_engine
                .solve(&tree, width, height, scale)
                .is_ok()
            {
                self.overlay_renderer.prepare(
                    gpu.0,
                    gpu.1,
                    width,
                    height,
                    self.overlay_engine.instances(),
                );
            }
            self.last_loading_key = Some(key);
            self.last_fade_key = None;
        }
        self.overlay_renderer.encode(encoder, target);
    }

    /// Composite a smooth dark reveal fade (`alpha` in `0.0..=1.0`) right after loading finishes.
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    pub fn encode_fade(
        &mut self,
        gpu: (&wgpu::Device, &wgpu::Queue),
        encoder: &mut wgpu::CommandEncoder,
        target: &wgpu::TextureView,
        size: [u32; 2],
        scale_factor: f64,
        alpha: f32,
    ) {
        let clamped = alpha.clamp(0.0, 1.0);
        if clamped <= 0.004 {
            return;
        }
        let [width, height] = size;
        let scale = scale_factor as f32;
        let q = (clamped * 255.0).round() as u8;
        let key = (width, height, scale.to_bits(), q);
        if self.last_fade_key != Some(key) {
            let tree = UiTree::new(
                UiNode::new("reveal_fade")
                    .with_layout(LayoutStyle {
                        width: Dim::Percent(100.0),
                        height: Dim::Percent(100.0),
                        ..LayoutStyle::default()
                    })
                    .with_style(PaintStyle {
                        fill: Some([0.012, 0.015, 0.022, f32::from(q) / 255.0]),
                        ..PaintStyle::default()
                    }),
            );
            if self
                .overlay_engine
                .solve(&tree, width, height, scale)
                .is_ok()
            {
                self.overlay_renderer.prepare(
                    gpu.0,
                    gpu.1,
                    width,
                    height,
                    self.overlay_engine.instances(),
                );
            }
            self.last_fade_key = Some(key);
            self.last_loading_key = None;
        }
        self.overlay_renderer.encode(encoder, target);
    }
}

fn build_loading_tree(loaded: usize, total: usize, pct: f32) -> UiTree {
    let mut title = UiNode::new("loading_title")
        .with_layout(LayoutStyle {
            width: Dim::Percent(100.0),
            height: Dim::Px(22.0),
            ..LayoutStyle::default()
        })
        .with_widget(Widget::Label("LOADING SCENE".into()));
    title.font_size = 14.0;

    let mut subtitle = UiNode::new("loading_subtitle")
        .with_layout(LayoutStyle {
            width: Dim::Percent(100.0),
            height: Dim::Px(18.0),
            ..LayoutStyle::default()
        })
        .with_widget(Widget::Label(format!(
            "Streaming assets ({loaded} / {})",
            total.max(1)
        )));
    subtitle.font_size = 11.5;

    UiTree::new(
        UiNode::new("loading_root")
            .with_layout(LayoutStyle {
                direction: Direction::Column,
                width: Dim::Percent(100.0),
                height: Dim::Percent(100.0),
                justify: Justify::Center,
                align: Align::Center,
                ..LayoutStyle::default()
            })
            .with_children(vec![
                UiNode::new("loading_card")
                    .with_layout(LayoutStyle {
                        direction: Direction::Column,
                        width: Dim::Px(320.0),
                        padding: Edges::xy(20.0, 18.0),
                        gap: [0.0, 10.0],
                        ..LayoutStyle::default()
                    })
                    .with_style(PaintStyle {
                        fill: Some([0.05, 0.06, 0.09, 0.94]),
                        border_color: Some([0.24, 0.30, 0.40, 0.9]),
                        border_width: 1.0,
                        radius: 8.0,
                        opacity: 1.0,
                    })
                    .with_children(vec![
                        title,
                        meter(
                            "loading_track",
                            "loading_fill",
                            pct,
                            [0.42, 0.87, 0.80, 1.0],
                        ),
                        subtitle,
                    ]),
            ]),
    )
}

fn initial_sensitivity(node: &UiNode) -> Option<f32> {
    if let ("sensitivity", ferrix_ui::Widget::Slider(value)) = (node.id.as_str(), &node.widget) {
        return Some(0.25 + value * 1.5);
    }
    node.children.iter().find_map(initial_sensitivity)
}

fn has_meter(node: &UiNode) -> bool {
    matches!(
        node.id.as_str(),
        "health_fill" | "battery_fill" | "stamina_fill"
    ) || node.children.iter().any(has_meter)
}

fn bind_live_vitals(node: &mut UiNode, battery_pct: f32, stamina_pct: f32) {
    if node.id == "battery_fill" || node.id == "health_fill" {
        node.layout.width = Dim::Percent(battery_pct);
    } else if node.id == "stamina_fill" {
        node.layout.width = Dim::Percent(stamina_pct);
    }
    for child in &mut node.children {
        bind_live_vitals(child, battery_pct, stamina_pct);
    }
}
