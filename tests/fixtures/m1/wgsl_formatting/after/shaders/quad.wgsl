struct Vertex {
    @builtin(position) position: vec4<f32>,
    @location(0) uv: vec2<f32>
}

@vertex
fn quad(
    @builtin(vertex_index) index: u32
) -> Vertex {
    let corner = vec2<f32>(
        f32(index & 1u),
        f32(index >> 1u)
    );
    return Vertex(vec4<f32>(corner * 2.0 - 1.0, 0.0, 1.0), corner);
}
