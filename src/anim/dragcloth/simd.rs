// SPDX-FileCopyrightText: 2026 Brian Rook
//
// SPDX-License-Identifier: Apache-2.0
//
// Eight-wide passes for the hyprimate cloth solver (provenance in
// solver.rs). The arithmetic is the scalar pass's, one lane per
// constraint, in the same order of operations; within a level no two
// constraints share a vertex, so the writes never race. These passes
// are this port's own — hyprimate runs its hinges four-wide on SSE2.

//! AVX2 passes for hinges and stretch. The scalar versions in
//! `solver.rs` are the reference these are tested against.

use super::solver::{Edge, Grid, Hinge, BEND_ALPHA, EDGE_ALPHA, PI, VERTICES};

#[cfg(target_arch = "x86_64")]
mod x86 {
    use super::*;
    use std::arch::x86_64::*;


    type V3 = (__m256, __m256, __m256);

    #[inline(always)]
    unsafe fn splat(v: f32) -> __m256 {
        unsafe { _mm256_set1_ps(v) }
    }
    #[inline(always)]
    unsafe fn dot3(a: V3, b: V3) -> __m256 {
        unsafe {
            _mm256_add_ps(_mm256_mul_ps(a.0, b.0), _mm256_add_ps(_mm256_mul_ps(a.1, b.1), _mm256_mul_ps(a.2, b.2)))
        }
    }
    /// Lanes to load: the eight vertices of a role, by index.
    #[inline(always)]
    unsafe fn load8(values: [i32; 8]) -> __m256i {
        unsafe { _mm256_loadu_si256(values.as_ptr().cast()) }
    }
    /// A `Point` is `{x, y, z}`. Scatters are AVX-512 and this machine
    /// is AVX2, so the eight vertices of a role go through a small
    /// buffer: three unaligned loads per role, three stores back.
    #[inline(always)]
    unsafe fn pack(p: &Grid, ids: [usize; 8]) -> ([f32; 8], [f32; 8], [f32; 8]) {
        let mut out = ([0f32; 8], [0f32; 8], [0f32; 8]);
        for (lane, &v) in ids.iter().enumerate() {
            let point = p[v];
            out.0[lane] = point.x;
            out.1[lane] = point.y;
            out.2[lane] = point.z;
        }
        out
    }
    /// Eight inverse masses, gathered by plain loads (a vector gather
    /// costs more than the loop).
    #[inline(always)]
    unsafe fn weights(w: &[f32; VERTICES], ids: [usize; 8]) -> __m256 {
        let mut buf = [0f32; 8];
        for (lane, &v) in ids.iter().enumerate() {
            buf[lane] = w[v];
        }
        unsafe { _mm256_loadu_ps(buf.as_ptr()) }
    }
    #[inline(always)]
    unsafe fn unpack(p: &mut Grid, ids: [usize; 8], v: ([f32; 8], [f32; 8], [f32; 8])) {
        for (lane, &i) in ids.iter().enumerate() {
            p[i] = super::super::solver::Point::new(v.0[lane], v.1[lane], v.2[lane]);
        }
    }
    #[inline(always)]
    unsafe fn v3(buf: &([f32; 8], [f32; 8], [f32; 8])) -> V3 {
        unsafe { (_mm256_loadu_ps(buf.0.as_ptr()), _mm256_loadu_ps(buf.1.as_ptr()), _mm256_loadu_ps(buf.2.as_ptr())) }
    }
    #[inline(always)]
    unsafe fn from_v3(v: V3) -> ([f32; 8], [f32; 8], [f32; 8]) {
        let mut out = ([0f32; 8], [0f32; 8], [0f32; 8]);
        unsafe {
            _mm256_storeu_ps(out.0.as_mut_ptr(), v.0);
            _mm256_storeu_ps(out.1.as_mut_ptr(), v.1);
            _mm256_storeu_ps(out.2.as_mut_ptr(), v.2);
        }
        out
    }
    #[inline(always)]
    unsafe fn lanes8(values: [u16; 8]) -> ([usize; 8], __m256i) {
        let ids = values.map(|v| v as usize);
        let raw = unsafe { load8(values.map(|v| v as i32)) };
        (ids, raw)
    }
    #[inline(always)]
    unsafe fn cross(a: V3, b: V3) -> V3 {
        unsafe {
            (
                _mm256_sub_ps(_mm256_mul_ps(a.1, b.2), _mm256_mul_ps(a.2, b.1)),
                _mm256_sub_ps(_mm256_mul_ps(a.2, b.0), _mm256_mul_ps(a.0, b.2)),
                _mm256_sub_ps(_mm256_mul_ps(a.0, b.1), _mm256_mul_ps(a.1, b.0)),
            )
        }
    }
    #[inline(always)]
    unsafe fn add(a: V3, b: V3) -> V3 {
        unsafe { (_mm256_add_ps(a.0, b.0), _mm256_add_ps(a.1, b.1), _mm256_add_ps(a.2, b.2)) }
    }
    #[inline(always)]
    unsafe fn sub(a: V3, b: V3) -> V3 {
        unsafe { (_mm256_sub_ps(a.0, b.0), _mm256_sub_ps(a.1, b.1), _mm256_sub_ps(a.2, b.2)) }
    }
    #[inline(always)]
    unsafe fn scale(a: V3, s: __m256) -> V3 {
        unsafe { (_mm256_mul_ps(a.0, s), _mm256_mul_ps(a.1, s), _mm256_mul_ps(a.2, s)) }
    }
    #[inline(always)]
    unsafe fn div(a: V3, s: __m256) -> V3 {
        unsafe { (_mm256_div_ps(a.0, s), _mm256_div_ps(a.1, s), _mm256_div_ps(a.2, s)) }
    }
    #[inline(always)]
    unsafe fn len2(a: V3) -> __m256 {
        unsafe { dot3(a, a) }
    }
    #[inline(always)]
    unsafe fn zero() -> __m256 {
        unsafe { _mm256_setzero_ps() }
    }
    #[inline(always)]
    unsafe fn mask(a: __m256, valid: __m256) -> __m256 {
        unsafe { _mm256_blendv_ps(zero(), a, valid) }
    }

