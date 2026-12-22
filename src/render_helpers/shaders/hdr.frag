// Blend-space transform for HDR outputs: encodes electrical sRGB content into PQ/BT.2020.
//
// niri_hdr_pq = 1.0 enables the transform, 0.0 passes through (SDR outputs; uniforms
// default to 0). niri_ref_lum_scale = reference luminance / 10000 (PQ peak).
//
// niri_linear selects extended-linear content handling (Windows scRGB or a parametric
// ext_linear image description): 0 = off, 1 = BT.709/sRGB container primaries, 2 = BT.2020.
// Encoded 1.0 corresponds to max_lum cd/m²; niri_linear_scale = max_lum / 10000 and
// niri_linear_to_ref = max_lum / reference_lum. Unlike other content it is also transformed
// on SDR outputs, since its raw linear values are meaningless there.

uniform float niri_hdr_pq;
uniform float niri_ref_lum_scale;
uniform float niri_linear;
uniform float niri_linear_scale;
uniform float niri_linear_to_ref;
uniform float niri_hdr_to_sdr;

// Client gamma ramp (wlr-gamma-control-v1), resampled to 8 control points. On HDR
// outputs the hardware CRTC GAMMA_LUT is bypassed so it cannot distort the PQ signal;
// night light and ICC 1D VCGT are applied here in the electrical sRGB domain instead.
uniform float niri_gamma_active;
uniform vec3 niri_gamma_lut[8];

vec3 niri_gamma_ramp(vec3 c) {
    if (niri_gamma_active < 0.5)
        return c;

    vec3 x = clamp(c, 0.0, 1.0) * 7.0;
    vec3 fl = floor(x);
    ivec3 lo = ivec3(clamp(fl, 0.0, 6.0));
    ivec3 hi = ivec3(clamp(fl + 1.0, 0.0, 7.0));
    vec3 f = clamp(x - vec3(lo), 0.0, 1.0);
    vec3 a = vec3(niri_gamma_lut[lo.r].r, niri_gamma_lut[lo.g].g, niri_gamma_lut[lo.b].b);
    vec3 b = vec3(niri_gamma_lut[hi.r].r, niri_gamma_lut[hi.g].g, niri_gamma_lut[hi.b].b);
    return mix(a, b, f);
}

vec3 niri_pq_inv_eotf(vec3 lin) {
    const float pq_m1 = 0.1593017578125;
    const float pq_m2 = 78.84375;
    const float pq_c1 = 0.8359375;
    const float pq_c2 = 18.8515625;
    const float pq_c3 = 18.6875;
    vec3 y = pow(clamp(lin, 0.0, 1.0), vec3(pq_m1));
    return pow((pq_c1 + pq_c2 * y) / (1.0 + pq_c3 * y), vec3(pq_m2));
}

vec3 niri_pq_eotf(vec3 pq) {
    const float pq_m1 = 0.1593017578125;
    const float pq_m2 = 78.84375;
    const float pq_c1 = 0.8359375;
    const float pq_c2 = 18.8515625;
    const float pq_c3 = 18.6875;
    vec3 p = pow(clamp(pq, 0.0, 1.0), vec3(1.0 / pq_m2));
    vec3 n = max(p - vec3(pq_c1), vec3(0.0));
    vec3 d = max(vec3(pq_c2) - pq_c3 * p, vec3(0.000001));
    return pow(n / d, vec3(1.0 / pq_m1));
}

// Smooth highlight roll-off for SDR conversion of HDR content.
//
// Hard clipping (rgb = clamp(rgb / ref_scale, 0, 1)) collapses every value above
// the SDR reference white to the same white, so specular highlights in HDR
// screenshots, recordings and SDR outputs turn into flat blown-out patches.
// This shoulder keeps the curve C1-continuous at the knee and asymptotically
// approaches 1.0, so 1x..Nx reference white stays ordered instead of clipping.
float niri_sdr_shoulder(float x, float knee) {
    if (x <= knee)
        return x;
    float range = 1.0 - knee;
    float t = x - knee;
    return knee + range * t / (t + range);
}

