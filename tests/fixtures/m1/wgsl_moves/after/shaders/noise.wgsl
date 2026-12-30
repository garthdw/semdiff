fn stripes(x: f32) -> f32 {
    return step(0.5, fract(x));
}

fn hash(point: vec2<f32>) -> f32 {
    return fract(sin(dot(point, vec2<f32>(12.9898, 78.233))) * 43758.547);
}

fn fade(t: f32) -> f32 {
    return t * t * (3.0 - 2.0 * t);
}
