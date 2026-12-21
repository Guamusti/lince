//! Rejillas de texeles que se pintan con cualquier matriz promediando el área de cada píxel.

use std::sync::Arc;

use raster::{Capa, Matriz, Pintor, Punto, Px};

pub enum Texeles {
    /// Color sin premultiplicar y alfa.
    Bytes(Vec<[u8; 4]>),
    /// Premultiplicado.
    Reales(Vec<Px>),
}

pub struct Nivel {
    pub ancho: usize,
    pub alto: usize,
    pub t: Texeles,
}

impl Nivel {
    /// Texel premultiplicado.
    #[inline(always)]
    fn en(&self, x: usize, y: usize) -> Px {
        let i = y * self.ancho + x;
        match &self.t {
            Texeles::Bytes(v) => {
                let [r, g, b, a] = v[i].map(|v| v as f32 * (1.0 / 255.0));
                [r * a, g * a, b * a, a]
            }
            Texeles::Reales(v) => v[i],
        }
    }
}

/// Una textura con sus versiones a la mitad, a la cuarta parte…
pub struct Textura {
    pub niveles: Vec<Nivel>,
}

impl Textura {
    pub fn sola(ancho: usize, alto: usize, t: Texeles) -> Textura {
        Textura { niveles: vec![Nivel { ancho, alto, t }] }
    }

    /// Con todas las reducciones, para poder dibujarla muy pequeña.
    pub fn piramide(c: Capa) -> Textura {
        let mut t = Textura::sola(c.ancho, c.alto, Texeles::Reales(c.px));
        while let Some(n) = t.niveles.last()
            && n.ancho >= 2
            && n.alto >= 2
            && n.ancho.is_multiple_of(2)
            && n.alto.is_multiple_of(2)
        {
            let (w, h) = (n.ancho / 2, n.alto / 2);
            let mut v = Vec::with_capacity(w * h);
            for y in 0..h {
                for x in 0..w {
                    let q = [n.en(2 * x, 2 * y), n.en(2 * x + 1, 2 * y), n.en(2 * x, 2 * y + 1), n.en(2 * x + 1, 2 * y + 1)];
                    v.push(std::array::from_fn(|k| (q[0][k] + q[1][k] + q[2][k] + q[3][k]) * 0.25));
                }
            }
            t.niveles.push(Nivel { ancho: w, alto: h, t: Texeles::Reales(v) });
        }
        t
    }

    pub fn bytes(&self) -> usize {
        self.niveles.iter().map(|n| n.ancho * n.alto * if matches!(n.t, Texeles::Bytes(_)) { 4 } else { 16 }).sum()
    }
}

/// Una textura colocada en la página.
pub struct Colocada {
    pub t: Arc<Textura>,
    /// De píxeles a texeles del nivel 0.
    inv: Matriz,
}

impl Colocada {
    /// `m`: del cuadrado unidad (con la primera fila de texeles arriba, en y = 1) a píxeles.
    pub fn new(t: Arc<Textura>, m: &Matriz) -> Option<Colocada> {
        let n = &t.niveles[0];
        let (w, h) = (n.ancho as f64, n.alto as f64);
        let inv = Matriz::new(w, 0.0, 0.0, -h, 0.0, h).tras(&m.inversa()?);
        Some(Colocada { t, inv })
    }

    /// Con la matriz de píxeles a texeles ya hecha.
    pub fn directa(t: Arc<Textura>, inv: Matriz) -> Colocada {
        Colocada { t, inv }
    }
}

/// Pasa a color sin premultiplicar.
#[inline]
fn suelto(s: Px, peso: f32) -> Px {
    if s[3] <= 0.0 || peso <= 0.0 {
        return [0.0; 4];
    }
    let k = 1.0 / s[3];
    [s[0] * k, s[1] * k, s[2] * k, (s[3] / peso).min(1.0)]
}

/// Texeles que toca un intervalo, con lo que pisa de cada uno.
fn pesos(a: f64, b: f64, n: usize, sal: &mut Vec<(u32, f32)>) {
    let (a, b) = (a.min(b).clamp(0.0, n as f64), a.max(b).clamp(0.0, n as f64));
    let mut i = a.floor();
    while i < b {
        let p = (i + 1.0).min(b) - i.max(a);
        if p > 1e-9 {
            sal.push((i as u32, p as f32));
        }
        i += 1.0;
    }
}

