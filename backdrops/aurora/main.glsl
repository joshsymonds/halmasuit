// Aurora | Halmasuit contributors | SPDX-License-Identifier: MIT OR Apache-2.0
#ifdef GL_FRAGMENT_PRECISION_HIGH
precision highp float;
#endif

uniform float uAperture;
uniform float uCurrent;
uniform float uRelease;

float hash(float n) {
    float a = fract(n * 0.1379);
    a *= a + 31.73;
    return fract(a * (a + 4.16));
}

float noise1d(float x) {
    float i = floor(x);
    return mix(hash(i), hash(i + 1.0), smoothstep(0.0, 1.0, fract(x)));
}

float stars(vec2 p) {
    vec2 grid = p * 32.0;
    vec2 cell = floor(grid);
    float seed = hash(hash(cell.y) * 71.0 + cell.x);
    vec2 offset = vec2(hash(seed + 5.0), hash(seed + 9.0));
    vec2 d = fract(grid) - (0.24 + 0.52 * offset);
    float r = dot(d, d);
    return seed * seed * seed * (0.52 * exp2(-1450.0 * r) + 0.065 * exp2(-90.0 * r));
}

// Looking up along the field lines. Curl the rays as they climb away
// from the zenith. All angular frequencies close over one revolution.
vec3 veil(float angle, float r, float opening, float t, float current, float back) {
    float a = angle + r * (1.35 + 0.55 * sin(angle * 2.0 - t)) - t
            + 0.14 * sin(3.0 * angle + t + 3.0 * r);
    float fold = a + 0.17 * sin(4.0 * a - t) + 0.055 * sin(7.0 * a + 1.7 * t);
    float crest = sin(3.0 * fold + 0.6 * t);
    float arc = 0.73 + 0.18 * sin(2.0 * a - t) + 0.14 * crest
              + 0.065 * sin(8.0 * fold + t) + 0.019 * sin(17.0 * fold - t);
    float hem = opening * arc;
    float h = r - hem;
    float density = 0.50 + 0.38 * cos(2.0 * a + t) + 0.12 * crest;
    float tint = smoothstep(0.15, 1.0, current + 0.23 * sin(a + 0.6 * t) - 0.46 * back);
    vec3 base = mix(vec3(0.34, 0.055, 0.95), vec3(0.015, 0.65, 0.91), tint);
    vec3 glow = base * exp2(-12.0 * abs(h)) * 0.38;
    if (h < -0.14) return density * glow;

    // Project a continuous 2D direction onto the strand field. Unlike
    // noise on atan itself this has no seam across the negative X axis.
    float u = sin(a + 0.16 * sin(5.0 * a + t)) + 0.014 * sin(12.0 * fold + t);
    float ribs = 0.55 * noise1d(u * 36.0) + 0.32 * noise1d(u * 89.0)
               + 0.13 * noise1d(u * 189.0);
    float ray = smoothstep(-0.024, 0.038, h) * exp2(-max(h, 0.0) * (9.0 - 5.7 * ribs));
    float rim = exp2(-62.0 * abs(h)) + 0.43 * exp2(-130.0 * abs(h + 0.012));
    vec3 edge = mix(vec3(1.0, 0.26, 0.62), vec3(0.24, 1.0, 0.57), tint);
    vec3 silk = mix(edge, base, smoothstep(0.0, 0.24, h));
    return density * (glow + 0.55 * rim * edge * smoothstep(-0.14, -0.055, h) + ray * silk * (0.36 + 1.37 * ribs));
}

void mainImage(out vec4 color, in vec2 pixel) {
    vec2 p = (pixel - 0.5 * iResolution.xy) / iResolution.y;
    float aspect = iResolution.x / iResolution.y;
    float t = 0.054 * iTime;
    float release = smoothstep(0.0, 1.0, uRelease);
    float current = smoothstep(0.0, 1.0, uCurrent);
    float open = smoothstep(0.0, 1.0, uAperture);
    float surge = 4.0 * release * (1.0 - release);

    vec2 q = p;
    q.x /= clamp(aspect * 0.72, 0.65, 2.8);
    q.y += q.x * 0.24 + 0.036 * sin(t);
    float r = length(q);
    float angle = atan(q.y, q.x + 0.00001);
    float radius = 0.056 + 0.44 * open + 0.085 * surge;
    float wave = smoothstep(0.0, 1.0, (uRelease - 0.13 * (1.0 + cos(angle))) / 0.74);
    float spin = angle + 0.54 * open + 0.51 * wave;

    vec3 sky = vec3(0.009, 0.013, 0.055) + vec3(0.073, 0.046, 0.16) * exp2(-4.0 * r);
    sky += vec3(0.80, 0.90, 1.0) * stars(p);
    vec3 lights = 0.65 * veil(spin + 1.64, r, radius * 1.39, -0.68 * t, current, 1.0);
    lights += veil(spin, r, radius, t, current, 0.0);
    sky += lights * (0.57 + 0.46 * current + 0.32 * surge) * smoothstep(0.0, 0.075, r);
    float grain = fract(43.7 * fract(dot(pixel, vec2(0.0791, 0.0137)))) - 0.5;
    color = vec4((sky + grain / 255.0) * smoothstep(0.0, 0.19, uAperture), 1.0);
}
