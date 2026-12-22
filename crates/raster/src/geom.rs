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

/// Un rectángulo alineado con los ejes.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Caja {
    pub x0: f64,
    pub y0: f64,
    pub x1: f64,
    pub y1: f64,
}

impl Caja {
    pub const VACIA: Caja =
        Caja { x0: f64::INFINITY, y0: f64::INFINITY, x1: f64::NEG_INFINITY, y1: f64::NEG_INFINITY };
    pub const TODO: Caja =
        Caja { x0: f64::NEG_INFINITY, y0: f64::NEG_INFINITY, x1: f64::INFINITY, y1: f64::INFINITY };

    pub const fn new(x0: f64, y0: f64, x1: f64, y1: f64) -> Self {
        Self { x0, y0, x1, y1 }
    }
    #[inline]
    pub fn meter(&mut self, p: Punto) {
        self.x0 = self.x0.min(p.x);
        self.y0 = self.y0.min(p.y);
        self.x1 = self.x1.max(p.x);
        self.y1 = self.y1.max(p.y);
    }
    #[inline]
    pub fn es_vacia(&self) -> bool {
        // Escrito así para que un NaN cuente como vacía.
        !(self.x0 <= self.x1 && self.y0 <= self.y1)
    }
    #[inline]
    pub fn cortar(&self, o: &Caja) -> Caja {
        Caja { x0: self.x0.max(o.x0), y0: self.y0.max(o.y0), x1: self.x1.min(o.x1), y1: self.y1.min(o.y1) }
    }
    #[inline]
    pub fn unir(&self, o: &Caja) -> Caja {
        Caja { x0: self.x0.min(o.x0), y0: self.y0.min(o.y0), x1: self.x1.max(o.x1), y1: self.y1.max(o.y1) }
    }
    #[inline]
    pub fn crecer(&self, d: f64) -> Caja {
        Caja { x0: self.x0 - d, y0: self.y0 - d, x1: self.x1 + d, y1: self.y1 + d }
    }
    #[inline]
    pub fn toca(&self, o: &Caja) -> bool {
        self.x0 <= o.x1 && o.x0 <= self.x1 && self.y0 <= o.y1 && o.y0 <= self.y1
    }
    #[inline]
    pub fn contiene(&self, o: &Caja) -> bool {
        self.x0 <= o.x0 && self.y0 <= o.y0 && self.x1 >= o.x1 && self.y1 >= o.y1
    }
    pub fn ancho(&self) -> f64 {
        self.x1 - self.x0
    }
    pub fn alto(&self) -> f64 {
        self.y1 - self.y0
    }
    pub fn esquinas(&self) -> [Punto; 4] {
        [
            Punto::new(self.x0, self.y0),
            Punto::new(self.x1, self.y0),
            Punto::new(self.x1, self.y1),
            Punto::new(self.x0, self.y1),
        ]
    }
    /// Caja de la imagen de esta por una matriz.
    #[inline]
    pub fn por(&self, m: &Matriz) -> Caja {
        if m.b == 0.0 && m.c == 0.0 && self.x0 <= self.x1 && self.y0 <= self.y1 {
            let (ax, bx) = (m.a * self.x0 + m.e, m.a * self.x1 + m.e);
            let (ay, by) = (m.d * self.y0 + m.f, m.d * self.y1 + m.f);
            return Caja::new(ax.min(bx), ay.min(by), ax.max(bx), ay.max(by));
        }
        let mut c = Caja::VACIA;
        for p in self.esquinas() {
            c.meter(m.aplicar(p));
        }
        c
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

    /// La parte lineal, sin traslación.
    #[inline]
    pub fn vector(&self, p: Punto) -> Punto {
        Punto { x: self.a * p.x + self.c * p.y, y: self.b * p.x + self.d * p.y }
    }

    pub const fn escala(s: f64) -> Self {
        Self { a: s, b: 0.0, c: 0.0, d: s, e: 0.0, f: 0.0 }
    }

    pub const fn mover(x: f64, y: f64) -> Self {
        Self { a: 1.0, b: 0.0, c: 0.0, d: 1.0, e: x, f: y }
    }

    pub fn det(&self) -> f64 {
        self.a * self.d - self.b * self.c
    }

    pub fn es_finita(&self) -> bool {
        [self.a, self.b, self.c, self.d, self.e, self.f].iter().all(|v| v.is_finite())
    }

    /// `None` si no tiene inversa (aplasta el plano).
    pub fn inversa(&self) -> Option<Matriz> {
        let d = self.det();
        let i = 1.0 / d;
        if d == 0.0 || !i.is_finite() || !self.es_finita() {
            return None;
        }
        Some(Matriz {
            a: self.d * i,
            b: -self.b * i,
            c: -self.c * i,
            d: self.a * i,
            e: (self.c * self.f - self.d * self.e) * i,
            f: (self.b * self.e - self.a * self.f) * i,
        })
    }

    /// Cuánto agranda como mucho una longitud (norma espectral).
    #[inline]
    pub fn escala_max(&self) -> f64 {
        if self.b == 0.0 && self.c == 0.0 && self.a.is_finite() && self.d.is_finite() {
            return self.a.abs().max(self.d.abs());
        }
        if self.a == 0.0 && self.d == 0.0 && self.b.is_finite() && self.c.is_finite() {
            return self.b.abs().max(self.c.abs());
        }
        let (e, f) = ((self.a + self.d) * 0.5, (self.a - self.d) * 0.5);
        let (g, h) = ((self.b + self.c) * 0.5, (self.b - self.c) * 0.5);
        e.hypot(h) + f.hypot(g)
    }

    /// Escala media: raíz del factor de área.
    #[inline]
    pub fn escala_media(&self) -> f64 {
        self.det().abs().sqrt()
    }

    /// Giro y escala uniforme, sin sesgo (con o sin reflejo).
    #[inline]
    pub fn es_semejanza(&self) -> bool {
        let e = 1e-9 * (self.a.abs() + self.b.abs() + self.c.abs() + self.d.abs());
        ((self.a - self.d).abs() <= e && (self.b + self.c).abs() <= e)
            || ((self.a + self.d).abs() <= e && (self.b - self.c).abs() <= e)
    }

    /// `m` aplicada primero y luego `self`: es lo que hace `cm` con la CTM (CTM' = m × CTM).
    #[inline]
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
