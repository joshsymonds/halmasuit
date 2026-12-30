// Hanami | Halmasuit contributors | SPDX-License-Identifier: MIT OR Apache-2.0
#ifdef GL_FRAGMENT_PRECISION_HIGH
precision highp float;
#endif

uniform float uSeed;
uniform float uRoots;
uniform float uShoot;
uniform float uCrown;
uniform float uBloom;
uniform float uNight;
uniform float uAutumn;

const vec3 ink = vec3(0.042, 0.073, 0.102);
const vec3 gold = vec3(1.0, 0.742, 0.32);

float ease(float x) {
    return smoothstep(0.0, 1.0, x);
}

float hash(vec2 p) {
    vec3 a = fract(p.xyx * vec3(0.1031, 0.1030, 0.0973));
    a += dot(a, a.yzx + 33.33);
    return fract((a.x + a.y) * a.z);
}

float noise(float x) {
    vec2 a = fract((floor(x) + vec2(0.0, 1.0)) * 0.1031);
    a *= a + 31.7;
    a = fract(a * (a + a));
    return mix(a.x, a.y, ease(fract(x))) - 0.5;
}

mat2 turn(float a) {
    return mat2(cos(a), sin(a), -sin(a), cos(a));
}

// Each joint has its own thickness and birth time. Both the trunk
// and its forks follow the same joints while the wood thickens.
float limb(vec2 p, vec2 a, vec2 b, float width, float tip, float growth) {
    vec2 ab = b - a;
    float g = clamp(growth, 0.0, 1.0);
    float t = clamp(dot(p - a, ab) / dot(ab, ab), 0.0, g);
    return mix(width, tip, t) * smoothstep(0.0, 0.16, g) - length(p - a - ab * t);
}

// Map a bough into local coordinates. Each interval bears a pair
// of tapered twigs and a cloud of buds. Return wood and foliage
// as separate fields so overlapping boughs share one flower pass.
vec2 bough(vec2 p, vec2 a, vec2 b, float bend, float cells, float age) {
    vec2 axis = b - a;
    float len = length(axis);
    if (age <= 0.0 || p.x < min(a.x, b.x) - 0.16 || p.x > max(a.x, b.x) + 0.16 ||
        p.y < a.y - 0.18 || p.y > b.y + 0.26) return vec2(-1.0);
    float u = dot(p - a, axis) / (len * len);
    float v = dot(p - a, vec2(-axis.y, axis.x)) / len * sign(axis.x);
    if (v < -0.20 || v > 0.30) return vec2(-1.0);
    float s = clamp(u, 0.0, 1.0);
    v -= sin(3.14159 * s) * (bend + 0.016 * sin(10.0 * s + cells));
    if (v < -0.15 || v > 0.235) return vec2(-1.0);
    float g = clamp(age * 1.28, 0.0, 1.0);
    float wood = (0.015 - 0.013 * s) * ease(8.0 * g)
               - length(vec2((u - clamp(u, 0.0, g)) * len, v));

    float k = clamp(floor(u * cells), 0.0, cells - 1.0);
    float seed = hash(vec2(k, b.x));
    float base = (k + 0.16 + 0.09 * seed) / cells;
    float twig = ease((age - base * 0.78) * 3.8);
    if (twig < 0.002) return vec2(wood, -1.0);
    vec2 q = vec2((u - base) * len, v);
    float reach = (0.047 + 0.060 * seed) * twig;
    float span = len / cells;
    vec2 end = vec2(span * (0.20 + 0.39 * seed), reach);
    float branch = 0.005 * sin(36.0 * v) * sin(80.0 * v + seed * 15.0);
    q.x += branch;
    wood = max(wood, limb(q, vec2(0), end, 0.0048, 0.001, twig));
    wood = max(wood, limb(q, 0.46 * end, end * vec2(-0.26, 0.88), 0.0026, 0.0006, twig));
    vec2 tip = vec2(0.45 * span, -0.013 - 0.049 * hash(vec2(k, a.x)));
    wood = max(wood, limb(q, vec2(0), tip, 0.0031, 0.0006, twig));
    float canopy = (0.058 + seed * 0.032) * twig
                 - length((q - end * 0.90) * vec2(0.71, 1.0));
    canopy = max(canopy, (0.019 + 0.036 * seed) * twig - length((q - tip * twig) * vec2(0.62, 1.1)));
    canopy = max(canopy, 0.037 * twig - length((q - end * 0.38) * vec2(0.62, 0.87)));
    return vec2(wood, canopy - 0.054 * (1.0 - twig));
}