// Tone map one linear-light BT.709 color into [0, 1] while preserving hue:
// scale all channels by the same factor derived from the peak channel, so no
// individual channel saturates before the others.
vec3 niri_hdr_to_sdr_tonemap(vec3 rgb, float ref_scale) {
    rgb = max(rgb / ref_scale, vec3(0.0));
    float peak = max(max(rgb.r, rgb.g), rgb.b);
    float mapped = niri_sdr_shoulder(peak, 0.85);
    return rgb * (mapped / max(peak, 0.00001));
}

// Premultiplied in, premultiplied out.
vec4 niri_blend(vec4 color) {
    if (niri_hdr_to_sdr > 0.5) {
        float a = color.a;
        vec3 rgb = a > 0.0 ? color.rgb / a : color.rgb;

        rgb = niri_pq_eotf(rgb);

        // BT.2020 -> BT.709, linear light, D65 (column-major).
        const mat3 to_bt709 = mat3(
            1.660491, -0.124550, -0.018151,
           -0.587641,  1.132900, -0.100579,
           -0.072850, -0.008349,  1.118730);
        rgb = to_bt709 * rgb;

        float ref_scale = niri_ref_lum_scale > 0.0 ? niri_ref_lum_scale : 0.0203;
        rgb = niri_hdr_to_sdr_tonemap(rgb, ref_scale);
        rgb = pow(rgb, vec3(1.0 / 2.2));
        return vec4(rgb * a, a);
    }

    if (niri_hdr_pq < 0.5 && niri_linear < 0.5) {
        if (niri_gamma_active > 0.5) {
            float a = color.a;
            vec3 rgb = a > 0.0 ? color.rgb / a : color.rgb;
            rgb = niri_gamma_ramp(rgb);
            return vec4(rgb * a, a);
        }
        return color;
    }

    float a = color.a;
    vec3 rgb = a > 0.0 ? color.rgb / a : color.rgb;

    // BT.709 -> BT.2020 primaries, linear light, D65 (column-major).
    const mat3 to_bt2020 = mat3(
        0.627404, 0.069097, 0.016391,
        0.329283, 0.919540, 0.088013,
        0.043313, 0.011362, 0.895595);

    if (niri_linear > 0.5) {
        if (niri_hdr_pq > 0.5) {
            // Extended-linear content on an HDR output: already linear light; negative
            // values escape the container gamut. The mapping to PQ is absolute
            // (max_lum / 10000 per channel) and deliberately independent of the SDR
            // reference luminance: scRGB-style content is display-referred for a
            // BT.2100/PQ-mode screen and must never be tone mapped, only clamped to the
            // output volume (which niri_pq_inv_eotf does).
            if (niri_linear < 1.5)
                rgb = to_bt2020 * rgb;
            rgb = niri_pq_inv_eotf(rgb * niri_linear_scale);
        } else {
            // Extended-linear content on an SDR output: rendering the raw linear values
            // would blow out (any channel above 1.0 clamps to full-scale in the
            // framebuffer, turning bright colors into white). Anchor the reference white
            // to display white, clamp the HDR headroom away, and gamma-encode.
            //
            // BT.2020 -> BT.709 primaries, linear light, D65 (column-major).
            const mat3 to_bt709 = mat3(
                1.660491, -0.124550, -0.018151,
                -0.587641, 1.132900, -0.100579,
                -0.072850, -0.008349, 1.118730);
            if (niri_linear > 1.5)
                rgb = to_bt709 * rgb;
            rgb = pow(clamp(rgb * niri_linear_to_ref, 0.0, 1.0), vec3(1.0 / 2.2));
        }
        return vec4(rgb * a, a);
    }

    // Night light / ICC VCGT, applied to the encoded signal before decoding.
    rgb = niri_gamma_ramp(rgb);

    // Pure 2.2 power decode: matches how SDR displays actually respond to the signal
    // (the piecewise sRGB curve would lift shadows).
    rgb = pow(max(rgb, vec3(0.0)), vec3(2.2));

    rgb = to_bt2020 * rgb;

    rgb = niri_pq_inv_eotf(rgb * niri_ref_lum_scale);
    return vec4(rgb * a, a);
}
