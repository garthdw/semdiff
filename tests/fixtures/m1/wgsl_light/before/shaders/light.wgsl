const MAX_LIGHTS: u32 = 4u;

override exposure: f32 = 1.0;

struct Light {
    position: vec3<f32>,
    color: vec3<f32>,
}

@group(0) @binding(0) var<uniform> lights: array<Light, MAX_LIGHTS>;
@group(0) @binding(1) var shadow_map: texture_2d<f32>;

/// How much of a light reaches a point.
fn falloff(distance: f32) -> f32 {
    return 1.0 / (distance * distance);
}

fn tone_map(color: vec3<f32>) -> vec3<f32> {
    let scaled = color * exposure;
    return scaled / (scaled + vec3<f32>(1.0));
}

fn luminance(color: vec3<f32>) -> f32 {
    return dot(color, vec3<f32>(0.2126, 0.7152, 0.0722));
}

@fragment
fn shade(@location(0) position: vec3<f32>, @location(1) normal: vec3<f32>) -> @location(0) vec4<f32> {
    var sum = vec3<f32>(0.0);
    for (var i = 0u; i < MAX_LIGHTS; i++) {
        let to_light = lights[i].position - position;
        sum += lights[i].color * falloff(length(to_light));
    }
    return vec4<f32>(tone_map(sum), 1.0);
}
