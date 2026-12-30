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
    vec2 d = fract(grid) - (0.09 + 0.82 * offset);
    float r = dot(d, d);
    float glimmer = 0.86 + 0.14 * sin(cell.x + iTime * (0.7 + 1.2 * seed));
    return glimmer * seed * seed * seed * seed * seed * (0.77 * exp2(-1120.0 * r) + 0.13 * exp2(-79.0 * r));
}

// Looking along a curtain from below. Wind bends the sheet, while
// fine rays stay aligned with the local magnetic field. Light diffuses
// above a soft lower edge. The far curtain catches the wind later.
vec3 curtain(float x, float y, float wind, float lift, float energy, float far) {
    float phase = x + 0.10 * sin(wind * 0.43 + x * 2.0);
    phase += 0.024 * sin(6.5 * phase - wind * 0.83 + 3.0 * y);
    float billow = phase + 0.143 * sin(5.3 * phase - wind)
                         + 0.047 * sin(10.4 * phase + 0.73 * wind);
    float fold = billow + 0.012 * sin(27.0 * billow - wind);
    float broad = sin(2.55 * phase + 0.66 * wind + 1.3);
    float curl = sin(6.7 * fold + 0.72 * wind);
    float hem = 0.676 - 0.19 * lift - 0.167 * broad
              + 0.109 * curl + 0.019 * sin(17.0 * fold + wind);
    float h = hem - y;
    float power = 0.53 + 0.17 * sin(4.8 * billow - wind)
                + 0.12 * curl + 0.17 * sin(2.4 * x + wind);
    float mint = smoothstep(-0.50, 0.75, energy + 0.29 * broad - 0.60 * far);
    vec3 glow = mix(vec3(0.28, 0.19, 0.51), vec3(0.02, 0.44, 0.34), mint);
    vec3 haze = glow * 0.52 * exp2(-8.0 * abs(h));
    if (h < -0.09) return power * haze;

    float strand = phase + 0.019 * curl + 0.016 * sin(wind + 11.0 * billow);
    float silk = 0.46 * noise1d(strand * 16.0) + 0.36 * noise1d(strand * 58.0)
               + 0.18 * noise1d(strand * 186.0);
    float rise = max(h, 0.0);
    float veil = smoothstep(-0.078, 0.086, h) * exp2(-(6.4 - 3.3 * silk) * rise);
    float bank = smoothstep(-0.019, 0.036, h) * exp2(-24.0 * rise);
    vec3 edge = mix(vec3(0.70, 0.48, 0.81), vec3(0.46, 1.0, 0.55), mint);
    vec3 high = mix(vec3(0.37, 0.24, 0.52), vec3(0.12, 0.62, 0.58), mint);
    vec3 ray = mix(edge, high, smoothstep(0.0, 0.19, h));
    ray = mix(ray, vec3(0.65, 0.28, 0.48), smoothstep(0.17, 0.49, h));
    return power * (haze + 0.61 * bank * edge
                  + veil * (0.42 + 0.84 * silk) * ray);
}

void mainImage(out vec4 color, in vec2 pixel) {
    vec2 p = (pixel - vec2(0.5 * iResolution.x, 0.0)) / iResolution.y;
    float x = p.x * max(1.0, 1.28 * iResolution.y / iResolution.x);
    float y = p.y;
    float t = iTime * 0.118;
    float light = smoothstep(0.0, 1.0, uCurrent);
    float opening = smoothstep(0.0, 1.0, uAperture);

    // The arriving current lifts the near veil from left to right.
    float start = 0.26 * smoothstep(-0.94, 0.94, x);
    float wave = smoothstep(start, start + 0.74, uRelease);
    float surge = 4.0 * wave * (1.0 - wave);
    float lift = 0.27 * opening + 0.62 * wave + 0.20 * surge;

    vec3 sky = mix(vec3(0.005, 0.012, 0.044), vec3(0.032, 0.072, 0.137), y);
    float dusk = 0.5 + 0.5 * sin(2.9 * x + 0.42 * t);
    vec3 twilight = mix(vec3(0.25, 0.13, 0.146), vec3(0.017, 0.127, 0.17), dusk);
    sky += twilight * exp2(-8.0 * (1.0 - y));
    sky += vec3(0.89, 0.91, 1.0) * stars(p) * (1.0 - smoothstep(0.69, 0.99, y));

    // The two curtains have different slopes and parallax. A low
    // vapor layer catches the light after the main band has passed.
    float lean = x + (0.42 * sin(1.26 * x) - 0.18) * (y - 0.48);
    float vapor = 0.82 + 0.05 * sin(x * 3.4 + t) + 0.025 * sin(x * 6.8 - t);
    sky += vec3(0.023, 0.064, 0.072) * exp2(-18.0 * abs(y - vapor)) * opening;
    vec3 far = curtain(-0.82 * lean + 0.94, y + 0.22, t * 0.69, 0.50 * lift, 0.26 * light, 1.0);
    vec3 near = curtain(lean - 0.41 + 0.21 * wave, y, t, lift, light - 0.35, 0.0);
    sky += (0.39 + 0.31 * opening) * far + (0.21 + 0.78 * light + 0.12 * surge) * near;
    float grain = fract(43.7 * fract(dot(pixel, vec2(0.0791, 0.0137)))) - 0.5;
    color = vec4((sky + grain / 255.0) * smoothstep(0.0, 0.13, uAperture), 1.0);
}
