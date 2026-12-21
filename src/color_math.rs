use serde::{Deserialize, Serialize};

pub type Mat3 = [[f64; 3]; 3];

/// CIE 1931 xy chromaticity coordinates of monitor primaries and white point.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct Primaries {
    pub rx: f64,
    pub ry: f64,
    pub gx: f64,
    pub gy: f64,
    pub bx: f64,
    pub by: f64,
    #[serde(default = "default_wx")]
    pub wx: f64,
    #[serde(default = "default_wy")]
    pub wy: f64,
}

fn default_wx() -> f64 {
    0.3127
}
fn default_wy() -> f64 {
    0.3290
}

impl Primaries {
    pub const SRGB: Self = Self {
        rx: 0.64,
        ry: 0.33,
        gx: 0.30,
        gy: 0.60,
        bx: 0.15,
        by: 0.06,
        wx: 0.3127,
        wy: 0.3290,
    };

    pub const fn new(rx: f64, ry: f64, gx: f64, gy: f64, bx: f64, by: f64) -> Self {
        Self {
            rx,
            ry,
            gx,
            gy,
            bx,
            by,
            wx: 0.3127,
            wy: 0.3290,
        }
    }

    pub fn is_valid(&self) -> bool {
        let vals = [
            self.rx, self.ry, self.gx, self.gy, self.bx, self.by, self.wx, self.wy,
        ];
        vals.iter().all(|v| v.is_finite() && *v > 0.01 && *v < 0.99)
    }
}

impl Default for Primaries {
    fn default() -> Self {
        Self::SRGB
    }
}

/// GPU color adjustment parameters (linear matrix + optional regamma LUT).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct ColorAdjust {
    #[serde(default)]
    pub gamut: f64, // 0 = sRGB, 1 = native monitor gamut
    #[serde(default = "default_one")]
    pub saturation: f64, // 1 = neutral, 0 = grayscale, 1.5 = +50%
    #[serde(default)]
    pub hue: f64, // degrees rotation around gray axis
    #[serde(default)]
    pub warmth: f64, // -1 cool .. +1 warm
    #[serde(default)]
    pub tint: f64, // -1 green .. +1 magenta
    #[serde(default = "default_gamma")]
    pub gamma: f64, // 2.2 = neutral (LUT only)
    #[serde(default = "default_one")]
    pub contrast: f64, // 1.0 = neutral (LUT only)
    #[serde(default)]
    pub black_lift: f64, // 0.0 .. 0.1 (LUT only)
    #[serde(default)]
    pub shadows: f64, // -1.0 .. +1.0 (LUT only)
}

fn default_one() -> f64 {
    1.0
}
fn default_gamma() -> f64 {
    2.2
}

impl Default for ColorAdjust {
    fn default() -> Self {
        Self {
            gamut: 0.0,
            saturation: 1.0,
            hue: 0.0,
            warmth: 0.0,
            tint: 0.0,
            gamma: 2.2,
            contrast: 1.0,
            black_lift: 0.0,
            shadows: 0.0,
        }
    }
}

impl ColorAdjust {
    pub fn needs_lut(&self) -> bool {
        (self.gamma - 2.2).abs() > 1e-3
            || (self.contrast - 1.0).abs() > 1e-3
            || self.black_lift > 1e-4
            || self.shadows.abs() > 1e-3
    }
}

const LUMA: [f64; 3] = [0.2126, 0.7152, 0.0722];

pub const IDENTITY: Mat3 = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];

pub fn mul(a: &Mat3, b: &Mat3) -> Mat3 {
    let mut r = [[0.0; 3]; 3];
    for i in 0..3 {
        for j in 0..3 {
            r[i][j] = a[i][0] * b[0][j] + a[i][1] * b[1][j] + a[i][2] * b[2][j];
        }
    }
    r
}

pub fn mul_vec(a: &Mat3, v: [f64; 3]) -> [f64; 3] {
    [
        a[0][0] * v[0] + a[0][1] * v[1] + a[0][2] * v[2],
        a[1][0] * v[0] + a[1][1] * v[1] + a[1][2] * v[2],
        a[2][0] * v[0] + a[2][1] * v[1] + a[2][2] * v[2],
    ]
}

