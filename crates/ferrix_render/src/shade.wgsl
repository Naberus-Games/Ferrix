fn shade(world: vec3f, local: vec3f, ground: bool, model: mat4x4f) -> vec4f {
    let grid = world.xz * 2.0;
    let width = max(fwidth(grid), vec2f(0.0001));
    if ground {
        let d = abs(fract(grid + 0.5) - 0.5) / width;
        let line = 1.0 - smoothstep(0.0, 1.1, min(d.x, d.y));
        let r2 = dot(world.xz, world.xz);
        let base = vec3f(0.008, 0.013, 0.025);
        let light = vec3f(0.025,0.055,0.085) * exp(-0.085*r2);
        let shadow = 1.0 - 0.87 * exp(-3.4*r2);
        return vec4f((base + light * (1.0 + line * 0.68)) * shadow, 1);
    }
    // Round the shading normals near the edges of the unit cube.
    let n = normalize(local - clamp(local,vec3f(-0.482),vec3f(0.482)));
    let normal = normalize((model * vec4f(n, 0)).xyz);
    let key = normalize(vec3f(-0.45,0.85,0.65));
    let diffuse = max(dot(normal,key),0.0);
    let rim = pow(max(dot(normal, normalize(vec3f(0.7,0.3,-0.65))),0.0),3.0);
    let albedo = mix(vec3f(0.012,0.16,0.49),vec3f(0.06,0.83,0.93),local.y + 0.5);
    let bevel = 1.0 - max(max(abs(n.x),abs(n.y)),abs(n.z));
    return vec4f(albedo * (0.28 + 0.92*diffuse) + vec3f(0.08,0.23,0.56)*rim + bevel*1.6,1);
}
