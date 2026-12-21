fn _physics_process(node, dt) {
    let below = node.raycast(0.0, -1.0, 0.0, 5.0);
    if below.hit && below.id == "1" {
        node.emissive = clamp(1.0 - below.distance, 0.0, 1.0);
    }
    node
}

fn _on_collision_enter(node, other) {
    if other == "1" {
        node.vel_y = 8.0;
        node.play_audio();
    }
    node
}