vec2 tree(vec2 p, float shoot, float crown) {
    vec2 a = vec2(-0.048, 0.126);
    vec2 b = vec2(-0.026, 0.221);
    vec2 c = vec2(0.089, 0.318);
    vec2 d = vec2(0.127, 0.393);
    vec2 e = vec2(0.083, 0.481);
    vec2 f = vec2(-0.044, 0.547);
    vec2 g = vec2(-0.092, 0.625);
    float w = 0.005 + 0.024 * smoothstep(0.0, 0.45, crown);
    float trunk = -1.0;
    if (p.x > -0.14 && p.x < 0.17 && p.y < 0.65) {
        trunk = limb(p, vec2(0), a, w * 1.37, w, shoot * 1.72);
        trunk = max(trunk, limb(p, a, b, w, w * 0.85, (shoot - 0.55) * 2.23));
        trunk = max(trunk, limb(p, b, c, w * 0.85, w * 0.78, 7.0 * crown));
        trunk = max(trunk, limb(p, c, d, w * 0.78, w * 0.68, 8.0 * crown - 1.1));
        trunk = max(trunk, limb(p, d, e, w * 0.68, w * 0.53, 8.0 * crown - 2.0));
        trunk = max(trunk, limb(p, e, f, w * 0.53, w * 0.38, 8.0 * crown - 3.0));
        trunk = max(trunk, limb(p, f, g, w * 0.38, w * 0.2, 9.0 * crown - 4.45));
    }
    if (crown <= 0.0 || p.y < 0.038) return vec2(trunk, -1.0);
    vec2 h = vec2(trunk, -1.0);
    h = max(h, bough(p, b, vec2(-0.883, 0.375), 0.044, 7.0, (crown - 0.03) * 1.38));
    h = max(h, bough(p, d, vec2(0.531, 0.504), -0.045, 4.0, (crown - 0.25) * 1.60));
    h = max(h, bough(p, e, vec2(-0.545, 0.556), -0.035, 5.0, (crown - 0.37) * 1.79));
    h = max(h, bough(p, e, vec2(0.353, 0.636), 0.015, 3.0, (crown - 0.38) * 1.72));
    h = max(h, bough(p, g, vec2(0.104, 0.700), 0.012, 2.0, (crown - 0.605) * 2.55));
    return h;
}

// Two overlapping scales of rosettes. A cell opens later on the
// outer branches, then folds to a small bud when night falls.
vec3 flowers(vec3 c, vec2 p, float mass, float size, float time, float bloom, float autumn, float px) {
    vec2 id = floor(p / size);
    float n = hash(id);
    vec2 q = fract(p / size) - 0.50 + 0.29 * (vec2(n, hash(id + 11.0)) - 0.5);
    float r = length(q);
    float sway = 0.13 * sin(time + 13.0 * n);
    vec2 blade = turn(n * 6.28 + sway) * q;
    float leaf = 0.19 * (1.0 - abs(blade.x) * 2.5) - abs(blade.y + 0.05 * sin(7.0 * blade.x));
    // cos(5a) from the local direction, without a polar seam.
    float v = blade.x / max(r, 0.00001);
    float petals = clamp(0.5 + 0.5 * v * (5.0 + v * v * (16.0 * v * v - 20.0)), 0.0, 1.0);
    float open = ease((bloom - 0.29 * n) * 1.42);
    float scale = smoothstep(-0.017, 0.014, mass) * (1.0 - smoothstep(0.15 + 0.40 * n, 0.65 + 0.33 * n, autumn));
    float edge = mix(0.062 + 0.029 * petals, 0.27 + 0.145 * sqrt(petals), open);
    float aa = px / size;
    vec3 foliage = mix(vec3(0.055, 0.245, 0.18), vec3(0.49, 0.68, 0.24), n);
    foliage = mix(foliage, vec3(0.96, 0.33, 0.047), smoothstep(0.0, 0.33, autumn));
    foliage *= 0.66 + 0.27 * sign(blade.y);
    c = mix(c, foliage, smoothstep(-aa, aa, leaf) * scale);
    vec3 rose = mix(vec3(0.88, 0.255, 0.281), vec3(1.0, 0.936, 0.816), 0.25 + 0.74 * n);
    rose = mix(rose, vec3(1.0, 0.485, 0.057), smoothstep(0.0, 0.38, autumn));
    rose *= 0.80 + 0.20 * petals;
    rose = mix(vec3(0.66, 0.115, 0.129), rose, smoothstep(0.04, 0.19, r));
    rose = mix(rose, gold, (1.0 - smoothstep(0.03, 0.068, r)) * open);
    rose *= 0.49 + 0.51 * open;
    return mix(c, rose, smoothstep(-aa, aa, edge * scale - r) * scale);
}

