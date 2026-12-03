// SPDX-License-Identifier: GPL-3.0-only
// Metal compute/render kernels for Veyra macOS.
//
// Compiled at runtime with MTLDevice.makeLibrary(source:) so the project
// builds with the Command Line Tools alone (the offline `metal` compiler ships
// only with full Xcode). Compilation takes ~100 ms once per launch.
//
// Motion estimation follows the Dense Inverse Search (DIS) structure that
// upstream Veyra uses for its GPU guidance (third_party/gpu-dis, a D3D12 port
// of OpenCV's dis_flow.cpp): coarse-to-fine pyramid, per-patch inverse
// compositional search, and photometric-weighted densification. This is an
// independent Metal implementation, not a line port; see NOTICE.md.
// Occlusion handling adapts Veyra's FlowClaim/FlowFill idea (atomic claims
// ranked by match quality, colour-guided hole fill) to forward splatting at
// the interpolation phase.

enum ShaderSource {
    static let all = #"""
#include <metal_stdlib>
using namespace metal;

constexpr sampler linPix(coord::pixel, address::clamp_to_edge, filter::linear);
constexpr constant float3 kLuma709 = float3(0.2126, 0.7152, 0.0722);

// ---------------------------------------------------------------- ingest
struct IngestParams { uint fullW, fullH, halfW, halfH, mode, pad0, pad1, pad2; };

inline float3 yuvToRgb709(float y, float2 c, uint mode) {
    float Y = y, Cb = c.x - 0.5, Cr = c.y - 0.5;
    if (mode == 1) {                      // video range
        Y  = (y   - 16.0/255.0)  * (255.0/219.0);
        Cb = (c.x - 128.0/255.0) * (255.0/224.0);
        Cr = (c.y - 128.0/255.0) * (255.0/224.0);
    }
    return saturate(float3(Y + 1.5748*Cr, Y - 0.1873*Cb - 0.4681*Cr, Y + 1.8556*Cb));
}

// One thread per 2x2 block: writes 4 RGBA pixels and one half-res luma sample.
kernel void ingest_nv12(texture2d<float, access::read>   yTex   [[texture(0)]],
                        texture2d<float, access::sample> cTex   [[texture(1)]],
                        texture2d<float, access::write>  outRGB [[texture(2)]],
                        texture2d<float, access::write>  outLum [[texture(3)]],
                        constant IngestParams& p [[buffer(0)]],
                        uint2 gid [[thread_position_in_grid]]) {
    if (gid.x >= p.halfW || gid.y >= p.halfH) return;
    float lsum = 0;
    for (uint dy = 0; dy < 2; ++dy) for (uint dx = 0; dx < 2; ++dx) {
        uint2 fp = min(gid * 2 + uint2(dx, dy), uint2(p.fullW - 1, p.fullH - 1));
        float y = yTex.read(fp).r;
        float2 c = cTex.sample(linPix, (float2(fp) + 0.5) * 0.5).rg;
        float3 rgb = yuvToRgb709(y, c, p.mode);
        outRGB.write(float4(rgb, 1), fp);
        lsum += dot(rgb, kLuma709);
    }
    outLum.write(float4(lsum * 0.25), gid);
}

kernel void ingest_bgra(texture2d<float, access::read>  src    [[texture(0)]],
                        texture2d<float, access::write> outRGB [[texture(2)]],
                        texture2d<float, access::write> outLum [[texture(3)]],
                        constant IngestParams& p [[buffer(0)]],
                        uint2 gid [[thread_position_in_grid]]) {
    if (gid.x >= p.halfW || gid.y >= p.halfH) return;
    float lsum = 0;
    for (uint dy = 0; dy < 2; ++dy) for (uint dx = 0; dx < 2; ++dx) {
        uint2 fp = min(gid * 2 + uint2(dx, dy), uint2(p.fullW - 1, p.fullH - 1));
        float3 rgb = src.read(fp).rgb;     // bgra8 view reads back as rgba
        outRGB.write(float4(rgb, 1), fp);
        lsum += dot(rgb, kLuma709);
    }
    outLum.write(float4(lsum * 0.25), gid);
}

// 2x2 box downsample (bilinear tap at the block centre averages 4 texels).
kernel void downsample(texture2d<float, access::sample> src [[texture(0)]],
                       texture2d<float, access::write>  dst [[texture(1)]],
                       uint2 gid [[thread_position_in_grid]]) {
    if (gid.x >= dst.get_width() || gid.y >= dst.get_height()) return;
    float2 s = float2(src.get_width(), src.get_height()) / float2(dst.get_width(), dst.get_height());
    dst.write(float4(src.sample(linPix, (float2(gid) + 0.5) * s).r), gid);
}

// ------------------------------------------------- repeated-picture test
// out[0] += sum(|a-b|) * 4096, out[1] += count(|a-b| > noise), out[2] += samples
kernel void picture_diff(texture2d<float, access::read> a [[texture(0)]],
                         texture2d<float, access::read> b [[texture(1)]],
                         device atomic_uint* out [[buffer(0)]],
                         constant float& noise [[buffer(1)]],
                         uint2 gid [[thread_position_in_grid]],
                         uint lane [[thread_index_in_simdgroup]]) {
    bool inside = gid.x < a.get_width() && gid.y < a.get_height();
    float d = inside ? abs(a.read(gid).r - b.read(gid).r) : 0.0;
    uint s = simd_sum(uint(d * 4096.0));
    uint c = simd_sum(uint(inside && d > noise));
    uint n = simd_sum(uint(inside));
    if (lane == 0) {
        atomic_fetch_add_explicit(&out[0], s, memory_order_relaxed);
        atomic_fetch_add_explicit(&out[1], c, memory_order_relaxed);
        atomic_fetch_add_explicit(&out[2], n, memory_order_relaxed);
    }
}

// --------------------------------------------------- DIS motion search
struct PatchParams {
    uint w, h, patchesX, patchesY;
    uint stride, iterations, hasInit, hasTemporal;
    float2 temporalCoordScale;   // level px -> temporal texture px
    float2 temporalValueScale;   // temporal vectors -> level px
    int searchRadius;            // integer grid search (coarsest level only)
    float temporalSign;          // -1 when the predictor is the opposite direction
    uint pad0, pad1;
};

#define PATCH 8
#define PATCH_PIXELS 64

// Mean-normalised SSD of one candidate, reduced across the SIMD-group.
inline float patchCost(texture2d<float, access::sample> I1, float2 c0, float2 c1,
                       float t0, float t1, float2 u) {
    float d0 = I1.sample(linPix, c0 + u).r * 255.0 - t0;
    float d1 = I1.sample(linPix, c1 + u).r * 255.0 - t1;
    float sd = simd_sum(d0 + d1);
    float sdd = simd_sum(d0 * d0 + d1 * d1);
    float m = sd / PATCH_PIXELS;
    return sdd / PATCH_PIXELS - m * m;
}

// One SIMD-group (32 lanes) per patch, two pixels per lane.
kernel void dis_patch(texture2d<float, access::sample> I0 [[texture(0)]],
                      texture2d<float, access::sample> I1 [[texture(1)]],
                      texture2d<float, access::sample> initFlow [[texture(2)]],
                      texture2d<float, access::sample> temporal [[texture(3)]],
                      device float4* patchOut [[buffer(0)]],
                      constant PatchParams& p [[buffer(1)]],
                      uint gid [[thread_position_in_grid]],
                      uint lane [[thread_index_in_simdgroup]]) {
    uint patch = gid / 32;
    if (patch >= p.patchesX * p.patchesY) return;      // whole SIMD-group exits together
    uint px = patch % p.patchesX, py = patch / p.patchesX;
    float2 o = float2(min(px * p.stride, p.w - PATCH), min(py * p.stride, p.h - PATCH));

    uint k0 = lane, k1 = lane + 32;
    float2 c0 = o + float2(k0 % PATCH, k0 / PATCH) + 0.5;
    float2 c1 = o + float2(k1 % PATCH, k1 / PATCH) + 0.5;
    float t0 = I0.sample(linPix, c0).r * 255.0;
    float t1 = I0.sample(linPix, c1).r * 255.0;
    float2 g0 = float2(I0.sample(linPix, c0 + float2(1, 0)).r - I0.sample(linPix, c0 - float2(1, 0)).r,
                       I0.sample(linPix, c0 + float2(0, 1)).r - I0.sample(linPix, c0 - float2(0, 1)).r) * 127.5;
    float2 g1 = float2(I0.sample(linPix, c1 + float2(1, 0)).r - I0.sample(linPix, c1 - float2(1, 0)).r,
                       I0.sample(linPix, c1 + float2(0, 1)).r - I0.sample(linPix, c1 - float2(0, 1)).r) * 127.5;
    float2 gm = float2(simd_sum(g0.x + g1.x), simd_sum(g0.y + g1.y)) / PATCH_PIXELS;
    g0 -= gm; g1 -= gm;                                  // zero-mean gradients => mean-normalised residual
    float hxx = simd_sum(g0.x * g0.x + g1.x * g1.x);
    float hxy = simd_sum(g0.x * g0.y + g1.x * g1.y);
    float hyy = simd_sum(g0.y * g0.y + g1.y * g1.y);
    float det = hxx * hyy - hxy * hxy;

    // ---- candidate selection
    // The coarse-level prediction (larger receptive field) is the default; any
    // other candidate must beat it clearly. Without the margin, a textureless
    // patch (flat colour, sky) ties every candidate and picks an arbitrary one.
    float2 center = o + float(PATCH) * 0.5;
    float2 tpred = float2(0);
    if (p.hasTemporal != 0)
        tpred = temporal.sample(linPix, center * p.temporalCoordScale).xy * p.temporalValueScale * p.temporalSign;
    float2 best = p.hasInit != 0 ? initFlow.sample(linPix, center).xy : tpred;
    float bestCost = patchCost(I1, c0, c1, t0, t1, best);
    #define CONSIDER(U) { float2 u_ = (U); float c_ = patchCost(I1, c0, c1, t0, t1, u_); \
                          if (c_ < bestCost * 0.9 - 0.5) { bestCost = c_; best = u_; } }
    if (p.hasInit != 0) {
        float2 cands[4] = { o + float2(1.5, 1.5), o + float2(6.5, 1.5), o + float2(1.5, 6.5), o + float2(6.5, 6.5) };
        for (int i = 0; i < 4; ++i) CONSIDER(initFlow.sample(linPix, cands[i]).xy)
        if (p.hasTemporal != 0) CONSIDER(tpred)
    }
    CONSIDER(float2(0))
    if (p.searchRadius > 0) {
        float2 seeds[2] = { float2(0), tpred };
        int nSeeds = p.hasTemporal != 0 ? 2 : 1;
        for (int s = 0; s < nSeeds; ++s)
            for (int dy = -p.searchRadius; dy <= p.searchRadius; ++dy)
                for (int dx = -p.searchRadius; dx <= p.searchRadius; ++dx)
                    CONSIDER(round(seeds[s]) + float2(dx, dy))
    }
    #undef CONSIDER

