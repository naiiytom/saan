
// Pixel-art filtering: flat inside each texel, one screen pixel of blending at its edges.
fn crisp_uv(uv: vec2<f32>, size: vec2<f32>) -> vec2<f32> {
    let texel = uv * size;
    let seam = floor(texel + 0.5);
    let width = max(fwidth(texel), vec2<f32>(0.0001));
    return (seam + clamp((texel - seam) / width, vec2<f32>(-0.5), vec2<f32>(0.5))) / size;
}