vec3 sapling(vec3 c, vec2 p, float grow, float time, float px) {
    if (grow <= 0.0) return c;
    float side = sign(p.x);
    vec2 q = turn(-0.38 + 0.055 * sin(time + side)) * vec2(abs(p.x), p.y);
    float len = grow * (0.127 + 0.024 * side);
    float t = clamp(q.x / max(len, px), 0.0, 1.0);
    q.y -= len * (0.155 * sin(3.14159 * t) + 0.17 * t * t);
    float edge = len * 0.225 * sin(3.14159 * t) - length(vec2(q.x - t * len, q.y));
    vec3 green = mix(vec3(0.09, 0.31, 0.19), vec3(0.73, 0.87, 0.32), 0.46 + 0.43 * sign(q.y) + 0.15 * t);
    green += vec3(0.30, 0.23, 0.024) * exp2(-400.0 * abs(q.y));
    return mix(c, green, smoothstep(-px, px, edge) * grow);
}

// A root follows the wet layer just beneath the soil. Side roots
// grow from their parent's height, curling in opposite directions.
float rootDepth(float x) {
    return 0.132 * (1.0 - exp2(-8.0 * abs(x))) + 0.013 * sin(25.0 * x) + 0.006 * sin(57.0 * x);
}

vec3 soil(vec2 p, float roots, float shoot, float px) {
    float layer = p.y + 0.023 * sin(p.x * 4.0) + 0.013 * noise(p.x * 10.0);
    vec3 c = mix(vec3(0.029, 0.032, 0.056), vec3(0.165, 0.171, 0.154), exp2(12.0 * layer));
    float reach = p.x < 0.0 ? 0.67 : 0.51;
    float f = abs(p.x) / reach;
    float spread = ease(roots) - f;
    if (spread < -0.06) return c;
    float width = max(0.0, 0.010 * (1.0 - f)) * ease(5.0 * spread);
    float mainDepth = rootDepth(p.x);
    float root = min(width - abs(p.y + mainDepth), spread);
    float row = abs(p.x) * 7.5;
    float k = floor(row);
    float n = hash(vec2(k + 1.0, sign(p.x)));
    float u = fract(row);
    float fork = ease(4.0 * (spread + u / (7.5 * reach) - 0.14));
    float taper = 0.0045 * (1.0 - u) * fork;
    float depth = mainDepth + (0.052 + 0.029 * n) * sin(1.39 * u) + 0.007 * sin(11.0 * u);
    float side = min(taper - abs(p.y + depth), 0.12 * (fork - u));
    float curl = 0.065 * ease((u - 0.23) * 1.8) + 0.005 * sin(15.0 * u);
    side = max(side, min(taper - abs(p.y + mainDepth - curl), 0.12 * (fork - u)));
    root = max(root, side - 0.026 * ease((u - 0.73) / 0.27));
    float pulse = exp2(-6.0 * abs(spread)) * (1.0 - 0.84 * shoot);
    float fade = smoothstep(-0.025, 0.045, spread);
    return c + gold * roots * fade * (0.33 * pulse * exp2(-69.0 * abs(root))
             + smoothstep(-px, px, root) * (0.25 + 0.79 * pulse));
}

