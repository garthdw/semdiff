fn shadow(position: vec3<f32>, bias: f32) -> f32 {
    let coords = position.xy * 0.5 + 0.5;
    let closest = textureSample(shadow_map, shadow_sampler, coords).r;
    lit = step(position.z - bias, closest);
    _ = bias;
    return lit;
}