    // ---- inverse compositional Gauss-Newton refinement
    float2 u = best;
    if (det > 1e-2) {
        float inv = 1.0 / det;
        for (uint it = 0; it < p.iterations; ++it) {
            float d0 = I1.sample(linPix, c0 + u).r * 255.0 - t0;
            float d1 = I1.sample(linPix, c1 + u).r * 255.0 - t1;
            float bx = simd_sum(g0.x * d0 + g1.x * d1);
            float by = simd_sum(g0.y * d0 + g1.y * d1);
            float2 du = float2(hyy * bx - hxy * by, hxx * by - hxy * bx) * inv;
            u -= du;
            if (dot(du, du) < 1e-4) break;
        }
        // DIS rejects refinements that wander further than a patch from the start.
        if (length(u - best) > float(PATCH)) u = best;
    }
    float cost = patchCost(I1, c0, c1, t0, t1, u);
    if (cost > bestCost) { u = best; cost = bestCost; }
    if (lane == 0) patchOut[patch] = float4(u, cost, 0);
}

// Dense flow from overlapping patches, weighted by per-pixel photometric error.
kernel void dis_densify(texture2d<float, access::sample> I0 [[texture(0)]],
                        texture2d<float, access::sample> I1 [[texture(1)]],
                        texture2d<float, access::write>  dense [[texture(2)]],
                        device const float4* patches [[buffer(0)]],
                        constant PatchParams& p [[buffer(1)]],
                        uint2 gid [[thread_position_in_grid]]) {
    if (gid.x >= p.w || gid.y >= p.h) return;
    float2 c = float2(gid) + 0.5;
    float i0 = I0.sample(linPix, c).r * 255.0;
    int sx = int(p.stride);
    int lox = max(0, (int(gid.x) - PATCH + 1) / sx - 1), hix = min(int(p.patchesX) - 1, int(gid.x) / sx + 1);
    int loy = max(0, (int(gid.y) - PATCH + 1) / sx - 1), hiy = min(int(p.patchesY) - 1, int(gid.y) / sx + 1);
    float2 acc = float2(0); float wsum = 0;
    for (int py = loy; py <= hiy + 1 && py < int(p.patchesY); ++py) {
        int oy = min(py * sx, int(p.h) - PATCH);
        if (int(gid.y) < oy || int(gid.y) >= oy + PATCH) continue;
        for (int px = lox; px <= hix + 1 && px < int(p.patchesX); ++px) {
            int ox = min(px * sx, int(p.w) - PATCH);
            if (int(gid.x) < ox || int(gid.x) >= ox + PATCH) continue;
            float2 u = patches[py * int(p.patchesX) + px].xy;
            float e = abs(I1.sample(linPix, c + u).r * 255.0 - i0);
            float w = 1.0 / max(1.0, e);
            acc += w * u; wsum += w;
        }
    }
    dense.write(float4(wsum > 0 ? acc / wsum : float2(0), 0, 0), gid);
}

