// Filled polygons (counties, later geology): triangles whose vertices carry a
// group index into a per-frame colour table, so hover and selection only
// change a uniform.

struct Overlay {
    // Mesh origin minus camera centre, metres.
    offset: vec2<f32>,
    // Half the viewport, metres.
    half: vec2<f32>,
    // x: 1 if the target is sRGB (write linear).
    flags: vec4<f32>,
    // Premultiplied-alpha colours (sRGB-encoded rgb) per group.
    colors: array<vec4<f32>, 256>,
};

@group(0) @binding(0) var<uniform> ov: Overlay;

struct VOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) color: vec4<f32>,
};

@vertex
fn vs_main(@location(0) p: vec2<f32>, @location(1) group: u32) -> VOut {
    var out: VOut;
    out.pos = vec4<f32>((p + ov.offset) / ov.half, 0.0, 1.0);
    out.color = ov.colors[min(group, 255u)];
    return out;
}

@fragment
fn fs_main(in: VOut) -> @location(0) vec4<f32> {
    var c = in.color;
    if ov.flags.x > 0.5 && c.a > 0.0 {
        let rgb = c.rgb / c.a;
        let lo = rgb / 12.92;
        let hi = pow((rgb + vec3<f32>(0.055)) / 1.055, vec3<f32>(2.4));
        c = vec4<f32>(select(hi, lo, rgb <= vec3<f32>(0.04045)) * c.a, c.a);
    }
    return c;
}
