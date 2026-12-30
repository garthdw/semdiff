fn density(depth: f32) -> f32 {
    let scaled = depth * ;
    return exp(-scaled);
}

fn blend(color: vec3<f32>, fog: vec3<f32>, depth: f32) -> vec3<f32> {
    return mix(fog, color, saturate(density(depth)));
}
