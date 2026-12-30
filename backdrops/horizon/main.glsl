// Horizon - SPDX-License-Identifier: MIT OR Apache-2.0
#ifdef GL_FRAGMENT_PRECISION_HIGH
precision highp float;
#endif

uniform float uLight;
uniform float uDusk;
uniform float uFlight;
uniform float uMist;

const vec2 moonCenter = vec2(-0.073, 0.24);
const float shore = 0.708;

float seed(float n) {
    float x = fract(n * 0.1031);
    x *= x + 31.7;
    return fract(x * (x + x));
}

// Piecewise linear folds keep sharp summits even on distant ridges.
float fold(float x) {
    float i = floor(x);
    return mix(seed(i), seed(i + 1.0), fract(x)) - 0.5;
}

float ridge(float x) {
    return 0.105 * fold(4.3 * x) + 0.037 * fold(16.0 * x)
         + 0.013 * fold(57.0 * x) + 0.005 * fold(161.0 * x);
}

// A fringe of firs. Each cell contains one crown with staggered boughs.
float firs(float x, float y, float px, float scale) {
    float cell = x / scale;
    float t = seed(floor(cell));
    float height = 0.23 + 2.65 * t * t;
    float top = y / scale + height;
    float width = top * (0.09 + 0.052 * fract(top * 2.6));
    float edge = width - abs(fract(cell) - 0.47 - 0.06 * t);
    return smoothstep(-px, px, min(edge, top) * scale);
}

float stars(vec2 p, float px) {
    vec2 grid = p * 21.0;
    vec2 cell = floor(grid);
    float id = cell.x + 173.0 * cell.y;
    float mag = seed(id);
    vec2 center = 0.15 + 0.7 * vec2(seed(id + 43.0), seed(id + 79.0));
    float r = length(fract(grid) - center) / 21.0;
    float pulse = sin(iTime * (1.2 + 2.15 * seed(id + 6.0)) + id);
    float glow = 0.77 + 0.35 * pulse + 0.15 * sin(1.73 * iTime - id);
    return glow * smoothstep(0.72, 1.0, mag)
         * (1.0 - smoothstep(0.0, max(0.0019 + 0.00035 * pulse, 1.1 * px), r));
}

// A shallow arc takes the sun from behind the ridge to the upper
// right. The reflection uses the same horizontal position.
vec2 sunPosition(float aspect) {
    float rise = smoothstep(0.24, 1.04, uLight);
    float fall = smoothstep(0.08, 0.81, uDusk);
    return vec2((-0.067 + 0.117 * rise + 0.115 * fall) * min(aspect, 1.0),
                0.746 - 0.438 * rise + 0.44 * fall);
}

