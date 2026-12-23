//! Rejillas de texeles que se pintan con cualquier matriz promediando el área de cada píxel.

use std::ops::Range;
use std::sync::{Arc, OnceLock};

use raster::{Capa, Matriz, Pintor, Punto, Px, Reparto};

use crate::repartir::por_trozos;

pub enum Texeles {
    /// Color sin premultiplicar y alfa.
    Bytes(Vec<[u8; 4]>),
    /// Premultiplicado.
    Reales(Vec<Px>),
}

#[inline(always)]
fn de_bytes(t: [u8; 4]) -> Px {
    let [r, g, b, a] = t.map(|v| v as f32 * (1.0 / 255.0));
    [r * a, g * a, b * a, a]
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
            Texeles::Bytes(v) => de_bytes(v[i]),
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
    pub fn piramide(c: Capa, reparto: Reparto) -> Textura {
        let mut t = Textura::sola(c.ancho, c.alto, Texeles::Reales(c.px));
        while let Some(n) = t.niveles.last()
            && n.ancho >= 2
            && n.alto >= 2
            && n.ancho.is_multiple_of(2)
            && n.alto.is_multiple_of(2)
        {
            let (w, h) = (n.ancho / 2, n.alto / 2);
            let mut v = vec![[0.0; 4]; w * h];
            por_trozos(&mut v, w * 16, reparto, |k, v| {
                for (i, p) in v.iter_mut().enumerate() {
                    let (x, y) = (2 * (i % w), 2 * (k * 16 + i / w));
                    let q = [n.en(x, y), n.en(x + 1, y), n.en(x, y + 1), n.en(x + 1, y + 1)];
                    *p = std::array::from_fn(|k| (q[0][k] + q[1][k] + q[2][k] + q[3][k]) * 0.25);
                }
            });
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
    /// Los texeles de cada columna de píxeles, si la imagen no gira: valen para todas las filas.
    columnas: OnceLock<Option<Columnas>>,
    /// Una muestra bilineal por píxel, para cuando los píxeles ya son más finos que los de la página.
    pub suave: bool,
}

/// Los texeles que pisa cada píxel de una fila, seguidos.
struct Columnas {
    x0: usize,
    t: Vec<(u32, f32)>,
    /// Dónde acaban en `t` los de cada píxel, y cuánto pesan entre todos.
    fin: Vec<(u32, f32)>,
}

/// Columnas que se guardan como mucho; una imagen más ancha las calcula en cada fila.
const TOPE_COLUMNAS: f64 = 16384.0;

impl Colocada {
    /// `m`: del cuadrado unidad (con la primera fila de texeles arriba, en y = 1) a píxeles.
    pub fn new(t: Arc<Textura>, m: &Matriz) -> Option<Colocada> {
        let n = &t.niveles[0];
        let (w, h) = (n.ancho as f64, n.alto as f64);
        let inv = Matriz::new(w, 0.0, 0.0, -h, 0.0, h).tras(&m.inversa()?);
        Some(Colocada::directa(t, inv))
    }

    /// Con la matriz de píxeles a texeles ya hecha.
    pub fn directa(t: Arc<Textura>, inv: Matriz) -> Colocada {
        Colocada { t, inv, columnas: OnceLock::new(), suave: false }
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

/// Los `i` de `0..n` en los que `a + b·i` está entre 0 y `tope`, con un poco de margen para el redondeo.
fn entre(a: f64, b: f64, tope: f64, n: usize) -> Range<usize> {
    const MARGEN: f64 = 1e-3;
    let (lo, hi) = (MARGEN - a, tope - MARGEN - a);
    if lo > hi || !(a + b * n as f64).is_finite() {
        return 0..0;
    }
    if b == 0.0 {
        return if lo <= 0.0 && hi >= 0.0 { 0..n } else { 0..0 };
    }
    let (x, y) = if b > 0.0 { (lo / b, hi / b) } else { (hi / b, lo / b) };
    let ini = x.ceil().clamp(0.0, n as f64) as usize;
    ini..((y.floor() + 1.0).clamp(0.0, n as f64) as usize).max(ini)
}

impl Pintor for Colocada {
    fn fila(&self, x0: usize, y: usize, sal: &mut [Px]) {
        let m = &self.inv;
        if m.b == 0.0 && m.c == 0.0 && self.t.niveles.len() == 1 {
            return self.recta(x0, y, sal);
        }
        if self.suave {
            return self.bilineal(x0, y, sal);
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
    /// Del nivel en el que un píxel pisa entre 0,75 y 1,5 texeles.
    fn bilineal(&self, x0: usize, y: usize, sal: &mut [Px]) {
        // Con el tipo de los texeles ya sabido en cada bucle.
        let n = &self.t.niveles[self.nivel_suave()];
        match &n.t {
            Texeles::Bytes(t) => self.interpolar(x0, y, sal, |i| de_bytes(t[i])),
            Texeles::Reales(t) => self.interpolar(x0, y, sal, |i| t[i]),
        }
    }

    fn nivel_suave(&self) -> usize {
        let m = &self.inv;
        let lado = m.a.hypot(m.b).max(m.c.hypot(m.d));
        ((lado / 1.5).log2().ceil().max(0.0) as usize).min(self.t.niveles.len() - 1)
    }

    #[inline(always)]
    fn interpolar(&self, x0: usize, y: usize, sal: &mut [Px], en: impl Fn(usize) -> Px) {
        let m = &self.inv;
        let k = self.nivel_suave();
        let n = &self.t.niveles[k];
        let e = 1.0 / (1u64 << k) as f64;
        let p = m.aplicar(Punto::new(x0 as f64 + 0.5, y as f64 + 0.5));
        let (u0, v0) = (p.x * e - 0.5, p.y * e - 0.5);
        let (du, dv) = (m.a * e, m.b * e);
        // `q`: los cuatro texeles; `fu` y `fv`, lo que hay desde el primero.
        let mezclar = |q: [Px; 4], fu: f32, fv: f32| {
            suelto(
                std::array::from_fn(|k| {
                    let (x, y) = (q[0][k] + (q[1][k] - q[0][k]) * fu, q[2][k] + (q[3][k] - q[2][k]) * fu);
                    x + (y - x) * fv
                }),
                1.0,
            )
        };
        // Los que tienen los cuatro dentro, con un margen: ahí basta con ir sumando en coma fija.
        let (w, h) = (n.ancho as f64 - 1.0, n.alto as f64 - 1.0);
        let dentro = {
            let (a, b) = (entre(u0, du, w, sal.len()), entre(v0, dv, h, sal.len()));
            let ini = a.start.max(b.start);
            ini..a.end.min(b.end).max(ini)
        };
        let borde = |i: usize| {
            let u = (u0 + du * i as f64).clamp(0.0, w);
            let v = (v0 + dv * i as f64).clamp(0.0, h);
            let (a, b) = (u as usize, v as usize);
            let (c, d) = ((a + 1).min(n.ancho - 1), (b + 1).min(n.alto - 1));
            let (fu, fv) = ((u - a as f64) as f32, (v - b as f64) as f32);
            let (b, d) = (b * n.ancho, d * n.ancho);
            mezclar([en(b + a), en(b + c), en(d + a), en(d + c)], fu, fv)
        };
        let fijo = |v: f64| (v * (1u64 << 32) as f64) as i64;
        let fraccion = |v: i64| (v as u32 >> 8) as i32 as f32 * (1.0 / (1 << 24) as f32);
        let (iu, iv) = (fijo(du), fijo(dv));
        let i = dentro.start as f64;
        let (mut u, mut v) = (fijo(u0 + du * i), fijo(v0 + dv * i));
        let (antes, resto) = sal.split_at_mut(dentro.start);
        let (medio, fin) = resto.split_at_mut(dentro.len());
        antes.iter_mut().enumerate().for_each(|(i, s)| *s = borde(i));
        for s in medio {
            let i = (v >> 32) as usize * n.ancho + (u >> 32) as usize;
            let j = i + n.ancho;
            *s = mezclar([en(i), en(i + 1), en(j), en(j + 1)], fraccion(u), fraccion(v));
            (u, v) = (u + iu, v + iv);
        }
        fin.iter_mut().enumerate().for_each(|(i, s)| *s = borde(dentro.end + i));
    }

    fn columnas(&self, x0: usize, n: usize) -> Columnas {
        let (m, ancho) = (&self.inv, self.t.niveles[0].ancho);
        let (mut t, mut fin) = (Vec::new(), Vec::with_capacity(n));
        let mut ini = 0;
        for i in 0..n {
            let x = (x0 + i) as f64;
            pesos(m.a * x + m.e, m.a * (x + 1.0) + m.e, ancho, &mut t);
            fin.push((t.len() as u32, t[ini..].iter().map(|t| t.1).sum()));
            ini = t.len();
        }
        Columnas { x0, t, fin }
    }

    /// Las de todos los píxeles que toca la imagen.
    fn todas(&self) -> Option<Columnas> {
        let (m, w) = (&self.inv, self.t.niveles[0].ancho as f64);
        let (a, b) = (-m.e / m.a, (w - m.e) / m.a);
        let (a, b) = (a.min(b).floor().max(0.0), a.max(b).ceil().min(1e9));
        (b > a && b - a <= TOPE_COLUMNAS).then(|| self.columnas(a as usize, (b - a) as usize))
    }

    /// Sin giro: área exacta, por ejes separados. Primero se juntan las filas de texeles que pisa la de
    /// píxeles, y luego las columnas de cada píxel.
    fn recta(&self, x0: usize, y: usize, sal: &mut [Px]) {
        let n = &self.t.niveles[0];
        let m = &self.inv;
        sal.fill([0.0; 4]);
        let mut filas = Vec::new();
        pesos(m.d * y as f64 + m.f, m.d * (y as f64 + 1.0) + m.f, n.alto, &mut filas);
        let suya;
        let (c, sal) = match self.columnas.get_or_init(|| self.todas()) {
            Some(c) => {
                // Fuera de la imagen no hay nada que pintar.
                let desde = c.x0.saturating_sub(x0).min(sal.len());
                let hasta = (c.x0 + c.fin.len()).saturating_sub(x0).clamp(desde, sal.len());
                (c, &mut sal[desde..hasta])
            }
            None => {
                suya = self.columnas(x0, sal.len());
                (&suya, sal)
            }
        };
        let i0 = x0.saturating_sub(c.x0);
        let fin = &c.fin[i0..][..sal.len()];
        let ini = if i0 > 0 { c.fin[i0 - 1].0 as usize } else { 0 };
        let t = &c.t[ini..fin.last().map_or(ini, |f| f.0 as usize)];
        // La imagen puede ir de derecha a izquierda, y dentro de cada píxel los texeles van al derecho.
        let (u0, u1) = t.iter().fold((u32::MAX, 0), |(a, b), t| (a.min(t.0), b.max(t.0 + 1)));
        if u0 >= u1 {
            return;
        }
        let (u0, u1) = (u0 as usize, u1 as usize);
        let mut junta = vec![[0.0f32; 4]; u1 - u0];
        for &(v, pv) in &filas {
            let r = v as usize * n.ancho + u0..v as usize * n.ancho + u1;
            match &n.t {
                Texeles::Bytes(t) => {
                    let pv = pv * (1.0 / 255.0);
                    for (s, t) in junta.iter_mut().zip(&t[r]) {
                        let a = t[3] as f32 * (1.0 / 255.0) * pv;
                        let c = [t[0] as f32 * a, t[1] as f32 * a, t[2] as f32 * a, 255.0 * a];
                        s.iter_mut().zip(c).for_each(|(s, c)| *s += c);
                    }
                }
                Texeles::Reales(t) => {
                    for (s, t) in junta.iter_mut().zip(&t[r]) {
                        s.iter_mut().zip(t).for_each(|(s, t)| *s += t * pv);
                    }
                }
            }
        }
        let alto: f32 = filas.iter().map(|f| f.1).sum();
        let mut desde = ini;
        for (s, &(f, ancho)) in sal.iter_mut().zip(fin) {
            let mut c = [0.0f32; 4];
            for &(u, pu) in &t[desde - ini..f as usize - ini] {
                let j = &junta[u as usize - u0];
                c.iter_mut().zip(j).for_each(|(c, j)| *c += j * pu);
            }
            *s = suelto(c, ancho * alto);
            desde = f as usize;
        }
    }
}

/// Un color liso, u otro pintor, con el alfa de una máscara de imagen.
pub struct Calada {
    pub alfa: Arc<dyn Pintor>,
    pub color: Result<[f32; 3], Arc<dyn Pintor>>,
    /// `/Matte`: el color con el que la imagen viene ya mezclada, que hay que quitarle (11.6.5.3).
    pub mate: Option<[f32; 3]>,
}

impl Pintor for Calada {
    fn fila(&self, x0: usize, y: usize, sal: &mut [Px]) {
        self.alfa.fila(x0, y, sal);
        match &self.color {
            Ok(c) => sal.iter_mut().for_each(|p| p[..3].copy_from_slice(c)),
            Err(q) => {
                let mut v = vec![[0.0; 4]; sal.len()];
                q.fila(x0, y, &mut v);
                for (p, mut c) in sal.iter_mut().zip(v) {
                    if let Some(m) = &self.mate
                        && p[3] > 0.0
                    {
                        for (c, m) in c.iter_mut().zip(m) {
                            *c = (m + (*c - m) / p[3]).clamp(0.0, 1.0);
                        }
                    }
                    *p = [c[0], c[1], c[2], c[3] * p[3]];
                }
            }
        }
    }
}
