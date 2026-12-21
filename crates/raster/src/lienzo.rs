//! Lienzo RGB y rasterizador de cobertura por área.
//!
//! Cada arista recta suma a las celdas que cruza el área exacta que deja a su derecha (con
//! signo según su sentido); la suma acumulada por fila da la cobertura con signo de cada píxel.
//! Para un path sin solapes es la cobertura exacta. Con solapes dentro de un mismo píxel es una
//! aproximación (la fase 3 la sustituye por winding exacto por intervalos).

use crate::{Punto, Trayecto};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Regla {
    NoNulo,
    ParImpar,
}

pub struct Lienzo {
    ancho: usize,
    alto: usize,
    /// Color lineal en [0, 1], RGB intercalado.
    color: Vec<f32>,
    /// Acumulador de áreas: (ancho + 2) celdas por fila.
    acc: Vec<f64>,
    // Caja de las celdas tocadas en el relleno en curso.
    x0: usize,
    x1: usize,
    y0: usize,
    y1: usize,
}

impl Lienzo {
    /// Un lienzo blanco. Devuelve `None` si no hay memoria para él.
    pub fn new(ancho: usize, alto: usize) -> Option<Self> {
        let n = ancho.checked_mul(alto)?;
        let mut color = Vec::new();
        color.try_reserve_exact(n.checked_mul(3)?).ok()?;
        color.resize(n * 3, 1.0);
        let mut acc = Vec::new();
        let na = (ancho + 2).checked_mul(alto)?;
        acc.try_reserve_exact(na).ok()?;
        acc.resize(na, 0.0);
        Some(Self { ancho, alto, color, acc, x0: usize::MAX, x1: 0, y0: usize::MAX, y1: 0 })
    }

    pub fn ancho(&self) -> usize {
        self.ancho
    }
    pub fn alto(&self) -> usize {
        self.alto
    }

    /// El color de un píxel, en [0, 1].
    pub fn pixel(&self, x: usize, y: usize) -> [f32; 3] {
        let i = (y * self.ancho + x) * 3;
        [self.color[i], self.color[i + 1], self.color[i + 2]]
    }

    /// RGB de 8 bits, fila a fila de arriba abajo.
    pub fn rgb8(&self) -> Vec<u8> {
        self.color.iter().map(|&c| (c.clamp(0.0, 1.0) * 255.0 + 0.5) as u8).collect()
    }

    /// Rellena el path con un color y un alfa constantes.
    pub fn rellenar(&mut self, t: &Trayecto, regla: Regla, color: [f32; 3], alfa: f32) {
        if t.puntos.iter().any(|p| !p.es_finito()) {
            return; // un path con NaN o infinitos no tiene área definida
        }
        for (pts, _) in t.subtrayectos() {
            if pts.len() < 2 {
                continue;
            }
            for w in pts.windows(2) {
                self.arista(w[0], w[1]);
            }
            // Rellenar cierra implícitamente cada subpath.
            self.arista(pts[pts.len() - 1], pts[0]);
        }
        self.componer(regla, color, alfa);
    }

    /// Recorta la arista a la banda [0, alto] y la parte en x = 0 y x = ancho: lo que queda a la
    /// izquierda se proyecta sobre x = 0 (cubre toda la fila a su derecha) y lo de la derecha
    /// sobre x = ancho (no cubre nada visible).
    fn arista(&mut self, mut p: Punto, mut q: Punto) {
        let h = self.alto as f64;
        let w = self.ancho as f64;
        if p.y == q.y || (p.y <= 0.0 && q.y <= 0.0) || (p.y >= h && q.y >= h) {
            return;
        }
        let corte_y = |p: Punto, q: Punto, y: f64| Punto::new(p.x + (q.x - p.x) * (y - p.y) / (q.y - p.y), y);
        if p.y < 0.0 {
            p = corte_y(p, q, 0.0);
        } else if p.y > h {
            p = corte_y(p, q, h);
        }
        if q.y < 0.0 {
            q = corte_y(p, q, 0.0);
        } else if q.y > h {
            q = corte_y(p, q, h);
        }
        // Cortes en x = 0 y x = ancho, en orden a lo largo de la arista.
        let mut ts = [0.0f64; 4];
        let mut n = 0;
        ts[n] = 0.0;
        n += 1;
        for xb in [0.0, w] {
            if (p.x - xb) * (q.x - xb) < 0.0 {
                ts[n] = (xb - p.x) / (q.x - p.x);
                n += 1;
            }
        }
        ts[n] = 1.0;
        n += 1;
        ts[..n].sort_by(f64::total_cmp);
        let en = |t: f64| Punto::new(p.x + (q.x - p.x) * t, p.y + (q.y - p.y) * t);
        for k in 0..n - 1 {
            let (a, b) = (en(ts[k]), en(ts[k + 1]));
            let a = if k == 0 { p } else { a };
            let b = if k == n - 2 { q } else { b };
            let xm = 0.5 * (a.x + b.x);
            let fija = |x: f64| x.clamp(0.0, w);
            if xm <= 0.0 {
                self.linea(Punto::new(0.0, a.y), Punto::new(0.0, b.y));
            } else if xm >= w {
                self.linea(Punto::new(w, a.y), Punto::new(w, b.y));
            } else {
                self.linea(Punto::new(fija(a.x), a.y), Punto::new(fija(b.x), b.y));
            }
        }
    }