vec3 sky(vec2 p, float px, float dawn, float day, float sunset, vec2 sun) {
    float y = p.y;
    vec3 high = mix(vec3(0.014, 0.027, 0.090), vec3(0.065, 0.109, 0.278), dawn);
    high = mix(high, vec3(0.065, 0.335, 0.455), day);
    vec3 middle = mix(vec3(0.114, 0.203, 0.370), vec3(0.591, 0.369, 0.593), dawn);
    middle = mix(middle, vec3(0.98, 0.698, 0.418), day);
    vec3 low = mix(vec3(0.387, 0.483, 0.710), vec3(1.0, 0.565, 0.451), dawn);
    low = mix(low, vec3(1.0, 0.857, 0.568), day);
    low = mix(low, vec3(1.0, 0.29, 0.185), sunset);
    vec3 color = mix(high, middle, smoothstep(-0.08, 0.48, y));
    color = mix(color, low, smoothstep(0.26, 0.64, y));
    if (dawn < 1.0 && y < 0.55) {
        vec2 moon = p - moonCenter;
        float outer = length(moon);
        float inner = length(moon - vec2(0.023, -0.012));
        float crescent = smoothstep(-px, px, min(0.043 - outer, inner - 0.041));
        float points = stars(p, px) * smoothstep(0.045, 0.06, outer);
        float glow = 0.15 / (1.0 + 88.0 * dot(moon, moon));
        color += vec3(0.76, 0.89, 1.0) * (glow + 0.9 * crescent + points)
               * (1.0 - dawn) * (1.0 - smoothstep(0.26, 0.55, y));
    }

    vec2 d = p - sun;
    float r = length(d);
    vec3 light = mix(vec3(1.0, 0.668, 0.319), vec3(1.0, 0.784, 0.526), day);
    light.g -= 0.26 * sunset;
    float halo = 1.0 / (1.0 + 14.0 * dot(d, d));
    color = mix(color, light, halo * dawn);
    color += vec3(0.10, 0.08, 0.07) * day * halo;
    color += vec3(0.14, 0.14, 0.10) * dawn * exp2(-18.0 * abs(r - 0.1));
    vec3 disc = mix(vec3(1.0, 0.993, 0.895), light, smoothstep(0.015, 0.21, d.y));
    // The long cloud streaks slide across the sun as it rises.
    float w = p.x + 0.085 * (uLight + uDusk) - 0.15 * sin(0.085 * iTime);
    float layer = y + 0.028 * w + 0.009 * fold(w * 5.0) + 0.003 * fold(w * 21.0);
    float streak = (1.0 - smoothstep(0.001, 0.009, abs(layer - 0.375))) * smoothstep(0.14, 0.40, -w);
    streak += (1.0 - smoothstep(0.0, 0.004, abs(layer - 0.352))) * smoothstep(0.18, 0.44, -w);
    streak += (1.0 - smoothstep(0.002, 0.011, abs(layer - 0.454))) * smoothstep(-0.08, 0.24, w);
    vec3 result = mix(color, disc, dawn * (1.0 - smoothstep(0.1 - px, 0.1 + px, r)));
    return mix(result, vec3(1.0, 0.79, 0.59), 0.39 * dawn * streak);
}

float treeLine(float x, float y, float px) {
    if (y < 0.60) return 0.0;
    float left = 1.0 + (x + 0.52) * 0.41;
    float right = 0.92 - (x + 0.04) * 0.43;
    float front = max(0.732, min(left, right)) + 0.61 * ridge(x - 7.0);
    float trees = smoothstep(front - px, front + px, y);
    if (y < front + px && y > front - 0.08) {
        trees = max(trees, firs(x, y - front, px, 0.022));
        trees = max(trees, firs(x + 4.0, y - front, px, 0.009));
    }
    return trees;
}

// Three pairs of swifts peel off from the headland. Evaluate the
// silhouettes only within the flock's moving bounds.
float swifts(vec2 p, float px) {
    float t = uFlight;
    vec2 lead = vec2(-0.61 + 1.09 * t, 0.58 - 0.41 * t - 0.085 * sin(3.14 * t));
    vec2 q = p - lead;
    if (abs(q.x + 0.14) > 0.20 || abs(q.y) > 0.14) return 0.0;
    float birds = 0.0;
    for (int i = 0; i < 6; i++) {
        float id = float(i);
        float side = mod(id, 2.0) * 2.0 - 1.0;
        vec2 offset = vec2(-0.054 * id, 0.016 * id * side + 0.015 * sin(7.0 * t + id));
        vec2 delta = q - offset * (0.48 + 0.61 * t);
        float size = (0.020 - 0.0017 * id) * (0.56 + 0.60 * sin(2.64 * t));
        float wing = abs(delta.x) / size;
        float beat = sin(46.0 * t + 2.35 * id);
        float lift = wing * (0.82 - 0.67 * wing + 0.53 * beat);
        float edge = min(1.0 - wing, 0.15 - 0.12 * wing - abs(delta.y / size + lift));
        birds = max(birds, smoothstep(-px, px, edge * size));
    }
    return birds * smoothstep(0.0, 0.18, t) * (1.0 - smoothstep(0.78, 1.0, t));
}

