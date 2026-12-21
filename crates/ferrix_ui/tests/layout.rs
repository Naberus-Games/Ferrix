use ferrix_ui::{
    Align, Dim, Direction, Edges, Justify, LayoutEngine, LayoutStyle, PaintStyle, Position, Rect,
    UiError, UiNode, UiTree,
};

fn sample_hud() -> UiTree {
    UiTree::new(
        UiNode::new("root")
            .with_layout(LayoutStyle {
                direction: Direction::Column,
                width: Dim::Percent(100.0),
                height: Dim::Percent(100.0),
                padding: Edges::all(16.0),
                justify: Justify::SpaceBetween,
                ..LayoutStyle::default()
            })
            .with_children(vec![
                UiNode::new("top_bar")
                    .with_layout(LayoutStyle {
                        direction: Direction::Row,
                        height: Dim::Px(36.0),
                        padding: Edges::xy(12.0, 6.0),
                        gap: [8.0, 0.0],
                        align: Align::Center,
                        ..LayoutStyle::default()
                    })
                    .with_style(PaintStyle {
                        fill: Some([0.08, 0.1, 0.14, 0.88]),
                        border_color: Some([0.42, 0.87, 0.8, 1.0]),
                        border_width: 1.0,
                        radius: 6.0,
                        opacity: 1.0,
                    })
                    .with_children(vec![
                        UiNode::new("badge")
                            .with_layout(LayoutStyle {
                                width: Dim::Px(24.0),
                                height: Dim::Px(24.0),
                                ..LayoutStyle::default()
                            })
                            .with_style(PaintStyle {
                                fill: Some([0.42, 0.87, 0.8, 1.0]),
                                radius: 12.0,
                                ..PaintStyle::default()
                            }),
                        UiNode::new("spacer").with_layout(LayoutStyle {
                            flex_grow: 1.0,
                            height: Dim::Px(8.0),
                            ..LayoutStyle::default()
                        }),
                        UiNode::new("pill")
                            .with_layout(LayoutStyle {
                                width: Dim::Px(80.0),
                                height: Dim::Px(20.0),
                                ..LayoutStyle::default()
                            })
                            .with_style(PaintStyle {
                                fill: Some([0.16, 0.2, 0.28, 1.0]),
                                radius: 10.0,
                                ..PaintStyle::default()
                            }),
                    ]),
                UiNode::new("clip_box")
                    .with_layout(LayoutStyle {
                        width: Dim::Px(120.0),
                        height: Dim::Px(24.0),
                        clip: true,
                        ..LayoutStyle::default()
                    })
                    .with_style(PaintStyle {
                        fill: Some([0.1, 0.12, 0.16, 0.9]),
                        border_color: Some([0.3, 0.35, 0.42, 1.0]),
                        border_width: 1.0,
                        radius: 4.0,
                        opacity: 1.0,
                    })
                    .with_children(vec![
                        UiNode::new("overflow_fill")
                            .with_layout(LayoutStyle {
                                position: Position::Absolute,
                                width: Dim::Px(200.0),
                                height: Dim::Px(24.0),
                                inset: Edges {
                                    left: Some(0.0),
                                    top: Some(0.0),
                                    right: None,
                                    bottom: None,
                                },
                                ..LayoutStyle::default()
                            })
                            .with_style(PaintStyle {
                                fill: Some([0.9, 0.25, 0.25, 1.0]),
                                ..PaintStyle::default()
                            }),
                    ]),
            ]),
    )
}

#[test]
fn flexbox_layout_scales_to_physical_pixels_and_clips_children() {
    let tree = sample_hud();
    let mut engine = LayoutEngine::new();
    engine.solve(&tree, 1600, 1000, 2.0).unwrap();

    // Logical size is 800x500; padding 16 => physical 32.
    let top_bar = engine.find("top_bar").unwrap();
    assert_eq!(
        top_bar.bounds,
        Rect {
            x: 32.0,
            y: 32.0,
            width: 1536.0,
            height: 72.0,
        }
    );

    // Pill is pushed to the right inside top_bar (padding x=12 => 24px).
    let pill = engine.find("pill").unwrap();
    assert_eq!(pill.bounds.width, 160.0);
    assert_eq!(pill.bounds.height, 40.0);
    assert_eq!(pill.bounds.x + pill.bounds.width, 32.0 + 1536.0 - 24.0);

    // Clip box is at the bottom due to SpaceBetween (height 24 => 48px, bottom pad 32px).
    let clip_box = engine.find("clip_box").unwrap();
    assert_eq!(
        clip_box.bounds,
        Rect {
            x: 32.0,
            y: 1000.0 - 32.0 - 48.0,
            width: 240.0,
            height: 48.0,
        }
    );

    // Child overflows to 400px wide, but its clip rect is clamped to clip_box's 240px width.
    let overflow = engine.find("overflow_fill").unwrap();
    assert_eq!(overflow.bounds.width, 400.0);
    assert_eq!(overflow.clip, clip_box.bounds);

    // Hit testing respects clip bounds: inside clip_box hits overflow_fill; beyond hits root.
    assert_eq!(engine.hit_test(100.0, 940.0), Some("overflow_fill"));
    assert_eq!(engine.hit_test(350.0, 940.0), Some("root"));
    assert_eq!(
        engine.hit_test(pill.bounds.x + 10.0, pill.bounds.y + 10.0),
        Some("pill")
    );
}

#[test]
fn ron_round_trip_is_byte_identical() {
    let tree = sample_hud();
    let ron_a = tree.to_ron().unwrap();
    let parsed = UiTree::from_ron(&ron_a).unwrap();
    assert_eq!(tree, parsed);
    let ron_b = parsed.to_ron().unwrap();
    assert_eq!(ron_a, ron_b);
}

#[test]
fn validation_rejects_duplicate_ids_and_invalid_numbers() {
    let dup =
        UiTree::new(UiNode::new("root").with_children(vec![UiNode::new("a"), UiNode::new("a")]));
    assert!(matches!(dup.validate(), Err(UiError::DuplicateId(_))));

    let bad_color = UiTree::new(UiNode::new("root").with_style(PaintStyle {
        fill: Some([1.5, 0.0, 0.0, 1.0]),
        ..PaintStyle::default()
    }));
    assert!(matches!(
        bad_color.validate(),
        Err(UiError::InvalidNumber { field: "fill", .. })
    ));

    let blank = UiTree::new(UiNode::new("   "));
    assert!(matches!(blank.validate(), Err(UiError::InvalidId)));
}
