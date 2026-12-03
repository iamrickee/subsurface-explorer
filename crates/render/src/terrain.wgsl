// Terrain: one instanced quad per DEM tile (or ancestor crop). Heights come
// from an R32Float texture array (one tile per layer, with a one-cell border),
// read texel by texel (nearest sampler) and filtered by hand (R32Float isn't filterable on
// every backend, WebGL2 included). Hillshade and contours are computed per
// pixel from the heights, so they stay sharp at any zoom.

struct View {
    // Half the viewport, metres.
    half: vec2<f32>,
    // Metres per physical pixel.
    px_m: f32,
    // Vertical exaggeration applied to slopes for shading.
    z_factor: f32,
    // xyz: unit vector towards the light; w: ambient term.
    light: vec4<f32>,
    // x: minor interval (m); y: every n-th line is an index line;
    // z: opacity; w: 1 to draw contours.
    contour: vec4<f32>,
    // x, y: elevation range of the colour ramp (m);
    // z: hillshade strength 0..1; w: 1 if the target is sRGB (write linear).
    ramp: vec4<f32>,
};

@group(0) @binding(0) var<uniform> view: View;
@group(1) @binding(0) var heights: texture_2d_array<f32>;
// Nearest, non-filtering. Reading through a sampler (not textureLoad) makes
// WebGL2 set nearest filtering on the texture; otherwise its default filter
// leaves an R32Float texture "incomplete" and every read returns 0.
@group(1) @binding(1) var nearest: sampler;

struct Inst {
    @location(0) rect: vec4<f32>,
    @location(1) origin: vec2<f32>,
    @location(2) cell: f32,
    @location(3) slot: u32,
    @location(4) size: vec2<u32>,
};

struct VOut {
    @builtin(position) pos: vec4<f32>,
    // Texel coordinates in the padded slot (tile cell (0,0) spans [1, 2)).
    @location(0) uv: vec2<f32>,
    @location(1) @interpolate(flat) slot: u32,
    @location(2) @interpolate(flat) size: vec2<u32>,
    @location(3) @interpolate(flat) cell: f32,
};

@vertex
fn vs_main(@builtin(vertex_index) vi: u32, inst: Inst) -> VOut {
    var corners = array<vec2<f32>, 6>(
        vec2<f32>(0.0, 0.0), vec2<f32>(1.0, 0.0), vec2<f32>(0.0, 1.0),
        vec2<f32>(0.0, 1.0), vec2<f32>(1.0, 0.0), vec2<f32>(1.0, 1.0),
    );
    let p = mix(inst.rect.xy, inst.rect.zw, corners[vi]);
    var out: VOut;
    out.pos = vec4<f32>(p / view.half, 0.0, 1.0);
    out.uv = (p - inst.origin) / inst.cell + vec2<f32>(1.0, 1.0);
    out.slot = inst.slot;
    out.size = inst.size;
    out.cell = inst.cell;
    return out;
}

fn texel(slot: u32, p: vec2<i32>) -> f32 {
    let size = vec2<f32>(textureDimensions(heights));
    let uv = (vec2<f32>(p) + vec2<f32>(0.5, 0.5)) / size;
    return textureSampleLevel(heights, nearest, uv, i32(slot), 0.0).r;
}

// Bilinear height at padded texel coordinate `uv`; y is 1 if all four taps
// hold data (NoData is stored as -1e4).
fn height(slot: u32, size: vec2<u32>, uv: vec2<f32>) -> vec2<f32> {
    let last = vec2<f32>(size) + vec2<f32>(1.0, 1.0);
    let p = clamp(uv - vec2<f32>(0.5, 0.5), vec2<f32>(0.0, 0.0), last);
    let fp = floor(p);
    let i0 = vec2<i32>(fp);
    let i1 = min(i0 + vec2<i32>(1, 1), vec2<i32>(last));
    let f = p - fp;
    let a = texel(slot, i0);
    let b = texel(slot, vec2<i32>(i1.x, i0.y));
    let c = texel(slot, vec2<i32>(i0.x, i1.y));
    let d = texel(slot, i1);
    let ok = select(0.0, 1.0, min(min(a, b), min(c, d)) > -9000.0);
    return vec2<f32>(mix(mix(a, b, f.x), mix(c, d, f.x), f.y), ok);
}