vec3 sky(vec2 p, float aspect, float day, float night, float autumn, float px) {
    float x = p.x;
    float y = p.y;
    vec3 high = mix(vec3(0.033, 0.062, 0.142), vec3(0.047, 0.36, 0.37), day);
    vec3 low = mix(vec3(0.18, 0.23, 0.28), vec3(1.0, 0.828, 0.539), day);
    low = mix(low, vec3(1.0, 0.36, 0.135), smoothstep(0.0, 0.46, autumn));
    vec3 c = mix(low, high, smoothstep(0.02, 0.86, y));
    vec2 disc = p - vec2(-0.411 * aspect, 0.51 + 0.09 * day);
    float radius = min(0.119, 0.143 * aspect);
    float r = length(disc);
    vec3 sun = mix(vec3(0.90, 0.953, 0.872), vec3(1.0, 0.736, 0.328), day);
    c += sun * 0.30 * exp2(-9.0 * r);
    c = mix(c, sun, (1.0 - smoothstep(radius - px, radius + px, r)) * (0.34 + 0.66 * max(day, night)));
    // Narrow bands of mist pass in front of the disc.
    if (y > 0.46 && y < 0.57) {
        float wind = x + 0.11 * sin(iTime * 0.125);
        float bank = y + 0.004 * noise(wind * 2.4);
        float cloud = 1.0 - smoothstep(0.008, 0.017, abs(bank - 0.507));
        cloud += 1.0 - smoothstep(0.001, 0.005, abs(bank - 0.486));
        cloud *= smoothstep(0.14, 0.51, -wind);
        c = mix(c, low, cloud * (0.10 + 0.21 * day));
    }
    if (y > 0.314) return c;
    for (int i = 0; i < 3; i++) {
        float layer = float(i);
        float h = 0.21 - 0.073 * layer + 0.063 * sin(5.1 * x + 2.3 * layer)
                + 0.052 * noise(6.0 * x + 14.0 * layer) + 0.013 * noise(x * 53.0 + layer);
        vec3 ridge = mix(vec3(0.062, 0.177, 0.206), vec3(0.17, 0.43, 0.36), day);
        ridge = mix(ridge, low, 0.55 * exp2(-9.0 * max(y, 0.0)));
        c = mix(c, ridge * (1.04 - layer * 0.22), 1.0 - smoothstep(h - px, h + px, y));
    }
    return c;
}

// A field of fireflies. Each stays inside its own patch of air.
// The same drift keeps the dark seed and root stages alive.
vec3 fireflies(vec2 p, float time) {
    vec2 uv = p * vec2(5.5, 5.0);
    vec2 id = floor(uv);
    float n = hash(id + 0.33);
    float t = time * (0.30 + n * 0.60) + 34.0 * n;
    vec2 path = vec2(sin(t), cos(t * 1.41));
    vec2 q = fract(uv) - 0.5 - 0.31 * path;
    float r = dot(q, q);
    float fire = ease(0.034 + 0.76 * sin(2.6 * t + 8.0 * n)) * (0.48 + 0.52 * n);
    return vec3(1.0, 0.845, 0.26) * fire
           * (1.14 * exp2(-5400.0 * r) + 0.34 * exp2(-121.0 * r));
}

// Wind carries the petals rightward. Anchor the emission envelope
// to the tree and accelerate the outward drift as autumn arrives.
vec3 fall(vec3 c, vec2 p, float time, float autumn, float px, float density) {
    float drift = time * 0.104;
    vec2 uv = (p + vec2(-0.52, 1.0) * (drift + 0.61 * autumn)) * 4.8;
    vec2 id = floor(uv);
    float n = hash(id + 12.5);
    vec2 q = fract(uv) - 0.5;
    float phase = 19.0 * n + time;
    q -= vec2(0.28 * sin(phase * 1.63), 0.32 * sin(phase * 0.41 + 5.4 * n));
    q = turn(phase * 2.7) * q;
    float scale = 0.025 + 0.036 * n;
    float edge = scale - length(q * vec2(1.0, 1.4 + abs(cos(1.9 * phase)) * 2.4));
    float land = smoothstep(0.0, 0.09, p.y) * (1.0 - smoothstep(0.51, 0.74, p.y));
    vec3 petal = mix(vec3(1.0, 0.59 + 0.36 * n, 0.58 + 0.29 * n), vec3(1.0, 0.37 + 0.43 * n, 0.035), autumn);
    return mix(c, petal, land * density * smoothstep(-px * 4.8, px * 4.8, edge));
}

