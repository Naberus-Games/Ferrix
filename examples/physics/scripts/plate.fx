fn _on_trigger_enter(node, other) {
    if other == "2" {
        node.emissive = 3.0;
    }
    node
}

fn _on_trigger_exit(node, other) {
    if other == "2" {
        node.emissive = 0.0;
    }
    node
}
