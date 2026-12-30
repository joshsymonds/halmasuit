#version 450

layout(location = 0) in vec2 qt_TexCoord0;
layout(location = 0) out vec4 fragColor;

// Main pass of the hexrain wallpaper. Two pre-passes feed it each frame
// (wired up by quickshell/Widgets/HexrainEffect.qml):
//   cellTex  — chrome_hexrain_cells.frag: per-cell data (2D stream
//              activations per edge, height differences to the neighbours,
//              each scale's orientation and pose, how far each neighbour
//              can reach into the cell), sampled with nearest filtering.
//   lightTex — chrome_hexrain_light.frag: the smooth sun field on a coarse
//              grid (three blocks), sampled bilinearly.
//
// The field is a layer of thin hexagonal scales floating over a glowing
// underlayer, seen through a perspective camera hung cameraDistance px
// above the centre of the virtual canvas, looking straight down. Each
// scale has its own height, tilt and flip rotation (cell pass); this pass
// casts a ray per pixel against the scale under it and, near edges, its
// neighbours, then shades the nearest hit: domed matte faces with grain,
// rounded rims, key light with the scales' drop shadows, front-sun light,
// and the underglow: streaming out over a scale wherever a neighbour
// floats high enough above it to leave an opening, the seam beside it
// glowing to match. Rays that miss every scale show the underglow through
// the gap.
layout(std140, binding = 0) uniform buf {
    mat4 qt_Matrix;
    float qt_Opacity;
#ifdef HS_CANVAS
    float scatterPitch;
#endif
#ifdef HS_SCALED
    float turnPitch;
#endif
    float hsStage;  // 0 black, 1 boot, 2 wall, 3 desktop
    float iTime;
    float intensity;
    float cellSize;
    vec3 iResolution;
    vec4 colorPrimary;
    vec4 colorSecondary;
    vec4 colorPrimaryContainer;
    vec4 colorTertiary;
    // modeAmount=0 = the flat 2D matrix-rain look (bar surfaces);
    // modeAmount=1 = the 3D scale field.
    float modeAmount;
    float domeStrength;    // 0..1 — multiplier on the underglow lip glow
    float seamGlow;        // 0..3 — underglow brightness (gaps, leak, rims)
    float seamBase;        // 0..1 — glow through a gap between level
                           //         neighbours, relative to a full step
    float heightAmount;    // 0..1 — brightness of underglow streaming out
                           //         over a scale through an opening
    float matteness;       // 0..1 — surface "light friction". Low =
                           //         streaming light reaches far across
                           //         a face; high = absorbed quickly.
    float hexBevel;        // 0..1 — width of the gap between scales (at
                           //         0.25 a sub-pixel hairline)
    // ── Scales ───────────────────────────────────────────────────
    float heightRange;     // px — scale heights span ±heightRange
    float tiltMax;         // rad — largest tilt a scale drifts to
    float slabThickness;   // px — scale thickness (edge-on during a flip)
    float domeHeight;      // px — how far each face bulges at its centre
    float cameraDistance;  // px — camera height above the canvas; larger
                           //      = flatter perspective
    float grainScale;      // 1/px — matte grain frequency (≤ 0.4)
    float grainStrength;   // 0..2 — grain relief
    float rimGlow;         // 0..3 — underglow caught by scale rims
    float keyLight;        // 0..2 — soft light from the upper left that
                           //         always shapes the scales (domes,
                           //         tilt, grain), suns or not
    float scaleShadow;     // 0..1 — shadows scales cast onto lower
                           //         neighbours (key light and suns)
    float occlusion;       // 0..1 — darkening of scales sitting low in the
                           //         height range
    // Front suns: localised spotlights (reach, colour and direction from
    // the light pass).
    float frontSunStrength;       // 0..N — brightness of each spotlight.
    // ── Palette flip wave ────────────────────────────────────────
    // A wave radiates from (flipOriginX, flipOriginY): each scale turns
    // over (cell pass) to show its underside in the staged Next palette
    // as the wave reaches it, the suns' colours switch as it reaches
    // them, and the 2D layer's palette blends. At idle, flipStartTime
    // sits far in the future (e.g. 1e9) so nothing has turned.
    vec4 colorPrimaryNext;
    vec4 colorSecondaryNext;
    vec4 colorPrimaryContainerNext;
    vec4 colorTertiaryNext;
    float flipOriginX;
    float flipOriginY;
    float flipStartTime;
    float flipPropDelay;
    float flipDuration;
    // xy = this window's top-left in the virtual canvas (multi-monitor
    // wallpaper). zw = this window's pixel size. For single-monitor
    // surfaces, xy = 0 and zw = iResolution.xy. The frag computes
    //   px = qt_TexCoord0 * windowGeom.zw + windowGeom.xy
    // so tiling, scales and suns all live in one shared space even when
    // split across outputs.
    vec4 windowGeom;
    // Pre-pass texture geometry (see the pass shaders for layouts).
    float gridCols;
    float gridRows;
    float gridMargin;
    float gridCellTexels;
    float lightCols;
    float lightRows;
    float lightTexelPx;
    vec4 backSun0; vec4 backSun1; vec4 backSun2; vec4 backSun3; vec4 fastBackSun;
} ubuf;

layout(binding = 1) uniform sampler2D cellTex;
layout(binding = 2) uniform sampler2D lightTex;
#ifdef HS_DESKTOP
#define HS_STAGE 3.0
#else
#define HS_STAGE ubuf.hsStage
#ifndef HS_SCATTER
layout(binding = 3) uniform sampler2D scatterTex;
#endif
#endif

const float PI3 = 1.04719755;        // π / 3
const float TWO_PI = 6.28318531;

// Key light: a soft fixed light from the upper left, about 45° up
// (unit vector toward the light; screen y runs down).
const vec3 KEY_DIR = vec3(-0.45113, -0.55138, 0.70175);

// Px over which a face fades into the seam glow at an edge where light
// pours out of the gap (scaled by that opening). The glow is what the
// gap shows, so there the face's edge and the gap meet at the same
// colour and the bright seam can't alias; level edges get no fade band,
// just the gap's antialiased hairline.
const float HALO_PX = 1.0;

float sdHexagon(vec2 p, float i) {
    const vec3 k = vec3(-0.866025404, 0.5, 0.577350269);
    p = abs(p);
    p -= 2.0 * min(dot(k.xy, p), 0.0) * k.xy;
    p -= vec2(clamp(p.x, -k.z * i, k.z * i), i);
    return length(p) * sign(p.y);
}

float hash(vec2 p) {
    p = fract(p * vec2(123.34, 456.21));
    p += dot(p, p + 45.32);
    return fract(p.x * p.y);
}

float noise(vec2 p) {
    vec2 f = fract(p);
    vec2 i_ = floor(p);
    f = f * f * (3.0 - 2.0 * f);
    return mix(
        mix(hash(i_ + vec2(0.0, 0.0)), hash(i_ + vec2(1.0, 0.0)), f.x),
        mix(hash(i_ + vec2(0.0, 1.0)), hash(i_ + vec2(1.0, 1.0)), f.x),
        f.y
    );
}

// Cell-pass texel j of the cell at lattice index `cell` (column, row).
vec4 cellTexel(vec2 cell, float j) {
    vec2 texel = vec2((cell.x + ubuf.gridMargin) * ubuf.gridCellTexels + j,
                      cell.y + ubuf.gridMargin);
    return texture(cellTex, (texel + 0.5)
                            / vec2(ubuf.gridCols * ubuf.gridCellTexels, ubuf.gridRows));
}

// The redundant alpha of the edge stream carries the half thickness.
float depthOf(vec2 cell) { return cellTexel(cell, 0.0).w; }

// Light-pass block b (0..2) at canvas position p.
vec4 lightAt(vec2 p, float b) {
    vec2 uv = clamp(p / ubuf.lightTexelPx,
                    vec2(0.5), vec2(ubuf.lightCols, ubuf.lightRows) - 0.5);
    return texture(lightTex, vec2((uv.x + b * ubuf.lightCols) / (ubuf.lightCols * 3.0),
                                  uv.y / ubuf.lightRows));
}

// Centre of the cell at lattice index `cell` (odd rows shifted half a pitch).
vec2 latticeCenter(vec2 cell, float pitchX, float pitchY) {
    return vec2(cell.x * pitchX + mod(cell.y, 2.0) * pitchX * 0.5, cell.y * pitchY);
}

