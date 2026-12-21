// Container transform: stretch the window snapshot from an icon-sized rect at
// the launch origin to the window's final rect.
precision highp float;

varying vec2 niri_v_coords;
uniform vec2 niri_size;
uniform float niri_scale;
uniform float niri_alpha;

uniform sampler2D niri_tex;
uniform vec4 window_rect;
uniform vec4 current_rect;
uniform vec4 texture_rect;
uniform vec2 area_origin;
uniform float corner_radius;

#if defined(DEBUG_FLAGS)
uniform float niri_tint;
#endif

float rounded_mask(vec2 p, vec2 half_size, float radius) {
    vec2 q = abs(p) - half_size + radius;
    float d = length(max(q, 0.0)) + min(max(q.x, q.y), 0.0) - radius;
    return 1.0 - smoothstep(-0.5, 0.5, d);
}

void main() {
    vec2 point = area_origin + niri_v_coords * (niri_size / niri_scale);
    vec2 uv = (point - current_rect.xy) / current_rect.zw;
    float inside = step(0.0, uv.x) * step(uv.x, 1.0)
        * step(0.0, uv.y) * step(uv.y, 1.0);

    vec2 local = (uv - 0.5) * current_rect.zw;
    float radius = min(corner_radius, min(current_rect.z, current_rect.w) * 0.5);
    float mask = rounded_mask(local, current_rect.zw * 0.5, radius);

    // current_rect is a sub-rect of window_rect; map it back through the
    // window geometry and then through the offscreen texture's padding.
    vec2 window_point = window_rect.xy + uv * window_rect.zw;
    vec2 tex_origin = window_rect.xy + texture_rect.xy * window_rect.zw;
    vec2 tex_size = texture_rect.zw * window_rect.zw;
    vec2 tex_uv = (window_point - tex_origin) / tex_size;
    float in_tex = step(0.0, tex_uv.x) * step(tex_uv.x, 1.0)
        * step(0.0, tex_uv.y) * step(tex_uv.y, 1.0);

    vec4 color = texture2D(niri_tex, clamp(tex_uv, 0.0, 1.0));
    color *= inside * mask * in_tex * niri_alpha;

#if defined(DEBUG_FLAGS)
    if (niri_tint == 1.0)
        color = vec4(0.0, 0.2, 0.0, 0.2) + color * 0.8;
#endif
    gl_FragColor = color;
}