    /// `grad × (scale × w)`, zeroed where the constraint is degenerate
    /// (its zeroed bend would still meet NaN gradients).
    #[inline(always)]
    unsafe fn delta(grad: V3, scale_v: __m256, w: __m256, valid: __m256) -> V3 {
        unsafe {
            let s = _mm256_mul_ps(scale_v, w);
            (mask(_mm256_mul_ps(grad.0, s), valid), mask(_mm256_mul_ps(grad.1, s), valid), mask(_mm256_mul_ps(grad.2, s), valid))
        }
    }

    #[target_feature(enable = "avx2")]
    pub(super) unsafe fn hinges_avx2(p: &mut Grid, w: &[f32; VERTICES], hinges: &[Hinge], ends: &[usize]) {
        unsafe {
            let mut start = 0usize;
            for &end in ends {
                let mut c = start;
                while c < end {
                    // A short tail repeats its last hinge: a repeated
                    // lane reads the same old positions and writes the
                    // same result, so it applies the hinge once.
                    let h: [Hinge; 8] = if c + 8 <= end {
                        hinges[c..c + 8].try_into().expect("eight hinges")
                    } else {
                        let mut h = [hinges[end - 1]; 8];
                        h[..end - c].copy_from_slice(&hinges[c..end]);
                        h
                    };
                    let ids = |f: fn(&Hinge) -> u16| lanes8([f(&h[0]), f(&h[1]), f(&h[2]), f(&h[3]), f(&h[4]), f(&h[5]), f(&h[6]), f(&h[7])]);
                    let floats = |f: fn(&Hinge) -> f32| {
                        load8([
                            f(&h[0]).to_bits() as i32,
                            f(&h[1]).to_bits() as i32,
                            f(&h[2]).to_bits() as i32,
                            f(&h[3]).to_bits() as i32,
                            f(&h[4]).to_bits() as i32,
                            f(&h[5]).to_bits() as i32,
                            f(&h[6]).to_bits() as i32,
                            f(&h[7]).to_bits() as i32,
                        ])
                    };
                    let ((pl, il), (ph, ih), (pleft, ileft), (pright, iright)) =
                        (ids(|h| h.low), ids(|h| h.high), ids(|h| h.left), ids(|h| h.right));
                    let rest = _mm256_castsi256_ps(floats(|h| h.rest));
                    let (low, high, left, right) = (v3(&pack(p, pl)), v3(&pack(p, ph)), v3(&pack(p, pleft)), v3(&pack(p, pright)));
                    let _ = (il, ih, ileft, iright);
                    let (wl, wh, wle, wr) = (
                        weights(w, pl),
                        weights(w, ph),
                        weights(w, pleft),
                        weights(w, pright),
                    );

                    let edge = sub(high, low);
                    let left_tip = sub(left, high);
                    let right_tip = sub(right, high);
                    let mut left_normal = cross(sub(left, low), left_tip);
                    let mut right_normal = cross(right_tip, sub(right, low));
                    let left_area = len2(left_normal);
                    let right_area = len2(right_normal);
                    let area_product = _mm256_mul_ps(left_area, right_area);
                    let length = _mm256_sqrt_ps(len2(edge));
                    let valid = _mm256_and_ps(
                        _mm256_cmp_ps(length, splat(1e-6), _CMP_GE_OQ),
                        _mm256_cmp_ps(area_product, splat(1e-24), _CMP_GE_OQ),
                    );
                    // The signed dihedral angle, as solver::angle.
                    let cosine = _mm256_div_ps(dot3(left_normal, right_normal), _mm256_sqrt_ps(area_product));
                    let abs_cosine = _mm256_min_ps(_mm256_andnot_ps(splat(-0.0), cosine), splat(1.0));
                    let s = _mm256_mul_ps(_mm256_sub_ps(splat(1.0), abs_cosine), splat(0.5));
                    // 1 + s·(C3 + s·(C5 + s·(C7 + s·(C9 + s·C11))))
                    let mut series = splat(63.0 / 2816.0);
                    for k in [35.0 / 1152.0, 5.0 / 112.0, 3.0 / 40.0, 1.0 / 6.0] {
                        series = _mm256_add_ps(splat(k), _mm256_mul_ps(s, series));
                    }
                    series = _mm256_add_ps(splat(1.0), _mm256_mul_ps(s, series));
                    let magnitude = _mm256_mul_ps(_mm256_mul_ps(splat(2.0), _mm256_sqrt_ps(s)), series);
                    let turn = dot3(cross(right_normal, left_normal), edge);
                    let sign = _mm256_blendv_ps(splat(-1.0), splat(1.0), _mm256_cmp_ps(turn, splat(0.0), _CMP_GE_OQ));
                    let ang = _mm256_mul_ps(
                        sign,
                        _mm256_blendv_ps(
                            magnitude,
                            _mm256_sub_ps(splat(PI), magnitude),
                            _mm256_cmp_ps(cosine, splat(0.0), _CMP_LT_OQ),
                        ),
                    );
                    let mut bend = _mm256_sub_ps(ang, rest);
                    bend = _mm256_blendv_ps(bend, _mm256_sub_ps(bend, splat(2.0 * PI)), _mm256_cmp_ps(bend, splat(PI), _CMP_GT_OQ));
                    bend = _mm256_blendv_ps(bend, _mm256_add_ps(bend, splat(2.0 * PI)), _mm256_cmp_ps(bend, splat(-PI), _CMP_LT_OQ));
                    left_normal = div(left_normal, left_area);
                    right_normal = div(right_normal, right_area);
                    let left_grad = scale(left_normal, length);
                    let right_grad = scale(right_normal, length);
                    let low_grad = div(
                        add(
                            scale(left_normal, dot3(left_tip, edge)),
                            scale(right_normal, dot3(right_tip, edge)),
                        ),
                        length,
                    );
                    let high_grad = sub(sub(sub((zero(), zero(), zero()), low_grad), left_grad), right_grad);
                    let denom = _mm256_add_ps(
                        _mm256_add_ps(_mm256_mul_ps(wl, len2(low_grad)), _mm256_mul_ps(wh, len2(high_grad))),
                        _mm256_add_ps(
                            _mm256_add_ps(_mm256_mul_ps(wle, len2(left_grad)), _mm256_mul_ps(wr, len2(right_grad))),
                            splat(BEND_ALPHA),
                        ),
                    );
                    let scale_v = _mm256_sub_ps(zero(), _mm256_div_ps(bend, denom));
                    unpack(p, pl, from_v3(add(low, delta(low_grad, scale_v, wl, valid))));
                    unpack(p, ph, from_v3(add(high, delta(high_grad, scale_v, wh, valid))));
                    unpack(p, pleft, from_v3(add(left, delta(left_grad, scale_v, wle, valid))));
                    unpack(p, pright, from_v3(add(right, delta(right_grad, scale_v, wr, valid))));
                    c += 8;
                }
                start = end;
            }
        }
    }