// Lattice index of neighbour k (angle k·60°). Odd rows sit half a pitch
// right, so the column step of the four diagonal neighbours depends on
// the row's parity.
vec2 neighbourIdx(vec2 cell, int k) {
    float odd = mod(cell.y, 2.0);
    if (k == 0) return cell + vec2(1.0, 0.0);
    if (k == 1) return cell + vec2(odd, 1.0);
    if (k == 2) return cell + vec2(odd - 1.0, 1.0);
    if (k == 3) return cell + vec2(-1.0, 0.0);
    if (k == 4) return cell + vec2(odd - 1.0, -1.0);
    return cell + vec2(odd, -1.0);
}

// Largest projection of p onto the three hex edge normals: p is inside a
// hex of inradius a when this is below a.
float hexExtent(vec2 p) {
    return max(abs(p.x), max(abs(dot(p, vec2(0.5, 0.8660254))),
                             abs(dot(p, vec2(-0.5, 0.8660254)))));
}

// Exact fraction of a unit pixel on the inner side of a straight edge
// whose unit normal is n, with the pixel centre `t` px inside it (box
// filter): linear across the middle, quadratic where the pixel's
// corners cross.
float edgeCoverage(float t, vec2 n) {
    float a = max(abs(n.x), abs(n.y));
    float b = min(abs(n.x), abs(n.y));
    float reach = 0.5 * (a + b);
    if (t >= reach) return 1.0;
    if (t <= -reach) return 0.0;
    if (abs(t) <= 0.5 * (a - b)) return 0.5 + t / a;
    float s = reach - abs(t);
    float corner = s * s / (2.0 * a * b);
    return t > 0.0 ? 1.0 - corner : corner;
}

// How much of the unit pixel centred at local point p a hex face of
// inradius a covers, judged against its nearest edge.
float hexCoverage(vec2 p, float a) {
    float e0 = abs(p.x);
    float e1 = abs(dot(p, vec2(0.5, 0.8660254)));
    float e2 = abs(dot(p, vec2(-0.5, 0.8660254)));
    float extent = max(e0, max(e1, e2));
    vec2 normal = (e0 >= e1 && e0 >= e2) ? vec2(1.0, 0.0) : vec2(0.5, 0.8660254);
#ifdef HS_SCALED
    return edgeCoverage((a - extent) / max(1.0, ubuf.turnPitch), normal);
#else
    return edgeCoverage(a - extent, normal);
#endif
}

vec3 rotate(vec4 q, vec3 v) {
    return v + 2.0 * cross(q.xyz, cross(q.xyz, v) + q.w * v);
}

// Matte grain: value-noise relief, one octave so its finest detail
// stays above a pixel (grainScale is capped below Nyquist) and it doesn't
// shimmer as the scales move.
float grainRelief(vec2 u) {
    return noise(u);
}

// Nearest scale hit along the current ray. Kept small (the shading
// passes fetch the scale's orientation and pose again): the ray test
// holds several of these at once.
struct Hit {
    float t;        // ray distance (1e30 = none)
    vec2 cell;      // lattice index
    vec3 p;         // hit point, scale-local
    float face;     // 0 = top/bottom, 1..3 = side pair k-1
    float side;     // +1 = top / +n side, -1 = bottom / -n side
};

// Ray (ro, rd) against the scale of `cell`: a hexagonal slab of inradius
// `apothem` and half-thickness `halfT` (edges facing the six neighbour
// directions), centred on its cell lifted by its height and oriented by
// its quaternion. A scale at rest — either way up, before or after its
// half-turn — is tested by the face toward the camera alone: its tilted
// rim would show only as sub-pixel slivers. A turning scale is
// tested as the full slab (slab method over the z pair and three edge
// pairs), so its rim shows as it goes edge-on. Keeps the two nearest
// hits in `best` and `next`.
void testScale(vec2 cell, vec3 ro, vec3 rd, float pitchX, float pitchY,
               float apothem, inout Hit best, inout Hit next) {
    float halfT = depthOf(cell);
    vec4 q = cellTexel(cell, 8.0);
    vec4 pose = cellTexel(cell, 9.0);
    vec4 qInv = vec4(-q.xyz, q.w);
    vec3 o = rotate(qInv, ro - vec3(latticeCenter(cell, pitchX, pitchY), pose.x));
    vec3 d = rotate(qInv, rd);
    float dz = abs(d.z) > 1e-6 ? d.z : (d.z < 0.0 ? -1e-6 : 1e-6);

    float t;
    float face = 0.0;
    float side = d.z < 0.0 ? 1.0 : -1.0;
    {
        float z0 = (-halfT - o.z) / dz;
        float z1 = (halfT - o.z) / dz;
        t = min(z0, z1);
        float tFar = max(z0, z1);
        for (int k = 0; k < 3; k++) {
            float ang = float(k) * PI3;
            vec2 n = vec2(cos(ang), sin(ang));
            float dn = dot(d.xy, n);
            dn = abs(dn) > 1e-6 ? dn : (dn < 0.0 ? -1e-6 : 1e-6);
            float on = dot(o.xy, n);
            float t0 = (-apothem - on) / dn;
            float t1 = (apothem - on) / dn;
            float tn = min(t0, t1);
            if (tn > t) {
                t = tn;
                face = float(k + 1);
                side = dn < 0.0 ? 1.0 : -1.0;
            }
            tFar = min(tFar, max(t0, t1));
        }
        if (!(t <= tFar && t > 0.0))
            return;
    }
    Hit hit = Hit(t, cell, o + d * t, face, side);
    if (t < best.t) {
        next = best;
        best = hit;
    } else if (t < next.t) {
        next = hit;
    }
}

// Strength of the light streaming out through an opening of `opening` px
// between one scale's top and a neighbour's bottom (0 when closed).
float openingLight(float opening, float halfT) {
    return smoothstep(0.0, 2.0 * halfT + 2.0, opening);
}

// A scale's neighbour height differences (cell pass): neighbour k's
// height minus the scale's own, in px, k = 0..3 in d03 and 4, 5 in d45.
// Fetched once per scale and handed to everything that reads them.
void cellDeltas(vec2 cell, out vec4 d03, out vec4 d45) {
    d03 = cellTexel(cell, 6.0);
    d45 = cellTexel(cell, 7.0);
}

float deltaAt(vec4 d03, vec4 d45, float k) {
    return k < 0.5 ? d03.x : k < 1.5 ? d03.y : k < 2.5 ? d03.z
         : k < 3.5 ? d03.w : k < 4.5 ? d45.x : d45.y;
}

// A light direction (unit, toward the light) raised to at least ~24° up:
// a lower light would throw shadows past the neighbour ring.
vec3 shadowLight(vec3 toLight) {
    return toLight.z < 0.4 ? normalize(vec3(toLight.xy, 0.0)) * 0.9165 + vec3(0.0, 0.0, 0.4) : toLight;
}

