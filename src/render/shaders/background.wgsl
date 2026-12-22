struct Uniforms {
    resolution: vec2<f32>,
    crt: f32,
    opacity: f32,
    time: f32,
    roll: f32,
}

@group(0) @binding(0) var<uniform> u_global: Uniforms;

struct VertexInput {
    @location(0) position: vec2<f32>,
    @location(1) color: vec3<f32>,
    @location(2) uv: vec2<f32>,
    @location(3) rect_size: vec2<f32>,
    @location(4) mode: u32,
    @location(5) data: u32,
}

struct VertexOutput {
    @builtin(position) clip_position: vec4<f32>,
    @location(0) color: vec3<f32>,
    @location(1) uv: vec2<f32>,
    @location(2) rect_size: vec2<f32>,
    @location(3) mode: u32,
    @location(4) data: u32,
}

/// Signed distance from p (relative to the center) to a rounded box.
fn box_distance(p: vec2<f32>, half_size: vec2<f32>, r: f32) -> f32 {
    let q = abs(p) - half_size + vec2<f32>(r);
    return length(max(q, vec2<f32>(0.0))) + min(max(q.x, q.y), 0.0) - r;
}

@vertex
fn vs_main(model: VertexInput) -> VertexOutput {
    var out: VertexOutput;
    out.clip_position = vec4<f32>(model.position, 0.0, 1.0);
    out.color = model.color;
    out.uv = model.uv;
    out.rect_size = model.rect_size;
    out.mode = model.mode;
    out.data = model.data;
    return out;
}