    /// Acumula el área de una arista ya dentro de [0, ancho] × [0, alto]. Es el algoritmo de
    /// font-rs: área exacta del trapecio que deja cada trozo de arista en cada celda.
    fn linea(&mut self, p0: Punto, p1: Punto) {
        if p0.y == p1.y {
            return;
        }
        let (dir, p0, p1) = if p0.y < p1.y { (1.0, p0, p1) } else { (-1.0, p1, p0) };
        let fila = self.ancho + 2;
        let dxdy = (p1.x - p0.x) / (p1.y - p0.y);
        let mut x = p0.x;
        let ya = (p0.y.max(0.0) as usize).min(self.alto);
        let yb = (p1.y.ceil().max(0.0) as usize).min(self.alto);
        if ya >= yb {
            return;
        }
        self.y0 = self.y0.min(ya);
        self.y1 = self.y1.max(yb);
        for y in ya..yb {
            let base = y * fila;
            let yf = y as f64;
            let dy = (yf + 1.0).min(p1.y) - yf.max(p0.y);
            if dy <= 0.0 {
                continue;
            }
            let xnext = x + dxdy * dy;
            let d = dy * dir;
            let (xa, xb) = if x < xnext { (x, xnext) } else { (xnext, x) };
            let xa_suelo = xa.floor();
            let xai = xa_suelo as usize;
            let xb_techo = xb.ceil();
            let xbi = xb_techo as usize;
            self.x0 = self.x0.min(xai);
            self.x1 = self.x1.max(xbi.max(xai + 1) + 1);
            if xbi <= xai + 1 {
                let xmf = 0.5 * (x + xnext) - xa_suelo;
                self.acc[base + xai] += d - d * xmf;
                self.acc[base + xai + 1] += d * xmf;
            } else {
                let s = 1.0 / (xb - xa);
                let xaf = xa - xa_suelo;
                let a0 = 0.5 * s * (1.0 - xaf) * (1.0 - xaf);
                let xbf = xb - xb_techo + 1.0;
                let am = 0.5 * s * xbf * xbf;
                self.acc[base + xai] += d * a0;
                if xbi == xai + 2 {
                    self.acc[base + xai + 1] += d * (1.0 - a0 - am);
                } else {
                    let a1 = s * (1.5 - xaf);
                    self.acc[base + xai + 1] += d * (a1 - a0);
                    for xi in xai + 2..xbi - 1 {
                        self.acc[base + xi] += d * s;
                    }
                    let a2 = a1 + (xbi - xai - 3) as f64 * s;
                    self.acc[base + xbi - 1] += d * (1.0 - a2 - am);
                }
                self.acc[base + xbi] += d * am;
            }
            x = xnext;
        }
    }

