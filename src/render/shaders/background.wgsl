struct Uniforms {
    resolution: vec2<f32>,
    time: f32,
    opacity: f32,
}

@group(0) @binding(0) var<uniform> u_global: Uniforms;

struct VertexInput {
    @location(0) position: vec2<f32>,
    @location(1) color: vec3<f32>,
    @location(2) uv: vec2<f32>,
    @location(3) rect_size: vec2<f32>,
    @location(4) is_sdf: u32,
}

struct VertexOutput {
    @builtin(position) clip_position: vec4<f32>,
    @location(0) color: vec3<f32>,
    @location(1) uv: vec2<f32>,
    @location(2) rect_size: vec2<f32>,
    @location(3) is_sdf: u32,
}

@vertex
fn vs_main(model: VertexInput) -> VertexOutput {
    var out: VertexOutput;
    out.clip_position = vec4<f32>(model.position, 0.0, 1.0);
    out.color = model.color;
    out.uv = model.uv;
    out.rect_size = model.rect_size;
    out.is_sdf = model.is_sdf;
    return out;
}

@fragment
fn fs_main(in: VertexOutput) -> @location(0) vec4<f32> {
    if (in.is_sdf == 1u) {
        let radius = 8.0;     
        let pos = in.uv * in.rect_size; 
        let half_size = in.rect_size * 0.5;
        let center_pos = pos - half_size;
        
        let d = length(max(abs(center_pos) - half_size + vec2<f32>(radius, radius), vec2<f32>(0.0))) - radius;
        let alpha = 1.0 - smoothstep(-1.0, 1.0, d);
        
        if (alpha <= 0.0) {
            discard;
        }

        let border_width = 1.5;
        let border_dist = abs(d + border_width / 2.0) - border_width / 2.0;
        let border_alpha = 1.0 - smoothstep(-1.0, 1.0, border_dist);
        
        let border_color = min(in.color + vec3<f32>(0.08, 0.08, 0.1), vec3<f32>(1.0));
        let final_color = mix(in.color, border_color, border_alpha);

        return vec4<f32>(final_color, u_global.opacity * alpha);
    } else {
        return vec4<f32>(in.color, u_global.opacity);
    }
}
