// Post-traitement « Bloom » d'Archonia (AgcmPostFX, options `OP_Bloom` / `OP_BloomVal`), écrit pour ArchRust
// d'après l'algorithme relevé dans `effect/post.fx` (voir `docs/FORMATS.md`, « Bloom et post-traitements »).
//
// Tout se calcule en espace gamma, comme Direct3D 9 : la scène est lue par une vue non sRGB de sa cible, les
// cibles réduites sont en RGBA8 (valeurs bornées à [0, 1] comme l'A8R8G8B8 d'origine) et la composition repasse
// en linéaire pour l'image sRGB de la fenêtre. Les coordonnées reproduisent celles de Direct3D 9 : le centre
// d'un pixel y reçoit la coordonnée de son coin (`d3d9_base`), d'où les moyennes 2 × 2 des filtres bilinéaires.

struct Params {
    // x : `GlowIntensity` (valeur de l'option × 0,01, FUN_14070f530) ; y : exposition (alpha de
    // `g_txCurrentExposure`, constante neutre sans chaîne `LightAdapt`) ; z, w : inutilisés.
    values: vec4<f32>,
};

@group(0) @binding(0) var src: texture_2d<f32>;
@group(0) @binding(1) var blur: texture_2d<f32>;
@group(0) @binding(2) var samp: sampler;
@group(0) @binding(3) var<uniform> params: Params;

struct VsOut {
    @builtin(position) position: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

// Triangle couvrant l'écran (trois sommets, sans tampon).
@vertex
fn vs_full(@builtin(vertex_index) i: u32) -> VsOut {
    let x = f32((i << 1u) & 2u);
    let y = f32(i & 2u);
    var out: VsOut;
    out.position = vec4<f32>(x * 2.0 - 1.0, 1.0 - y * 2.0, 0.0, 1.0);
    out.uv = vec2<f32>(x, y);
    return out;
}

// Coordonnée que Direct3D 9 donne au pixel courant d'une cible de `target` pixels : son coin, pas son centre.
fn d3d9_base(frag: vec4<f32>, size: vec2<f32>) -> vec2<f32> {
    return floor(frag.xy) / size;
}

fn luminance_avg(c: vec3<f32>) -> f32 {
    return (c.r + c.g + c.b) / 3.0;
}

fn srgb_to_linear(c: vec3<f32>) -> vec3<f32> {
    let lo = c / 12.92;
    let hi = pow((c + vec3<f32>(0.055)) / 1.055, vec3<f32>(2.4));
    return select(hi, lo, c <= vec3<f32>(0.04045));
}

// `DownSample` : demi-résolution (prise bilinéaire, soit une moyenne 2 × 2), seuil −0,45 sur les quatre
// composantes. La scène est tenue pour opaque (alpha 1, donc 0,55 après le seuil).
@fragment
fn fs_downsample(in: VsOut) -> @location(0) vec4<f32> {
    let half_size = vec2<f32>(textureDimensions(src)) * 0.5;
    let half_dims = max(floor(half_size + vec2<f32>(0.5)), vec2<f32>(1.0));
    let uv = d3d9_base(in.position, half_dims);
    let c = vec4<f32>(textureSampleLevel(src, samp, uv, 0.0).rgb, 1.0);
    return clamp(c - vec4<f32>(0.45), vec4<f32>(0.0), vec4<f32>(1.0));
}

// Flou séparable à treize prises bilinéaires (centre, ±1,5, ±3,5, ±5,5, ±7,5, ±9,5, ±11,5 texels), poids
// 40, 14, 8, 3, 3, 3, 3 sur 64 (somme 108/64 : le flou éclaircit, borné à 1 par la cible).
fn blur7(in: VsOut, dir: vec2<f32>) -> vec4<f32> {
    let dims = vec2<f32>(textureDimensions(src));
    let base = d3d9_base(in.position, dims);
    let stride = dir / dims;
    let offsets = array<f32, 7>(0.0, 1.5, 3.5, 5.5, 7.5, 9.5, 11.5);
    let weights = array<f32, 7>(40.0, 14.0, 8.0, 3.0, 3.0, 3.0, 3.0);
    var acc = textureSampleLevel(src, samp, base, 0.0) * (weights[0] / 64.0);
    for (var k = 1; k < 7; k++) {
        let o = stride * offsets[k];
        let w = weights[k] / 64.0;
        acc += textureSampleLevel(src, samp, base + o, 0.0) * w;
        acc += textureSampleLevel(src, samp, base - o, 0.0) * w;
    }
    return clamp(acc, vec4<f32>(0.0), vec4<f32>(1.0));
}

@fragment
fn fs_blur_h(in: VsOut) -> @location(0) vec4<f32> {
    return blur7(in, vec2<f32>(1.0, 0.0));
}

@fragment
fn fs_blur_v(in: VsOut) -> @location(0) vec4<f32> {
    return blur7(in, vec2<f32>(0.0, 1.0));
}

// `BoxBlur1` : recopie bilinéaire au coin du pixel, soit une moyenne 2 × 2.
@fragment
fn fs_box_blur(in: VsOut) -> @location(0) vec4<f32> {
    let dims = vec2<f32>(textureDimensions(src));
    return textureSampleLevel(src, samp, d3d9_base(in.position, dims), 0.0);
}

// Scène au centre du pixel et flou de demi-résolution, décalé d'un demi-texel de la pleine résolution.
fn comp_inputs(in: VsOut) -> array<vec4<f32>, 2> {
    let full = vec2<f32>(textureDimensions(src));
    let orig = textureSampleLevel(src, samp, in.uv, 0.0);
    let b = textureSampleLevel(blur, samp, in.uv + vec2<f32>(0.5) / full, 0.0);
    return array<vec4<f32>, 2>(orig, b);
}

// `BloomComp` : scène assombrie (`pow(scène, 1,4)`) plus `GlowIntensity` × flou, exposition
// (0,7 × E + 0,6), puis une légère désaturation des tons moyens.
@fragment
fn fs_bloom_comp(in: VsOut) -> @location(0) vec4<f32> {
    let t = comp_inputs(in);
    let orig = pow(t[0].rgb, vec3<f32>(1.4));
    var color = orig + params.values.x * t[1].rgb;
    color *= 0.7 * params.values.y + 0.6;
    let avg = luminance_avg(color);
    color -= vec3<f32>(avg * (-4.0 * avg + 4.0) * 0.01);
    return vec4<f32>(srgb_to_linear(clamp(color, vec3<f32>(0.0), vec3<f32>(1.0))), 1.0);
}

// `BoxBloomComp` : 0,7 × scène (`SceneIntensity`) plus flou pondéré par `GlowIntensity` × son alpha,
// exposition (0,7 × E + 1).
@fragment
fn fs_box_bloom_comp(in: VsOut) -> @location(0) vec4<f32> {
    let t = comp_inputs(in);
    let glow = t[1].rgb * (params.values.x * t[1].a);
    var color = 0.7 * t[0].rgb + glow;
    color *= 0.7 * params.values.y + 1.0;
    return vec4<f32>(srgb_to_linear(clamp(color, vec3<f32>(0.0), vec3<f32>(1.0))), 1.0);
}
