@group(0) @binding(0) var frame_texture: texture_2d<f32>;
@group(0) @binding(1) var frame_sampler: sampler;
// Top-left clip coordinate and signed clip-space size.
struct Geometry {
    rectangle: vec4<f32>,
    transform: vec4<f32>,
}
@group(0) @binding(2) var<uniform> geometry: Geometry;

struct VertexOutput {
    @builtin(position) position: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@vertex
fn vertex(@builtin(vertex_index) index: u32) -> VertexOutput {
    let corners = array(
        vec2(0.0, 0.0), vec2(0.0, 1.0), vec2(1.0, 0.0),
        vec2(1.0, 0.0), vec2(0.0, 1.0), vec2(1.0, 1.0),
    );
    let uv = corners[index];
    let rectangle = geometry.rectangle;
    let m = geometry.transform;
    let delta = uv - vec2(0.5);
    let source = vec2(dot(m.xy, delta), dot(m.zw, delta)) + vec2(0.5);
    return VertexOutput(vec4(rectangle.xy + uv * rectangle.zw, 0.0, 1.0), source);
}

@fragment
fn fragment(input: VertexOutput) -> @location(VIDEO_OUTPUT_LOCATION) vec4<f32> {
    let pixel = textureSample(frame_texture, frame_sampler, input.uv);
    if VIDEO_SRGB_TARGET {
        let linear = select(pixel.rgb / 12.92,
            pow((pixel.rgb + 0.055) / 1.055, vec3(2.4)), pixel.rgb > vec3(0.04045));
        return vec4(linear, pixel.a);
    }
    return pixel;
}
