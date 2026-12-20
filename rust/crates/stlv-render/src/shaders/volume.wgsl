// Ray-marched volume rendering of a 3D scalar texture (values normalised to 0..1).
//
// One full-screen triangle; each pixel casts a ray from the camera through the volume's
// box (world space: voxel centers span 0..box_size) and either composites a transfer
// function (mode 0), takes the maximum intensity (mode 1) or shades the first surface
// above the threshold (mode 2).

struct Uniforms {
    cam_pos: vec4f,   // xyz
    right: vec4f,     // xyz, w = tan(fov/2) * aspect
    up: vec4f,        // xyz, w = tan(fov/2)
    fwd: vec4f,       // xyz, w = world step length
    box_size: vec4f,  // xyz, w = mode
    tex_scale: vec4f, // xyz: (n-1)/n per axis, w = opacity
    tex_offset: vec4f,// xyz: 0.5/n per axis, w = max steps
    window: vec4f,    // x = low, y = high (normalised values), z = shading on
    bg_top: vec4f,
    bg_bottom: vec4f,
    texel: vec4f,     // xyz: 1/n per axis (gradient offsets)
};

@group(0) @binding(0) var<uniform> u: Uniforms;
@group(0) @binding(1) var vol: texture_3d<f32>;
@group(0) @binding(2) var samp: sampler;

struct VsOut {
    @builtin(position) pos: vec4f,
    @location(0) ndc: vec2f,
};

@vertex
fn vs_main(@builtin(vertex_index) i: u32) -> VsOut {
    let xy = vec2f(f32((i << 1u) & 2u), f32(i & 2u)) * 2.0 - 1.0;
    var out: VsOut;
    out.pos = vec4f(xy, 0.0, 1.0);
    out.ndc = xy;
    return out;
}

fn tex_coord(p: vec3f) -> vec3f {
    return p / u.box_size.xyz * u.tex_scale.xyz + u.tex_offset.xyz;
}

fn sample_at(p: vec3f) -> f32 {
    return textureSampleLevel(vol, samp, tex_coord(p), 0.0).r;
}

fn gradient(p: vec3f) -> vec3f {
    let t = tex_coord(p);
    let d = u.texel.xyz;
    let gx = textureSampleLevel(vol, samp, t + vec3f(d.x, 0.0, 0.0), 0.0).r
        - textureSampleLevel(vol, samp, t - vec3f(d.x, 0.0, 0.0), 0.0).r;
    let gy = textureSampleLevel(vol, samp, t + vec3f(0.0, d.y, 0.0), 0.0).r
        - textureSampleLevel(vol, samp, t - vec3f(0.0, d.y, 0.0), 0.0).r;
    let gz = textureSampleLevel(vol, samp, t + vec3f(0.0, 0.0, d.z), 0.0).r
        - textureSampleLevel(vol, samp, t - vec3f(0.0, 0.0, d.z), 0.0).r;
    // Per world unit, so anisotropic voxels shade correctly.
    return vec3f(gx, gy, gz) / (2.0 * d * u.box_size.xyz / u.tex_scale.xyz);
}

// Headlight: diffuse + a little specular, both sides lit.
fn shade(base: vec3f, p: vec3f, dir: vec3f) -> vec3f {
    let g = gradient(p);
    let len = length(g);
    if (len < 1e-6) {
        return base * 0.75;
    }
    let n = -g / len;
    let l = -dir;
    let diffuse = abs(dot(n, l));
    let h = normalize(l - dir);
    let spec = pow(abs(dot(n, h)), 30.0) * 0.35;
    return base * (0.25 + 0.75 * diffuse) + vec3f(spec);
}

// Warm ramp (dark red -> bone white) for the composite transfer function.
fn ramp(t: f32) -> vec3f {
    let a = vec3f(0.62, 0.22, 0.12);
    let b = vec3f(0.95, 0.75, 0.55);
    let c = vec3f(1.0, 0.98, 0.94);
    if (t < 0.5) {
        return mix(a, b, t * 2.0);
    }
    return mix(b, c, t * 2.0 - 1.0);
}