// How much the neighbours of scale `cell` (centred at `center`) block the
// key light (x) and, when `withFront`, the front light along frontDir (y)
// at `point` on it (0..1 each). Only the neighbours lying toward a light
// can cast onto it. A neighbour that floats clear of this scale leaves an
// opening the underglow pours out of, brightening this scale along that
// edge, so its shadow gives way to that light as the opening widens: at
// any edge it's light from below or a shadow, never both.
// Each scale is treated as a flat hex at its top, so a neighbour's shadow
// is its hex shifted along the light by the height difference to the
// point (the neighbour deltas plus the point's own offset from this
// scale's top, `selfTop`); the test checks the point against it, with a
// penumbra that widens with the height difference. While a flip runs, a
// turning neighbour's footprint narrows across its flip axis, so its
// shadow thins to nothing edge-on.
vec2 heightShadows(vec3 point, vec3 frontDir, bool withFront, vec2 cell, vec2 center,
                   vec4 d03, vec4 d45, float selfTop, bool turning, float pitchX,
                   float apothem, float halfT) {
    vec3 key = shadowLight(KEY_DIR);
    vec3 front = shadowLight(frontDir);
    vec2 shadow = vec2(0.0);
    for (int k = 0; k < 6; k++) {
        float ang = float(k) * PI3;
        vec2 dir = vec2(cos(ang), sin(ang));
        bool keyFaces = dot(dir, key.xy) > 0.05;
        bool frontFaces = withFront && dot(dir, front.xy) > 0.05;
        if (!keyFaces && !frontFaces) continue;
        float delta = deltaAt(d03, d45, float(k));
        float otherHalf = depthOf(neighbourIdx(cell, k));
        float open = openingLight(delta - halfT - otherHalf, halfT);
        if (open >= 1.0) continue;
        // Height difference only: the dome is shading curvature, and a
        // scale's rim (what shades its neighbour) sits at its flat top.
        float rise = delta + selfTop + otherHalf - halfT - point.z;
        if (rise <= 0.5) continue;
        // The neighbour's footprint frame: along / across its flip axis,
        // squashed across it as it turns.
        vec2 axis = vec2(1.0, 0.0);
        float squash = 1.0;
        if (turning) {
            vec4 pose = cellTexel(neighbourIdx(cell, k), 9.0);
            axis = pose.zw;
            squash = 1.0 / max(abs(cos(pose.y)) + abs(sin(pose.y)) * otherHalf / apothem, 0.05);
        }
        vec2 across = vec2(-axis.y, axis.x);
        vec2 rel = point.xy - center - dir * pitchX;
        float penumbra = 0.6 + rise * 0.12;
        if (keyFaces) {
            vec2 q = rel + key.xy * (rise / key.z);
            q = axis * dot(q, axis) + across * (dot(q, across) * squash);
            shadow.x = max(shadow.x, smoothstep(-penumbra, penumbra, apothem - hexExtent(q)) * (1.0 - open));
        }
        if (frontFaces) {
            vec2 q = rel + front.xy * (rise / front.z);
            q = axis * dot(q, axis) + across * (dot(q, across) * squash);
            shadow.y = max(shadow.y, smoothstep(-penumbra, penumbra, apothem - hexExtent(q)) * (1.0 - open));
        }
    }
    return shadow;
}

// How open the gap beside local point p of scale `cell` is (0..1, see
// openingLight), from the two edges nearest p. Toward the corner between
// them the more open edge carries through, fading over 2 px: light from
// an open gap spills into the junction and a dim seam begins past it,
// rather than the dim seam eating into the end of the lit one.
float edgeOpening(vec2 cell, vec4 d03, vec4 d45, vec2 p, float halfT) {
    float d0 = -1e9, d1 = -1e9;
    float k0 = 0.0, k1 = 0.0;
    for (int k = 0; k < 6; k++) {
        float ang = float(k) * PI3;
        float d = dot(p, vec2(cos(ang), sin(ang)));
        if (d > d0) {
            d1 = d0; k1 = k0;
            d0 = d; k0 = float(k);
        } else if (d > d1) {
            d1 = d; k1 = float(k);
        }
    }
    float open0 = openingLight(abs(deltaAt(d03, d45, k0)) - halfT - depthOf(neighbourIdx(cell, int(k0))), halfT);
    float open1 = openingLight(abs(deltaAt(d03, d45, k1)) - halfT - depthOf(neighbourIdx(cell, int(k1))), halfT);
    return max(open0, open1 * (1.0 - smoothstep(0.0, 2.0, d0 - d1)));
}

// The glowing underlayer seen through a gap `opening` open (edgeOpening). It lies below every scale (heightRange + 6 px under the canvas
// plane), so parallax shifts it like real depth. How much of it escapes
// follows the gap: a little always (seamBase), and fully where one scale
// floats clear of the other and the light streams out — the same opening
// that lights the lower scale's face, so a bright seam always comes with
// light on the scale beside it (and no shadow from that neighbour there;
// see heightShadows).
vec3 underlayer(vec3 ro, vec3 rd, float opening) {
    float z = -(ubuf.heightRange + 1.2 * ubuf.cellSize);
    vec3 point = ro + rd * ((z - ro.z) / rd.z);
    float escape = mix(ubuf.seamBase, 1.0, opening);
    return lightAt(point.xy, 0.0).rgb * ubuf.seamGlow * escape;
}

#ifdef HS_CANVAS
const vec3 unlockGold = vec3(1.0, 0.70, 0.32);
#endif

// The next surface lights the bevel before it faces the camera.
vec3 risingSun(vec3 back, vec3 front) {
    if (HS_STAGE < 1.0) return vec3(0.18,0.64,1.0);
#ifdef HS_CANVAS
    if (HS_STAGE < 2.0) return unlockGold;
#else
    if (HS_STAGE < 2.0) return vec3(1.0);
#endif
    float strength = max(back.r,max(back.g,back.b));
    vec3 tint = back / max(0.001,strength);
    return mix(front, tint, smoothstep(0.06,0.45,strength));
}

// Rear lights are placed in the same virtual canvas used by the light pass.
float radius() { return max(ubuf.iResolution.x,ubuf.iResolution.y); }
vec4 emitter(int k) {
    if(k==0) return ubuf.backSun0;
    if(k==1) return ubuf.backSun1;
    if(k==2) return ubuf.backSun2;
    if(k==3) return ubuf.backSun3;
    return ubuf.fastBackSun;
}
float flux(vec2 p, int k) {
    vec4 lamp=emitter(k);
    vec2 r=(lamp.xy-p)/(radius()*(k==4?0.25:0.275));
    return lamp.z*exp(-dot(r,r))*(k==4?1.12:1.0);
}
vec3 lampAt(int k) { return vec3(emitter(k).xy,-0.34*radius()); }
vec3 incident(vec2 px) {
    vec3 back=lightAt(px,0.0).rgb;
    vec3 hue=risingSun(back,lightAt(px,1.0).rgb);
    return hue * sqrt(max(back.r,max(back.g,back.b)));
}
vec2 nearestTile(vec2 p, float dx, float dy, out vec2 local) {
    float row=floor(p.y/dy);
    vec2 a=vec2(floor(p.x/dx-0.5*mod(row,2.0)+0.5),row);
    vec2 b=vec2(floor(p.x/dx-0.5*mod(row+1.0,2.0)+0.5),row+1.0);
    vec2 u=p-latticeCenter(a,dx,dy), v=p-latticeCenter(b,dx,dy);
    bool nearerA = dot(u,u) < dot(v,v);
    local = nearerA ? u : v;
    return nearerA ? a : b;
}
// The eye and light rays cross the tile plane at the same point.
struct Slab {
    vec4 inverseQ;
    vec4 origin;
    vec4 extent;
};

Slab slabAt(vec2 c, vec2 local, float height, float a) {
    vec4 q = cellTexel(c, 8.0);
    q.xyz = -q.xyz;
    vec3 p = rotate(q, vec3(local, -height));
    vec4 u = p.xyzz;
    u.yz = 0.8660254 * p.y + vec2(0.5, -0.5) * p.x;
    return Slab(q, u, vec4(a, a, a, depthOf(c)));
}

Slab neighbourSlab(vec2 c, vec2 p, float dx, float dy, float a) {
    return slabAt(c, p - latticeCenter(c, dx, dy), cellTexel(c, 9.0).x, a);
}

