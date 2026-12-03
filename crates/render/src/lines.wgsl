// Polylines (rivers, roads) as instanced segments: each instance is one
// segment a→b of a class; the vertex shader widens it to a quad a constant
// number of pixels wide (with square caps so joints have no gaps), and the
// fragment shader anti-aliases the edges.

struct Lines {
    // Mesh origin minus camera centre, metres.
    offset: vec2<f32>,
    // Half the viewport, metres.
    half: vec2<f32>,
    // x: metres per physical pixel; y: 1 if the target is sRGB.
    params: vec4<f32>,
    // Skip fragments inside this box (camera-relative metres xmin, ymin,
    // xmax, ymax): where a more detailed layer is drawn instead.
    exclude: vec4<f32>,
    // Per class: premultiplied colour (sRGB-encoded), and width in pixels (0 hides it).
    colors: array<vec4<f32>, 8>,
    widths: array<vec4<f32>, 2>,
};

@group(0) @binding(0) var<uniform> ln: Lines;

struct VOut {
    @builtin(position) pos: vec4<f32>,
    // Signed distance from the centreline, pixels.
    @location(0) across: f32,
    @location(1) @interpolate(flat) half_w: f32,
    @location(2) color: vec4<f32>,
    @location(3) world: vec2<f32>,
};

fn width_of(c: u32) -> f32 {
    let w = ln.widths[c / 4u];
    let k = c % 4u;
    if k == 0u { return w.x; }
    if k == 1u { return w.y; }
    if k == 2u { return w.z; }
    return w.w;
}

@vertex
fn vs_main(
    @builtin(vertex_index) vi: u32,
    @location(0) a: vec2<f32>,
    @location(1) b: vec2<f32>,
    @location(2) kind: u32,
) -> VOut {
    var corner = array<vec2<f32>, 6>(
        vec2<f32>(0.0, -1.0), vec2<f32>(1.0, -1.0), vec2<f32>(0.0, 1.0),
        vec2<f32>(0.0, 1.0), vec2<f32>(1.0, -1.0), vec2<f32>(1.0, 1.0),
    );
    let c = corner[vi];
    let px = ln.params.x;
    let half_w = width_of(kind) * 0.5;
    // One extra pixel each side for the anti-aliased edge.
    let ext = (half_w + 1.0) * px;
    let d = b - a;
    let len = length(d);
    var dir = vec2<f32>(1.0, 0.0);
    if len > 1e-6 {
        dir = d / len;
    }
    let n = vec2<f32>(-dir.y, dir.x);
    let base = mix(a, b, c.x) + dir * (c.x * 2.0 - 1.0) * ext;
    let p = base + n * c.y * ext + ln.offset;
    var out: VOut;
    out.pos = vec4<f32>(p / ln.half, 0.0, 1.0);
    if half_w <= 0.0 {
        out.pos = vec4<f32>(2.0, 2.0, 2.0, 1.0); // hidden class: off screen
    }
    out.across = c.y * (half_w + 1.0);
    out.half_w = half_w;
    out.color = ln.colors[min(kind, 7u)];
    out.world = p;
    return out;
}

@fragment
fn fs_main(in: VOut) -> @location(0) vec4<f32> {
    let e = ln.exclude;
    if in.world.x > e.x && in.world.x < e.z && in.world.y > e.y && in.world.y < e.w {
        discard;
    }
    let a = clamp(in.half_w + 0.5 - abs(in.across), 0.0, 1.0);
    var c = in.color;
    if ln.params.y > 0.5 && c.a > 0.0 {
        let rgb = c.rgb / c.a;
        let lo = rgb / 12.92;
        let hi = pow((rgb + vec3<f32>(0.055)) / 1.055, vec3<f32>(2.4));
        c = vec4<f32>(select(hi, lo, rgb <= vec3<f32>(0.04045)) * c.a, c.a);
    }
    return c * a;
}