// Coarse level -> finer level initial flow (resample and rescale vectors).
kernel void flow_upsample(texture2d<float, access::sample> coarse [[texture(0)]],
                          texture2d<float, access::write>  fine   [[texture(1)]],
                          uint2 gid [[thread_position_in_grid]]) {
    if (gid.x >= fine.get_width() || gid.y >= fine.get_height()) return;
    float2 cs = float2(coarse.get_width(), coarse.get_height());
    float2 fs = float2(fine.get_width(), fine.get_height());
    float2 u = coarse.sample(linPix, (float2(gid) + 0.5) * cs / fs).xy * (fs / cs);
    fine.write(float4(u, 0, 0), gid);
}

// Component-wise 3x3 median: removes isolated wrong patches (quality mode).
kernel void flow_median(texture2d<float, access::read>  src [[texture(0)]],
                        texture2d<float, access::write> dst [[texture(1)]],
                        uint2 gid [[thread_position_in_grid]]) {
    uint w = src.get_width(), h = src.get_height();
    if (gid.x >= w || gid.y >= h) return;
    float xs[9], ys[9]; int n = 0;
    for (int dy = -1; dy <= 1; ++dy) for (int dx = -1; dx <= 1; ++dx) {
        uint2 q = uint2(clamp(int2(gid) + int2(dx, dy), int2(0), int2(w - 1, h - 1)));
        float2 v = src.read(q).xy; xs[n] = v.x; ys[n] = v.y; ++n;
    }
    for (int i = 0; i < 5; ++i) for (int j = i + 1; j < 9; ++j) {
        if (xs[j] < xs[i]) { float t = xs[i]; xs[i] = xs[j]; xs[j] = t; }
        if (ys[j] < ys[i]) { float t = ys[i]; ys[i] = ys[j]; ys[j] = t; }
    }
    dst.write(float4(xs[4], ys[4], 0, 0), gid);
}

