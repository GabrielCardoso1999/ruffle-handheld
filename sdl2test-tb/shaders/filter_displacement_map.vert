#version 300 es
precision highp float;

in vec2 position;
in vec2 uv;

out vec2 frag_uv;

void main() {
    frag_uv = uv;
    // Offscreen surfaces and texture UVs both use the same Y direction.
    gl_Position = vec4(position * 2.0 - 1.0, 0.0, 1.0);
}
