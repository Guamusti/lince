//! Modos de fusión y composición (ISO 32000-1, 11.3).

/// Un píxel: color premultiplicado por el alfa, y el alfa.
pub type Px = [f32; 4];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash)]
pub enum Mezcla {
    #[default]
    Normal,
    Multiply,
    Screen,
    Overlay,
    Darken,
    Lighten,
    ColorDodge,
    ColorBurn,
    HardLight,
    SoftLight,
    Difference,
    Exclusion,
    Hue,
    Saturation,
    Color,
    Luminosity,
}

impl Mezcla {
    pub fn de_nombre(n: &[u8]) -> Option<Mezcla> {
        Some(match n {
            b"Normal" | b"Compatible" => Mezcla::Normal,
            b"Multiply" => Mezcla::Multiply,
            b"Screen" => Mezcla::Screen,
            b"Overlay" => Mezcla::Overlay,
            b"Darken" => Mezcla::Darken,
            b"Lighten" => Mezcla::Lighten,
            b"ColorDodge" => Mezcla::ColorDodge,
            b"ColorBurn" => Mezcla::ColorBurn,
            b"HardLight" => Mezcla::HardLight,
            b"SoftLight" => Mezcla::SoftLight,
            b"Difference" => Mezcla::Difference,
            b"Exclusion" => Mezcla::Exclusion,
            b"Hue" => Mezcla::Hue,
            b"Saturation" => Mezcla::Saturation,
            b"Color" => Mezcla::Color,
            b"Luminosity" => Mezcla::Luminosity,
            _ => return None,
        })
    }

    /// B(Cb, Cs).
    #[inline]
    pub fn fundir(self, b: [f32; 3], s: [f32; 3]) -> [f32; 3] {
        let cada = |f: fn(f32, f32) -> f32| [f(b[0], s[0]), f(b[1], s[1]), f(b[2], s[2])];
        match self {
            Mezcla::Normal => s,
            Mezcla::Multiply => cada(|b, s| b * s),
            Mezcla::Screen => cada(|b, s| b + s - b * s),
            Mezcla::Overlay => cada(|b, s| dura(s, b)),
            Mezcla::Darken => cada(f32::min),
            Mezcla::Lighten => cada(f32::max),
            Mezcla::ColorDodge => cada(|b, s| {
                if b <= 0.0 {
                    0.0
                } else if s >= 1.0 {
                    1.0
                } else {
                    (b / (1.0 - s)).min(1.0)
                }
            }),
            Mezcla::ColorBurn => cada(|b, s| {
                if b >= 1.0 {
                    1.0
                } else if s <= 0.0 {
                    0.0
                } else {
                    1.0 - ((1.0 - b) / s).min(1.0)
                }
            }),
            Mezcla::HardLight => cada(dura),
            Mezcla::SoftLight => cada(|b, s| {
                if s <= 0.5 {
                    b - (1.0 - 2.0 * s) * b * (1.0 - b)
                } else {
                    let d = if b <= 0.25 { ((16.0 * b - 12.0) * b + 4.0) * b } else { b.max(0.0).sqrt() };
                    b + (2.0 * s - 1.0) * (d - b)
                }
            }),
            Mezcla::Difference => cada(|b, s| (b - s).abs()),
            Mezcla::Exclusion => cada(|b, s| b + s - 2.0 * b * s),
            Mezcla::Hue => con_lum(con_sat(s, sat(b)), lum(b)),
            Mezcla::Saturation => con_lum(con_sat(b, sat(s)), lum(b)),
            Mezcla::Color => con_lum(s, lum(b)),
            Mezcla::Luminosity => con_lum(b, lum(s)),
        }
    }
}

fn dura(b: f32, s: f32) -> f32 {
    if s <= 0.5 { b * 2.0 * s } else { b + (2.0 * s - 1.0) - b * (2.0 * s - 1.0) }
}

pub fn lum(c: [f32; 3]) -> f32 {
    0.3 * c[0] + 0.59 * c[1] + 0.11 * c[2]
}

fn sat(c: [f32; 3]) -> f32 {
    c[0].max(c[1]).max(c[2]) - c[0].min(c[1]).min(c[2])
}

fn con_lum(c: [f32; 3], l: f32) -> [f32; 3] {
    let d = l - lum(c);
    let c = c.map(|v| v + d);
    let l = lum(c);
    let n = c[0].min(c[1]).min(c[2]);
    let x = c[0].max(c[1]).max(c[2]);
    let mut c = c;
    if n < 0.0 && l > n {
        c = c.map(|v| l + (v - l) * l / (l - n));
    }
    if x > 1.0 && x > l {
        c = c.map(|v| l + (v - l) * (1.0 - l) / (x - l));
    }
    c
}

fn con_sat(c: [f32; 3], s: f32) -> [f32; 3] {
    let n = c[0].min(c[1]).min(c[2]);
    let x = c[0].max(c[1]).max(c[2]);
    if x > n { c.map(|v| (v - n) * s / (x - n)) } else { [0.0; 3] }
}

/// Recupera el color de un píxel premultiplicado o de una suma de muestras.
/// Con alfa subnormal, calcular primero el recíproco puede producir infinito
/// y luego NaN incluso cuando el color está entre cero y uno.
#[inline]
pub fn desmultiplicar([r, g, b, a]: Px) -> [f32; 3] {
    if a >= f32::MIN_POSITIVE {
        let k = 1.0 / a;
        [r * k, g * k, b * k]
    } else if a > 0.0 {
        [r / a, g / a, b / a]
    } else {
        [0.0; 3]
    }
}

/// Compone color `c` con alfa `a` en modo Normal.
#[inline(always)]
pub fn normal(p: &mut Px, c: [f32; 3], a: f32) {
    let k = 1.0 - a;
    let s = [c[0] * a, c[1] * a, c[2] * a, a];
    for i in 0..4 {
        p[i] = p[i] * k + s[i];
    }
}

/// Compone con cualquier modo. `fondo` es lo que hay debajo de un grupo no aislado.
#[inline]
pub fn componer(p: &mut Px, c: [f32; 3], a: f32, m: Mezcla, fondo: Option<Px>) {
    if m == Mezcla::Normal {
        return normal(p, c, a);
    }
    let b = match fondo {
        None => *p,
        Some(f) => std::array::from_fn(|i| p[i] + f[i] * (1.0 - p[3])),
    };
    let ab = b[3];
    let cs = if ab > 1e-6 {
        let cb = [(b[0] / ab).min(1.0), (b[1] / ab).min(1.0), (b[2] / ab).min(1.0)];
        let f = m.fundir(cb, c);
        [c[0] + (f[0] - c[0]) * ab, c[1] + (f[1] - c[1]) * ab, c[2] + (f[2] - c[2]) * ab]
    } else {
        c
    };
    normal(p, cs, a);
}

#[test]
fn alfa_subnormal_no_contamina_el_fondo() {
    let a = f32::from_bits(4);
    let rgb = desmultiplicar([a, a / 2.0, 0.0, a]);
    assert_eq!(rgb, [1.0, 0.5, 0.0]);
    assert_eq!(desmultiplicar([0.0; 4]), [0.0; 3]);
    let mut blanco = [1.0; 4];
    normal(&mut blanco, rgb, a);
    assert_eq!(blanco, [1.0; 4]);
}