fn windowed(v: f32) -> f32 {
    return clamp((v - u.window.x) / max(u.window.y - u.window.x, 1e-6), 0.0, 1.0);
}

@fragment
fn fs_main(in: VsOut) -> @location(0) vec4f {
    if (i32(u.box_size.w + 0.5) == 3) {
        // 2D slice: uv = 0.5 + ndc * k (right.xy), z slice in right.z.
        let uv = vec2f(0.5 + in.ndc.x * u.right.x, 0.5 - in.ndc.y * u.right.y);
        if (uv.x < 0.0 || uv.x > 1.0 || uv.y < 0.0 || uv.y > 1.0) {
            return vec4f(0.04, 0.04, 0.05, 1.0);
        }
        let g = windowed(textureSampleLevel(vol, samp, vec3f(uv, u.right.z), 0.0).r);
        return vec4f(vec3f(g), 1.0);
    }
    let bg = mix(u.bg_bottom.rgb, u.bg_top.rgb, in.ndc.y * 0.5 + 0.5);
    let dir = normalize(
        u.fwd.xyz + in.ndc.x * u.right.w * u.right.xyz + in.ndc.y * u.up.w * u.up.xyz
    );
    let origin = u.cam_pos.xyz;

    // Slab test against the box [0, box_size].
    let inv = 1.0 / dir;
    let t0 = (vec3f(0.0) - origin) * inv;
    let t1 = (u.box_size.xyz - origin) * inv;
    let tmin = min(t0, t1);
    let tmax = max(t0, t1);
    let enter = max(max(max(tmin.x, tmin.y), tmin.z), 0.0);
    let exit = min(min(tmax.x, tmax.y), tmax.z);
    if (exit <= enter) {
        return vec4f(bg, 1.0);
    }

    let step = u.fwd.w;
    let mode = i32(u.box_size.w + 0.5);
    let max_steps = i32(u.tex_offset.w);
    let steps = min(i32(ceil((exit - enter) / step)), max_steps);
    // Jitter the start per pixel to hide wood-grain banding.
    let jitter = fract(sin(dot(in.pos.xy, vec2f(12.9898, 78.233))) * 43758.5453);
    var t = enter + step * jitter;

    if (mode == 1) {
        // Maximum intensity projection.
        var m = 0.0;
        for (var i = 0; i < steps; i++) {
            m = max(m, sample_at(origin + dir * t));
            t += step;
        }
        let g = windowed(m);
        return vec4f(mix(bg, vec3f(g), g), 1.0);
    }

    if (mode == 2) {
        // First surface above the threshold (window low), refined by bisection.
        let iso = u.window.x;
        var prev_t = t;
        for (var i = 0; i < steps; i++) {
            if (sample_at(origin + dir * t) >= iso) {
                var lo = prev_t;
                var hi = t;
                for (var k = 0; k < 6; k++) {
                    let mid = (lo + hi) * 0.5;
                    if (sample_at(origin + dir * mid) >= iso) {
                        hi = mid;
                    } else {
                        lo = mid;
                    }
                }
                let p = origin + dir * hi;
                return vec4f(shade(vec3f(0.93, 0.88, 0.78), p, dir), 1.0);
            }
            prev_t = t;
            t += step;
        }
        return vec4f(bg, 1.0);
    }

    // Front-to-back compositing.
    let opacity = u.tex_scale.w;
    var color = vec3f(0.0);
    var alpha = 0.0;
    for (var i = 0; i < steps; i++) {
        let p = origin + dir * t;
        let w = windowed(sample_at(p));
        if (w > 0.0) {
            let a = clamp(w * w * opacity, 0.0, 1.0);
            var c = ramp(w);
            if (u.window.z > 0.5 && a > 0.004) {
                c = shade(c, p, dir);
            }
            color += (1.0 - alpha) * a * c;
            alpha += (1.0 - alpha) * a;
            if (alpha > 0.98) {
                break;
            }
        }
        t += step;
    }
    return vec4f(color + (1.0 - alpha) * bg, 1.0);
}