    /// Suma las áreas por fila, compone el color y deja el acumulador a cero.
    fn componer(&mut self, regla: Regla, color: [f32; 3], alfa: f32) {
        if self.y0 >= self.y1 {
            self.x0 = usize::MAX;
            self.x1 = 0;
            return;
        }
        let fila = self.ancho + 2;
        let x1 = self.x1.min(fila);
        for y in self.y0..self.y1 {
            let base = y * fila;
            let mut s = 0.0f64;
            for x in self.x0..x1 {
                s += self.acc[base + x];
                self.acc[base + x] = 0.0;
                if x >= self.ancho {
                    continue;
                }
                let c = match regla {
                    Regla::NoNulo => s.abs().min(1.0),
                    Regla::ParImpar => {
                        let m = s.abs() % 2.0;
                        if m > 1.0 { 2.0 - m } else { m }
                    }
                } as f32
                    * alfa;
                if c > 0.0 {
                    let i = (y * self.ancho + x) * 3;
                    for k in 0..3 {
                        let v = &mut self.color[i + k];
                        *v += (color[k] - *v) * c;
                    }
                }
            }
        }
        self.x0 = usize::MAX;
        self.x1 = 0;
        self.y0 = usize::MAX;
        self.y1 = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(x0: f64, y0: f64, x1: f64, y1: f64) -> Trayecto {
        let mut t = Trayecto::new();
        t.mover(Punto::new(x0, y0));
        t.linea(Punto::new(x1, y0));
        t.linea(Punto::new(x1, y1));
        t.linea(Punto::new(x0, y1));
        t.cerrar();
        t.terminar();
        t
    }

    fn cobertura(l: &Lienzo, x: usize, y: usize) -> f32 {
        1.0 - l.pixel(x, y)[0] // se pinta negro sobre blanco
    }

    #[test]
    fn rectangulo_con_bordes_fraccionarios() {
        let mut l = Lienzo::new(4, 4).expect("lienzo");
        l.rellenar(&rect(0.5, 0.25, 2.75, 3.0), Regla::NoNulo, [0.0; 3], 1.0);
        let c = |x, y| cobertura(&l, x, y);
        assert!((c(0, 0) - 0.5 * 0.75).abs() < 1e-6);
        assert!((c(1, 1) - 1.0).abs() < 1e-6);
        assert!((c(2, 1) - 0.75).abs() < 1e-6);
        assert!((c(2, 0) - 0.75 * 0.75).abs() < 1e-6);
        assert!(c(3, 1).abs() < 1e-6);
        assert!(c(1, 3).abs() < 1e-6);
    }

    #[test]
    fn triangulo_area_exacta() {
        // Triángulo rectángulo que corta la diagonal del píxel (0,0): cubre la mitad.
        let mut l = Lienzo::new(2, 2).expect("lienzo");
        let mut t = Trayecto::new();
        t.mover(Punto::new(0.0, 0.0));
        t.linea(Punto::new(1.0, 0.0));
        t.linea(Punto::new(0.0, 1.0));
        t.cerrar();
        t.terminar();
        l.rellenar(&t, Regla::NoNulo, [0.0; 3], 1.0);
        assert!((cobertura(&l, 0, 0) - 0.5).abs() < 1e-6);
        assert!(cobertura(&l, 1, 0).abs() < 1e-6);
    }

    #[test]
    fn fuera_del_lienzo_por_la_izquierda_y_arriba() {
        let mut l = Lienzo::new(3, 3).expect("lienzo");
        l.rellenar(&rect(-1e9, -5.0, 1.5, 1.5), Regla::NoNulo, [0.0; 3], 1.0);
        assert!((cobertura(&l, 0, 0) - 1.0).abs() < 1e-6);
        assert!((cobertura(&l, 1, 0) - 0.5).abs() < 1e-6);
        assert!((cobertura(&l, 1, 1) - 0.25).abs() < 1e-6);
        assert!(cobertura(&l, 2, 2).abs() < 1e-6);
    }

    #[test]
    fn par_impar_hace_agujero() {
        let mut l = Lienzo::new(4, 4).expect("lienzo");
        let mut t = rect(0.0, 0.0, 4.0, 4.0);
        let r2 = rect(1.0, 1.0, 3.0, 3.0);
        t.puntos.extend_from_slice(&r2.puntos);
        let off = t.puntos.len() - r2.puntos.len();
        t.subs.extend(r2.subs.iter().map(|&(i, f, c)| (i + off, f + off, c)));
        l.rellenar(&t, Regla::ParImpar, [0.0; 3], 1.0);
        assert!((cobertura(&l, 0, 0) - 1.0).abs() < 1e-6);
        assert!(cobertura(&l, 1, 1).abs() < 1e-6);
        assert!(cobertura(&l, 2, 2).abs() < 1e-6);
    }

    #[test]
    fn nan_no_pinta_ni_revienta() {
        let mut l = Lienzo::new(2, 2).expect("lienzo");
        l.rellenar(&rect(0.0, 0.0, f64::NAN, 2.0), Regla::NoNulo, [0.0; 3], 1.0);
        assert_eq!(l.pixel(0, 0), [1.0; 3]);
    }

    #[test]
    fn acumulador_queda_limpio() {
        let mut l = Lienzo::new(8, 8).expect("lienzo");
        l.rellenar(&rect(1.3, 1.7, 6.1, 5.2), Regla::NoNulo, [0.0; 3], 0.5);
        assert!(l.acc.iter().all(|&a| a == 0.0));
    }
}
