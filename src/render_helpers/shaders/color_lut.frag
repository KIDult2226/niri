precision highp float;

uniform sampler2D tex;
uniform sampler2D lut_tex;
uniform float lut_size;
uniform vec3 lut_domain_min;
uniform vec3 lut_domain_max;

uniform mat3 matrix;
uniform vec2 niri_size;

varying vec2 niri_v_coords;

vec3 lut_lookup(vec3 color) {
    float n = lut_size;
    vec3 range = lut_domain_max - lut_domain_min;
    vec3 normalized = clamp(
        (clamp(color, lut_domain_min, lut_domain_max) - lut_domain_min) / range,
        0.0,
        1.0
    );
    vec3 pos = normalized * (n - 1.0);
    vec3 lo = floor(pos);
    vec3 hi = min(lo + 1.0, vec3(n - 1.0));
    vec3 f = pos - lo;

    float row_width = n * n;
    vec2 scale = vec2(1.0 / row_width, 1.0 / n);
    float x0 = lo.x;
    float x1 = hi.x;
    float y0 = lo.y;
    float y1 = hi.y;

    vec3 c000 = texture2D(lut_tex, vec2((x0 + y0 * n + 0.5) * scale.x, (lo.z + 0.5) * scale.y)).rgb;
    vec3 c100 = texture2D(lut_tex, vec2((x1 + y0 * n + 0.5) * scale.x, (lo.z + 0.5) * scale.y)).rgb;
    vec3 c010 = texture2D(lut_tex, vec2((x0 + y1 * n + 0.5) * scale.x, (lo.z + 0.5) * scale.y)).rgb;
    vec3 c110 = texture2D(lut_tex, vec2((x1 + y1 * n + 0.5) * scale.x, (lo.z + 0.5) * scale.y)).rgb;
    vec3 c001 = texture2D(lut_tex, vec2((x0 + y0 * n + 0.5) * scale.x, (hi.z + 0.5) * scale.y)).rgb;
    vec3 c101 = texture2D(lut_tex, vec2((x1 + y0 * n + 0.5) * scale.x, (hi.z + 0.5) * scale.y)).rgb;
    vec3 c011 = texture2D(lut_tex, vec2((x0 + y1 * n + 0.5) * scale.x, (hi.z + 0.5) * scale.y)).rgb;
    vec3 c111 = texture2D(lut_tex, vec2((x1 + y1 * n + 0.5) * scale.x, (hi.z + 0.5) * scale.y)).rgb;

    vec3 c00 = mix(c000, c100, f.x);
    vec3 c10 = mix(c010, c110, f.x);
    vec3 c01 = mix(c001, c101, f.x);
    vec3 c11 = mix(c011, c111, f.x);
    vec3 c0 = mix(c00, c10, f.y);
    vec3 c1 = mix(c01, c11, f.y);
    return mix(c0, c1, f.z);
}

void main() {
    // The scene texture holds the unfiltered framebuffer copy. Its coordinates follow the
    // output projection, exactly like the live-framebuffer sample in screen_rotation.frag.
    vec2 local_px = niri_v_coords * niri_size;
    vec2 uv = (matrix * vec3(local_px, 1.0)).xy * 0.5 + 0.5;
    vec4 scene = texture2D(tex, clamp(uv, vec2(0.0), vec2(1.0)));
    vec3 calibrated = lut_lookup(scene.rgb);
    gl_FragColor = vec4(calibrated, 1.0);
}
