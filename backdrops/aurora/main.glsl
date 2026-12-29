// Aurora | Halmasuit contributors | SPDX-License-Identifier: MIT OR Apache-2.0
#ifdef GL_FRAGMENT_PRECISION_HIGH
precision highp float;
#endif

uniform float uGlow;
uniform float uSpread;
uniform float uViolet;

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

// A softly lit hem and a fan of aligned rays. Sample along the fold
// so the fine structure follows the same current as the larger pleats.
vec3 curtain(float x, float y, float t, float spread, float violet) {
    float wave = 3.90 * x + 0.32 * sin(0.7 * t);
    float fold = wave + 0.55 * sin(wave * 2.2 - t + 1.4)
                      + 0.16 * sin(wave * 4.1 + t * 0.71);
    float arch = cos(wave);
    float hem = 0.374 - 0.128 * arch + 0.077 * sin(2.8 * fold + 0.3 * t)
              + 0.011 * sin(6.3 * fold - t) + 0.08 * (1.0 - spread);
    float h = (hem - y) / (0.63 + 0.48 * spread);
    float power = 0.64 - 0.23 * arch + 0.20 * sin(fold * 3.0);
    float hue = clamp(violet + 0.22 * sin(1.5 * wave + t), 0.0, 1.0);
    vec3 blue = mix(vec3(0.01, 0.44, 0.68), vec3(0.39, 0.08, 0.74), hue);
    vec3 glow = 0.25 * exp2(-8.0 * abs(h)) * blue;

    // Below the hem only the diffuse light reaches the sky.
    if (h < -0.12) {
        return power * glow;
    }

    float ray = x + 0.017 * sin(2.6 * fold + t) + 0.026 * sin(0.68 * t + x);
    float strands = 0.47 * noise1d(ray * 35.0) + 0.33 * noise1d(ray * 129.0)
                  + 0.20 * noise1d(ray * 312.0);
    float silk = 0.39 + 1.24 * strands;
    float height = max(h, 0.0);
    float veil = smoothstep(-0.035, 0.045, h) * exp2(-5.8 * height);
    float edge = smoothstep(-0.013, 0.013, h) * exp2(-23.0 * height);
    float lip = exp2(-76.0 * abs(h + 0.012)) * smoothstep(-0.12, -0.08, h);

    vec3 mint = mix(vec3(0.16, 1.0, 0.58), vec3(0.74, 0.38, 1.0), hue);
    vec3 light = mix(mint, blue, smoothstep(0.015, 0.30, h));
    return power * (0.62 * veil * silk * light + 0.35 * edge * mint
                  + 0.24 * lip * vec3(0.96, 0.36, 0.79) + glow);
}

float ridge(float x) {
    return 0.105 * noise1d(x * 5.0) + 0.048 * noise1d(x * 13.0)
         + 0.020 * noise1d(x * 32.0) + 0.008 * noise1d(x * 91.0)
         + 0.004 * noise1d(x * 240.0) + 0.0016 * noise1d(x * 550.0);
}

void mainImage(out vec4 color, in vec2 pixel) {
    vec2 p = (pixel - vec2(iResolution.x * 0.5, 0.0)) / iResolution.y;
    float y = p.y;
    float aspect = iResolution.x / iResolution.y;
    // Frame the curtains in portrait without stretching the sky or terrain.
    float x = p.x * max(1.0, 1.42 / aspect);
    float t = iTime * 0.095;
    float spread = smoothstep(0.0, 1.0, uSpread);
    float violet = smoothstep(0.0, 1.0, uViolet);

    vec3 sky = mix(vec3(0.009, 0.017, 0.072), vec3(0.052, 0.106, 0.24), y);
    float drift = 0.5 + 0.5 * sin(x * 4.0 + 0.48 * t);
    vec3 haze = mix(vec3(0.42, 0.19, 0.31), vec3(0.035, 0.35, 0.43), drift);
    float horizon = 0.865 + 0.016 * sin(7.1 * x + t * 0.27);
    sky += haze * exp2(-11.0 * abs(y - horizon));
    if (y < 0.78) {
        sky += vec3(0.82, 0.91, 1.0) * stars(p) * (1.0 - smoothstep(0.48, 0.78, y));
    }

    // On a panorama, shift the first arch toward the leftmost display.
    float s = x * (1.08 - 0.12 * spread) + 0.46 * max(aspect - 1.8, 0.0);
    sky += 0.60 * curtain(1.11 * s + 1.52 - 0.22 * y, y - 0.025, -0.64 * t, spread, 0.94);
    float lean = 0.10 + 0.20 * clamp(x, -1.0, 1.0);
    sky += curtain(s + lean * (y - 0.4), y, t, spread, violet);

    // The tallest possible ridge is less than 0.19 screen heights.
    if (y > 0.70) {
        float aa = 1.0 / iResolution.y;
        float distant = y - 0.906 + 0.68 * ridge(1.28 * p.x + 3.2);
        float middle = y - 0.898 + ridge(p.x + 0.07);
        float front = y - 1.018 + ridge(0.77 * p.x + 27.0);
        vec3 mist = haze * smoothstep(0.76, 1.02, y);
        sky = mix(sky, vec3(0.089, 0.132, 0.239) + mist, smoothstep(-aa, aa, distant));
        sky = mix(sky, vec3(0.042, 0.074, 0.15) + 0.45 * mist, smoothstep(-aa, aa, middle));
        sky = mix(sky, vec3(0.012, 0.025, 0.067), smoothstep(-aa, aa, front));
    }

    // Stationary grain breaks up banding in the midnight gradients.
    float grain = fract(43.7 * fract(dot(pixel, vec2(0.0791, 0.0137)))) - 0.5;
    color = vec4((sky + grain / 255.0) * uGlow, 1.0);
}
