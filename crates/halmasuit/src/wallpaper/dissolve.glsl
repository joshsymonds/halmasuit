#version 100
//_DEFINES_
#ifdef EXTERNAL
#extension GL_OES_EGL_image_external : require
#endif
precision highp float;
#ifdef EXTERNAL
uniform samplerExternalOES tex;
#else
uniform sampler2D tex;
#endif
uniform float alpha;
uniform float progress;
varying vec2 v_coords;
#ifdef DEBUG_FLAGS
uniform float tint;
#endif

// A continuous, stationary noise field keeps the edge from flickering as
// it travels. The same texel disappears only once, even when scrubbing.
float hash(vec2 p) {
    vec3 v = fract(p.xyx * vec3(.1031, .1030, .0973));
    v += dot(v, v.yzx + 33.33);
    return fract((v.x + v.y) * v.z);
}
float cloud(vec2 p) {
    vec2 i = floor(p), f = fract(p);
    f = f * f * (3.0 - 2.0 * f);
    return mix(mix(hash(i), hash(i + vec2(1, 0)), f.x),
               mix(hash(i + vec2(0, 1)), hash(i + vec2(1)), f.x), f.y);
}
void main() {
    vec2 uv = v_coords;
    vec3 rgb = texture2D(tex, uv).rgb;
    vec2 p = uv * vec2(12., 9.);
    float mist = .55 * cloud(p) + .30 * cloud(3.1*p) + .15 * cloud(9.3*p);
    // The dark surround opens first. Bright lettering lingers over the
    // moving wallpaper, then breaks up along the same soft contours.
    float light = max(max(rgb.r, rgb.g), rgb.b);
    float edge = .32 * uv.x + .36 * mist + .32 * light;
    float t = mix(-.14, 1.14, smoothstep(0., 1., progress));
    float coverage = smoothstep(t - .13, t + .13, edge);
    vec4 color = vec4(rgb, 1.) * (alpha * coverage);
#ifdef DEBUG_FLAGS
    color.rgb = mix(color.rgb, vec3(0., .2, 0.) * color.a, tint);
#endif
    gl_FragColor = color;
}
