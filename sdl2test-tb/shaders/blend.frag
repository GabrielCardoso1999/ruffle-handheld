// Shared by the color, bitmap and gradient fragment shaders.
uniform int u_blend_mode;
uniform sampler2D u_destination;

vec4 apply_blend(vec4 src) {
    if (u_blend_mode != 0) {
        vec4 dest = texelFetch(u_destination, ivec2(gl_FragCoord.xy), 0);
        // Prepare premultiplied blend colors for hardware source-over.
        // The framebuffer contributes dest * (1 - src.a), including its alpha.
        vec3 blended;
        if (u_blend_mode == 1) {
            // Lighten: max(source, backdrop) in straight color space.
            blended = max(src.rgb * dest.a, dest.rgb * src.a);
        } else {
            // Overlay: Multiply on dark backdrop channels, Screen on light ones.
            // Algebra in premultiplied space avoids dividing by either alpha.
            vec3 dark = 2.0 * src.rgb * dest.rgb;
            vec3 light = src.a * dest.a
                - 2.0 * (src.a - src.rgb) * (dest.a - dest.rgb);
            blended = mix(dark, light, step(vec3(0.5 * dest.a), dest.rgb));
        }
        src.rgb = src.rgb * (1.0 - dest.a) + blended;
    }
    return src;
}
