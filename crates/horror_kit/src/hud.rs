//! Post-upscale `ferrix_ui` horror HUD (flashlight battery, sprint stamina, reticle).
use crate::sim::FrameSnapshot;
use ferrix_ui::{
    Align, Dim, Direction, Edges, Justify, LayoutEngine, LayoutStyle, PaintStyle, Position, UiNode,
    UiRenderer, UiTree,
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
    engine: LayoutEngine,
    renderer: UiRenderer,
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
            engine: LayoutEngine::new(),
            renderer: UiRenderer::new(device, format),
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
                    self.custom_tree = Some(tree);
                    self.custom_rev = self.custom_rev.wrapping_add(1);
                }
            } else {
                self.custom_tree = None;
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
        self.poll_custom_hud(false);
        let [width, height] = size;
        let scale = scale_factor as f32;
        let bat_q = (snap.battery.clamp(0.0, 1.0) * 100.0).round() as u8;
        let sta_q = (snap.stamina.clamp(0.0, 1.0) * 100.0).round() as u8;
        let key = (
            width,
            height,
            scale.to_bits(),
            bat_q,
            sta_q,
            snap.can_interact,
            self.custom_rev,
        );
        if self.last_key != Some(key) {
            let tree = if let Some(custom) = &self.custom_tree {
                let mut live = custom.clone();
                bind_live_vitals(&mut live.root, f32::from(bat_q), f32::from(sta_q));
                live
            } else {
                build_hud_tree(snap)
            };
            if self.engine.solve(&tree, width, height, scale).is_ok() {
                self.renderer
                    .prepare(gpu.0, gpu.1, width, height, self.engine.instances());
            }
            self.last_key = Some(key);
        }
        self.renderer.encode(encoder, target);
    }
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