float transmission(Slab slab, vec3 ray, float z) {
    vec3 d = rotate(slab.inverseQ, ray);
    vec4 u = slab.origin;
    vec4 h = slab.extent;
    vec4 v=vec4(d.xyzz);
    v.yz=0.8660254*d.y+vec2(0.5,-0.5)*d.x;
    vec4 inv=1.0/mix(v,vec4(1e-6),lessThan(abs(v),vec4(1e-6)));
    vec4 lo=(-h-u)*inv, hi=(h-u)*inv;
    vec4 left=min(lo,hi),right=max(lo,hi);
    float enter=max(max(left.x,left.y),max(left.z,left.w));
    float leave=min(min(right.x,right.y),min(right.z,right.w));
    // Projected penumbra grows as the ray travels away from the occluder.
    float margin = min(z,leave)-enter;
    float softness = 0.65 + 0.014*max(0.0,z-enter);
    return 1.0-smoothstep(-softness,softness,margin);
}
// Direct, forward light only. The line of sight through the gap must
// intersect a luminous part of a rear sun. The camera is at positive Z.
vec3 throughLight(vec2 px,vec3 ro,vec3 rd) {
    float depth=lampAt(0).z;
    vec2 onPlane=ro.xy+rd.xy*((depth-ro.z)/rd.z);
    float core=0.0;
    for(int k=0;k<5;k++) {
        vec4 source=emitter(k);
        vec2 offset=(onPlane-source.xy)/(0.061*radius());
        float r2=dot(offset,offset);
        core+=source.z*(0.89*exp(-r2)+0.11*exp(-r2*0.32));
    }
    vec3 hue=risingSun(lightAt(onPlane,0.0).rgb,lightAt(px,1.0).rgb);
    return mix(hue,vec3(1),0.20*smoothstep(0.45,1.0,core))*core;
}
#ifdef HS_SCATTER
// Soft optical halo from nearby visible openings. Every tap follows a
// camera ray to the back plane. No projection along the tile faces.
float cameraGap(vec2 p,vec3 ro,float dx,float dy,float a){
    vec2 local;
    vec2 c = nearestTile(p, dx, dy, local);
    vec4 pose = cellTexel(c, 9.0);
    float gate=smoothstep(0.13,0.98,sin(pose.y));
    if(gate<=0.0)return 0.0;
    vec3 ray=vec3((ro.xy-p)/ro.z,1.0);
    float vis = transmission(slabAt(c, local, pose.x, a), ray, 50.0);
    if(vis<=0.0)return 0.0;
    for(int j=0;j<6;j++){
        vec2 n=vec2(cos(float(j)*PI3),sin(float(j)*PI3));
        if (dot(local,n) > a-18.0)
            vis *= transmission(neighbourSlab(neighbourIdx(c,j), p, dx, dy, a), ray, 50.0);
    }
    return gate*vis;
}
vec3 haloLight(vec2 px,vec3 ro,vec3 rd,float dx,float dy,float a){
    vec3 radiance=throughLight(px,ro,rd);
    if(max(radiance.r,max(radiance.g,radiance.b))<0.009)return vec3(0);
    float openSum=0.0;
#ifdef HS_ANDROID
    // Only reject a closed tile if the whole spiral fits inside it.
    vec2 local;
    vec2 cell = nearestTile(px, dx, dy, local);
    if (hexExtent(local) + 19.0 < 0.5 * dx && sin(cellTexel(cell, 9.0).y) <= 0.13)
        return vec3(0);
#endif
#if defined(HS_CANVAS) || defined(HS_ANDROID)
    // A 2x3 block covers the 48-point spiral. Keep the interleave
    // fixed in canvas space so the bilinear resolve is stable in time.
    vec2 grid = mod(floor(gl_FragCoord.xy), vec2(2.0, 3.0));
    float phase = grid.x + 2.0 * grid.y;
    const int taps = 8;
    for(int j=0;j<taps;j++){
        float sampleIndex = 6.0 * float(j) + phase;
        float angle=sampleIndex*2.39996323;
        vec2 tap=px+vec2(cos(angle),sin(angle))*(0.65+sampleIndex*0.39);
        openSum+=cameraGap(tap,ro,dx,dy,a);
    }
    return radiance*(0.88/float(taps))*openSum;
#else
    for(int j=0;j<48;j++){
        float angle=float(j)*2.39996323;
        vec2 tap=px+vec2(cos(angle),sin(angle))*(0.65+float(j)*0.39);
        openSum+=cameraGap(tap,ro,dx,dy,a);
    }
    return radiance*(0.88/48.0)*openSum;
#endif
}

float slitVisibility(Slab slab, vec3 lightRay, vec3 eyeRay) {
    return min(transmission(slab, lightRay, 48.0), transmission(slab, eyeRay, 48.0));
}

// A ray from the light to a sample in the air crosses the tile plane at p.
// Require the gap to be visible to the viewer as well as to the sun.
float slit(vec2 p,vec3 sun,vec3 ro,float dx,float dy,float a) {
    vec2 local;
    vec2 c = nearestTile(p, dx, dy, local);
    vec4 pose = cellTexel(c, 9.0);
    float tilt=sin(pose.y);
    if(tilt<=0.35)return 0.0;
    vec3 lightRay=vec3((sun.xy-p)/sun.z,1);
    vec3 eyeRay=vec3((ro.xy-p)/ro.z,1);
    float vis = slitVisibility(slabAt(c, local, pose.x, a), lightRay, eyeRay);
    if(vis<=0.0)return 0.0;
    for(int j=0;j<6;j++){
        vec2 n=vec2(cos(float(j)*PI3),sin(float(j)*PI3));
        if(dot(local,n)>a-21.0){
            vec2 h=neighbourIdx(c,j);
            vis *= slitVisibility(neighbourSlab(h, p, dx, dy, a), lightRay, eyeRay);
        }
    }
    return smoothstep(0.35,0.97,tilt)*vis;
}

// Only shafts need a surface hit. Bloom has its own camera rays.
const float COLUMN_RADIUS = 300.0;
const float MIN_EMISSION = 0.025;

vec2 projectedSun(vec3 sun, vec3 ro) {
    return ro.xy + (sun.xy - ro.xy) * (ro.z / (ro.z - sun.z));
}

bool needsSurface(vec2 px, vec3 ro) {
    for (int k = 0; k < 5; k++) {
        if (emitter(k).z < MIN_EMISSION) continue;
        if (length(px - projectedSun(lampAt(k), ro)) <= COLUMN_RADIUS) return true;
    }
    return false;
}

// Integrate the forward lobe between the visible surface and the camera.
// In perspective the sample's shadow lookup travels from the pixel toward
// the projected sun. The shaft broadens as it comes out of the aperture.
vec3 columnLight(vec2 px, vec3 ro, vec3 rd, float surface,float dx,float dy,float a){
    vec3 outLight=vec3(0);
    for(int k=0;k<5;k++){
        vec4 e=emitter(k);
        if (e.z<MIN_EMISSION)continue;
        vec3 sun=lampAt(k);
        vec2 centre=projectedSun(sun, ro);
        vec2 radial=px-centre;
        float dist=length(radial);
        if(dist>COLUMN_RADIUS)continue;
        float sum=0.0;
        float offset=fract(52.982*fract(dot(px,vec2(0.06711056,0.00583715))));
#if defined(HS_CANVAS) || defined(HS_ANDROID)
        const int N=8;
#else
        const int N=48;
#endif
        for(int j=0;j<N;j++){
            float f=(float(j)+0.30+0.40*offset)/float(N);
            float z=max(surface,0.0)+f*(900.0+f*700.0);
            float q=(1.0-z/ro.z)/(1.0-z/sun.z);
            vec2 p=centre+radial*q;
            float angle=dist*q/(-sun.z);
            if(angle>0.101)continue;
            float gate=1.0-smoothstep(0.044,0.101,angle);
            float visible=slit(p,sun,ro,dx,dy,a);
            sum+=visible*gate*(0.52+0.48*smoothstep(0.0,0.26,f))*(1.0-smoothstep(0.06,1.0,f));
        }
#ifdef HS_ANDROID
        if (sum == 0.0) continue;
#endif
        vec3 col=risingSun(lightAt(sun.xy,0.0).rgb,lightAt(centre,1.0).rgb);
        outLight+=mix(col,vec3(1.0),0.15)*e.z*sum*(2.42/float(N))*(1.0-smoothstep(200.0,COLUMN_RADIUS,dist));
    }
    return outLight/(1.0+0.72*max(outLight.r,max(outLight.g,outLight.b)));
}