impl Pintor for Colocada {
    fn fila(&self, x0: usize, y: usize, sal: &mut [Px]) {
        let m = &self.inv;
        if m.b == 0.0 && m.c == 0.0 && self.t.niveles.len() == 1 {
            return self.recta(x0, y, sal);
        }
        // Un nivel en el que el píxel no pise más de 4 texeles de lado, y 4 × 4 muestras.
        let lado = m.a.hypot(m.b).max(m.c.hypot(m.d));
        let k = ((lado / 4.0).log2().ceil().max(0.0) as usize).min(self.t.niveles.len() - 1);
        let n = &self.t.niveles[k];
        let e = 1.0 / (1u64 << k) as f64;
        let (w, h) = (n.ancho as f64, n.alto as f64);
        let mut pasos = [(0.0, 0.0); 16];
        for (i, p) in pasos.iter_mut().enumerate() {
            let q = m.vector(Punto::new((i % 4) as f64 * 0.25 + 0.125, (i / 4) as f64 * 0.25 + 0.125));
            *p = (q.x * e, q.y * e);
        }
        for (i, s) in sal.iter_mut().enumerate() {
            let p = m.aplicar(Punto::new((x0 + i) as f64, y as f64));
            let (px, py) = (p.x * e, p.y * e);
            let mut c = [0.0f32; 4];
            let mut hay = 0.0;
            for (dx, dy) in pasos {
                let (u, v) = (px + dx, py + dy);
                if u >= 0.0 && v >= 0.0 && u < w && v < h {
                    let t = n.en(u as usize, v as usize);
                    hay += 1.0;
                    for j in 0..4 {
                        c[j] += t[j];
                    }
                }
            }
            *s = suelto(c, hay);
        }
    }
}

impl Colocada {
    /// Sin giro: área exacta, por ejes separados.
    fn recta(&self, x0: usize, y: usize, sal: &mut [Px]) {
        let n = &self.t.niveles[0];
        let m = &self.inv;
        let mut filas = Vec::new();
        pesos(m.d * y as f64 + m.f, m.d * (y as f64 + 1.0) + m.f, n.alto, &mut filas);
        let mut cols = Vec::new();
        let mut fin = Vec::with_capacity(sal.len());
        for i in 0..sal.len() {
            let x = (x0 + i) as f64;
            pesos(m.a * x + m.e, m.a * (x + 1.0) + m.e, n.ancho, &mut cols);
            fin.push(cols.len());
        }
        sal.fill([0.0; 4]);
        let mut peso = vec![0.0f32; sal.len()];
        for &(v, pv) in &filas {
            let mut ini = 0;
            for ((s, w), &f) in sal.iter_mut().zip(&mut peso).zip(&fin) {
                let mut c = [0.0f32; 4];
                for &(u, pu) in &cols[ini..f] {
                    let t = n.en(u as usize, v as usize);
                    for j in 0..4 {
                        c[j] += t[j] * pu;
                    }
                    *w += pu * pv;
                }
                for j in 0..4 {
                    s[j] += c[j] * pv;
                }
                ini = f;
            }
        }
        for (s, w) in sal.iter_mut().zip(peso) {
            *s = suelto(*s, w);
        }
    }
}

/// Un color liso, u otro pintor, con el alfa de una máscara de imagen.
pub struct Calada {
    pub alfa: Arc<dyn Pintor>,
    pub color: Result<[f32; 3], Arc<dyn Pintor>>,
}

impl Pintor for Calada {
    fn fila(&self, x0: usize, y: usize, sal: &mut [Px]) {
        self.alfa.fila(x0, y, sal);
        match &self.color {
            Ok(c) => sal.iter_mut().for_each(|p| p[..3].copy_from_slice(c)),
            Err(q) => {
                let mut v = vec![[0.0; 4]; sal.len()];
                q.fila(x0, y, &mut v);
                for (p, c) in sal.iter_mut().zip(v) {
                    *p = [c[0], c[1], c[2], c[3] * p[3]];
                }
            }
        }
    }
}
