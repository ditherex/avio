// SPDX-License-Identifier: MIT

#include <metal_stdlib>
using namespace metal;

struct Raster {
    float4 position [[position]];
    float2 uv;
};

vertex Raster playback_vertex(uint id [[vertex_id]]) {
    constexpr float2 corners[] = {{-1.0, 1.0}, {3.0, 1.0}, {-1.0, -3.0}};
    constexpr float2 uv[] = {{0.0, 0.0}, {2.0, 0.0}, {0.0, 2.0}};
    return {float4(corners[id], 0.0, 1.0), uv[id]};
}

constexpr sampler sample_video(coord::normalized, address::clamp_to_edge, filter::linear);

fragment float4 packed_rgb(Raster input [[stage_in]], texture2d<float> image [[texture(0)]]) {
    return float4(image.sample(sample_video, input.uv).rgb, 1.0);
}

struct Conversion {
    float4 range;
    float4 matrix;
};

float4 convert_yuv(float y, float2 chroma, constant Conversion &conversion) {
    y = (y - conversion.range.x) * conversion.range.y;
    chroma = (chroma - 128.0 / 255.0) * conversion.range.z;
    float3 rgb = float3(
        y + conversion.matrix.x * chroma.y,
        y - dot(conversion.matrix.yz, chroma),
        y + conversion.matrix.w * chroma.x
    );
    return float4(saturate(rgb), 1.0);
}

float2 chroma_coord(float2 uv, texture2d<float> y, texture2d<float> chroma) {
    // Scale for the extra half chroma sample at odd luma dimensions.
    return uv * float2(y.get_width(), y.get_height())
        / (2.0 * float2(chroma.get_width(), chroma.get_height()));
}

fragment float4 planar_yuv(
    Raster input [[stage_in]],
    texture2d<float> y [[texture(0)]],
    texture2d<float> cb [[texture(1)]],
    texture2d<float> cr [[texture(2)]],
    constant Conversion &conversion [[buffer(0)]]
) {
    const float2 uv = chroma_coord(input.uv, y, cb);
    return convert_yuv(y.sample(sample_video, input.uv).r,
                       float2(cb.sample(sample_video, uv).r, cr.sample(sample_video, uv).r),
                       conversion);
}

fragment float4 nv12_yuv(
    Raster input [[stage_in]],
    texture2d<float> y [[texture(0)]],
    texture2d<float> chroma [[texture(1)]],
    constant Conversion &conversion [[buffer(0)]]
) {
    return convert_yuv(y.sample(sample_video, input.uv).r,
                       chroma.sample(sample_video, chroma_coord(input.uv, y, chroma)).rg,
                       conversion);
}