#endif
// Shade a scale hit.
vec3 shadeScale(Hit hit, vec3 ro, vec3 rd, float i, float pitchX, float pitchY,
                float apothem, float halfT) {
    vec4 d03, d45;
    cellDeltas(hit.cell, d03, d45);
    // Fetched after the deltas: NVIDIA's compiler schedules the reverse
    // order into a ~20% slower pass.
    vec4 q = cellTexel(hit.cell, 8.0);      // orientation (scale-local → world)
    vec4 pose = cellTexel(hit.cell, 9.0);   // height, flip angle, flip axis
    bool turning = fract(HS_STAGE) > 0.0;
    vec3 world = ro + rd * hit.t;
    vec4 lightA = lightAt(world.xy, 0.0);   // underglow, front reach
    vec4 lightB = lightAt(world.xy, 1.0);   // front colour, front darkness
    vec3 frontDir = lightAt(world.xy, 2.0).xyz;
    vec3 underglow = lightA.rgb;

    // Face coordinates. The underside is the top mirrored across the
    // flip axis, so after a half-turn it lands exactly where the top
    // was: committing the palette after a flip changes nothing on screen.
    vec2 flipAxis = pose.zw;
    vec2 faceXY = hit.side > 0.0 ? hit.p.xy
                                 : 2.0 * dot(hit.p.xy, flipAxis) * flipAxis - hit.p.xy;

    vec3 normal;
    vec3 tint;
    float albedo = 1.0;
    float leak = 0.0;
    float lit = 0.0;      // how much light streams in here, 0..1
    float depthShade = 1.0;
    if (hit.face < 0.5) {
        // Domed face: z = ±(halfT + domeHeight·(1 − r²/apothem²)).
        vec3 nl = vec3(2.0 * ubuf.domeHeight * hit.p.xy / (apothem * apothem), hit.side);

        // Matte grain in face coordinates, seeded per scale: a fine, soft
        // relief that tilts the normal so grazing light picks out the
        // finish, with only a faint albedo variation following it.
        if (ubuf.grainStrength > 0.0) {
            vec2 u = faceXY * min(ubuf.grainScale, 0.4) + hit.cell * 17.31;
            float e = 0.35;
            float g0 = grainRelief(u);
            vec2 grad = vec2(grainRelief(u + vec2(e, 0.0)) - g0,
                             grainRelief(u + vec2(0.0, e)) - g0) / e;
            nl.xy -= grad * ubuf.grainStrength * min(ubuf.grainScale, 0.4) * 0.8 * hit.side;
            albedo = 1.0 + (g0 - 0.5) * 0.25 * min(ubuf.grainStrength, 2.0);
        }
        normal = rotate(q, normalize(nl));
        tint = hit.side > 0.0 ? ubuf.colorPrimaryContainer.rgb
                              : ubuf.colorPrimaryContainerNext.rgb;

        // Underglow at each edge, by the opening to that neighbour: the
        // gap between its bottom and this face's top (both slabs are
        // 2·halfT thick). An open window lets light rising through the
        // gap stream out over this face — brighter and further the wider
        // it is, fading over the matte. A neighbour that doesn't clear
        // this face (or a level or lower one) lets none through, so that
        // edge stays unlit; actual shadows come only from the key light.
        // Where this scale is the one floating clear, the same light
        // catches its overhanging lip instead, fading within a few px, so
        // light shows on both sides of an opening.
        float reachScale = mix(1.6, 0.35, ubuf.matteness);
        float stream = 0.0;
        float lip = 0.0;
        for (int k = 0; k < 6; k++) {
            float delta = deltaAt(d03, d45, float(k));
            // Light transmitted through the rim reaches the inset below the face.
            // Each opaque cap is still only half the original slab deep.
            float clearance = ubuf.slabThickness;
            float ang = float(k) * PI3;
            float distIn = max(0.0, apothem - dot(faceXY, vec2(cos(ang), sin(ang))));
            if (delta - clearance > 0.0)
                stream += openingLight(delta - clearance, 0.5 * clearance)
                        * exp(-distIn / ((2.0 + (delta - clearance) * 1.5) * reachScale));
            else if (-delta - clearance > 0.0)
                lip += openingLight(-delta - clearance, 0.5 * clearance) * exp(-distIn / 2.5);
        }
        leak = clamp((stream + lip * 0.6) * ubuf.heightAmount, 0.0, 1.0) * ubuf.domeStrength;
        lit = clamp((stream + lip) * 2.0, 0.0, 1.0);
        // Depth: less light overall the lower the scale sits in its
        // height range.
        float lowness = clamp(0.5 - pose.x / max(ubuf.heightRange, 0.001) * 0.5, 0.0, 1.0);
        depthShade = 1.0 - ubuf.occlusion * 0.45 * lowness;

    } else {
        // Rim: the edge face, rounded toward the top and bottom so it
        // catches light along its length.
        float ang = (hit.face - 1.0) * PI3;
        vec3 nl = vec3(vec2(cos(ang), sin(ang)) * hit.side, hit.p.z / halfT * 0.8);
        normal = rotate(q, normalize(nl));
        tint = mix(ubuf.colorPrimaryContainer.rgb, ubuf.colorPrimaryContainerNext.rgb, 0.5) * 0.8;
    }

    // Front suns: matte (wrapped Lambert) light from the dominant front
    // direction, gated by reach, and shadowed by the scales standing
    // toward the suns — so the shadows swing round beneath each sun as it
    // drifts. Light from below fills them in like the key light's. The
    // light itself stays modest (0.5×) so it never drowns the underglow;
    // the shadows are what show where a sun is.
    float lambert = max(0.0, (dot(normal, frontDir) + 0.1) / 1.1);
    float sunLight = ubuf.frontSunStrength * 0.5 * lightA.a * lambert
                   * max(lightB.r, max(lightB.g, lightB.b));
    // Key light (x) and front (y) shadows; see the key light below.
    vec2 shadows = ubuf.scaleShadow * (1.0 - lit)
                 * heightShadows(world, frontDir, sunLight > 0.01, hit.cell,
                                 latticeCenter(hit.cell, pitchX, pitchY), d03, d45,
                                 pose.x + halfT, turning, pitchX, apothem, halfT);

    float sunShadow = shadows.y;
    float seed = hash(hit.cell + vec2(58.9, 6.43));

    // Pigment in the base coat varies from tile to tile. No brushing direction.
    float bias = hash(hit.cell + vec2(171.1, 22.07)) - 0.5;
    float heightMix = clamp(0.5 + 0.5*pose.x/max(ubuf.heightRange, 0.001),0.0,1.0);
    vec3 faceN = rotate(q,vec3(0,0,hit.side));
    float slope = dot(faceN.xy,frontDir.xy);
    float catchLight = smoothstep(0.17, 0.86, 0.60*seed + 0.14 +
                        0.20*heightMix + 0.29*bias + 0.71*slope);
    float absorb = mix(0.20,1.08,catchLight);
    float diff = max(0.0,dot(normal,frontDir));
    float occluded = (1.0 - 0.82*sunShadow) * (1.0-lightB.a);
    float reach = lightA.a*occluded;

    // A broad, lightly tinted reflection rolls across the curved clear coat.
    vec3 halfV = normalize(frontDir-rd);
    float nh = clamp(dot(normal,halfV),0.0,1.0);
    float nv = clamp(dot(normal,-rd),0.0,1.0);
    float rim = 1.0 - smoothstep(0.0,4.5,apothem-hexExtent(hit.p.xy));
    float sheen = exp2((nh-1.0) * 13.8);
    float nap = (1.0-nv)*(1.0-nv) + rim*0.12;
    float base = (0.30+0.70*diff)*absorb;
    float coat = 0.48*sheen*(0.24+0.76*absorb) + 0.36*nap*(0.25+0.75*diff);
    float lightOnTile = reach * (0.69*base+coat) * ubuf.frontSunStrength;
    float darkUnderStar = 1.0-0.43*lightA.a*(1.0-catchLight);
    // Fine, low contrast metallic flake fixed to each face, fading at grazing angles.
    vec2 micro = faceXY*0.40+hit.cell*9.31;
    float tooth = (grainRelief(micro)-0.5)*0.14*smoothstep(0.45,0.95,nv);
    float finish = (0.89+0.19*seed+0.19*bias) * (1.0+0.13*tooth+0.12*nap);
    float pearl = reach*(0.09+0.22*sheen+0.24*nap);
    vec3 sky=mix(lightB.rgb,vec3(0.96,0.98,1.0),clamp(pearl,0.0,0.5));
    vec3 front=sky * lightOnTile;
    // Key light: so every scale's dome, tilt and grain read even outside
    // the suns' reach. Taller neighbours shadow it — except where light
    // from below streams in, which fills the shadow back in: a shadow
    // never reaches a lit edge.
    float keyLambert = max(0.0, (dot(normal, KEY_DIR) + 0.1) / 1.1);
    float shadow = shadows.x;

    // Body: the matte tint under ambient + key light, plus front light,
    // all modulated by grain, depth and shadow, then eaten by front-
    // negative suns. Underglow arrives as the lip leak on faces and along
    // rims facing sideways or down.
    vec3 body = (tint * finish * darkUnderStar * (0.65 * (1.0 - 0.35 * shadow) + ubuf.keyLight * 1.6 * keyLambert * (1.0 - shadow))
                 + front * (1.0+0.21*tooth) * (1.0 - 0.3*shadow))
              * albedo * depthShade * (1.0 - lightB.a);
    // A turned-up underside carries the glow it spent its life facing,
    // in the new palette: full as it comes into view edge-on, fading as
    // the scale settles face-up (sin of its turn: 1 at 90°, 0 at 180°).
    float afterglow = hit.face < 0.5 && hit.side < 0.0 ? sin(pose.y) : 0.0;
    vec3 glow = underglow * (1.0 - 0.20*lightA.a) * ubuf.seamGlow
              * (leak + afterglow
                 + ubuf.rimGlow * (1.0 - abs(normal.z)) * (hit.face < 0.5 ? 0.0 : 1.0)
                 + max(-normal.z, 0.0) * ubuf.rimGlow);
    vec3 color = body + glow;
    if (hit.face < 0.5) {
        float halo = 1.0 - smoothstep(0.0, HALO_PX, apothem - hexExtent(hit.p.xy));
        float pour = halo > 0.0 ? edgeOpening(hit.cell, d03, d45, faceXY, halfT) : 0.0;
        if (pour > 0.0)
            color = mix(color, underlayer(ro, rd, pour), pour * halo);
    }
    // The ray hit chooses the material. Do not tint the projected
    // lattice cell: a neighbouring tile may be crossing this pixel.
    if (HS_STAGE < 3.0) {
        float opening = max(0.0, sin(pose.y));
        vec3 ice = risingSun(underglow,lightB.rgb);
        vec3 glint=vec3(0);
        if(opening>0.04 && (hit.face>0.5 || rim>0.0)){
            float highlight=0.0;
            for(int k=0;k<5;k++){
                float w=flux(world.xy,k);
                if(w<0.025)continue;
                vec3 l=normalize(lampAt(k)-world);
                float focus=max(0.0,dot(normal,normalize(l-rd)));
                float nl=max(0.0,dot(normal,l));
                if(nl<=0.0)continue;
                // Neighbouring slabs can shadow the polished lip too.
                vec3 ray=l/l.z;
                vec2 origin=world.xy-world.z*ray.xy;
                float vis=1.0;
                for(int j=0;j<6;j++) {
                    vec2 other=neighbourIdx(hit.cell,j);
                    vis *= transmission(neighbourSlab(other, origin, pitchX, pitchY, apothem), ray, world.z);
                    if (vis <= 0.0) break;
                }
                highlight+=w*vis*(0.34*nl+pow(focus,15.0)*smoothstep(0.0,0.22,nl));
            }
            glint=incident(world.xy)*highlight*smoothstep(0.04,0.82,opening);
        }
        if (hit.face > 0.5) {
            // A solid, narrow metal rim silhouetted against the backlight.
            float lip = smoothstep(0.56, 1.0, abs(hit.p.z) / halfT);
            vec3 resting = HS_STAGE < 1.0 ? vec3(0.0) :
                (HS_STAGE < 2.0 ? vec3(0.015, 0.03, 0.065) : color);
            if (pose.y > 1.57)
                resting = HS_STAGE < 1.0 ? vec3(0.) : vec3(0.04 + 0.05 * lip);
            float bevel = 1.0 - smoothstep(0.0, 1.35, halfT - abs(hit.p.z));
            float roll = 0.5 + 0.5 * dot(normal, normalize(vec3(-0.3,-0.8,0.52)));
            vec3 metal = mix(vec3(0.019,0.027,0.048),vec3(0.17,0.24,0.35),roll * roll);
            float edgeBand = exp2(-0.78*abs(halfT-abs(hit.p.z)));
            metal = mix(metal,vec3(dot(metal,vec3(0.26,0.60,0.14))),HS_STAGE>=1.0 && HS_STAGE<2.0?1.0:0.0);
            vec3 reflection = ice*bevel*(0.075+0.15*roll)
                            + glint*(0.12+0.70*edgeBand);
#ifdef HS_CANVAS
            // Catch the gold light only as the bevel passes edge-on.
            if (HS_STAGE > 1.0 && HS_STAGE < 2.0)
                reflection += ice * smoothstep(0.76, 1.0, opening)
                            * (0.12 + 0.82 * bevel) * (0.55 + 0.45 * roll);
#endif
            return mix(resting, metal + reflection, opening);
        }
        if (hit.side < 0.0) {
            if (HS_STAGE < 1.0) return opening*(ice*0.025 + glint*rim*0.50);
            float key = max(0.0, dot(normal, normalize(vec3(-0.45, -0.84, 0.32))));
            float raised = clamp(0.5 + pose.x / max(2.0 * ubuf.heightRange, 0.001), 0.0, 1.0);
            float edge = 1.0 - smoothstep(0.0, 2.0, apothem - hexExtent(hit.p.xy));
            float wash = dot(underglow, vec3(0.27, 0.62, 0.11));

            // Silver face light, smoke-grey underlight. Still monochrome.
            float graphite = (0.046 + 0.111*raised + key*0.14) * finish * darkUnderStar;
            float silver = lightOnTile * (0.57 + 0.22*tooth);
            float back = 0.065 * wash + min(0.27,leak * wash * 0.58);
            float stone = (graphite + back) * (1.0 - 0.58*shadow) + silver;
            float chisel = edge * (0.51*key - 0.145 + 0.24*lightOnTile);
            return vec3(max(0.006, stone + chisel) + opening*0.06) + opening*(glint*rim*0.50+ice*0.03);
        }
        if (HS_STAGE < 2.0) {
            // Pale ice from above; cobalt from behind.
            float back = dot(underglow,vec3(0.24,0.45,0.31));
            float edge = exp(-0.92 * abs(apothem - hexExtent(hit.p.xy)));
            color=vec3(0.018,0.055,0.13) * finish * (0.65+keyLambert) * depthShade
                 + vec3(0.06,0.29,1.0) * (back*(0.035+leak*2.7) + edge*0.13)
                 + vec3(0.56,0.91,1.0) * lightOnTile * (0.74+0.25*tooth);
        }
        color += opening*(ice*0.08 + glint*rim*0.50);
    }
    return color;
}

