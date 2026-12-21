//! Opt-in `--ui` post-upscale `ferrix_ui` flexbox HUD preview.
use ferrix_ui::{
    Align, Dim, Direction, Edges, Justify, LayoutEngine, LayoutStyle, PaintStyle, Position, UiNode,
    UiRenderer, UiTree,
};

pub struct Overlay {
    tree: UiTree,
    engine: LayoutEngine,
    renderer: UiRenderer,
    cached: Option<(u32, u32, u32)>,
}

impl Overlay {
    pub fn new(device: &wgpu::Device, format: wgpu::TextureFormat) -> Self {
        Self {
            tree: demo_tree(),
            engine: LayoutEngine::new(),
            renderer: UiRenderer::new(device, format),
            cached: None,
        }
    }

    #[allow(clippy::cast_possible_truncation)]
    pub fn encode(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        target: &wgpu::TextureView,
        size: [u32; 2],
        scale_factor: f64,
    ) {
        let [width, height] = size;
        let scale = scale_factor as f32;
        let key = (width, height, scale.to_bits());
        if self.cached != Some(key) {
            self.engine
                .solve(&self.tree, width, height, scale)
                .expect("validated demo HUD");
            self.renderer
                .prepare(device, queue, width, height, self.engine.instances());
            self.cached = Some(key);
        }
        self.renderer.encode(encoder, target);
    }
}

fn demo_tree() -> UiTree {
    UiTree::new(
        UiNode::new("root")
            .with_layout(LayoutStyle {
                direction: Direction::Column,
                width: Dim::Percent(100.0),
                height: Dim::Percent(100.0),
                padding: Edges::all(20.0),
                justify: Justify::End,
                ..LayoutStyle::default()
            })
            .with_children(vec![
                UiNode::new("bottom_row")
                    .with_layout(LayoutStyle {
                        direction: Direction::Row,
                        width: Dim::Percent(100.0),
                        justify: Justify::SpaceBetween,
                        align: Align::End,
                        ..LayoutStyle::default()
                    })
                    .with_children(vec![
                        UiNode::new("vitals_card")
                            .with_layout(LayoutStyle {
                                direction: Direction::Column,
                                width: Dim::Px(220.0),
                                padding: Edges::xy(12.0, 10.0),
                                gap: [0.0, 8.0],
                                ..LayoutStyle::default()
                            })
                            .with_style(PaintStyle {
                                fill: Some([0.07, 0.09, 0.13, 0.84]),
                                border_color: Some([0.42, 0.87, 0.80, 0.9]),
                                border_width: 1.5,
                                radius: 8.0,
                                opacity: 1.0,
                            })
                            .with_children(vec![
                                bar("health_track", "health_fill", 78.0, [0.22, 0.85, 0.62, 1.0]),
                                bar(
                                    "stamina_track",
                                    "stamina_fill",
                                    54.0,
                                    [0.35, 0.68, 0.96, 1.0],
                                ),
                            ]),
                        UiNode::new("badge_pill")
                            .with_layout(LayoutStyle {
                                direction: Direction::Row,
                                width: Dim::Px(96.0),
                                height: Dim::Px(28.0),
                                padding: Edges::xy(10.0, 6.0),
                                gap: [8.0, 0.0],
                                align: Align::Center,
                                ..LayoutStyle::default()
                            })
                            .with_style(PaintStyle {
                                fill: Some([0.07, 0.09, 0.13, 0.84]),
                                border_color: Some([0.32, 0.37, 0.45, 0.95]),
                                border_width: 1.0,
                                radius: 14.0,
                                opacity: 1.0,
                            })
                            .with_children(vec![
                                UiNode::new("status_dot")
                                    .with_layout(LayoutStyle {
                                        width: Dim::Px(10.0),
                                        height: Dim::Px(10.0),
                                        ..LayoutStyle::default()
                                    })
                                    .with_style(PaintStyle {
                                        fill: Some([0.42, 0.87, 0.80, 1.0]),
                                        radius: 5.0,
                                        ..PaintStyle::default()
                                    }),
                                UiNode::new("status_bar")
                                    .with_layout(LayoutStyle {
                                        flex_grow: 1.0,
                                        height: Dim::Px(6.0),
                                        ..LayoutStyle::default()
                                    })
                                    .with_style(PaintStyle {
                                        fill: Some([0.82, 0.86, 0.92, 0.85]),
                                        radius: 3.0,
                                        ..PaintStyle::default()
                                    }),
                            ]),
                    ]),
            ]),
    )
}

fn bar(track_id: &str, fill_id: &str, percent: f32, color: [f32; 4]) -> UiNode {
    UiNode::new(track_id)
        .with_layout(LayoutStyle {
            width: Dim::Percent(100.0),
            height: Dim::Px(10.0),
            clip: true,
            ..LayoutStyle::default()
        })
        .with_style(PaintStyle {
            fill: Some([0.14, 0.17, 0.22, 1.0]),
            radius: 5.0,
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
                    radius: 5.0,
                    ..PaintStyle::default()
                }),
        ])
}
