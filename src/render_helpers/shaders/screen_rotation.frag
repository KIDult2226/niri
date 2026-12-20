precision highp float;

varying vec2 niri_v_coords;
uniform mat3 matrix;
uniform vec2 niri_size;
uniform float niri_alpha;
uniform sampler2D previous;
uniform sampler2D current;
uniform vec4 previous_uv;
uniform vec2 rotation;
uniform vec4 shape; // physical extent, corner radius, old edge allowance
uniform vec4 backdrop;
uniform float fullscreen;

vec4 niri_blend(vec4 color);

void main() {
    vec2 center = niri_size * 0.5;
    vec2 pixel = niri_v_coords * niri_size - center;
    if (fullscreen > 0.5) {
        // A lock surface fills the screen, so keep the previous frame covering
        // the whole output while it turns into the live one. shape.xy is the
        // previous snapshot's physical size.
        vec4 color = vec4(0.0);
        if (niri_alpha < 1.0) {
            vec2 turned = mat2(rotation.x, -rotation.y, rotation.y, rotation.x) * pixel;
            float cover = max(
                (niri_size.x * abs(rotation.x) + niri_size.y * abs(rotation.y)) / shape.x,
                (niri_size.x * abs(rotation.y) + niri_size.y * abs(rotation.x)) / shape.y
            );
            vec2 uv = turned / (cover * shape.xy) + 0.5;
            color = niri_blend(texture2D(previous, uv));
        }
        if (niri_alpha > 0.0) {
            vec2 uv = (matrix * vec3(niri_v_coords * niri_size, 1.0)).xy * 0.5 + 0.5;
            vec4 live = texture2D(current, uv);
            color = mix(color, live, niri_alpha);
        }
        gl_FragColor = color;
        return;
    }
    vec2 p = mat2(rotation.x, -rotation.y, rotation.y, rotation.x) * pixel;
    vec2 q = abs(p) - shape.xy * 0.5 + shape.z;
    float d = length(max(q, 0.0)) + min(max(q.x, q.y), 0.0) - shape.z;
    vec4 bg = niri_blend(backdrop);
    if (d >= 0.5 + shape.w) {
        gl_FragColor = bg;
        return;
    }

    // Both layouts occupy the same rotating rectangle throughout the handoff.
    vec2 local = p / shape.xy;
    vec4 color = bg;
    if (niri_alpha < 1.0) {
        vec2 uv = mat2(previous_uv.xy, previous_uv.zw) * local + 0.5;
        vec4 old = niri_blend(texture2D(previous, uv));
        color = mix(old, bg, smoothstep(-0.5, 0.5, d - shape.w));
    }
    if (niri_alpha > 0.0) {
        // The live framebuffer is already in output transform and blend space.
        vec2 point = center + local * niri_size;
        vec2 uv = (matrix * vec3(point, 1.0)).xy * 0.5 + 0.5;
        vec4 live = mix(texture2D(current, uv), bg, smoothstep(-0.5, 0.5, d));
        color = mix(color, live, niri_alpha);
    }
    gl_FragColor = color;
}