// A cheap stand-in for a scale covering the lesser part of an edge pixel
// shared with another scale: its matte tint under ambient and key light,
// sunk by its depth and taken as partly shadowed.
vec3 standInScale(Hit hit, vec3 ro, vec3 rd, float i, float apothem, float halfT) {
    vec3 tint = hit.side > 0.0 ? ubuf.colorPrimaryContainer.rgb : ubuf.colorPrimaryContainerNext.rgb;
    float lowness = clamp(0.5 - cellTexel(hit.cell, 9.0).x / max(ubuf.heightRange, 0.001) * 0.5, 0.0, 1.0);
    vec3 body = tint * (0.55 + ubuf.keyLight * 0.8)
              * (1.0 - ubuf.occlusion * 0.45 * lowness) * (1.0 - 0.35 * ubuf.scaleShadow);
    // Near an opening it is lit like the full shading would light it:
    // light streaming in from the edge, the seam colour at the edge.
    vec4 d03, d45;
    cellDeltas(hit.cell, d03, d45);
    float pour = edgeOpening(hit.cell, d03, d45, hit.p.xy, halfT);
    if (pour <= 0.0)
        return body;
    float distIn = max(apothem - hexExtent(hit.p.xy), 0.0);
    vec3 seam = underlayer(ro, rd, pour);
    float reach = (2.0 + 3.0 * halfT) * mix(1.6, 0.35, ubuf.matteness);
    body += underlayer(ro, rd, 1.0) * pour * exp(-distIn / reach)
          * ubuf.heightAmount * ubuf.domeStrength;
    return mix(body, seam, pour * (1.0 - smoothstep(0.0, HALO_PX, distIn)));
}

#ifdef HS_SCALED
// The lesser share of an edge sample gets the material facing
// the viewer. Use the desktop approximation as Satin turns up.
vec3 edgeShade(Hit hit, vec3 ro, vec3 rd, float i, float apothem, float halfT) {
#ifdef HS_ANDROID
    if (HS_STAGE >= 3.0 || hit.side > 0.0)
#else
    if (HS_STAGE >= 3.0 || (HS_STAGE >= 2.0 && hit.side > 0.0))
#endif
        return standInScale(hit, ro, rd, i, apothem, halfT);
#ifndef HS_ANDROID
    if (hit.side < 0.0 && HS_STAGE < 1.0) return vec3(0.0);
#endif
    vec2 pos = ro.xy + rd.xy * hit.t;
    vec4 light = lightAt(pos, 0.0);
    float wash = dot(light.rgb, vec3(0.27, 0.62, 0.11));
#ifndef HS_ANDROID
    if (hit.side > 0.0)
        return vec3(0.018,0.055,0.13) + vec3(0.06,0.29,1.0) * (0.10 + 0.035*wash)
            + vec3(0.56,0.91,1.0) * light.a * 0.25;
#endif
    float height = cellTexel(hit.cell, 9.0).x;
    float raised = clamp(0.5 + height / max(2.0 * ubuf.heightRange, 0.001), 0.0, 1.0);
    return vec3(0.046 + 0.111*raised + 0.065*wash + 0.20*light.a);
}

