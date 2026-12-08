@group(0) @binding(0) var image: texture_2d<f32>;
@group(0) @binding(1) var chroma: texture_2d<f32>;
@group(0) @binding(2) var chroma_v: texture_2d<f32>;

override output_srgb: bool = false;
override kr: f32 = 0.299;
override kb: f32 = 0.114;
override y_offset: f32 = 0.0;
override y_scale: f32 = 1.0;
override chroma_scale: f32 = 1.0;

struct Vertex {
    @builtin(position) position: vec4f,
    @location(0) uv: vec2f,
};

@vertex fn vertex(@builtin(vertex_index) index: u32) -> Vertex {
    let uv = array(vec2f(0.0, 0.0), vec2f(2.0, 0.0), vec2f(0.0, 2.0))[index];
    return Vertex(vec4f(2.0 * uv.x - 1.0, 1.0 - 2.0 * uv.y, 0.0, 1.0), uv);
}

fn pixel(uv: vec2f) -> vec2i {
    let size = vec2i(textureDimensions(image));
    return clamp(vec2i(uv * vec2f(size)), vec2i(0), size - vec2i(1));
}

fn rgb_from_yuv(y: f32, uv: vec2f) -> vec3f {
    let luma = (y - y_offset) * y_scale;
    let cb_cr = (uv - vec2f(128.0 / 255.0)) * chroma_scale;
    let red = luma + 2.0 * (1.0 - kr) * cb_cr.y;
    let blue = luma + 2.0 * (1.0 - kb) * cb_cr.x;
    let green = (luma - kr * red - kb * blue) / (1.0 - kr - kb);
    return clamp(vec3f(red, green, blue), vec3f(0.0), vec3f(1.0));
}

fn output_color(rgb: vec3f) -> vec4f {
    if output_srgb {
        // The source already contains encoded values. Linearize them before
        // writing to an sRGB attachment, which encodes them again.
        let linear = select(
            rgb / 12.92,
            pow((rgb + vec3f(0.055)) / 1.055, vec3f(2.4)),
            rgb > vec3f(0.04045),
        );
        return vec4f(linear, 1.0);
    }
    return vec4f(rgb, 1.0);
}

@fragment fn packed(@location(0) uv: vec2f) -> @location(0) vec4f {
    return output_color(textureLoad(image, pixel(uv), 0).rgb);
}

@fragment fn nv12(@location(0) uv: vec2f) -> @location(0) vec4f {
    let xy = pixel(uv);
    let y = textureLoad(image, xy, 0).r;
    return output_color(rgb_from_yuv(y, textureLoad(chroma, xy / 2, 0).rg));
}

@fragment fn planar(@location(0) uv: vec2f) -> @location(0) vec4f {
    let xy = pixel(uv);
    let y = textureLoad(image, xy, 0).r;
    let u = textureLoad(chroma, xy / 2, 0).r;
    let v = textureLoad(chroma_v, xy / 2, 0).r;
    return output_color(rgb_from_yuv(y, vec2f(u, v)));
}