vec3 atmosphere(vec3 c, vec3 ink, float x, float y, float screenX, float px) {
    if (uFlight > 0.0 && uFlight < 1.0) {
        c = mix(c, ink * 0.19, swifts(vec2(screenX, y), px));
    }

    // Banks of cool mist climb the valley at lock. Keep near trees
    // silhouetted and the sun in place for the return to the desktop.
    if (uMist > 0.0) {
        float fog = smoothstep(0.0, 1.0, uMist);
        float w = x + 0.26 * fog + 0.17 * sin(0.18 * iTime);
        float line = 1.18 - 1.30 * fog + 0.078 * sin(6.5 * w) + 0.035 * sin(13.0 * w);
        float bank = smoothstep(line - 0.13, line + 0.09, y);
        vec3 vapor = mix(vec3(0.26, 0.38, 0.52), vec3(0.058, 0.13, 0.22),
                         smoothstep(0.22, 0.92, y + 0.07 * sin(w * 9.0)));
        float opacity = (1.0 - 0.20 * smoothstep(0.31, 0.52, y)) * smoothstep(0.0, 0.48, fog);
        vapor += vec3(0.10, 0.15, 0.18) * exp2(-28.0 * abs(y - 0.56 - 0.04 * sin(7.0 * w)));
        vapor *= 0.50 + 0.50 * smoothstep(-0.12, 0.31, y);
        c = mix(min(c, vec3(1.0)), vapor, opacity * bank);
        c *= mix(vec3(1.0), vec3(0.55, 0.68, 0.86), fog);
    }
    return c;
}

// A short ballistic leap, two wakes and a few drops. Keep the long
// quiet intervals cheap. The clock runs straight through lock and unlock.
float wake(vec2 p, float age, float px) {
    if (age < 0.0 || age > 1.56) return 0.0;
    float d = length(p * vec2(1.0, 4.5));
    float wave = d - 0.095 * age;
    float fade = smoothstep(0.0, 0.08, age) * (1.0 - smoothstep(0.18, 1.56, age));
    float rings = cos(280.0 * wave) * exp2(-105.0 * abs(wave));
    return rings * fade * min(1.0, 0.002 / px);
}

vec3 trout(vec3 c, vec2 p, float px, vec3 ink) {
    float cycle = floor(iTime / 19.0);
    float t = mod(iTime, 19.0) - (9.45 + 6.0 * seed(cycle));
    if (t < -0.07 || t > 2.10 || abs(p.x + 0.12) > 0.33 || abs(p.y - 0.758) > 0.09) return c;
    p.x -= -0.126 + 0.066 * seed(cycle + 4.0);
    p.x *= mix(-1.0, 1.0, step(0.5, seed(cycle + 2.0)));
    p.y -= 0.755 + 0.013 * seed(cycle + 1.0);
    const float span = 0.108;
    const float launch = 0.52;
    vec2 start = vec2(-0.5 * span, 0.0);
    vec2 end = -start;
    float rings = 0.65 * wake(p - start, t, px) + wake(p - end, t - launch, px);
    c += vec3(0.51, 0.49, 0.40) * rings;
    if (t > launch + 0.38) return c;

    float f = t / launch;
    vec2 arc = vec2(span * (f - 0.5), 0.245 * f * (f - 1.0));
    vec2 tangent = normalize(vec2(span, 0.245 * (2.0 * f - 1.0)));
    vec2 q = p - arc;
    vec2 local = vec2(dot(q, tangent), dot(q, vec2(-tangent.y, tangent.x)));
    local.y -= 0.0016 * sin(190.0 * local.x + t * 25.0);
    float body = 0.0058 - length(local * vec2(0.36, 1.0));
    float fin = min(local.x + 0.022, min(-0.010 - local.x, -0.50 * (local.x + 0.010) - abs(local.y)));
    float edge = min(max(body, fin), -p.y);
    c = mix(c, ink * 0.45, smoothstep(-px, px, edge));
    float age = t > launch ? t - launch : t;
    vec2 splash = p - (t > launch ? end : start);
    if (age >= 0.0 && age < 0.38 && abs(splash.x) < 0.08) {
        for (int i = 0; i < 5; i++) {
            float n = float(i);
            vec2 drop = vec2((n - 1.8) * 0.09, age - 0.21 - 0.16 * seed(n + 13.0)) * age;
            float size = 0.0021 - 0.003 * age;
            c += vec3(0.77, 0.85, 0.9) * smoothstep(-px, px, min(-p.y, size - length(splash - drop)));
        }
    }
    return c;
}

