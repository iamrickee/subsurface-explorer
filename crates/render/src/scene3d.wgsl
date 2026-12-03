// The 3D section view: lit, coloured triangle meshes (terrain, bedrock
// surface, wells) and the section curtain, which takes its colours from a
// texture of the section. Drawn offscreen with depth and MSAA, then copied
// into the egui panel by `vs_blit`/`fs_blit`.

struct Draw {
    view_proj: mat4x4<f32>,
    // xyz: direction towards the light (unit); w: ambient share.
    light: vec4<f32>,
    // x: opacity; y: 1 to take colour from the texture.
    params: vec4<f32>,
};

@group(0) @binding(0) var<uniform> dr: Draw;
@group(1) @binding(0) var tex: texture_2d<f32>;
@group(1) @binding(1) var samp: sampler;

struct VOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) normal: vec3<f32>,
    @location(1) color: vec4<f32>,
    @location(2) uv: vec2<f32>,
};

@vertex
fn vs_main(
    @location(0) p: vec3<f32>,
    @location(1) n: vec3<f32>,
    @location(2) c: vec4<f32>,
    @location(3) uv: vec2<f32>,
) -> VOut {
    var out: VOut;
    out.pos = dr.view_proj * vec4<f32>(p, 1.0);
    out.normal = n;
    out.color = c;
    out.uv = uv;
    return out;
}

@fragment
fn fs_main(in: VOut) -> @location(0) vec4<f32> {
    let t = textureSample(tex, samp, in.uv);
    var c = in.color;
    if dr.params.y > 0.5 {
        c = c * t;
    }
    // A zero normal means unlit (the curtain is shaded already).
    var shade = 1.0;
    let nl = length(in.normal);
    if nl > 0.5 {
        // Two-sided: surfaces are seen from below too.
        let d = abs(dot(in.normal / nl, dr.light.xyz));
        shade = dr.light.w + (1.0 - dr.light.w) * d;
    }
    let a = c.a * dr.params.x;
    return vec4<f32>(c.rgb * shade * a, a);
}

// ---------------------------------------------------------------- blit

struct BlitOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

struct Blit {
    // x: 1 if the target is sRGB (decode our sRGB-valued colours).
    params: vec4<f32>,
};

@group(0) @binding(0) var<uniform> bl: Blit;
@group(0) @binding(1) var src: texture_2d<f32>;
@group(0) @binding(2) var src_samp: sampler;

@vertex
fn vs_blit(@builtin(vertex_index) vi: u32) -> BlitOut {
    // One triangle covering the viewport.
    let x = f32((vi << 1u) & 2u);
    let y = f32(vi & 2u);
    var out: BlitOut;
    out.pos = vec4<f32>(x * 2.0 - 1.0, 1.0 - y * 2.0, 0.0, 1.0);
    out.uv = vec2<f32>(x, y);
    return out;
}

@fragment
fn fs_blit(in: BlitOut) -> @location(0) vec4<f32> {
    var c = textureSample(src, src_samp, in.uv);
    if bl.params.x > 0.5 && c.a > 0.0 {
        let rgb = c.rgb / c.a;
        let lo = rgb / 12.92;
        let hi = pow((rgb + vec3<f32>(0.055)) / 1.055, vec3<f32>(2.4));
        c = vec4<f32>(select(hi, lo, rgb <= vec3<f32>(0.04045)) * c.a, c.a);
    }
    return c;
}
