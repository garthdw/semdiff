import package::noise::{fade, hash};
import package::light::{Light, shade};

@if(WAVES)
const WAVE_HEIGHT = 0.3;

fn water(uv: vec2f) -> vec4f {
    let depth = fade(uv.y) + hash(uv) * 0.1;
    @if(FOAM && WAVES) return vec4f(1.0);
    return shade(depth);
}
