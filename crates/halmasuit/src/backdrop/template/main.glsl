// Tideline | Halmasuit contributors | MIT OR Apache-2.0
uniform float uLight;

void mainImage(out vec4 color, in vec2 fragCoord) {
    // Coordinates span the whole desktop, including adjacent monitors.
    vec2 p = (fragCoord - 0.5 * iResolution.xy) / iResolution.y;
    float t = iTime * 0.45;
    float tide = 0.08 * sin(3.2 * p.x + t) + 0.04 * cos(5.0 * p.x - t);
    float y = p.y - tide + 0.12 - 0.16 * uLight;
    float glow = exp(-6.0 * abs(y));
    float ripple = 0.5 + 0.5 * cos(65.0 * y + t);
    vec3 sky = mix(vec3(0.03, 0.05, 0.16), vec3(0.28, 0.18, 0.48), glow);
    vec3 water = vec3(0.06, 0.52, 0.59) * glow * (0.45 + 0.55 * ripple);
    vec3 rgb = mix(water, sky, smoothstep(-0.004, 0.004, y));
    rgb += vec3(1.0, 0.72, 0.42) * exp(-80.0 * abs(y));
    color = vec4(rgb * uLight, 1.0);
}