vec3 butterfly(vec3 c, vec2 p, float time, float px, float phase) {
    float t = time * 0.62 + phase;
    vec2 path = vec2(-0.42 + 0.395 * sin(t) + 0.084 * sin(3.72 * t),
                      0.196 + 0.117 * sin(2.31 * t) + 0.018 * sin(17.0 * t));
    vec2 q = p - path;
    if (abs(q.x) + abs(q.y) > 0.064) return c;
    q = turn(0.64 * cos(t) + 0.24 * sin(t * 5.6)) * q;
    float beat = 0.28 + 0.72 * abs(sin(20.0 * t));
    q.x = abs(q.x) / beat;
    float outer = 0.013 - length((q - vec2(0.013, 0.009)) * vec2(1.0, 1.23));
    float inner = 0.009 - length(q - vec2(0.009, -0.007));
    float edge = max(max(outer, inner), 0.0025 - length(q * vec2(1.0, 0.21)));
    vec3 wing = mix(vec3(0.98, 0.39, 0.048), vec3(1.0, 0.91, 0.57), smoothstep(0.0, 0.019, q.y));
    vec3 body = mix(ink, wing, smoothstep(0.002, 0.004, max(outer, inner)));
    return mix(c, body, smoothstep(-px, px, edge));
}

void mainImage(out vec4 color, in vec2 pixel) {
    float px = 1.0 / iResolution.y;
    float aspect = iResolution.x * px;
    vec2 p = vec2((pixel.x / iResolution.x - 0.645) * aspect, 0.805 - pixel.y * px);
    float time = iTime * 0.92;
    float shoot = ease(uShoot);
    float crown = ease(uCrown) * smoothstep(0.80, 1.0, shoot);
    float night = ease(uNight);
    float blossom = ease(uBloom) * smoothstep(0.53, 1.0, uCrown);
    float day = (0.19 * uRoots + 0.56 * shoot + 0.25 * crown) * (1.0 - night);
    float autumn = uAutumn;
    float scale = clamp(aspect / 1.75, 0.24, 1.68);
    vec2 q = vec2(p.x / scale, p.y / 0.86);
    float ground = p.y + 0.058 * min(p.x * p.x, 0.82);
    if (abs(ground) < 0.049) ground += 0.007 * noise(p.x * 16.0);
    vec3 c;
    if (ground < 0.0) {
        c = soil(vec2(q.x, p.y), uRoots, shoot, px);
    } else {
        c = sky(p, aspect, day, night, autumn, px);
    }

    c += vec3(0.61, 0.41, 0.10) * exp2(-425.0 * abs(ground)) * (0.4 + day * 0.6);
    bool nearTrunk = abs(q.x) < 0.205 && p.y > -0.025;
    if (shoot > 0.0 && (nearTrunk || (q.y > 0.048 && q.x > -1.07 && q.x < 0.68))) {
        q.x += (0.015 * sin(time + q.y * 5.0) + 0.004 * sin(3.0 * time + p.x * 7.0)) * q.y;
        vec2 warped = q + 0.0017 * sin(q.yx * vec2(109.0, 128.0));
        vec2 h = tree(warped, shoot, crown);
        if (h.x > -px) {
            vec3 bark = mix(vec3(0.185, 0.312, 0.119), vec3(0.112, 0.067, 0.102), ease(4.0 * crown));
            bark += vec3(0.36, 0.19, 0.06) * exp2(-290.0 * abs(h.x));
            float streak = q.x + 0.062 * sin(12.0 * q.y) + 0.019 * sin(26.0 * q.y);
            float grooves = noise(103.0 * streak) + 0.50 * noise(258.0 * streak);
            bark += vec3(0.235, 0.119, 0.048) * (0.46 + grooves) * smoothstep(0.001, 0.019, h.x);
            float wood = smoothstep(-px, px, h.x) * smoothstep(-0.016, 0.001, ground);
            c = mix(c, bark * (1.0 - 0.44 * night), wood);
        }
        float leaf = smoothstep(0.59, 1.0, shoot) * (1.0 - smoothstep(0.0, 0.28, crown));
        float tip = clamp((shoot - 0.55) * 2.23, 0.0, 1.0);
        vec2 base = mix(vec2(-0.048, 0.126), vec2(-0.026, 0.221), tip);
        if (leaf > 0.0) c = sapling(c, q - base, leaf, time, px);

        if (h.y > -0.032) {
            float density = h.y + 0.027 * noise(q.x * 46.0 + q.y * 21.0)
                                + 0.015 * noise(q.y * 87.0 - q.x * 61.0);
            vec3 green = mix(vec3(0.043, 0.215, 0.149), vec3(0.78, 0.164, 0.04), smoothstep(0.0, 0.42, autumn));
            green *= 1.0 - 0.42 * night;
            c = mix(c, green, smoothstep(-0.001, 0.015, density) * (1.0 - ease(autumn * 1.6)));
            vec2 petal = vec2(q.x * scale, p.y);
            petal += 0.009 * sin(vec2(time * 0.7 + q.y * 12.0, q.x * 16.0 + time * 0.59)) * q.y;
            c = flowers(c, petal, density, 0.027, time, blossom, autumn, px);
            if (density > 0.0) {
                c = flowers(c, petal + 0.113, density - 0.017, 0.043, time, blossom, autumn, px);
            }
        }
    }
    if (shoot < 1.0) {
        vec2 pod = turn(0.59 + 0.035 * sin(time)) * (p - vec2(0.0, 0.014));
        float r = length(pod * vec2(1.58, 1.0));
        c += gold * 0.63 * exp2(-24.0 * length(p)) * (1.0 - shoot);
        float shell = r + 0.17 * pod.y;
        float seam = abs(pod.x + 0.004 * sin(90.0 * pod.y));
        float spark = 0.91 + 0.09 * sin(time * 2.4);
        vec3 seed = gold * (0.61 + 0.28 * sign(pod.x) + 0.10 * sin(78.0 * pod.y));
        seed += vec3(1.0, 0.73, 0.4) * (exp2(-440.0 * seam) + exp2(-420.0 * abs(shell - 0.034)));
        c = mix(c, spark * seed, (1.0 - smoothstep(0.035 - px, 0.035 + px, shell)) * (1.0 - shoot));
    }
    float shed = smoothstep(0.025, 0.47, autumn);
    if (p.y > 0.0) {
        if (day < 1.0) c += fireflies(p, time) * (1.0 - day) * smoothstep(0.0, 0.06, p.y);
        if (crown > 0.0 && p.y < 0.74) {
            float breeze = mix(0.67 * blossom, 1.0, shed) * crown;
            c = fall(c, p, time, shed, px, breeze);
            if (shed > 0.0) {
                c = fall(c, vec2(p.x + 0.52, p.y), time * 1.32, shed, px, shed * crown);
                c = fall(c, vec2(p.x - 0.14, p.y), time * 0.78, shed * 0.84, px, shed * crown);
            }
            if (p.y < 0.405 && abs(p.x) < 1.0 && blossom > 0.0 && shed < 1.0) {
                vec3 wings = butterfly(c, p, time, px, 0.0);
                wings = butterfly(wings, vec2(-p.x - 0.26, p.y * 1.27), time * 1.11, px, 1.82);
                c = mix(c, wings, blossom * (1.0 - shed));
            }
        }
    }
    float grain = fract(52.982 * fract(dot(pixel, vec2(0.06711, 0.005837)))) - 0.5;
    color = vec4((c + grain * 0.032) * ease(uSeed) * (1.0 - smoothstep(0.72, 1.0, autumn)), 1.0);
}