pub fn try_inverse(m: &Mat3) -> Option<Mat3> {
    let (a, b, c) = (m[0][0], m[0][1], m[0][2]);
    let (d, e, f) = (m[1][0], m[1][1], m[1][2]);
    let (g, h, i) = (m[2][0], m[2][1], m[2][2]);
    let det = a * (e * i - f * h) - b * (d * i - f * g) + c * (d * h - e * g);
    if !det.is_finite() || det.abs() < 1e-9 {
        return None;
    }
    let inv = [
        [
            (e * i - f * h) / det,
            (c * h - b * i) / det,
            (b * f - c * e) / det,
        ],
        [
            (f * g - d * i) / det,
            (a * i - c * g) / det,
            (c * d - a * f) / det,
        ],
        [
            (d * h - e * g) / det,
            (b * g - a * h) / det,
            (a * e - b * d) / det,
        ],
    ];
    inv.iter().flatten().all(|v| v.is_finite()).then_some(inv)
}

pub(crate) fn try_rgb_to_xyz(p: Primaries) -> Option<Mat3> {
    let r = xyz(p.rx, p.ry)?;
    let g = xyz(p.gx, p.gy)?;
    let b = xyz(p.bx, p.by)?;
    let w = xyz(p.wx, p.wy)?;
    let mut m = [[r[0], g[0], b[0]], [r[1], g[1], b[1]], [r[2], g[2], b[2]]];
    let inv = try_inverse(&m)?;
    let s = mul_vec(&inv, w);
    if !s.iter().all(|&c| c.is_finite() && c > 0.0) {
        return None;
    }
    for row in &mut m {
        for j in 0..3 {
            row[j] *= s[j];
        }
    }
    m.iter().flatten().all(|v| v.is_finite()).then_some(m)
}

fn xyz(x: f64, y: f64) -> Option<[f64; 3]> {
    if !x.is_finite() || !y.is_finite() || y <= 1e-6 {
        return None;
    }
    let v = [x / y, 1.0, (1.0 - x - y) / y];
    v.iter().all(|c| c.is_finite()).then_some(v)
}

/// Linear RGB in space `from` -> linear RGB in space `to`.
#[cfg(test)]
pub fn rgb_to_rgb(from: Primaries, to: Primaries) -> Mat3 {
    let (Some(src), Some(dst)) = (try_rgb_to_xyz(from), try_rgb_to_xyz(to)) else {
        return IDENTITY;
    };
    let Some(dst_inv) = try_inverse(&dst) else {
        return IDENTITY;
    };
    let m = mul(&dst_inv, &src);
    if m.iter().flatten().all(|v| v.is_finite()) {
        m
    } else {
        IDENTITY
    }
}

fn lerp(a: &Mat3, b: &Mat3, t: f64) -> Mat3 {
    let mut r = [[0.0; 3]; 3];
    for i in 0..3 {
        for j in 0..3 {
            r[i][j] = (1.0 - t) * a[i][j] + t * b[i][j];
        }
    }
    r
}

pub fn saturation(s: f64) -> Mat3 {
    let mut r = [[0.0; 3]; 3];
    for (i, row) in r.iter_mut().enumerate() {
        for (j, cell) in row.iter_mut().enumerate() {
            *cell = (1.0 - s) * LUMA[j] + if i == j { s } else { 0.0 };
        }
    }
    r
}

pub fn hue_rotate(degrees: f64) -> Mat3 {
    let a = degrees * std::f64::consts::PI / 180.0;
    let (s, c) = a.sin_cos();
    [
        [
            0.213 + c * 0.787 - s * 0.213,
            0.715 - c * 0.715 - s * 0.715,
            0.072 - c * 0.072 + s * 0.928,
        ],
        [
            0.213 - c * 0.213 + s * 0.143,
            0.715 + c * 0.285 + s * 0.140,
            0.072 - c * 0.072 - s * 0.283,
        ],
        [
            0.213 - c * 0.213 - s * 0.787,
            0.715 - c * 0.715 + s * 0.715,
            0.072 + c * 0.928 + s * 0.072,
        ],
    ]
}

pub fn white_balance(warmth: f64, tint: f64) -> Mat3 {
    let r = (1.0 + 0.12 * warmth + 0.04 * tint).max(0.01);
    let g = (1.0 - 0.10 * tint).max(0.01);
    let b = (1.0 - 0.15 * warmth + 0.04 * tint).max(0.01);
    let max = r.max(g).max(b);
    [
        [r / max, 0.0, 0.0],
        [0.0, g / max, 0.0],
        [0.0, 0.0, b / max],
    ]
}