@fragment
fn fs_main(in: VertexOutput) -> @location(0) vec4<f32> {
    let mode = in.mode;

    // data == 1 on fills/boxes marks opaque UI (settings menu) that must hide what's beneath.
    if (mode == 0u) {
        let a = select(u_global.opacity, 1.0, in.data == 1u);
        return vec4<f32>(in.color * a, a);
        
    } else if (mode == 1u) {
        // Block body: square box + 1px bevel border + 1-bit dithered drop shadow (retro window).
        let shadow_pad = 8.0;
        let half_size = (in.rect_size - vec2<f32>(shadow_pad * 2.0)) * 0.5;
        let p = in.uv * in.rect_size - in.rect_size * 0.5;

        let d = max(abs(p.x) - half_size.x, abs(p.y) - half_size.y);
        if (d <= 0.0) {
            let border = select(in.color, in.color + vec3<f32>(0.18), d > -1.0);
            let a = select(u_global.opacity, 1.0, in.data == 1u);
            return vec4<f32>(border * a, a);
        }

        let ps = p - vec2<f32>(5.0, 5.0);
        let d_shadow = max(abs(ps.x) - half_size.x, abs(ps.y) - half_size.y);
        let px = vec2<u32>(in.clip_position.xy);
        if (d_shadow > 0.0 || ((px.x + px.y) & 1u) == 0u) { discard; }
        return vec4<f32>(0.0, 0.0, 0.0, 0.85);

    } else if (mode == 3u) {
        let U_data = in.data & 7u;
        let D_data = (in.data >> 8u) & 7u;
        let L_data = (in.data >> 16u) & 7u;
        let R_data = (in.data >> 24u) & 7u;

        let center = in.rect_size * 0.5;
        let local_pos = (in.uv * in.rect_size) - center;
        let px_x = abs(local_pos.x);
        let px_y = abs(local_pos.y);

        var alpha = 0.0;

        let v_w = select(D_data & 3u, U_data & 3u, local_pos.y < 0.0);
        let v_d = select((D_data & 4u) != 0u, (U_data & 4u) != 0u, local_pos.y < 0.0);

        if (v_w == 1u) { if (px_x <= 0.5) { alpha = 1.0; } }
        else if (v_w == 2u) { if (px_x <= 1.5) { alpha = 1.0; } }
        else if (v_w == 3u) { if (px_x >= 1.0 && px_x <= 2.0) { alpha = 1.0; } } 

        if (v_d && alpha > 0.0 && (u32(px_y) / 4u) % 2u != 0u) { alpha = 0.0; } 

        let h_w = select(R_data & 3u, L_data & 3u, local_pos.x < 0.0);
        let h_d = select((R_data & 4u) != 0u, (L_data & 4u) != 0u, local_pos.x < 0.0);

        var h_a = 0.0;
        if (h_w == 1u) { if (px_y <= 0.5) { h_a = 1.0; } }
        else if (h_w == 2u) { if (px_y <= 1.5) { h_a = 1.0; } }
        else if (h_w == 3u) { if (px_y >= 1.0 && px_y <= 2.0) { h_a = 1.0; } }

        if (h_d && h_a > 0.0 && (u32(px_x) / 4u) % 2u != 0u) { h_a = 0.0; }

        alpha = max(alpha, h_a);
        
        if (alpha == 0.0) { discard; }
        let final_a = u_global.opacity;
        return vec4<f32>(in.color * final_a, final_a);

    } else if (mode == 4u) {
        let pos = in.uv;
        var alpha = 0.0;
        if (in.data == 0u) {        
            if (abs(pos.y - 0.5) <= 0.5 * (1.0 - pos.x)) { alpha = 1.0; }
        } else if (in.data == 1u) { 
            let max_dy = 0.5 * (1.0 - pos.x);
            if (abs(abs(pos.y - 0.5) - max_dy) <= 0.05 && pos.x <= 0.95) { alpha = 1.0; }
        } else if (in.data == 2u) { 
            if (abs(pos.y - 0.5) <= 0.5 * pos.x) { alpha = 1.0; }
        } else if (in.data == 3u) { 
            let max_dy = 0.5 * pos.x;
            if (abs(abs(pos.y - 0.5) - max_dy) <= 0.05 && pos.x >= 0.05) { alpha = 1.0; }
        }
        if (alpha == 0.0) { discard; }
        let final_a = u_global.opacity;
        return vec4<f32>(in.color * final_a, final_a);

    } else if (mode == 6u) {
        let center = in.rect_size * 0.5;
        var p = (in.uv * in.rect_size) - center;

        if (in.data == 1u) { p.x = -p.x; }                     
        else if (in.data == 2u) { p.x = -p.x; p.y = -p.y; }    
        else if (in.data == 3u) { p.y = -p.y; }                

        let r = 4.0; 
        let arc_c = vec2<f32>(r, r);
        var alpha = 0.0;

        if (p.x <= r && p.y <= r) {
            if (abs(length(p - arc_c) - r) <= 0.5) { alpha = 1.0; }
        } else {
            if (p.x > r && abs(p.y) <= 0.5) { alpha = 1.0; }
            if (p.y > r && abs(p.x) <= 0.5) { alpha = 1.0; }
        }

        if (alpha == 0.0) { discard; }
        let final_a = u_global.opacity;
        return vec4<f32>(in.color * final_a, final_a);

    } else if (mode == 7u) {
        let center = in.rect_size * 0.5;
        let local_pos = (in.uv * in.rect_size) - center;
        let aspect = in.rect_size.y / in.rect_size.x;
        var alpha = 0.0;

        if (in.data == 1u || in.data == 3u) { 
            if (abs(local_pos.x * aspect + local_pos.y) <= 0.5) { alpha = 1.0; }
        }
        if (in.data == 2u || in.data == 3u) { 
            if (abs(local_pos.x * aspect - local_pos.y) <= 0.5) { alpha = 1.0; }
        }
        if (alpha == 0.0) { discard; }
        let final_a = u_global.opacity;
        return vec4<f32>(in.color * final_a, final_a);
    } else if (mode == 9u) {
        // Styled underline strip. data 0: curly (one sine period per cell, so cells join),
        // 1: dotted, 2: dashed (pattern from screen x, so it runs on across cells).
        let p = in.uv * in.rect_size;
        var on = false;
        if (in.data == 0u) {
            let th = max(1.0, in.rect_size.y / 4.0);
            let amp = (in.rect_size.y - th) * 0.5;
            let wave = in.rect_size.y * 0.5 - amp * sin(in.uv.x * 6.2831853);
            on = abs(p.y - wave) <= th * 0.6;
        } else {
            let th = in.rect_size.y;
            let period = select(th * 6.0, th * 2.0, in.data == 1u);
            on = (in.clip_position.x % period) < period * 0.5;
        }
        if (!on) { discard; }
        return vec4<f32>(in.color * u_global.opacity, u_global.opacity);
    } else if (mode == 8u) {
        // CRT overlay: every 3rd scanline darkened (alpha) plus, with roll on, an accent-tinted
        // band sweeping down with a fading tail above it (rgb adds light: premultiplied blend).
        let scan = select(0.0, 0.26, (u32(in.clip_position.y) % 3u) == 0u) * u_global.crt;
        // Starts and ends off-screen so the band enters and leaves instead of popping.
        let pos = fract(u_global.time / 7.0) * 1.4 - 0.2;
        let d = pos - in.uv.y;
        let tail = select(0.0, exp(-d * 12.0) * 0.07, d >= 0.0);
        let head = exp(-d * d * 8000.0) * 0.12;
        return vec4<f32>(in.color * (tail + head) * u_global.roll, scan);
    } else if (mode == 11u) {
        // Rounded fill. data: bit 0 opaque, bit 1 only the top corners, radius from bit 8.
        let p = (in.uv - vec2<f32>(0.5)) * in.rect_size;
        let r = select(f32(in.data >> 8u), 0.0, (in.data & 2u) != 0u && p.y > 0.0);
        let cover = clamp(0.5 - box_distance(p, in.rect_size * 0.5, r), 0.0, 1.0);
        let a = cover * select(u_global.opacity, 1.0, (in.data & 1u) != 0u);
        return vec4<f32>(in.color * a, a);
    } else if (mode == 12u) {
        // Halo in the 8 px around a rounded box: soft shadow in black, glow in the accent color.
        let p = (in.uv - vec2<f32>(0.5)) * in.rect_size;
        let d = box_distance(p, in.rect_size * 0.5 - vec2<f32>(8.0), f32(in.data >> 8u));
        if (d <= -1.0 || d >= 8.0) { discard; }
        let a = 0.45 * pow(1.0 - max(d, 0.0) / 8.0, 2.0);
        return vec4<f32>(in.color * a, a);
    } else if (mode == 13u) {
        // Rounded outline along the inner edge. data: line width in the low byte, radius from bit 8.
        let p = (in.uv - vec2<f32>(0.5)) * in.rect_size;
        let d = box_distance(p, in.rect_size * 0.5, f32(in.data >> 8u));
        let a = clamp(0.5 - d, 0.0, 1.0) * clamp(d + f32(in.data & 255u) + 0.5, 0.0, 1.0);
        return vec4<f32>(in.color * a, a);
    } else if (mode == 10u) {
        let a = f32(in.data) / 255.0;
        return vec4<f32>(in.color * a, a);
    }

    return vec4<f32>(0.0);
}
