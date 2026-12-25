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

// For a target that converts to sRGB when it is written to.
@fragment
fn fs_main_linear(in: VertexOutput) -> @location(0) vec4<f32> {
    return in.color;
}

// For a target that stores what it is given. egui prefers one of these, and
// without the conversion every layer colour comes out darker than the one that
// was picked.
@fragment
fn fs_main_gamma(in: VertexOutput) -> @location(0) vec4<f32> {
    let c = clamp(in.color.rgb, vec3<f32>(0.0), vec3<f32>(1.0));
    let low = c * 12.92;
    let high = 1.055 * pow(c, vec3<f32>(1.0 / 2.4)) - 0.055;
    return vec4<f32>(select(high, low, c <= vec3<f32>(0.0031308)), in.color.a);
}