/// sRGB gamut emulation on the native panel (the `gamut = 0` end of the slider).
///
/// Keeps the panel's own white: each row is scaled to sum to 1.0 (a von Kries
/// adaptation in panel RGB), so white input is never tinted or clipped. EDID
/// white points are factory data, not a measurement; warmth and tint are there
/// for manual correction. Implausible primaries, where D65 needs less than half
/// of a channel or a negative amount, fall back to no conversion.
pub fn gamut_to_native(native: Primaries) -> Mat3 {
    let (Some(src), Some(dst)) = (try_rgb_to_xyz(Primaries::SRGB), try_rgb_to_xyz(native)) else {
        return IDENTITY;
    };
    let Some(dst_inv) = try_inverse(&dst) else {
        return IDENTITY;
    };
    let mut m = mul(&dst_inv, &src);
    if !m.iter().flatten().all(|v| v.is_finite() && v.abs() <= 4.0) {
        return IDENTITY;
    }
    for row in &mut m {
        let sum: f64 = row.iter().sum();
        if !sum.is_finite() || sum < 0.5 {
            return IDENTITY;
        }
        row.iter_mut().for_each(|c| *c /= sum);
    }
    if m.iter().flatten().all(|v| v.is_finite()) {
        m
    } else {
        IDENTITY
    }
}

fn finite_clamp(v: f64, default: f64, lo: f64, hi: f64) -> f64 {
    if v.is_finite() {
        v.clamp(lo, hi)
    } else {
        default
    }
}

impl ColorAdjust {
    /// Replaces non-finite values with defaults and clamps every parameter into a safe range
    /// before building an NVAPI CSC matrix or LUT.
    pub fn sanitized(&self) -> Self {
        Self {
            gamut: finite_clamp(self.gamut, 0.0, 0.0, 1.0),
            saturation: finite_clamp(self.saturation, 1.0, 0.0, 2.0),
            hue: finite_clamp(self.hue, 0.0, -180.0, 180.0),
            warmth: finite_clamp(self.warmth, 0.0, -1.0, 1.0),
            tint: finite_clamp(self.tint, 0.0, -1.0, 1.0),
            gamma: finite_clamp(self.gamma, 2.2, 0.5, 4.0),
            contrast: finite_clamp(self.contrast, 1.0, 0.1, 3.0),
            black_lift: finite_clamp(self.black_lift, 0.0, 0.0, 0.2),
            shadows: finite_clamp(self.shadows, 0.0, -1.0, 1.0),
        }
    }
}

/// Complete linear color conversion matrix: sRGB content -> native monitor RGB.
pub fn build_matrix(a: &ColorAdjust, native: Primaries) -> Mat3 {
    let a = a.sanitized();
    let native = if native.is_valid() {
        native
    } else {
        Primaries::SRGB
    };
    let gamut = lerp(&gamut_to_native(native), &IDENTITY, a.gamut);
    let m = mul(&hue_rotate(a.hue), &saturation(a.saturation));
    let m = mul(&gamut, &m);
    mul(&white_balance(a.warmth, a.tint), &m)
}

pub fn srgb_to_linear(v: f64) -> f64 {
    if v <= 0.04045 {
        v / 12.92
    } else {
        ((v + 0.055) / 1.055).powf(2.4)
    }
}

pub fn linear_to_srgb(v: f64) -> f64 {
    if v <= 0.0031308 {
        v * 12.92
    } else {
        1.055 * v.powf(1.0 / 2.4) - 0.055
    }
}

pub fn regamma(a: &ColorAdjust, lin: f64) -> f64 {
    let a = a.sanitized();
    let lin = finite_clamp(lin, 0.0, 0.0, 1.0);
    let mut v = linear_to_srgb(lin).powf(a.gamma / 2.2);
    v = 0.5 + (v - 0.5) * a.contrast;
    if a.shadows.abs() > 1e-6 {
        v += a.shadows * 0.15 * v * (1.0 - v).powi(3) * 4.0;
    }
    v = a.black_lift + (1.0 - a.black_lift) * v;
    finite_clamp(v, 0.0, 0.0, 1.0)
}

pub const LUT_SIZE: usize = 1024;

/// Builds interleaved [degamma(1024x3), regamma(1024x3)] f32 buffer for NVAPI CSC V2.
pub fn build_lut_buffer(a: &ColorAdjust) -> Vec<f32> {
    let a = a.sanitized();
    let mut buf = vec![0.0f32; 2 * LUT_SIZE * 3];
    for i in 0..LUT_SIZE {
        let x = i as f64 / (LUT_SIZE - 1) as f64;
        let d = srgb_to_linear(x) as f32;
        let r = regamma(&a, x) as f32;
        for ch in 0..3 {
            buf[i * 3 + ch] = d;
            buf[(LUT_SIZE + i) * 3 + ch] = r;
        }
    }
    buf[0] = 0.0;
    buf[1] = 0.0;
    buf[2] = 0.0;
    buf
}