    #[target_feature(enable = "avx2")]
    pub(super) unsafe fn edges_avx2(p: &mut Grid, w: &[f32; VERTICES], edges: &[Edge], ends: &[usize]) {
        unsafe {
            let mut start = 0usize;
            for &end in ends {
                let mut c = start;
                while c < end {
                    // The short tail repeats its last edge (see hinges).
                    let e: [Edge; 8] = if c + 8 <= end {
                        edges[c..c + 8].try_into().expect("eight edges")
                    } else {
                        let mut e = [edges[end - 1]; 8];
                        e[..end - c].copy_from_slice(&edges[c..end]);
                        e
                    };
                    let ids = |f: fn(&Edge) -> u16| lanes8([f(&e[0]), f(&e[1]), f(&e[2]), f(&e[3]), f(&e[4]), f(&e[5]), f(&e[6]), f(&e[7])]);
                    let floats = |f: fn(&Edge) -> f32| {
                        load8([
                            f(&e[0]).to_bits() as i32,
                            f(&e[1]).to_bits() as i32,
                            f(&e[2]).to_bits() as i32,
                            f(&e[3]).to_bits() as i32,
                            f(&e[4]).to_bits() as i32,
                            f(&e[5]).to_bits() as i32,
                            f(&e[6]).to_bits() as i32,
                            f(&e[7]).to_bits() as i32,
                        ])
                    };
                    let ((pl, il), (ph, ih)) = (ids(|e| e.low), ids(|e| e.high));
                    let rest = _mm256_castsi256_ps(floats(|e| e.rest));
                    let (low, high) = (v3(&pack(p, pl)), v3(&pack(p, ph)));
                    let _ = (il, ih);
                    let (wl, wh) = (weights(w, pl), weights(w, ph));
                    let delta_v = sub(high, low);
                    let length = _mm256_sqrt_ps(len2(delta_v));
                    let denominator = _mm256_mul_ps(length, _mm256_add_ps(_mm256_add_ps(wl, wh), splat(EDGE_ALPHA)));
                    let valid = _mm256_cmp_ps(denominator, splat(1e-12), _CMP_GE_OQ);
                    let correction = div(scale(delta_v, _mm256_sub_ps(length, rest)), denominator);
                    let correction = (mask(correction.0, valid), mask(correction.1, valid), mask(correction.2, valid));
                    unpack(p, pl, from_v3(add(low, scale(correction, wl))));
                    unpack(p, ph, from_v3(sub(high, scale(correction, wh))));
                    c += 8;
                }
                start = end;
            }
        }
    }
}

#[cfg(target_arch = "x86_64")]
pub(super) fn hinges(p: &mut Grid, w: &[f32; VERTICES], hinges: &[Hinge], ends: &[usize]) {
    // SAFETY: the caller checked `is_x86_feature_detected!("avx2")`.
    unsafe { x86::hinges_avx2(p, w, hinges, ends) }
}
#[cfg(target_arch = "x86_64")]
pub(super) fn edges(p: &mut Grid, w: &[f32; VERTICES], edges: &[Edge], ends: &[usize]) {
    // SAFETY: the caller checked `is_x86_feature_detected!("avx2")`.
    unsafe { x86::edges_avx2(p, w, edges, ends) }
}
