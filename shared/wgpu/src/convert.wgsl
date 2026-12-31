struct Params {
    // Visible rectangle in luma pixels.
    rect: vec4<f32>,
    // Y offset/scale, chroma center/scale.
    levels: vec4<f32>,
    // Kr, Kb, and multiplier for the normalized plane representation.
    matrix: vec4<f32>,
    color: vec4<f32>,
    field: vec4<f32>,
}

@group(0) @binding(0) var luma: texture_2d<f32>;
@group(0) @binding(1) var chroma: texture_2d<f32>;
@group(0) @binding(2) var<uniform> params: Params;

@group(0) @binding(3) var monitor: texture_3d<f32>;

fn calibrated(rgb: vec3<f32>) -> vec3<f32> {
    if params.color.w == 0.0 { return rgb; }
    let p = rgb * 32.0;
    let i = min(vec3<i32>(p), vec3(31));
    let f = p - vec3<f32>(i);
    var planes: array<vec3<f32>,2>;
    for (var z=0; z<2; z++) {
        let a = textureLoad(monitor,i+vec3(0,0,z),0).rgb;
        let b = textureLoad(monitor,i+vec3(1,0,z),0).rgb;
        let c = textureLoad(monitor,i+vec3(0,1,z),0).rgb;
        let d = textureLoad(monitor,i+vec3(1,1,z),0).rgb;
        planes[z] = mix(mix(a,b,f.x),mix(c,d,f.x),f.y);
    }
    return mix(planes[0],planes[1],f.z);
}

struct Vertex {
    @builtin(position) position: vec4<f32>,
    @location(0) uv: vec2<f32>,
}

@vertex
fn vertex(@builtin(vertex_index) index: u32) -> Vertex {
    let uv = vec2<f32>(f32((index << 1u) & 2u), f32(index & 2u));
    return Vertex(vec4<f32>(uv * vec2<f32>(2.0, -2.0) + vec2<f32>(-1.0, 1.0), 0.0, 1.0), uv);
}

// Decode PQ into absolute cd/m², or apply the HLG reference 1000-nit OOTF.
// For HDR use a luminance-preserving shoulder with 203-nit diffuse white.
fn display_rgb(rgb: vec3<f32>) -> vec3<f32> {
    if params.color.z != 0.0 { return rgb; }
    let transfer = params.color.y;
    let hdr = transfer == 16.0 || transfer == 18.0;
    let bt2020 = params.color.x == 9.0;
    if !hdr && !bt2020 { return rgb; }
    var linear: vec3<f32>;
    if transfer == 16.0 {
        let p = pow(rgb, vec3(32.0 / 2523.0));
        linear = 10000.0 * pow(max(p - 0.8359375, vec3(0.0)) /
            (18.8515625 - 18.6875 * p), vec3(16384.0 / 2610.0));
    } else if transfer == 18.0 {
        let scene = select(rgb * rgb / 3.0,
            (exp((rgb - 0.55991073) / 0.17883277) + 0.28466892) / 12.0, rgb > vec3(0.5));
        linear = 1000.0 * scene * pow(dot(scene, vec3(0.2627,0.6780,0.0593)),0.2);
    } else {
        linear = select(rgb / 4.5, pow((rgb + 0.099) / 1.099, vec3(1.0 / 0.45)), rgb >= vec3(0.081));
    }
    if bt2020 {
        linear = mat3x3(vec3(1.66049,-0.12455,-0.01815), vec3(-0.58764,1.13290,-0.10058),
                         vec3(-0.07285,-0.00835,1.11873)) * linear;
    }
    if hdr {
        let luminance = max(0.0, dot(linear, vec3(0.2126,0.7152,0.0722)));
        linear = linear / (100.0 + luminance);
    }
    linear = clamp(linear,vec3(0.0),vec3(1.0));
    return select(12.92 * linear, 1.055 * pow(linear,vec3(1.0/2.4)) - 0.055, linear > vec3(0.0031308));
}

fn sample_codes(pos:vec2<i32>) -> vec3<f32> {
    let l = textureLoad(luma, pos, 0);
    let c = textureLoad(chroma, pos / 2, 0);
    var codes = vec3(l.r,c.rg) * params.matrix.z;
    // Byte-packed uploads retain all ten bits even without normalized u16 texture support.
    if params.matrix.w == 2.0 || params.matrix.w == 3.0 {
        let weights = vec2(255.0,65280.0) / select(1.0,64.0,params.matrix.w == 3.0);
        codes = vec3(dot(l.rg,weights),dot(c.rg,weights),dot(c.ba,weights));
    }
    return codes;
}

@fragment
fn fragment(input: Vertex) -> @location(0) vec4<f32> {
    let pos = vec2<i32>(params.rect.xy + input.uv * params.rect.zw);
    var codes:vec3<f32>;
    // Single-rate bob: preserve the first field and interpolate missing
    // lines in code space, before transfer conversion or ICC correction.
    let field=i32(params.field.x);
    if field != 0 && (pos.y & 1) != field-1 && params.rect.w > 1.0 {
        let lo=i32(params.rect.y);
        let hi=lo+i32(params.rect.w)-1;
        let prev=select(pos.y-1,pos.y+1,pos.y<=lo);
        let next=select(pos.y+1,pos.y-1,pos.y>=hi);
        codes=(sample_codes(vec2(pos.x,prev))+sample_codes(vec2(pos.x,next)))*0.5;
    } else {
        codes=sample_codes(pos);
    }
    let y = (codes.x - params.levels.x) * params.levels.y;
    let uv = (codes.yz - params.levels.z) * params.levels.w;
    let kr = params.matrix.x;
    let kb = params.matrix.y;
    let r = y + (2.0 - 2.0 * kr) * uv.y;
    let b = y + (2.0 - 2.0 * kb) * uv.x;
    let g = (y - kr * r - kb * b) / (1.0 - kr - kb);
    return vec4(calibrated(display_rgb(clamp(vec3(r,g,b),vec3(0.0),vec3(1.0)))),1.0);
}
