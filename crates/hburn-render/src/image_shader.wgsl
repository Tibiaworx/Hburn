// Textured-quad rendering for images placed on the bed.
//
// Shares the camera transform with the line shader: no rotation, so world to
// clip is a per-axis multiply-add.

struct Camera {
    scale: vec2<f32>,
    offset: vec2<f32>,
};

@group(0) @binding(0) var<uniform> camera: Camera;

@group(1) @binding(0) var image_texture: texture_2d<f32>;
@group(1) @binding(1) var image_sampler: sampler;

struct VertexInput {
    @location(0) position: vec2<f32>,  // world millimetres
    @location(1) uv: vec2<f32>,
};

struct VertexOutput {
    @builtin(position) clip_position: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@vertex
fn vs_main(in: VertexInput) -> VertexOutput {
    var out: VertexOutput;
    let clip = in.position * camera.scale + camera.offset;
    out.clip_position = vec4<f32>(clip, 0.0, 1.0);
    out.uv = in.uv;
    return out;
}

@fragment
fn fs_main(in: VertexOutput) -> @location(0) vec4<f32> {
    // Single-channel greyscale expanded to RGB. White is "no burn", so the
    // image reads the same way it will on the material.
    let value = textureSample(image_texture, image_sampler, in.uv).r;
    return vec4<f32>(value, value, value, 1.0);
}
