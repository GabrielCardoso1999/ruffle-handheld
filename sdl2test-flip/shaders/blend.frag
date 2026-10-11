// Shared by the color, bitmap and gradient fragment shaders.
uniform bool u_lighten;
uniform sampler2D u_destination;

vec4 apply_blend(vec4 src) {
    if (u_lighten) {
        vec4 dest = texelFetch(u_destination, ivec2(gl_FragCoord.xy), 0);
        // Premultiplied Lighten, followed by the usual hardware source-over.
        // The framebuffer contributes dest * (1 - src.a), including its alpha.
        src.rgb = src.rgb * (1.0 - dest.a)
                + max(src.rgb * dest.a, dest.rgb * src.a);
    }
    return src;
}