// Forward-backward consistency and photometric error for both directions.
// outAB/outBA: xy flow, z |f + f_other(x+f)| (flow px), w |I1(x+f) - I0(x)| (0..1).
// stats[0] += inconsistent pixels, stats[1] += photometric error * 4096, stats[2] += pixels
kernel void flow_finalize(texture2d<float, access::sample> fAB [[texture(0)]],
                          texture2d<float, access::sample> fBA [[texture(1)]],
                          texture2d<float, access::sample> lumA [[texture(2)]],
                          texture2d<float, access::sample> lumB [[texture(3)]],
                          texture2d<float, access::write> outAB [[texture(4)]],
                          texture2d<float, access::write> outBA [[texture(5)]],
                          device atomic_uint* stats [[buffer(0)]],
                          constant float& inconsistentPx [[buffer(1)]],
                          uint2 gid [[thread_position_in_grid]],
                          uint lane [[thread_index_in_simdgroup]]) {
    bool inside = gid.x < outAB.get_width() && gid.y < outAB.get_height();
    uint bad = 0, photo = 0;
    if (inside) {
        float2 c = float2(gid) + 0.5;
        float2 ab = fAB.sample(linPix, c).xy, ba = fBA.sample(linPix, c).xy;
        float cAB = length(ab + fBA.sample(linPix, c + ab).xy);
        float cBA = length(ba + fAB.sample(linPix, c + ba).xy);
        float pAB = abs(lumB.sample(linPix, c + ab).r - lumA.sample(linPix, c).r);
        float pBA = abs(lumA.sample(linPix, c + ba).r - lumB.sample(linPix, c).r);
        outAB.write(float4(ab, cAB, pAB), gid);
        outBA.write(float4(ba, cBA, pBA), gid);
        bad = uint(cAB > inconsistentPx);
        photo = uint(pAB * 4096.0);
    }
    uint sb = simd_sum(bad), sp = simd_sum(photo), sn = simd_sum(uint(inside));
    if (lane == 0) {
        atomic_fetch_add_explicit(&stats[0], sb, memory_order_relaxed);
        atomic_fetch_add_explicit(&stats[1], sp, memory_order_relaxed);
        atomic_fetch_add_explicit(&stats[2], sn, memory_order_relaxed);
    }
}

