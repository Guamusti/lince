//! Aritmética de las funciones tipo 4, escalar pero sin ramas para que el compilador la vectorice.
//!
//! PostScript no tiene ceros con signo, y el de aquí no se nota: las operaciones a las que les cambiaría
//! el resultado (dividir, `atan`, `exp`) lo quitan sumando +0. Eso deja reordenar restas y signos.

/// Operaciones de la forma intermedia. Los booleanos son 0 y 1.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Op {
    Suma,
    Resta,
    Mul,
    Div,
    DivEnt,
    Mod,
    Neg,
    Abs,
    Techo,
    Suelo,
    Redondeo,
    Truncar,
    Raiz,
    Seno,
    Coseno,
    Atan,
    Exp,
    Ln,
    Log,
    Igual,
    Distinto,
    Menor,
    MenorIgual,
    Y,
    O,
    Xor,
    /// Negación booleana.
    No,
    YBits,
    OBits,
    XorBits,
    NoBits,
    Desplazar,
    /// `c ? a : b`.
    Elegir,
}

/// Seno de un ángulo en grados. La reducción a una vuelta es exacta: 360 es entero.
#[inline(always)]
pub fn seno(x: f64) -> f64 {
    // x = 90·q + r, con r en [-45, 45].
    let q = (x * (1.0 / 90.0)).round_ties_even();
    let r = (x - q * 90.0) * (std::f64::consts::PI / 180.0);
    let r2 = r * r;
    let s = r
        + r * r2
            * (-1.666_666_666_666_663e-1
                + r2 * (8.333_333_333_322_49e-3
                    + r2 * (-1.984_126_982_985_795e-4
                        + r2 * (2.755_731_370_707_007e-6
                            + r2 * (-2.505_076_025_340_686_3e-8 + r2 * 1.589_690_995_211_55e-10)))));
    let c = 1.0 - 0.5 * r2
        + r2 * r2
            * (4.166_666_666_666_66e-2
                + r2 * (-1.388_888_888_887_411e-3
                    + r2 * (2.480_158_728_947_673e-5
                        + r2 * (-2.755_731_435_139_066_3e-7
                            + r2 * (2.087_572_321_298_175e-9 + r2 * -1.135_964_755_778_819_5e-11)))));
    // q mod 4 decide si es seno o coseno, y el signo.
    let m = q - 4.0 * (q * 0.25).floor();
    let v = if m == 1.0 || m == 3.0 { c } else { s };
    if m >= 2.0 { -v } else { v }
}

#[inline(always)]
pub fn resto(a: f64, b: f64) -> f64 {
    // Enteros de menos de 2^53: el cociente truncado puede salir uno de más por el redondeo.
    let r = a - b * (a / b).trunc();
    if r != 0.0 && (r < 0.0) != (a < 0.0) { r + b.abs() * if a < 0.0 { -1.0 } else { 1.0 } } else { r }
}

/// Una operación de uno o dos operandos.
#[inline(always)]
pub fn escalar(op: Op, a: f64, b: f64) -> f64 {
    let bit = |v: bool| v as u8 as f64;
    match op {
        Op::Suma => a + b,
        Op::Resta => a - b,
        Op::Mul => a * b,
        Op::Div => a / (b + 0.0),
        Op::DivEnt => (a.trunc() / b.trunc()).trunc(),
        Op::Mod => resto(a, b),
        Op::Neg => -a,
        Op::Abs => a.abs(),
        Op::Techo => a.ceil(),
        Op::Suelo => a.floor(),
        // PostScript redondea las mitades hacia arriba.
        Op::Redondeo => (a + 0.5).floor(),
        Op::Truncar => a.trunc(),
        Op::Raiz => a.sqrt(),
        Op::Seno => seno(a),
        Op::Coseno => seno(a + 90.0),
        Op::Atan => {
            let g = (a + 0.0).atan2(b + 0.0).to_degrees();
            if g < 0.0 { g + 360.0 } else { g }
        }
        Op::Exp => (a + 0.0).powf(b),
        Op::Ln => a.ln(),
        Op::Log => a.log10(),
        Op::Igual => bit(a == b),
        Op::Distinto => bit(a != b),
        Op::Menor => bit(a < b),
        // No menor al revés: así `ge` y `lt not` son lo mismo también con un NaN, que en PostScript no existe.
        Op::MenorIgual => 1.0 - bit(b < a),
        Op::Y => bit(a != 0.0 && b != 0.0),
        Op::O => bit(a != 0.0 || b != 0.0),
        Op::Xor => bit((a != 0.0) != (b != 0.0)),
        Op::No => bit(a == 0.0),
        Op::YBits => (a as i64 as i32 & b as i64 as i32) as f64,
        Op::OBits => (a as i64 as i32 | b as i64 as i32) as f64,
        Op::XorBits => (a as i64 as i32 ^ b as i64 as i32) as f64,
        Op::NoBits => !(a as i64 as i32) as f64,
        Op::Desplazar => {
            let (v, s) = (a as i64 as i32, b as i64);
            let r = if s >= 32 || s <= -32 {
                0
            } else if s >= 0 {
                v.wrapping_shl(s as u32)
            } else {
                ((v as u32) >> (-s) as u32) as i32
            };
            r as f64
        }
        Op::Elegir => 0.0, // tiene tres operandos: se trata aparte
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seno_como_la_biblioteca() {
        let mut x = -100_000.0;
        while x < 100_000.0 {
            let r = seno(x);
            // La de la biblioteca pierde al pasar a radianes: se reduce antes.
            let e = (x % 360.0).to_radians().sin();
            assert!((r - e).abs() < 1e-14, "{x}: {r} {e}");
            x += 7.31;
        }
        assert_eq!(seno(0.0), 0.0);
        assert_eq!(seno(90.0), 1.0);
        assert_eq!(seno(180.0), 0.0);
        assert_eq!(seno(270.0), -1.0);
    }

    #[test]
    fn restos_con_signo() {
        assert_eq!(resto(5.0, 3.0), 2.0);
        assert_eq!(resto(-5.0, 3.0), -2.0);
        assert_eq!(resto(5.0, -3.0), 2.0);
        assert_eq!(resto(9_007_199_254_740_991.0, 3.0), (9_007_199_254_740_991u64 % 3) as f64);
    }
}