#endif

// Reach of neighbour k into this cell (cell pass): k = 0..3 in r03, 4, 5
// in the zw of d45's texel.
float reachAt(vec4 r03, vec4 d45, int k) {
    return k == 0 ? r03.x : k == 1 ? r03.y : k == 2 ? r03.z
         : k == 3 ? r03.w : k == 4 ? d45.z : d45.w;
}

// The underglow seen through the gap at canvas pixel px (local point
// `local` of the flat-tiling cell `cell`): as much as the gap beside the
// nearest edge lets out. During a flip the wave front is a band of light:
// where scales stand on edge the gaps open wide (by sin of the turn
// there, evaluated per pixel so the band is a smooth line following the
// wave).
vec3 gapGlow(vec2 px, vec2 cell, vec2 local, vec3 ro, vec3 rd, float pitchY, float halfT) {
    vec4 d03, d45;
    cellDeltas(cell, d03, d45);
    float opening = edgeOpening(cell, d03, d45, local, halfT);
    if (HS_STAGE < 3.0) {
        float angle = cellTexel(cell, 9.0).y;
        float spill = max(0.0, sin(angle));
        vec3 light = underlayer(ro, rd, max(spill, opening));
        vec3 ice = vec3(0.27, 0.73, 1.0);
        float lum = dot(light, vec3(0.25, 0.60, 0.15));
        vec3 base = HS_STAGE < 2.0 ? ice * (0.14 + lum) : light;
        vec3 back = HS_STAGE < 1.0 ? vec3(0.0) : vec3(min(lum, 0.30));
        // Keep the backlight visible on the dark side of the field without
        // washing out tiles already resting on their new face.
        vec3 radiance = mix(base, back, smoothstep(0.0, 3.14159265, angle));
        vec3 exposed = incident(px)*(0.24+0.25*lum);
#ifdef HS_CANVAS
        if (HS_STAGE > 1.0 && HS_STAGE < 2.0)
            exposed += unlockGold * smoothstep(0.65, 1.0, spill);
#endif

        vec3 direct=spill>0.035 ? throughLight(px,ro,rd)*smoothstep(0.04,0.97,spill) : vec3(0);
        return mix(radiance,exposed*0.32,spill)+0.84*direct;
    }
    return underlayer(ro, rd, opening);
}

// Colour of the 3D scale field at canvas pixel px. One ray, tested
// against scales grown by AA_PX so the pixels just outside an outline
// still find the face; its coverage of the pixel (from the distance to
// the true outline) blends it over what the ray meets next — the scale
// behind, or the underglow through the gap. That antialiases both sides
// of every outline, gaps and overlaps alike.
vec3 scaleField(vec2 px, float i, float pitchX, float pitchY) {
#ifdef HS_SCALED
    // Match the sample footprint used by neighbourReach and hexCoverage.
    float AA_PX = 0.75 * max(1.0, ubuf.turnPitch);
#else
    const float AA_PX = 0.75;
#endif
    float seamWidth = max(0.1, ubuf.hexBevel * i * 0.04);
    float apothem = i - seamWidth;
    float camDist = max(ubuf.cameraDistance, 100.0);
    vec3 ro = vec3(ubuf.iResolution.xy * 0.5, camDist);
    vec3 rd = normalize(vec3(px, 0.0) - ro);
#ifdef HS_SCATTER
    if (fract(HS_STAGE) == 0.0) return vec3(0.0);
    vec3 bloom = haloLight(px, ro, rd, pitchX, pitchY, apothem);
    if (!needsSurface(px, ro)) return bloom;
#endif

    // The flat-tiling cell under px: the scale under it before parallax.
    float row0 = floor(px.y / pitchY);
    vec2 c0 = vec2(floor((px.x - mod(row0, 2.0) * pitchX * 0.5) / pitchX + 0.5), row0);
    vec2 c1 = vec2(floor((px.x - mod(row0 + 1.0, 2.0) * pitchX * 0.5) / pitchX + 0.5), row0 + 1.0);
    vec2 d0 = px - latticeCenter(c0, pitchX, pitchY);
    vec2 d1 = px - latticeCenter(c1, pitchX, pitchY);
    bool nearRow0 = dot(d0, d0) < dot(d1, d1);
    vec2 cellIdx = nearRow0 ? c0 : c1;
    vec2 local = nearRow0 ? d0 : d1;

    // A neighbouring scale reaches past the edge it shares with this cell
    // only by parallax, tilt and (while turning over) its thickness; the
    // cell pass works out how far for each (its projected silhouette,
    // already grown by AA_PX), and only neighbours reaching px are tested.
    float halfT = depthOf(cellIdx);
    vec4 reach03 = cellTexel(cellIdx, 10.0);
    vec4 reach45 = cellTexel(cellIdx, 7.0);
    Hit hit = Hit(1e30, vec2(0.0), vec3(0.0), 0.0, 0.0);
    Hit behind = hit;
    testScale(cellIdx, ro, rd, pitchX, pitchY, apothem + AA_PX, hit, behind);
    for (int k = 0; k < 6; k++) {
        float ang = float(k) * PI3;
        if (i - dot(local, vec2(cos(ang), sin(ang))) < reachAt(reach03, reach45, k))
            testScale(neighbourIdx(cellIdx, k), ro, rd, pitchX, pitchY, apothem + AA_PX, hit, behind);
    }
#ifdef HS_SCATTER
    vec3 beam=columnLight(px,ro,rd,hit.t>1e29 ? 0.0 : ro.z+rd.z*hit.t,pitchX,pitchY,apothem);
    float peak=max(beam.r,max(beam.g,beam.b));
    vec3 fog=bloom*(1.0-0.57*smoothstep(0.0,0.35,peak))+beam;
    return fog;
#else
    vec3 fog=vec3(0.0);
#ifndef HS_DESKTOP
    if (fract(HS_STAGE) != 0.0) {
#ifdef HS_ANDROID
        vec2 uv = (px - ubuf.windowGeom.xy) / (ceil(ubuf.windowGeom.zw * 0.25) * 4.0);
#elif defined(HS_CANVAS)
        // Older renderers leave the new uniform at zero and allocate
        // a half-resolution target. Cover partial blocks at the far edge.
        float pitch = max(2.0, ubuf.scatterPitch);
        vec2 uv = px / (ceil(ubuf.iResolution.xy / pitch) * pitch);
#else
        vec2 uv = (px - ubuf.windowGeom.xy) / (ceil(ubuf.windowGeom.zw * 0.5) * 2.0);
#endif
        fog = texture(scatterTex, uv).rgb;
    }
#endif
    if (hit.t > 1e29)
        return fog+gapGlow(px, cellIdx, local, ro, rd, pitchY, halfT);

    // How much of the pixel each surface covers: the front scale its own
    // share, the next scale up to what the front leaves (scales either
    // side of a gap cover separate parts of the pixel; one overlapping
    // another by parallax shows only where the front one doesn't), and
    // the underglow in the gap whatever remains.
    float coverage = hit.face < 0.5 ? hexCoverage(hit.p.xy, apothem) : 1.0;
    float behindCoverage = coverage < 1.0 && behind.t < 1e29 && behind.face < 0.5
        ? min(hexCoverage(behind.p.xy, apothem), 1.0 - coverage) : 0.0;

    // The surface covering more of the pixel gets the full shading, the
    // other the cheap stand-in: a front scale found only through the
    // antialiasing margin mustn't push the scale actually filling the
    // pixel down to the stand-in.
    Hit main = hit;
    Hit other = behind;
    float mainCoverage = coverage;
    float otherCoverage = behindCoverage;
    if (behindCoverage > coverage) {
        main = behind;
        other = hit;
        mainCoverage = behindCoverage;
        otherCoverage = coverage;
    }
    vec3 color = shadeScale(main, ro, rd, i, pitchX, pitchY, apothem, depthOf(main.cell)) * mainCoverage;
    if (mainCoverage >= 1.0)
        return color+fog;
#ifdef HS_SCALED
    if (otherCoverage > 0.0)
        color += edgeShade(other, ro, rd, i, apothem, depthOf(other.cell)) * otherCoverage;
#else
    if (otherCoverage > 0.0)
        color += (HS_STAGE < 3.0
                  ? shadeScale(other, ro, rd, i, pitchX, pitchY, apothem, depthOf(other.cell))
                  : standInScale(other, ro, rd, i, apothem, depthOf(other.cell))) * otherCoverage;
#endif
    float gap = 1.0 - coverage - behindCoverage;
    if (gap > 0.0)
        color += gapGlow(px, cellIdx, local, ro, rd, pitchY, halfT) * gap;
    return color+fog;
#endif
}