// ------------------------------------------------------ frame synthesis
struct SynthParams {
    uint fw, fh, indexBits, pad0;
    float t;               // phase of this side (A: t, B: 1 - t)
    float consSigma;       // consistency error (flow px) at which confidence falls to 1/e
    float scale;           // full-res px per flow px
    uint overlay;
};

kernel void claims_clear(device uint* claims [[buffer(0)]], constant uint& n [[buffer(1)]],
                         uint gid [[thread_position_in_grid]]) {
    if (gid < n) claims[gid] = 0;
}

// Every flow pixel claims the cells around where it lands at phase t; the best
// forward-backward match wins (it is the visible one; occluded pixels fail the check).
kernel void splat(texture2d<float, access::read> flow [[texture(0)]],
                  device atomic_uint* claims [[buffer(0)]],
                  constant SynthParams& p [[buffer(1)]],
                  uint2 gid [[thread_position_in_grid]]) {
    if (gid.x >= p.fw || gid.y >= p.fh) return;
    float4 f = flow.read(gid);
    float2 q = float2(gid) + p.t * f.xy;
    uint rankBits = 32 - p.indexBits;
    uint rankMax = (1u << rankBits) - 1u;
    uint rank = rankMax - uint(saturate(f.z / (4.0 * p.consSigma)) * float(rankMax));
    uint key = (rank << p.indexBits) | (gid.y * p.fw + gid.x + 1);
    int2 b = int2(floor(q));
    for (int dy = 0; dy < 2; ++dy) for (int dx = 0; dx < 2; ++dx) {
        int2 cell = b + int2(dx, dy);
        if (cell.x < 0 || cell.y < 0 || cell.x >= int(p.fw) || cell.y >= int(p.fh)) continue;
        atomic_fetch_max_explicit(&claims[cell.y * int(p.fw) + cell.x], key, memory_order_relaxed);
    }
}

// mid: xy vector from the output pixel to this side's frame (flow px),
//      z confidence (0 = hole), w consistency error.
kernel void resolve(device const uint* claims [[buffer(0)]],
                    texture2d<float, access::read> flow [[texture(0)]],
                    texture2d<float, access::write> mid [[texture(1)]],
                    constant SynthParams& p [[buffer(1)]],
                    uint2 gid [[thread_position_in_grid]]) {
    if (gid.x >= p.fw || gid.y >= p.fh) return;
    uint key = claims[gid.y * p.fw + gid.x];
    uint idx = key & ((1u << p.indexBits) - 1u);
    if (idx == 0) { mid.write(float4(0, 0, 0, 1e4), gid); return; }
    idx -= 1;
    float4 f = flow.read(uint2(idx % p.fw, idx / p.fw));
    float conf = exp(-(f.z * f.z) / (p.consSigma * p.consSigma));
    mid.write(float4(-p.t * f.xy, max(conf, 1e-3), f.z), gid);
}

// Holes (disocclusions at phase t): borrow a nearby confident vector. When the
// other side sees this pixel, pick the candidate whose sample agrees with it
// (uncovered background matches background); otherwise take the nearest.
constant int2 kDirs[8] = { int2(1,0), int2(-1,0), int2(0,1), int2(0,-1), int2(1,1), int2(-1,1), int2(1,-1), int2(-1,-1) };
constant int kRadii[9] = { 1, 2, 3, 5, 8, 12, 18, 27, 40 };

