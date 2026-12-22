//! Mosaicos tabulados: un patrón es periódico, así que lo que vale un píxel solo depende de en qué punto
//! de la celda cae su centro. Es la celda promediada en la huella del píxel, y basta calcularlo una vez.

use crate::cobertura::Regla;
use crate::{Matriz, Pintor, Punto, Px, Trayecto, cobertura_de};

/// Casillas por píxel, y por lado de la celda como poco y como mucho.
const POR_PIXEL: f64 = 8.0;
const LADO_MIN: f64 = 64.0;
const LADO_MAX: f64 = 512.0;
/// Casillas de la huella de un píxel, como mucho: con más, la celda es demasiado pequeña o sesgada.
const TOPE_HUELLA: f64 = 1e6;

/// Cómo se tabula una celda de paso `paso` vista con la matriz `m` (de la celda a píxeles).
pub struct Rejilla {
    pub ancho: usize,
    pub alto: usize,
    /// De la celda a casillas.
    pub m: Matriz,
}

impl Rejilla {
    /// `esquina`, la de la celda, cae justo entre casillas: así las celdas vecinas casan sin rendijas (dos
    /// medias coberturas no tapan lo de debajo del todo).
    pub fn new(paso: (f64, f64), esquina: (f64, f64), m: &Matriz) -> Option<Rejilla> {
        let (px, py) = (paso.0.abs(), paso.1.abs());
        // Múltiplo de 8, para que también casen las mitades y los cuartos.
        let lado = |l: f64| ((l * POR_PIXEL / 8.0).ceil() * 8.0).clamp(LADO_MIN, LADO_MAX);
        let (n, k) = (lado(m.a.hypot(m.b) * px), lado(m.c.hypot(m.d) * py));
        let (ex, ey) = (n / px, k / py);
        let m = Matriz::new(ex, 0.0, 0.0, ey, -esquina.0 * ex, -esquina.1 * ey);
        let r = Rejilla { ancho: n as usize, alto: k as usize, m };
        r.m.es_finita().then_some(r)
    }
}

/// En cada esquina de casilla, el color (premultiplicado) de un píxel centrado ahí.
pub struct Tabla {
    ancho: usize,
    alto: usize,
    v: Vec<Px>,
}

impl Tabla {
    /// Promedia una celda ya dibujada en su rejilla con la huella de un píxel.
    pub fn new(r: &Rejilla, celda: &[Px], m: &Matriz) -> Option<Tabla> {
        let (n, k) = (r.ancho, r.alto);
        let q = r.m.tras(&m.inversa()?);
        // La huella: el cuadrado del píxel llevado a casillas, un paralelogramo.
        let (u, v) = (q.vector(Punto::new(0.5, 0.0)), q.vector(Punto::new(0.0, 0.5)));
        let (rx, ry) = ((u.x.abs() + v.x.abs()).ceil(), (u.y.abs() + v.y.abs()).ceil());
        let cabe = rx * ry * 4.0 <= TOPE_HUELLA;
        if !cabe {
            return None;
        }
        let (w, h) = (2 * rx as usize, 2 * ry as usize);
        let mut t = Trayecto::new();
        t.poligono(
            [(-1.0, -1.0), (1.0, -1.0), (1.0, 1.0), (-1.0, 1.0)]
                .map(|(a, b)| Punto::new(rx + a * u.x + b * v.x, ry + a * u.y + b * v.y)),
        );
        // Lo que se sale de la celda vuelve por el otro lado.
        let mut pesos = vec![0.0f32; n * k];
        let mut total = 0.0;
        for (i, c) in cobertura_de(&t, w, h, Regla::NoNulo).into_iter().enumerate().filter(|c| c.1 > 0.0) {
            let vuelta = |a: usize, r: f64, n: usize| (a as i64 - r as i64).rem_euclid(n as i64) as usize;
            pesos[vuelta(i / w, ry, k) * n + vuelta(i % w, rx, n)] += c;
            total += c as f64;
        }
        if total <= 0.0 {
            return None;
        }
        let mut s = vec![[0.0; 4]; n * k];
        let suma = |s: &mut [Px], c: &[Px], p: f32| {
            for (a, b) in s.iter_mut().zip(c) {
                for i in 0..4 {
                    a[i] += b[i] * p;
                }
            }
        };
        for (i, &p) in pesos.iter().enumerate().filter(|p| *p.1 > 0.0) {
            let p = (p as f64 / total) as f32;
            let (dx, dy) = (i % n, i / n);
            for y in 0..k {
                let c = &celda[(y + dy) % k * n..][..n];
                let (a, b) = s[y * n..][..n].split_at_mut(n - dx);
                suma(a, &c[dx..], p);
                suma(b, &c[..dx], p);
            }
        }
        Some(Tabla { ancho: n, alto: k, v: s })
    }

    /// Entre las cuatro esquinas de la casilla, en proporción.
    #[inline]
    fn en(&self, x: f64, y: f64) -> Px {
        let (n, k) = (self.ancho as f64, self.alto as f64);
        let (x, y) = (x - (x / n).floor() * n, y - (y / k).floor() * k);
        let (i, j) = ((x as usize).min(self.ancho - 1), (y as usize).min(self.alto - 1));
        let (fx, fy) = ((x - i as f64) as f32, (y - j as f64) as f32);
        let (i2, j2) = (if i + 1 == self.ancho { 0 } else { i + 1 }, if j + 1 == self.alto { 0 } else { j + 1 });
        let (a, b) = (&self.v[j * self.ancho..], &self.v[j2 * self.ancho..]);
        std::array::from_fn(|c| {
            let (p, q) = (a[i][c] + (a[i2][c] - a[i][c]) * fx, b[i][c] + (b[i2][c] - b[i][c]) * fx);
            p + (q - p) * fy
        })
    }
}

/// Pinta un mosaico tabulado.
pub struct Tabulado {
    pub tabla: std::sync::Arc<Tabla>,
    /// De píxeles a casillas.
    pub m: Matriz,
}

impl Pintor for Tabulado {
    fn fila(&self, x0: usize, y: usize, sal: &mut [Px]) {
        let p = self.m.aplicar(Punto::new(x0 as f64 + 0.5, y as f64 + 0.5));
        for (i, s) in sal.iter_mut().enumerate() {
            let q = self.tabla.en(p.x + self.m.a * i as f64, p.y + self.m.b * i as f64);
            let k = if q[3] > 0.0 { 1.0 / q[3] } else { 0.0 };
            *s = [q[0] * k, q[1] * k, q[2] * k, q[3].min(1.0)];
        }
    }
}
