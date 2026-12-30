#define_import_path shop::sky
#import shop::view
#import shop::sun

#ifdef STARS
const STAR_COUNT: u32 = 200u;
#endif

fn sky(direction: vec3<f32>) -> vec3<f32> {
    var color = mix(horizon, zenith, direction.y);
#ifdef STARS
    color += stars(direction) * twinkle;
#endif
#ifdef SUN
    color += sun(direction);
#endif
    return color;
}
