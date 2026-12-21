/// Un punto en f64.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Punto {
    pub x: f64,
    pub y: f64,
}

impl Punto {
    pub const fn new(x: f64, y: f64) -> Self {
        Self { x, y }
    }
    pub fn es_finito(self) -> bool {
        self.x.is_finite() && self.y.is_finite()
    }
}

/// Matriz afín de PDF `[a b c d e f]`: (x, y) ↦ (a·x + c·y + e, b·x + d·y + f).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Matriz {
    pub a: f64,
    pub b: f64,
    pub c: f64,
    pub d: f64,
    pub e: f64,
    pub f: f64,
}

impl Default for Matriz {
    fn default() -> Self {
        Self::IDENTIDAD
    }
}

impl Matriz {
    pub const IDENTIDAD: Matriz = Matriz { a: 1.0, b: 0.0, c: 0.0, d: 1.0, e: 0.0, f: 0.0 };

    pub const fn new(a: f64, b: f64, c: f64, d: f64, e: f64, f: f64) -> Self {
        Self { a, b, c, d, e, f }
    }

    #[inline]
    pub fn aplicar(&self, p: Punto) -> Punto {
        Punto { x: self.a * p.x + self.c * p.y + self.e, y: self.b * p.x + self.d * p.y + self.f }
    }

    /// `m` aplicada primero y luego `self`: es lo que hace `cm` con la CTM (CTM' = m × CTM).
    pub fn tras(&self, m: &Matriz) -> Matriz {
        Matriz {
            a: m.a * self.a + m.b * self.c,
            b: m.a * self.b + m.b * self.d,
            c: m.c * self.a + m.d * self.c,
            d: m.c * self.b + m.d * self.d,
            e: m.e * self.a + m.f * self.c + self.e,
            f: m.e * self.b + m.f * self.d + self.f,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn composicion_como_cm() {
        // Trasladar y luego escalar (cm de escala dentro de una cm de traslación).
        let t = Matriz::new(1.0, 0.0, 0.0, 1.0, 10.0, 20.0);
        let s = Matriz::new(2.0, 0.0, 0.0, 3.0, 0.0, 0.0);
        let m = t.tras(&s);
        assert_eq!(m.aplicar(Punto::new(1.0, 1.0)), Punto::new(12.0, 23.0));
    }
}
