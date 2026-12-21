use ferrix_ui::{LayoutEngine, Pointer, UiAction, UiNode, UiState, UiTree, Widget};

fn demo() -> LayoutEngine {
    let tree = UiTree::from_ron(include_str!("../../../examples/physics/.ferrix/hud.ron")).unwrap();
    assert_eq!(UiTree::from_ron(&tree.to_ron().unwrap()).unwrap(), tree);
    let mut layout = LayoutEngine::new();
    layout.solve(&tree, 1280, 720, 2.).unwrap();
    layout
}

#[test]
fn captured_slider_and_menu_overlay() {
    let mut engine = demo();
    let mut ui = UiState::default();
    let b = engine.find("sensitivity").unwrap().bounds;
    ui.pointer(&engine, Pointer::Move(b.x, b.y + 1.));
    assert_eq!(
        ui.pointer(&engine, Pointer::Down).1,
        Some(UiAction::Changed("sensitivity", 0.))
    );
    assert_eq!(
        ui.pointer(&engine, Pointer::Move(1200., 700.)).1,
        Some(UiAction::Changed("sensitivity", 1.))
    );
    assert!(ui.pointer(&engine, Pointer::Up).0);
    let menu = engine.find("vertical_look").unwrap().bounds;
    ui.pointer(&engine, Pointer::Move(menu.x + 2., menu.y + 1.));
    ui.pointer(&engine, Pointer::Down);
    ui.pointer(&engine, Pointer::Up);
    let count = engine.instances().len();
    engine.repaint(&ui);
    assert!(engine.instances().len() > count);
    ui.pointer(
        &engine,
        Pointer::Move(menu.x + 2., menu.y + 2.5 * menu.height),
    );
    ui.pointer(&engine, Pointer::Down);
    assert_eq!(
        ui.pointer(&engine, Pointer::Up).1,
        Some(UiAction::Selected("vertical_look", 1))
    );
    engine.repaint(&ui);
    assert_eq!(engine.find("vertical_look").unwrap().bounds, menu);
}

#[test]
fn buttons_require_release_inside_and_cancel_on_focus_loss() {
    let engine = demo();
    let mut ui = UiState::default();
    let b = engine.find("flashlight").unwrap().bounds;
    let inside = Pointer::Move(b.x + 10., b.y + 10.);
    for event in [Pointer::Cancel, Pointer::Move(0., 0.)] {
        ui.pointer(&engine, inside);
        assert!(ui.pointer(&engine, Pointer::Down).0);
        ui.pointer(&engine, event);
        assert_eq!(ui.pointer(&engine, Pointer::Up).1, None);
    }
    ui.pointer(&engine, inside);
    assert!(ui.take_dirty());
    ui.pointer(&engine, inside);
    assert!(!ui.take_dirty());
    ui.pointer(&engine, Pointer::Down);
    assert_eq!(
        ui.pointer(&engine, Pointer::Up).1,
        Some(UiAction::Click("flashlight"))
    );
}

#[test]
fn invalid_controls_rejected_and_legacy_panels_unchanged() {
    for w in [
        Widget::Menu(vec![]),
        Widget::Menu(vec![" ".into()]),
        Widget::Slider(f32::NAN),
        Widget::Slider(1.1),
    ] {
        assert!(
            UiTree::new(UiNode::new("bad").with_widget(w))
                .validate()
                .is_err()
        );
    }
    let old = UiTree::from_ron(r#"(version:1,root:(id:"old"))"#).unwrap();
    assert!(!old.to_ron().unwrap().contains("widget"));
}

#[test]
fn clipped_controls_ignore_input_outside_their_parent() {
    use ferrix_ui::{Dim, LayoutStyle, Position};
    let tree = UiTree::new(
        UiNode::new("clip")
            .with_layout(LayoutStyle {
                width: Dim::Px(40.),
                height: Dim::Px(20.),
                clip: true,
                ..LayoutStyle::default()
            })
            .with_children(vec![
                UiNode::new("child")
                    .with_layout(LayoutStyle {
                        position: Position::Absolute,
                        width: Dim::Px(100.),
                        height: Dim::Px(20.),
                        ..LayoutStyle::default()
                    })
                    .with_widget(Widget::Button("Hidden".into())),
            ]),
    );
    let mut engine = LayoutEngine::new();
    engine.solve(&tree, 200, 60, 1.).unwrap();
    let mut ui = UiState::default();
    assert!(!ui.pointer(&engine, Pointer::Move(40., 10.)).0);
    assert!(!ui.pointer(&engine, Pointer::Down).0);
    assert!(ui.pointer(&engine, Pointer::Move(39., 10.)).0);
    assert!(engine.instances().iter().all(|q| q.clip[2] <= 40.));
}
