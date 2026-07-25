// Line rendering for the Hburn canvas.
//
// The camera has no rotation, so the world-to-clip transform collapses to a
// per-axis multiply-add rather than a full matrix.

struct Camera {
    scale: vec2<f32>,
    offset: vec2<f32>,
};

@group(0) @binding(0) var<uniform> camera: Camera;

struct VertexInput {
    @location(0) position: vec2<f32>,  // world millimetres
    @location(1) color: vec4<f32>,     // linear RGBA, straight (not premultiplied) alpha
};

struct VertexOutput {
    @builtin(position) clip_position: vec4<f32>,
    @location(0) color: vec4<f32>,
};

@vertex
fn vs_main(in: VertexInput) -> VertexOutput {
    var out: VertexOutput;
    let clip = in.position * camera.scale + camera.offset;
    out.clip_position = vec4<f32>(clip, 0.0, 1.0);
    out.color = in.color;
    return out;
}

@fragment
fn fs_main(in: VertexOutput) -> @location(0) vec4<f32> {
    return in.color;
}
