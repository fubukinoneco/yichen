struct Camera {
    view_projection: mat4x4<f32>,
};

struct Material {
    base_color_factor: vec4<f32>,
    alpha_cutoff: f32,
    alpha_mode: u32,
    _padding: vec2<u32>,
};

@group(0) @binding(0)
var<uniform> camera: Camera;

@group(1) @binding(0)
var base_color_texture: texture_2d<f32>;

@group(1) @binding(1)
var base_color_sampler: sampler;

@group(1) @binding(2)
var<uniform> material: Material;

struct VertexInput {
    @location(0) position: vec3<f32>,
    @location(1) uv: vec2<f32>,
};

struct VertexOutput {
    @builtin(position) clip_position: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@vertex
fn vs_main(input: VertexInput) -> VertexOutput {
    var output: VertexOutput;
    output.clip_position = camera.view_projection * vec4<f32>(input.position, 1.0);
    output.uv = input.uv;
    return output;
}

@fragment
fn fs_main(input: VertexOutput) -> @location(0) vec4<f32> {
    let sampled = textureSample(base_color_texture, base_color_sampler, input.uv);
    let color = sampled * material.base_color_factor;
    if material.alpha_mode == 1u && color.a < material.alpha_cutoff {
        discard;
    }
    return color;
}
