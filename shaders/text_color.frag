#version 450

// Color-glyph (emoji) fragment shader. The atlas holds premultiplied RGBA
// texels rasterized from a color bitmap font. Of the per-vertex color only the
// opacity is used, so emoji keep their own colors and can still fade.
layout(binding = 0) uniform sampler2D emojiAtlas;

layout(location = 0) in vec2 fragTexCoord;
layout(location = 1) in vec4 fragColor;  // only .a (opacity) is used

layout(location = 0) out vec4 outColor;

void main() {
    // Premultiplied, so opacity scales all four channels.
    outColor = texture(emojiAtlas, fragTexCoord) * fragColor.a;
}
