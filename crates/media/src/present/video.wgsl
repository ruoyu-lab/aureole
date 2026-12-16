// 统一写出线性 sRGB 原色。浮点表面保留广色域负分量与超白，合成时按目标显示器余量映射一次。
// 普通 SDR 表面由硬件写入时编码为 8 位 sRGB。

struct YuvTransform {
    range: vec4<f32>,
    matrix: array<vec4<f32>, 3>,
}

struct Params {
    rect: vec4<f32>,
    yuv: YuvTransform,
    gamut: array<vec4<f32>, 3>,
    // 取样方式、传递函数、顺时针转了几个 90 度、不用
    mode: vec4<u32>,
}

@group(0) @binding(0) var<uniform> p: Params;
@group(0) @binding(1) var samp: sampler;
@group(0) @binding(2) var t0: texture_2d<f32>;
@group(0) @binding(3) var t1: texture_2d<f32>;
@group(0) @binding(4) var t2: texture_2d<f32>;

struct VsOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
}

@vertex
fn vs(@builtin(vertex_index) i: u32) -> VsOut {
    // 两个三角形的条带：左下、右下、左上、右上
    let corner = vec2<f32>(f32(i & 1u), f32(i >> 1u));
    var out: VsOut;
    out.pos = vec4<f32>(mix(p.rect.x, p.rect.z, corner.x), mix(p.rect.y, p.rect.w, corner.y), 0.0, 1.0);
    // 显示的坐标（左上是原点）换成源画面里的坐标：画面顺时针转过时反着取
    let d = vec2<f32>(corner.x, 1.0 - corner.y);
    switch p.mode.z {
        case 1u: { out.uv = vec2<f32>(d.y, 1.0 - d.x); }
        case 2u: { out.uv = vec2<f32>(1.0 - d.x, 1.0 - d.y); }
        case 3u: { out.uv = vec2<f32>(1.0 - d.y, d.x); }
        default: { out.uv = d; }
    }
    return out;
}

// 常量由管线创建时传入，和图片解码、表面亮度声明共用同一参考值。
override REFERENCE_WHITE_NITS: f32;
override HLG_PEAK_NITS: f32;

// PQ（SMPTE ST 2084）：编码值换成亮度，以 203 尼特（标准动态范围的白）为 1
fn pq_to_linear(c: vec3<f32>) -> vec3<f32> {
    let m1 = 0.1593017578125;
    let m2 = 78.84375;
    let c1 = 0.8359375;
    let c2 = 18.8515625;
    let c3 = 18.6875;
    let e = pow(saturate(c), vec3<f32>(1.0 / m2));
    let nits = 10000.0 * pow(max(e - c1, vec3<f32>(0.0)) / (c2 - c3 * e), vec3<f32>(1.0 / m1));
    return nits / REFERENCE_WHITE_NITS;
}

// HLG：反 OETF 得到场景光，按 1000 尼特的显示器做 OOTF（伽马 1.2），以 203 尼特为 1
fn hlg_to_linear(c: vec3<f32>) -> vec3<f32> {
    let a = 0.17883277;
    let b = 0.28466892;
    let k = 0.55991073;
    let lo = c * c / 3.0;
    let hi = (exp((c - k) / a) + b) / 12.0;
    let scene = select(hi, lo, c <= vec3<f32>(0.5));
    let y = dot(scene, vec3<f32>(0.2627, 0.6780, 0.0593));
    return scene * pow(max(y, 1e-6), 0.2) * (HLG_PEAK_NITS / REFERENCE_WHITE_NITS);
}

@fragment
fn fs(in: VsOut) -> @location(0) vec4<f32> {
    var rgb: vec3<f32>;
    if p.mode.x == 0u {
        rgb = textureSample(t0, samp, in.uv).rgb;
    } else {
        let y = textureSample(t0, samp, in.uv).r;
        var c: vec2<f32>;
        if p.mode.x == 1u {
            c = textureSample(t1, samp, in.uv).rg;
        } else {
            c = vec2<f32>(textureSample(t1, samp, in.uv).r, textureSample(t2, samp, in.uv).r);
        }
        let range = p.yuv.range;
        let ycc = vec3<f32>((y - range.x) * range.y, (c - range.zz) * range.ww);
        rgb = clamp(vec3<f32>(dot(p.yuv.matrix[0].xyz, ycc), dot(p.yuv.matrix[1].xyz, ycc), dot(p.yuv.matrix[2].xyz, ycc)), vec3<f32>(0.0), vec3<f32>(1.0));
    }
    switch p.mode.y {
        case 1u: { rgb = decode_srgb(rgb); }
        case 2u: { rgb = pq_to_linear(rgb); }
        case 3u: { rgb = hlg_to_linear(saturate(rgb)); }
        default: {}
    }
    rgb = vec3<f32>(dot(p.gamut[0].xyz, rgb), dot(p.gamut[1].xyz, rgb), dot(p.gamut[2].xyz, rgb));
    return vec4<f32>(rgb, 1.0);
}