kernel void fill_holes(texture2d<float, access::read> midSelf [[texture(0)]],
                       texture2d<float, access::read> midOther [[texture(1)]],
                       texture2d<float, access::sample> lumSelf [[texture(2)]],
                       texture2d<float, access::sample> lumOther [[texture(3)]],
                       texture2d<float, access::write> outMid [[texture(4)]],
                       constant SynthParams& p [[buffer(1)]],
                       uint2 gid [[thread_position_in_grid]]) {
    if (gid.x >= p.fw || gid.y >= p.fh) return;
    float4 m = midSelf.read(gid);
    if (m.z > 0) { outMid.write(m, gid); return; }
    float4 o = midOther.read(gid);
    bool otherSees = o.z > 0.05;
    float2 c = float2(gid) + 0.5;
    float ref = otherSees ? lumOther.sample(linPix, c + o.xy).r : 0;
    float bestScore = 1e9; float2 best = float2(0);
    for (int r = 0; r < 9; ++r) {
        for (int d = 0; d < 8; ++d) {
            int2 q = int2(gid) + kDirs[d] * kRadii[r];
            if (q.x < 0 || q.y < 0 || q.x >= int(p.fw) || q.y >= int(p.fh)) continue;
            float4 cand = midSelf.read(uint2(q));
            if (cand.z < 0.05) continue;
            float score = otherSees ? abs(lumSelf.sample(linPix, c + cand.xy).r - ref) + 0.002 * float(kRadii[r])
                                    : float(kRadii[r]);
            if (score < bestScore) { bestScore = score; best = cand.xy; }
        }
        if (!otherSees && bestScore < 1e9) break;
    }
    outMid.write(float4(best, 0, 1e4), gid);
}

inline float4 fetchMid(texture2d<float, access::read> mid, float2 qf, uint fw, uint fh) {
    // Bilinear where the four vectors agree; nearest across motion boundaries.
    float2 b = qf - 0.5;
    int2 i0 = int2(floor(b));
    float2 f = b - float2(i0);
    int2 mx = int2(fw - 1, fh - 1);
    float4 v00 = mid.read(uint2(clamp(i0, int2(0), mx)));
    float4 v10 = mid.read(uint2(clamp(i0 + int2(1, 0), int2(0), mx)));
    float4 v01 = mid.read(uint2(clamp(i0 + int2(0, 1), int2(0), mx)));
    float4 v11 = mid.read(uint2(clamp(i0 + int2(1, 1), int2(0), mx)));
    float2 lo = min(min(v00.xy, v10.xy), min(v01.xy, v11.xy));
    float2 hi = max(max(v00.xy, v10.xy), max(v01.xy, v11.xy));
    if (all(hi - lo < 1.0)) return mix(mix(v00, v10, f.x), mix(v01, v11, f.x), f.y);
    int2 n = clamp(int2(floor(qf)), int2(0), mx);
    return mid.read(uint2(n));
}

kernel void composite(texture2d<float, access::sample> A [[texture(0)]],
                      texture2d<float, access::sample> B [[texture(1)]],
                      texture2d<float, access::read> midA [[texture(2)]],
                      texture2d<float, access::read> midB [[texture(3)]],
                      texture2d<float, access::write> out [[texture(4)]],
                      constant SynthParams& p [[buffer(1)]],
                      uint2 gid [[thread_position_in_grid]]) {
    uint W = out.get_width(), H = out.get_height();
    if (gid.x >= W || gid.y >= H) return;
    float2 pf = float2(gid) + 0.5;
    float2 qf = pf / p.scale;
    float4 ma = fetchMid(midA, qf, p.fw, p.fh);
    float4 mb = fetchMid(midB, qf, p.fw, p.fh);
    float4 ca = A.sample(linPix, pf + ma.xy * p.scale);
    float4 cb = B.sample(linPix, pf + mb.xy * p.scale);
    float t = p.t;
    float wa = (1.0 - t) * (ma.z + 1e-3);
    float wb = t * (mb.z + 1e-3);
    float4 c = (ca * wa + cb * wb) / (wa + wb);
    // Ghost suppression: where neither side's motion is trustworthy (fast thin
    // objects such as hands, missed by the coarse-to-fine search) and the two
    // samples disagree, a blend shows a double image. Fade to the more
    // reliable side instead (one sharp image, at worst slightly early or late).
    float conf = max(ma.z, mb.z);
    float k = saturate((length(ca.rgb - cb.rgb) - 0.08) / 0.10) * saturate((0.55 - conf) / 0.35);
    float4 pick = (ma.z * (1.0 - t) >= mb.z * t) ? ca : cb;
    c = mix(c, pick, k);
    // HUD lock: a pixel whose 3x3 neighbourhood is identical in A and B did not
    // move (HUD, minimap, subtitles, letterbox). Keep it exactly instead of
    // letting motion from the world around it drag it along.
    float stat = 0;
    for (int dy = -1; dy <= 1; ++dy) for (int dx = -1; dx <= 1; ++dx) {
        float2 q = pf + float2(dx, dy) * 2.0;
        stat = max(stat, length(A.sample(linPix, q).rgb - B.sample(linPix, q).rgb));
    }
    float lockK = 1.0 - saturate((stat - 0.012) / 0.02);
    c = mix(c, 0.5 * (A.sample(linPix, pf) + B.sample(linPix, pf)), lockK);
    if (p.overlay != 0 && (gid.x < 6 || gid.y < 6 || gid.x >= W - 6 || gid.y >= H - 6)) c = float4(1.0, 0.25, 0.85, 1);
    out.write(float4(c.rgb, 1), gid);
}