#ifdef HS_SCATTER
void main() {
    // One light sample per block of the virtual canvas.
#ifdef HS_ANDROID
    vec2 p = ubuf.windowGeom.xy + gl_FragCoord.xy * 4.0;
#elif defined(HS_CANVAS)
    vec2 p = gl_FragCoord.xy * max(2.0, ubuf.scatterPitch);
#else
    vec2 p = ubuf.windowGeom.xy + qt_TexCoord0 * (ceil(ubuf.windowGeom.zw * 0.5) * 2.0);
#endif
    float i=max(1.0,ubuf.cellSize);
    fragColor=vec4(scaleField(p,i,2.0*i,1.7320508*i),1.0);
}
#else
void main() {
#ifdef HS_CANVAS
#ifdef HS_SCALED
    // Map the smaller target back onto this exact viewport, including
    // the far edge of odd-sized heads. The shared canvas stays native.
    float pitch = max(1.0, ubuf.turnPitch);
    vec2 scale = ubuf.windowGeom.zw / ceil(ubuf.windowGeom.zw / pitch);
    vec2 px = gl_FragCoord.xy * scale + ubuf.windowGeom.xy;
#else
    // Use exact pixel centers across Halmasuit's per-output viewports.
    vec2 px = gl_FragCoord.xy + ubuf.windowGeom.xy;
#endif
#else
    // Qt and Android supply oriented texture coordinates.
    vec2 px = qt_TexCoord0 * ubuf.windowGeom.zw + ubuf.windowGeom.xy;
#endif
    float i = max(1.0, ubuf.cellSize);

    // ── Hex tiling ─────────────────────────────────────────────────
    float pitchX = 2.0 * i;
    float pitchY = 1.7320508 * i;

    float row0 = floor(px.y / pitchY);
    float row1 = row0 + 1.0;
    float xOff0 = mod(row0, 2.0) < 0.5 ? 0.0 : pitchX * 0.5;
    float xOff1 = mod(row1, 2.0) < 0.5 ? 0.0 : pitchX * 0.5;
    float col0 = floor((px.x - xOff0) / pitchX + 0.5);
    float col1 = floor((px.x - xOff1) / pitchX + 0.5);
    vec2 c0 = vec2(col0 * pitchX + xOff0, row0 * pitchY);
    vec2 c1 = vec2(col1 * pitchX + xOff1, row1 * pitchY);
    vec2 d0 = px - c0;
    vec2 d1 = px - c1;
    bool nearRow0 = dot(d0, d0) < dot(d1, d1);
    vec2 local = nearRow0 ? d0 : d1;
    vec2 cellCenter = px - local;
    vec2 cellIdx = nearRow0 ? vec2(col0, row0) : vec2(col1, row1);

    // ── Per-cell flip phase ───────────────────────────────────────
    // Distance from this cell to the flip origin, in hex steps. Each
    // hex starts its transition delayed by (hex steps from origin) ×
    // flipPropDelay, then walks 0 → 1 over flipDuration seconds. At
    // idle, flipStartTime is far in the future so this clamps to 0.
    vec2 flipOrigin = vec2(ubuf.flipOriginX, ubuf.flipOriginY);
    float distFromFlipOrigin = distance(cellCenter, flipOrigin);
    float stepsFromOrigin = distFromFlipOrigin / max(pitchY, 1.0);
    float cellFlipPhase = clamp(
        (ubuf.iTime - ubuf.flipStartTime - stepsFromOrigin * ubuf.flipPropDelay) /
        max(ubuf.flipDuration, 0.001),
        0.0, 1.0);

    // ── Edge identification ────────────────────────────────────────
    // Snap fragment angle to one of 6 edge buckets (every 60°).
    float angle = atan(local.y, local.x);
    if (angle < 0.0) angle += TWO_PI;
    float bucket = mod(floor(angle / PI3 + 0.5), 6.0);

    // This cell's texel for the facing edge: the 2D-layer stream
    // activations there (rgb).
    vec4 cell = cellTexel(cellIdx, bucket);
    float litA = cell.r;
    float litB = cell.g;
    float litC = cell.b;

    // ── Combined activation and color ──────────────────────────────
    // hotCol pre-weights each color by its own lit value so summing
    // gives correctly-weighted blends where streams overlap. lit total
    // is clamped at 1.0 for the alpha channel.
    // Each palette colour is blended with its "Next" counterpart by
    // the cell's flip phase, so the 2D background also transitions
    // during the wave (otherwise the 2D contribution snaps to the
    // post-commit palette when the swap happens, causing a final pop).
    vec3 primaryBlend   = mix(ubuf.colorPrimary.rgb,   ubuf.colorPrimaryNext.rgb,   cellFlipPhase);
    vec3 secondaryBlend = mix(ubuf.colorSecondary.rgb, ubuf.colorSecondaryNext.rgb, cellFlipPhase);
    vec3 tertiaryBlend  = mix(ubuf.colorTertiary.rgb,  ubuf.colorTertiaryNext.rgb,  cellFlipPhase);
    vec3 containerBlend = mix(ubuf.colorPrimaryContainer.rgb,
                              ubuf.colorPrimaryContainerNext.rgb, cellFlipPhase);
    vec3 hotCol = primaryBlend   * litA
               + secondaryBlend * litB
               + tertiaryBlend  * litC;

    float lit = clamp(litA + litB + litC, 0.0, 1.0);

    // ── Distance to edge — for the glow falloff perpendicular to it
    float distToEdge = sdHexagon(local.yx, i);

    // litGlowRaw is the bare perpendicular-falloff (no `lit` multiplied
    // in) because hotCol is already pre-weighted by per-stream litI
    // values. Multiplying both would double-count.
    float litGlowRaw = exp(-abs(distToEdge) * 0.6);
    // Faint always-on outline, sharper still so the base hex network
    // reads as thin lines, not glow halos.
    float baseOutline = exp(-abs(distToEdge) * 0.9);

    // ── Layered composition (premultiplied) ────────────────────────
    // Three independent layers sum into the final color/alpha:
    //   interior — constant deep purple, fills the whole bar uniformly
    //   outline  — thin faint cyan tracing every hex edge (always on)
    //   lit      — bright hot color on edges currently firing
    // Each layer contributes both color and alpha; the output is
    // their sum, clamped at 1.0 for the alpha. Color stays additive
    // so peak brightness can pop against the constant interior.
    float interiorAlpha = 0.55;
    float outlineAlpha = baseOutline * 0.18;
    // hotCol is the pre-weighted color sum (Σ color_i * lit_i). Total
    // alpha for the lit layer is Σ lit_i scaled by the spatial falloff,
    // = lit * litGlowRaw. Color contribution is hotCol * litGlowRaw —
    // not hotCol * litAlpha, because that would multiply by lit twice.
    float litAlpha = lit * litGlowRaw;

    vec3 finalColor2D =
        containerBlend * interiorAlpha
      + primaryBlend  * outlineAlpha
      + hotCol * litGlowRaw;

    float alpha2D = clamp(interiorAlpha + outlineAlpha + litAlpha, 0.0, 1.0);

    // ── 3D scale field ────────────────────────────────────────────
    vec3 color3D = ubuf.modeAmount > 0.0 ? scaleField(px, i, pitchX, pitchY) : vec3(0.0);

    // ── Mix 2D and 3D looks ────────────────────────────────────────
    vec3 finalColor = mix(finalColor2D, color3D, ubuf.modeAmount);
    // The desktop's flat accent layer must not cover the holes or
    // shine through the back of a turning tile.
    if (HS_STAGE < 3.0) {
        float angle = cellTexel(cellIdx, 9.0).y;
        float accent = HS_STAGE >= 2.0 ? 1.0 - smoothstep(0.0, 0.6, angle) : 0.0;
        finalColor = mix(color3D, finalColor, accent);
    }
    float a = mix(alpha2D, 1.0, ubuf.modeAmount);

    fragColor = vec4(finalColor * ubuf.intensity * ubuf.qt_Opacity,
                     a * ubuf.intensity * ubuf.qt_Opacity);
}
#endif