pub fn format_matrix(m: &Mat3) -> String {
    (0..3)
        .map(|i| format!("{:.4} {:.4} {:.4}", m[i][0], m[i][1], m[i][2]))
        .collect::<Vec<_>>()
        .join(" | ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn degenerate_and_collinear_primaries_fall_back_to_identity() {
        let collinear = Primaries::new(0.2, 0.2, 0.4, 0.4, 0.6, 0.6);
        let nan_p = Primaries::new(f64::NAN, 0.3, 0.2, 0.7, 0.1, 0.05);
        let near = Primaries::new(0.011, 0.011, 0.012, 0.012 + 1e-12, 0.98, 0.98);
        for p in [collinear, nan_p, near] {
            assert_eq!(gamut_to_native(p), IDENTITY);
        }
    }

    #[test]
    fn gamut_endpoints_and_white_preservation() {
        let wide = Primaries::new(0.690, 0.303, 0.238, 0.718, 0.146, 0.056);
        let m0 = build_matrix(
            &ColorAdjust {
                gamut: 0.0,
                ..Default::default()
            },
            wide,
        );
        let r0 = rgb_to_rgb(Primaries::SRGB, wide);
        let m1 = build_matrix(
            &ColorAdjust {
                gamut: 1.0,
                ..Default::default()
            },
            wide,
        );

        for i in 0..3 {
            for j in 0..3 {
                assert!((m0[i][j] - r0[i][j]).abs() < 1e-12);
                assert!((m1[i][j] - IDENTITY[i][j]).abs() < 1e-12);
            }
        }

        for adj in [
            ColorAdjust {
                gamut: 0.4,
                saturation: 1.3,
                hue: 10.0,
                ..Default::default()
            },
            ColorAdjust {
                gamut: 0.7,
                ..Default::default()
            },
        ] {
            let w = mul_vec(&build_matrix(&adj, wide), [1.0, 1.0, 1.0]);
            for c in w {
                assert!((c - 1.0).abs() < 1e-6, "white drifted: {c}");
            }
        }
    }

    #[test]
    fn panel_white_is_kept_when_it_is_not_d65() {
        let panel = Primaries {
            wx: 0.3050,
            wy: 0.3200,
            ..Primaries::new(0.690, 0.303, 0.238, 0.718, 0.146, 0.056)
        };
        for gamut in [0.0, 0.4, 1.0] {
            let adj = ColorAdjust {
                gamut,
                ..Default::default()
            };
            for c in mul_vec(&build_matrix(&adj, panel), [1.0, 1.0, 1.0]) {
                assert!((c - 1.0).abs() < 1e-9, "white moved at gamut {gamut}: {c}");
            }
        }
    }

    #[test]
    fn implausible_primaries_leave_colors_untouched() {
        let nonsense = Primaries {
            wx: 0.45,
            wy: 0.38,
            ..Primaries::new(0.64, 0.33, 0.45, 0.50, 0.40, 0.30)
        };
        assert!(nonsense.is_valid());
        assert_eq!(gamut_to_native(nonsense), IDENTITY);
    }

    #[test]
    fn regamma_neutral_matches_srgb_roundtrip() {
        let neutral = ColorAdjust::default();
        assert!(!neutral.needs_lut());
        for i in 0..=100 {
            let x = i as f64 / 100.0;
            let back = regamma(&neutral, srgb_to_linear(x));
            assert!((back - x).abs() < 1e-6);
        }
    }

    #[test]
    fn sanitize_blocks_nan_inf_and_extreme_values() {
        let bad = ColorAdjust {
            gamut: f64::NAN,
            saturation: f64::INFINITY,
            hue: f64::NEG_INFINITY,
            warmth: f64::NAN,
            tint: 99.0,
            gamma: -1.0,
            contrast: f64::NAN,
            black_lift: 10.0,
            shadows: f64::INFINITY,
        };
        let m = build_matrix(&bad, Primaries::SRGB);
        for row in m {
            for c in row {
                assert!(c.is_finite(), "matrix entry not finite: {c}");
            }
        }
        for v in build_lut_buffer(&bad) {
            assert!(v.is_finite(), "LUT entry not finite: {v}");
        }
    }
}