// Debug: visualise a flow field (hue = direction, brightness = magnitude).
kernel void flow_visualize(texture2d<float, access::sample> flow [[texture(0)]],
                           texture2d<float, access::write> out [[texture(1)]],
                           constant float& maxMag [[buffer(0)]],
                           uint2 gid [[thread_position_in_grid]]) {
    if (gid.x >= out.get_width() || gid.y >= out.get_height()) return;
    float2 s = float2(flow.get_width(), flow.get_height()) / float2(out.get_width(), out.get_height());
    float2 u = flow.sample(linPix, (float2(gid) + 0.5) * s).xy;
    float a = atan2(u.y, u.x) / (2 * M_PI_F) + 0.5;
    float m = saturate(length(u) / maxMag);
    float3 rgb = saturate(abs(fract(a + float3(0, 2.0/3.0, 1.0/3.0)) * 6.0 - 3.0) - 1.0);
    out.write(float4(mix(float3(1), rgb, m), 1), gid);
}

// ------------------------------------------------------- neural engine I/O
// Apple's VideoToolbox ML processors (super resolution, frame interpolation)
// take NV12 video-range BT.709 IOSurfaces; the pipeline works in RGBA8.
// Region parameters: x, y = origin in the source picture (clamped to it),
// z, w = source size. One thread per 2x2 block of the destination.
kernel void rgb_to_nv12(texture2d<float, access::read>  src  [[texture(0)]],
                        texture2d<float, access::write> yOut [[texture(1)]],
                        texture2d<float, access::write> cOut [[texture(2)]],
                        constant int4& r [[buffer(0)]],
                        uint2 gid [[thread_position_in_grid]]) {
    if (gid.x >= cOut.get_width() || gid.y >= cOut.get_height()) return;
    float3 sum = 0;
    for (uint dy = 0; dy < 2; ++dy) for (uint dx = 0; dx < 2; ++dx) {
        int2 sp = clamp(int2(gid * 2 + uint2(dx, dy)) + r.xy, int2(0), r.zw - 1);
        float3 rgb = src.read(uint2(sp)).rgb;
        sum += rgb;
        yOut.write(float4(16.0/255.0 + dot(rgb, kLuma709) * (219.0/255.0)), gid * 2 + uint2(dx, dy));
    }
    float3 rgb = sum * 0.25;
    float Y = dot(rgb, kLuma709);
    float Cb = (rgb.b - Y) / 1.8556, Cr = (rgb.r - Y) / 1.5748;
    cOut.write(float4(128.0/255.0 + Cb * (224.0/255.0), 128.0/255.0 + Cr * (224.0/255.0), 0, 0), gid);
}