vec3 landscape(vec2 uv, float aspect, float px) {
    // Frame a single sun in the right-hand valley. Extend the ranges on wide desktops.
    float wide = smoothstep(1.95, 3.4, aspect);
    float focus = 0.744 + 0.064 * wide;
    float span = max(1.48, 0.34 + 0.81 * aspect);
    float x = (uv.x - focus) * span;
    float screenX = (uv.x - focus) * aspect;
    float y = uv.y;
    float dawn = smoothstep(0.1, 0.58, uLight);
    float day = smoothstep(0.64, 1.0, uLight) * (1.0 - smoothstep(0.0, 0.60, uDusk));
    vec2 sun = sunPosition(aspect);
    float sunset = dawn * smoothstep(0.0, 0.32, uDusk);

    // Skip the reflected landscape where the foreground is opaque.
    vec3 ink = mix(vec3(0.048, 0.100, 0.227), vec3(0.238, 0.208, 0.394), dawn);
    ink = mix(ink, vec3(0.045, 0.230, 0.267), day);
    float trees = treeLine(x, y, px);
    if (trees >= 1.0) return ink * 0.24;

    vec3 c = vec3(0.0);
    if (y <= shore) {
        c = sky(vec2(screenX, y), px, dawn, day, sunset, sun);
    }

    // Bound the terrain before sampling it. The four octaves of
    // ridge sum to at most 0.080 in either direction, the additional
    // fold on the distant ridge contributes at most 0.052.
    float valley = 1.0 / (1.0 + 9.0 * x * x);
    float summit = x + 0.91 + 0.61 * wide;
    float peak = 0.32 + max(summit * 0.52, -summit * 0.78);
    float middle = min(peak, 0.465 + 0.162 * valley);
    float top = min(0.273 + 0.244 * valley, middle - 0.080);
    if (y < min(0.46, top - px)) {
        return atmosphere(c, ink, x, y, screenX, px);
    }

    // Reflect the ridges in short, offset horizontal strips.
    float depth = max(y - shore, 0.0);
    float row = floor(depth * 370.0);
    float ripple = seed(row + 2.0) - 0.5;
    ripple += 0.21 * sin(row * 1.72 - 18.0 * (uLight + uDusk) + 6.0 * uMist + iTime * 1.37);
    float h = y - depth * 2.05 + depth * 0.12 * ripple;
    float aa = px + depth * 0.075;
    float far = 0.405 + 0.244 * valley + ridge(x * 1.32 + 12.0) + 0.104 * fold(x * 1.8);
    float mid = middle + ridge(x - 2.0);
    float near = 0.573 + 0.155 * valley + 0.083 * fold(x * 2.6 + 4.0)
               + 0.55 * ridge(x + 22.0);

    vec3 mist = mix(vec3(0.276, 0.390, 0.589), vec3(0.942, 0.515, 0.533), dawn);
    mist = mix(mist, vec3(1.0, 0.794, 0.535), day);
    float lit = dawn * (1.0 - 0.55 * day) / (1.0 + 6.0 * x * x);
    mist += lit * vec3(0.28, 0.20, 0.01);
    mist.gb *= 1.0 - 0.33 * sunset;
    vec3 farColor = mix(ink, mist, 0.38 + 0.54 * smoothstep(0.39, 0.72, h));
    vec3 midColor = mix(ink, mist, 0.02 + 0.76 * smoothstep(0.36, 0.75, h));
    vec3 nearColor = mix(ink * 0.63, mist, 0.48 * smoothstep(0.48, 0.74, h));

    // Alpenglow reaches the summit first, then follows the snow
    // gullies down the east face. Mirror the same light in the lake.
    if (h < 0.57 && abs(summit) < 0.50) {
        float face = summit - (h - 0.32) * 0.60 + 0.62 * ridge(1.78 * h);
        float slope = h + 0.052 * fold(20.0 * face) + 0.021 * fold(61.0 * face);
        float snow = (1.0 - smoothstep(0.32, 0.45, slope)) * smoothstep(-0.11, 0.02, face);
        float line = 0.245 + 0.36 * smoothstep(0.37, 0.95, uLight) * (1.0 - smoothstep(0.22, 0.75, uDusk));
        float sunlit = smoothstep(-0.012, 0.012, face) * (1.0 - smoothstep(line - 0.016, line + 0.016, slope));
        sunlit *= 1.0 - smoothstep(0.43, 0.57, h);
        float shoulder = 1.0 - smoothstep(0.22, 0.49, abs(summit));
        midColor += shoulder * snow * vec3(0.30, 0.28, 0.29);
        midColor += shoulder * sunlit * mix(vec3(0.51, 0.19, 0.08), vec3(0.62, 0.39, 0.17), day);
    }
    if (depth > 0.0) c = mist;
    c = mix(c, farColor, smoothstep(far - aa, far + aa, h));
    c = mix(c, midColor, smoothstep(mid - aa, mid + aa, h));
    c = mix(c, nearColor, smoothstep(near - aa, near + aa, h));

    if (depth > 0.0) {
        float moonX = moonCenter.x * span / aspect;
        float path = x - mix(moonX, sun.x * span / aspect, dawn) + ripple * (0.033 + depth * 0.5);
        float reflection = 1.0 / (1.0 + 64.0 * path * path);
        c = mix(c, mist, 0.36 + 0.12 * reflection);
        c = mix(c, ink * 0.39, smoothstep(0.0, 0.41, depth));
        float breeze = sin(43.0 * x + 0.87 * row - iTime * 1.88);
        c += ripple * 0.035 + 0.014 * breeze;
        float band = abs(fract(depth * 370.0) - 0.5);
        float glint = 1.0 - smoothstep(0.0, 0.018 + 0.10 * seed(row), abs(path + 0.016 * breeze));
        glint *= (0.84 + 0.16 * breeze) * (1.0 - smoothstep(0.04, 0.46, band));
        vec3 sheen = mix(vec3(0.14, 0.24, 0.36), vec3(1.0, 0.73, 0.38),
                         smoothstep(0.39, 0.57, uLight));
        c += sheen * (0.16 * reflection + glint) * (1.0 - 2.6 * depth);
    }

    c = trout(c, vec2(x, y), px, ink);

    // A wooded spur reaches out from the left into the water.
    if (y > 0.46) {
        float bank = 0.86 - min(0.307, -x * 0.25) + ridge(x + 8.0);
        float bankY = min(y, 1.61 - y + depth * ripple * 0.09);
        vec3 bankColor = mix(ink * 0.52, mist, 0.19 * smoothstep(0.62, 0.82, bankY));
        c = mix(c, bankColor, smoothstep(bank - px, bank + px, bankY));
    }
    c = atmosphere(c, ink, x, y, screenX, px);
    return mix(c, ink * 0.24, trees);
}

void mainImage(out vec4 color, in vec2 pixel) {
    float px = 1.0 / iResolution.y;
    vec3 c = landscape(pixel / iResolution.xy, iResolution.x * px, px);

    // Stationary subpixel grain breaks up bands in the sky without shimmering.
    float grain = seed(dot(pixel, vec2(1.0, 3.713))) - 0.5;
    c += grain * (3.0 / 255.0);
    c *= mix(0.47, 1.0, smoothstep(0.0, 0.12, uLight));
    color = vec4(c * (1.0 - smoothstep(0.67, 1.0, uDusk)), 1.0);
}
