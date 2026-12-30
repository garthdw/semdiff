#define_import_path shop::sky
#import shop::view

#ifdef STARS
const STAR_COUNT: u32 = 100u;
#endif

fn sky(direction: vec3<f32>) -> vec3<f32> {
    var color = mix(horizon, zenith, direction.y);
#ifdef STARS
    color += stars(direction);
#endif
    return color;
}