// Copies a region of an NV12 picture into an RGBA8 picture.
// a.xy = source origin, a.zw = destination origin; b.xy = region size,
// b.z = 1 paints the generated-frame marker border, b.w unused.
kernel void nv12_to_rgb(texture2d<float, access::read>   yTex [[texture(0)]],
                        texture2d<float, access::sample> cTex [[texture(1)]],
                        texture2d<float, access::write>  out  [[texture(2)]],
                        constant int4& a [[buffer(0)]],
                        constant int4& b [[buffer(1)]],
                        uint2 gid [[thread_position_in_grid]]) {
    if (int(gid.x) >= b.x || int(gid.y) >= b.y) return;
    uint2 sp = uint2(a.xy) + gid, dp = uint2(a.zw) + gid;
    if (dp.x >= out.get_width() || dp.y >= out.get_height()) return;
    float3 rgb = yuvToRgb709(yTex.read(sp).r, cTex.sample(linPix, (float2(sp) + 0.5) * 0.5).rg, 1);
    uint W = out.get_width(), H = out.get_height();
    if (b.z != 0 && (dp.x < 6 || dp.y < 6 || dp.x >= W - 6 || dp.y >= H - 6)) rgb = float3(1.0, 0.25, 0.85);
    out.write(float4(rgb, 1), dp);
}

// Super-resolution merge, luma detail only: the colours come from a bilinear
// upscale of the original RGBA picture (so chroma subsampling and the model's
// colour handling can never shift them); the model contributes the sharper
// luma. a.xy = origin in the tile's output, a.zw = destination origin,
// b.xy = region size.
kernel void sr_merge_luma(texture2d<float, access::read>   ySR  [[texture(0)]],
                          texture2d<float, access::sample> src  [[texture(1)]],
                          texture2d<float, access::write>  out  [[texture(2)]],
                          constant int4& a [[buffer(0)]],
                          constant int4& b [[buffer(1)]],
                          uint2 gid [[thread_position_in_grid]]) {
    if (int(gid.x) >= b.x || int(gid.y) >= b.y) return;
    uint2 dp = uint2(a.zw) + gid;
    if (dp.x >= out.get_width() || dp.y >= out.get_height()) return;
    constexpr sampler lin(coord::normalized, address::clamp_to_edge, filter::linear);
    float2 uv = (float2(dp) + 0.5) / float2(out.get_width(), out.get_height());
    float3 rgb = src.sample(lin, uv).rgb;
    float ySharp = (ySR.read(uint2(a.xy) + gid).r - 16.0/255.0) * (255.0/219.0);
    float yBi = dot(rgb, kLuma709);
    // Edge mask: keep the model's detail where the picture has structure, and
    // drop the grain it invents on smooth gradients and flat areas.
    float2 t = 1.0 / float2(src.get_width(), src.get_height());
    float gx = dot(src.sample(lin, uv + float2(t.x, 0)).rgb - src.sample(lin, uv - float2(t.x, 0)).rgb, kLuma709);
    float gy = dot(src.sample(lin, uv + float2(0, t.y)).rgb - src.sample(lin, uv - float2(0, t.y)).rgb, kLuma709);
    float edge = smoothstep(0.03, 0.12, abs(gx) + abs(gy));
    float detail = clamp(ySharp - yBi, -0.25, 0.25) * edge;
    out.write(float4(saturate(rgb + detail), 1), dp);
}

// ------------------------------------------------------------- MetalFX
// MetalFX frame interpolation wants one full-resolution motion vector per
// pixel of the *current* picture (B), pointing to where that pixel was in the
// previous picture (A), in pixels. That is Veyra's B -> A flow (`motionBwd`,
// flow-level pixels), resampled and rescaled.
kernel void mfx_motion(texture2d<float, access::sample> flowBA [[texture(0)]],
                       texture2d<float, access::write>  motion [[texture(1)]],
                       uint2 gid [[thread_position_in_grid]]) {
    if (gid.x >= motion.get_width() || gid.y >= motion.get_height()) return;
    float2 fs = float2(flowBA.get_width(), flowBA.get_height());
    float2 ms = float2(motion.get_width(), motion.get_height());
    float2 u = flowBA.sample(linPix, (float2(gid) + 0.5) * fs / ms).xy * (ms / fs);
    motion.write(float4(u, 0, 0), gid);
}

// ------------------------------------------------------------- present
struct BlitOut { float4 pos [[position]]; float2 uv; };

vertex BlitOut blit_vertex(uint vid [[vertex_id]]) {
    float2 p = float2((vid << 1) & 2, vid & 2);
    BlitOut o; o.pos = float4(p * 2.0 - 1.0, 0, 1); o.uv = float2(p.x, 1.0 - p.y); return o;
}

fragment float4 blit_fragment(BlitOut in [[stage_in]], texture2d<float> tex [[texture(0)]]) {
    constexpr sampler s(filter::linear, address::clamp_to_edge);
    return float4(tex.sample(s, in.uv).rgb, 1);
}
"""#
}
