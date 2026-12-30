import package::noise::fade;
import package::light::{Light, shade};

@if(WAVES)
const WAVE_HEIGHT = 0.2;

fn water(uv: vec2f) -> vec4f {
    let depth = fade(uv.y);
    @if(FOAM) return vec4f(1.0);
    return shade(depth);
}