// Hypsometric tint, t in 0..1 (sRGB-encoded colours).
fn ramp(t_in: f32) -> vec3<f32> {
    let t = clamp(t_in, 0.0, 1.0);
    let c0 = vec3<f32>(0.42, 0.58, 0.40);
    let c1 = vec3<f32>(0.64, 0.72, 0.47);
    let c2 = vec3<f32>(0.86, 0.83, 0.60);
    let c3 = vec3<f32>(0.78, 0.65, 0.47);
    let c4 = vec3<f32>(0.66, 0.53, 0.42);
    if t < 0.25 {
        return mix(c0, c1, t / 0.25);
    } else if t < 0.5 {
        return mix(c1, c2, (t - 0.25) / 0.25);
    } else if t < 0.75 {
        return mix(c2, c3, (t - 0.5) / 0.25);
    }
    return mix(c3, c4, (t - 0.75) / 0.25);
}

fn to_linear(c: vec3<f32>) -> vec3<f32> {
    let lo = c / 12.92;
    let hi = pow((c + vec3<f32>(0.055)) / 1.055, vec3<f32>(2.4));
    return select(hi, lo, c <= vec3<f32>(0.04045));
}

// Distance (in pixels) from a fragment to the nearest multiple of 1 in `f`.
fn line_dist(f: f32) -> vec2<f32> {
    let w = max(fwidth(f), 1e-6);
    return vec2<f32>(abs(fract(f + 0.5) - 0.5) / w, w);
}

@fragment
fn fs_main(in: VOut) -> @location(0) vec4<f32> {
    let c = height(in.slot, in.size, in.uv);
    let hx1 = height(in.slot, in.size, in.uv + vec2<f32>(1.0, 0.0)).x;
    let hx0 = height(in.slot, in.size, in.uv - vec2<f32>(1.0, 0.0)).x;
    let hy1 = height(in.slot, in.size, in.uv + vec2<f32>(0.0, 1.0)).x;
    let hy0 = height(in.slot, in.size, in.uv - vec2<f32>(0.0, 1.0)).x;

    // Contours (derivatives must be taken before any discard).
    let minor = line_dist(c.x / view.contour.x);
    let index = line_dist(c.x / (view.contour.x * view.contour.y));

    if c.y < 0.5 {
        discard;
    }

    // Lambertian hillshade, normalised so flat ground keeps its tint.
    let k = view.z_factor / (2.0 * in.cell);
    let n = normalize(vec3<f32>(-(hx1 - hx0) * k, -(hy1 - hy0) * k, 1.0));
    let amb = view.light.w;
    let lit = amb + (1.0 - amb) * max(dot(n, view.light.xyz), 0.0);
    let flat_lit = amb + (1.0 - amb) * view.light.z;
    let shade = mix(1.0, lit / flat_lit, view.ramp.z);

    var col = ramp((c.x - view.ramp.x) / max(view.ramp.y - view.ramp.x, 1.0)) * shade;

    if view.contour.w > 0.5 {
        // Minor lines fade out before they get denser than ~4 px apart.
        let minor_a = (1.0 - smoothstep(0.3, 1.0, minor.x)) * (1.0 - smoothstep(0.12, 0.25, minor.y));
        let index_a = (1.0 - smoothstep(0.6, 1.4, index.x)) * (1.0 - smoothstep(0.12, 0.25, index.y));
        let a = max(minor_a * 0.45, index_a * 0.8) * view.contour.z;
        col = mix(col, vec3<f32>(0.30, 0.20, 0.12), a);
    }
    col = clamp(col, vec3<f32>(0.0), vec3<f32>(1.0));
    if view.ramp.w > 0.5 {
        col = to_linear(col);
    }
    return vec4<f32>(col, 1.0);
}
