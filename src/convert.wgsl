struct Params {
    // Visible rectangle in luma pixels.
    rect: vec4<f32>,
    // Y offset/scale, chroma center/scale.
    levels: vec4<f32>,
    // Kr, Kb, and multiplier for the normalized plane representation.
    matrix: vec4<f32>,
}

@group(0) @binding(0) var luma: texture_2d<f32>;
@group(0) @binding(1) var chroma: texture_2d<f32>;
@group(0) @binding(2) var<uniform> params: Params;

struct Vertex {
    @builtin(position) position: vec4<f32>,
    @location(0) uv: vec2<f32>,
}

@vertex
fn vertex(@builtin(vertex_index) index: u32) -> Vertex {
    let uv = vec2<f32>(f32((index << 1u) & 2u), f32(index & 2u));
    return Vertex(vec4<f32>(uv * vec2<f32>(2.0, -2.0) + vec2<f32>(-1.0, 1.0), 0.0, 1.0), uv);
}

@fragment
fn fragment(input: Vertex) -> @location(0) vec4<f32> {
    let pos = vec2<i32>(params.rect.xy + input.uv * params.rect.zw);
    let y = (textureLoad(luma, pos, 0).r * params.matrix.z - params.levels.x) * params.levels.y;
    let uv = (textureLoad(chroma, pos / 2, 0).rg * params.matrix.z - params.levels.z) * params.levels.w;
    let kr = params.matrix.x;
    let kb = params.matrix.y;
    let r = y + (2.0 - 2.0 * kr) * uv.y;
    let b = y + (2.0 - 2.0 * kb) * uv.x;
    let g = (y - kr * r - kb * b) / (1.0 - kr - kb);
    return vec4<f32>(clamp(vec3<f32>(r, g, b), vec3<f32>(0.0), vec3<f32>(1.0)), 1.0);
}
