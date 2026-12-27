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

    /// Transpone una textura de un solo nivel (para imágenes giradas 90°/270° ya reducidas a la rejilla de la página).
    pub fn transponer(self, reparto: Reparto) -> Textura {
        // Cada tarea escribe filas completas de la salida y lee segmentos contiguos de la entrada.
        // Limitar las filas abiertas a la vez evita saltar por toda la imagen en cada columna.
        fn girar<T: Copy + Default + Send + Sync>(v: &[T], w: usize, h: usize, reparto: Reparto) -> Vec<T> {
            const FILAS: usize = 32;
            let mut sal = vec![T::default(); v.len()];
            if w == 0 || h == 0 {
                return sal;
            }
            por_trozos(&mut sal, FILAS * h, reparto, |k, filas| {
                let x = k * FILAS;
                let n = filas.len() / h;
                for (y, src) in v.chunks_exact(w).enumerate() {
                    for (dst, &p) in filas.chunks_exact_mut(h).zip(&src[x..x + n]) {
                        dst[y] = p;
                    }
                }
            });
            sal
        }
        let n = &self.niveles[0];
        let (w, h) = (n.ancho, n.alto);
        let t = match &n.t {
            Texeles::Bytes(v) => Texeles::Bytes(girar(v, w, h, reparto)),
            Texeles::Reales(v) => Texeles::Reales(girar(v, w, h, reparto)),
        };
        Textura::sola(h, w, t)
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

/// Los texeles que pisa cada píxel de una fila, seguidos, con pesos ya normalizados por píxel.
struct Columnas {
    x0: usize,
    t: Vec<(u32, f32)>,
    /// Dónde acaban en `t` los de cada píxel.
    fin: Vec<u32>,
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

    /// Nivel de la pirámide para muestreo recto: conserva al menos 2–4 texeles/px en ambos ejes.
    #[inline]
    fn nivel_recto(&self) -> usize {
        if self.t.niveles.len() <= 1 {
            return 0;
        }
        let m = &self.inv;
        let lado = m.a.abs().min(m.d.abs());
        ((lado / 4.0).log2().ceil().max(0.0) as usize).min(self.t.niveles.len() - 1)
    }

    /// Nivel de la pirámide para muestreo girado 90°/270°.
    #[inline]
    fn nivel_girado(&self) -> usize {
        if self.t.niveles.len() <= 1 {
            return 0;
        }
        let m = &self.inv;
        let lado = m.b.abs().min(m.c.abs());
        ((lado / 4.0).log2().ceil().max(0.0) as usize).min(self.t.niveles.len() - 1)
    }
}

/// Pasa a color sin premultiplicar.
#[inline(always)]
fn suelto(s: Px, peso: f32) -> Px {
    if s[3] <= 0.0 || peso <= 0.0 {
        return [0.0; 4];
    }
    let [r, g, b] = raster::desmultiplicar(s);
    [r, g, b, (s[3] / peso).min(1.0)]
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
        if self.suave {
            return self.bilineal(x0, y, sal);
        }
        if m.b == 0.0 && m.c == 0.0 {
            if m.a == 1.0 && m.d == 1.0 && m.e.fract() == 0.0 && m.f.fract() == 0.0 {
                return self.copia_1a1(x0, y, sal);
            }
            return self.recta(x0, y, sal);
        }
        if m.a == 0.0 && m.d == 0.0 {
            return self.recta_girada(x0, y, sal);
        }
        self.fila_4x4(x0, y, sal);
    }

    fn bloque(&self, x0: usize, y0: usize, ancho: usize, alto: usize, sal: &mut [Px]) {
        let m = &self.inv;
        if !self.suave
            && m.b == 0.0
            && m.c == 0.0
            && !(m.a == 1.0 && m.d == 1.0 && m.e.fract() == 0.0 && m.f.fract() == 0.0)
        {
            let k = self.nivel_recto();
            let n = &self.t.niveles[k];
            let esc = 1.0 / (1u64 << k) as f64;
            let (md, mf) = (m.d * esc, m.f * esc);
            let mut filas = Vec::new();
            let mut junta = Vec::new();
            let mut fila_prev: Option<u32> = None;
            let mut vacia_prev = false;
            for f in 0..alto {
                let y = y0 + f;
                filas.clear();
                pesos(md * y as f64 + mf, md * (y as f64 + 1.0) + mf, n.alto, &mut filas);
                if filas.is_empty() {
                    sal[f * ancho..(f + 1) * ancho].fill([0.0; 4]);
                    fila_prev = None;
                    vacia_prev = true;
                    continue;
                }
                // Si la fila actual pisa únicamente la misma fila de texeles que la anterior,
                // los pesos normalizados son idénticos (1.0): basta copiar la fila ya remuestreada.
                if filas.len() == 1 && fila_prev == Some(filas[0].0) && f > 0 && !vacia_prev {
                    let (ant, act) = sal.split_at_mut(f * ancho);
                    act[..ancho].copy_from_slice(&ant[(f - 1) * ancho..]);
                    continue;
                }
                vacia_prev = false;
                fila_prev = if filas.len() == 1 { Some(filas[0].0) } else { None };
                self.recta_con_filas(k, x0, &mut sal[f * ancho..(f + 1) * ancho], &filas, &mut junta);
            }
            return;
        }
        if !self.suave && m.a == 0.0 && m.d == 0.0 {
            let k = self.nivel_girado();
            let n = &self.t.niveles[k];
            let esc = 1.0 / (1u64 << k) as f64;
            let (mc, me) = (m.c * esc, m.e * esc);
            let mut cols_u = Vec::new();
            let mut prev_u: Option<u32> = None;
            let mut vacia_prev = false;
            for f in 0..alto {
                let y = y0 + f;
                cols_u.clear();
                pesos(mc * y as f64 + me, mc * (y as f64 + 1.0) + me, n.ancho, &mut cols_u);
                if cols_u.is_empty() {
                    sal[f * ancho..(f + 1) * ancho].fill([0.0; 4]);
                    prev_u = None;
                    vacia_prev = true;
                    continue;
                }
                if cols_u.len() == 1 && prev_u == Some(cols_u[0].0) && f > 0 && !vacia_prev {
                    let (ant, act) = sal.split_at_mut(f * ancho);
                    act[..ancho].copy_from_slice(&ant[(f - 1) * ancho..]);
                    continue;
                }
                vacia_prev = false;
                prev_u = if cols_u.len() == 1 { Some(cols_u[0].0) } else { None };
                self.recta_girada_con(k, x0, &mut sal[f * ancho..(f + 1) * ancho], &mut cols_u);
            }
            return;
        }
        for f in 0..alto {
            self.fila(x0, y0 + f, &mut sal[f * ancho..(f + 1) * ancho]);
        }
    }
}

impl Colocada {
    /// Un nivel en el que el píxel no pise más de 4 texeles de lado, y 4 × 4 muestras.
    fn fila_4x4(&self, x0: usize, y: usize, sal: &mut [Px]) {
        let m = &self.inv;
        let lado = m.a.hypot(m.b).max(m.c.hypot(m.d));
        let k = ((lado / 4.0).log2().ceil().max(0.0) as usize).min(self.t.niveles.len() - 1);
        let n = &self.t.niveles[k];
        match &n.t {
            Texeles::Bytes(t) => self.muestrear_4x4(k, n.ancho, n.alto, x0, y, sal, |i| de_bytes(t[i])),
            Texeles::Reales(t) => self.muestrear_4x4(k, n.ancho, n.alto, x0, y, sal, |i| t[i]),
        }
    }

    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    fn muestrear_4x4(
        &self,
        k: usize,
        ancho: usize,
        alto: usize,
        x0: usize,
        y: usize,
        sal: &mut [Px],
        en: impl Fn(usize) -> Px,
    ) {
        let m = &self.inv;
        let e = 1.0 / (1u64 << k) as f64;
        let (w, h) = (ancho as f64, alto as f64);
        let mut pasos = [(0.0f64, 0.0f64); 16];
        let (mut min_dx, mut max_dx) = (f64::INFINITY, f64::NEG_INFINITY);
        let (mut min_dy, mut max_dy) = (f64::INFINITY, f64::NEG_INFINITY);
        for (i, p) in pasos.iter_mut().enumerate() {
            let q = m.vector(Punto::new((i % 4) as f64 * 0.25 + 0.125, (i / 4) as f64 * 0.25 + 0.125));
            let (dx, dy) = (q.x * e, q.y * e);
            *p = (dx, dy);
            min_dx = min_dx.min(dx);
            max_dx = max_dx.max(dx);
            min_dy = min_dy.min(dy);
            max_dy = max_dy.max(dy);
        }
        let p0 = m.aplicar(Punto::new(x0 as f64, y as f64));
        let (px0, py0) = (p0.x * e, p0.y * e);
        let (dpx, dpy) = (m.a * e, m.b * e);

        // Rango interior donde las 16 muestras caen seguro dentro de [0, w) × [0, h):
        // sin comprobación de límites ni contador variable (`hay = 16.0` constante).
        let dentro = if ancho < (1 << 30) && alto < (1 << 30) {
            let ru = entre(px0 + min_dx, dpx, w - (max_dx - min_dx), sal.len());
            let rv = entre(py0 + min_dy, dpy, h - (max_dy - min_dy), sal.len());
            let ini = ru.start.max(rv.start);
            ini..ru.end.min(rv.end).max(ini)
        } else {
            0..0
        };

        let borde = |i: usize| -> Px {
            let px = px0 + dpx * i as f64;
            let py = py0 + dpy * i as f64;
            let mut c = [0.0f32; 4];
            let mut hay = 0.0f32;
            for (dx, dy) in pasos {
                let (u, v) = (px + dx, py + dy);
                if u >= 0.0 && v >= 0.0 && u < w && v < h {
                    let t = en(v as usize * ancho + u as usize);
                    hay += 1.0;
                    c[0] += t[0];
                    c[1] += t[1];
                    c[2] += t[2];
                    c[3] += t[3];
                }
            }
            suelto(c, hay)
        };

        let (antes, resto) = sal.split_at_mut(dentro.start);
        let (medio, fin) = resto.split_at_mut(dentro.len());
        for (i, s) in antes.iter_mut().enumerate() {
            *s = borde(i);
        }
        if !medio.is_empty() {
            let fijo = |v: f64| (v * (1u64 << 32) as f64) as i64;
            let pasos_fix: [(i64, i64); 16] = pasos.map(|(dx, dy)| (fijo(dx), fijo(dy)));
            let (idpx, idpy) = (fijo(dpx), fijo(dpy));
            let ini_f = dentro.start as f64;
            let (mut px, mut py) = (fijo(px0 + dpx * ini_f), fijo(py0 + dpy * ini_f));
            for s in medio {
                let mut c = [0.0f32; 4];
                for &(dx, dy) in &pasos_fix {
                    let u = ((px + dx) >> 32) as usize;
                    let v = ((py + dy) >> 32) as usize;
                    let t = en(v * ancho + u);
                    c[0] += t[0];
                    c[1] += t[1];
                    c[2] += t[2];
                    c[3] += t[3];
                }
                *s = suelto(c, 16.0);
                px += idpx;
                py += idpy;
            }
        }
        for (i, s) in fin.iter_mut().enumerate() {
            *s = borde(dentro.end + i);
        }
    }

    /// Copia directa cuando la textura ya está en la rejilla exacta de la página (`m = trasladar`).
    fn copia_1a1(&self, x0: usize, y: usize, sal: &mut [Px]) {
        let n = &self.t.niveles[0];
        let v = y as i64 + self.inv.f as i64;
        if v < 0 || v >= n.alto as i64 {
            sal.fill([0.0; 4]);
            return;
        }
        let u0 = x0 as i64 + self.inv.e as i64;
        let ini = (-u0).max(0) as usize;
        if ini >= sal.len() {
            sal.fill([0.0; 4]);
            return;
        }
        let fin = (n.ancho as i64 - u0).clamp(ini as i64, sal.len() as i64) as usize;
        sal[..ini].fill([0.0; 4]);
        sal[fin..].fill([0.0; 4]);
        if ini >= fin {
            return;
        }
        let base = v as usize * n.ancho + (u0 + ini as i64) as usize;
        let len = fin - ini;
        let dst = &mut sal[ini..fin];
        match &n.t {
            Texeles::Bytes(t) => {
                const K: f32 = 1.0 / 255.0;
                for (s, p) in dst.iter_mut().zip(&t[base..base + len]) {
                    *s = [p[0] as f32 * K, p[1] as f32 * K, p[2] as f32 * K, p[3] as f32 * K];
                }
            }
            Texeles::Reales(t) => {
                for (s, &p) in dst.iter_mut().zip(&t[base..base + len]) {
                    *s = suelto(p, 1.0);
                }
            }
        }
    }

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

    fn columnas_eje(&self, x0: usize, n: usize, escala: f64, origen: f64, tope: usize) -> Columnas {
        let (mut t, mut fin) = (Vec::new(), Vec::with_capacity(n));
        let mut ini = 0;
        for i in 0..n {
            let x = (x0 + i) as f64;
            pesos(escala * x + origen, escala * (x + 1.0) + origen, tope, &mut t);
            let ancho: f32 = t[ini..].iter().map(|t| t.1).sum();
            if ancho > 0.0 {
                let inv = 1.0 / ancho;
                for item in &mut t[ini..] {
                    item.1 *= inv;
                }
            }
            fin.push(t.len() as u32);
            ini = t.len();
        }
        Columnas { x0, t, fin }
    }

    fn columnas_nivel(&self, k: usize, x0: usize, n: usize) -> Columnas {
        let esc = 1.0 / (1u64 << k) as f64;
        self.columnas_eje(x0, n, self.inv.a * esc, self.inv.e * esc, self.t.niveles[k].ancho)
    }

    fn todas_eje(&self, escala: f64, origen: f64, tope: usize) -> Option<Columnas> {
        let (a, b) = (-origen / escala, (tope as f64 - origen) / escala);
        let (a, b) = (a.min(b).floor().max(0.0), a.max(b).ceil().min(1e9));
        (b > a && b - a <= TOPE_COLUMNAS).then(|| self.columnas_eje(a as usize, (b - a) as usize, escala, origen, tope))
    }

    /// Las de todos los píxeles que toca la imagen en el nivel `k`.
    fn todas_nivel(&self, k: usize) -> Option<Columnas> {
        let esc = 1.0 / (1u64 << k) as f64;
        self.todas_eje(self.inv.a * esc, self.inv.e * esc, self.t.niveles[k].ancho)
    }

    /// Girada 90° o 270° (`m.a == 0 && m.d == 0`): área exacta separable, intercambiando ejes `u ↔ v`.
    fn recta_girada(&self, x0: usize, y: usize, sal: &mut [Px]) {
        let k = self.nivel_girado();
        let n = &self.t.niveles[k];
        let m = &self.inv;
        let esc = 1.0 / (1u64 << k) as f64;
        let mut cols_u = Vec::new();
        pesos(m.c * esc * y as f64 + m.e * esc, m.c * esc * (y as f64 + 1.0) + m.e * esc, n.ancho, &mut cols_u);
        if cols_u.is_empty() {
            sal.fill([0.0; 4]);
            return;
        }
        self.recta_girada_con(k, x0, sal, &mut cols_u);
    }

    fn recta_girada_con(&self, k: usize, x0: usize, sal: &mut [Px], cols_u: &mut [(u32, f32)]) {
        let n = &self.t.niveles[k];
        let m = &self.inv;
        let esc = 1.0 / (1u64 << k) as f64;
        let alto_u: f32 = cols_u.iter().map(|c| c.1).sum();
        let inv_u = 1.0 / alto_u;
        for c in cols_u.iter_mut() {
            c.1 *= inv_u;
        }
        let suya;
        let (c, sal) = match self.columnas.get_or_init(|| self.todas_eje(m.b * esc, m.f * esc, n.alto)) {
            Some(c) => {
                let desde = c.x0.saturating_sub(x0).min(sal.len());
                let hasta = (c.x0 + c.fin.len()).saturating_sub(x0).clamp(desde, sal.len());
                sal[..desde].fill([0.0; 4]);
                sal[hasta..].fill([0.0; 4]);
                (c, &mut sal[desde..hasta])
            }
            None => {
                suya = self.columnas_eje(x0, sal.len(), m.b * esc, m.f * esc, n.alto);
                (&suya, sal)
            }
        };
        if sal.is_empty() {
            return;
        }
        let i0 = x0.saturating_sub(c.x0);
        let fin = &c.fin[i0..][..sal.len()];
        let ini = if i0 > 0 { c.fin[i0 - 1] as usize } else { 0 };
        let tv = &c.t[ini..fin.last().map_or(ini, |&f| f as usize)];
        let mut desde = ini;
        match &n.t {
            Texeles::Bytes(tex) => {
                const K: f32 = 1.0 / 255.0;
                if cols_u.len() == 1 {
                    let u = cols_u[0].0 as usize;
                    let paso = n.ancho;
                    for (s, &f) in sal.iter_mut().zip(fin) {
                        let f = f as usize;
                        let cuantos = f - desde;
                        if cuantos == 1 {
                            let v = tv[desde - ini].0 as usize;
                            let p = tex[v * paso + u];
                            *s = if p[3] == 0 {
                                [0.0; 4]
                            } else {
                                [p[0] as f32 * K, p[1] as f32 * K, p[2] as f32 * K, p[3] as f32 * K]
                            };
                        } else if cuantos == 2 {
                            let (v0, pv0) = tv[desde - ini];
                            let (v1, pv1) = tv[desde - ini + 1];
                            let p0 = tex[v0 as usize * paso + u];
                            let p1 = tex[v1 as usize * paso + u];
                            if p0[3] == 255 && p1[3] == 255 {
                                *s = [
                                    (p0[0] as f32 * pv0 + p1[0] as f32 * pv1) * K,
                                    (p0[1] as f32 * pv0 + p1[1] as f32 * pv1) * K,
                                    (p0[2] as f32 * pv0 + p1[2] as f32 * pv1) * K,
                                    1.0,
                                ];
                            } else {
                                let a0 = p0[3] as f32 * K * pv0;
                                let a1 = p1[3] as f32 * K * pv1;
                                let sum = [
                                    (p0[0] as f32 * a0 + p1[0] as f32 * a1) * K,
                                    (p0[1] as f32 * a0 + p1[1] as f32 * a1) * K,
                                    (p0[2] as f32 * a0 + p1[2] as f32 * a1) * K,
                                    a0 + a1,
                                ];
                                *s = suelto(sum, 1.0);
                            }
                        } else if cuantos == 0 {
                            *s = [0.0; 4];
                        } else {
                            let mut sum = [0.0f32; 4];
                            let mut a_and = 255u8;
                            for &(v, pv) in &tv[desde - ini..f - ini] {
                                let p = tex[v as usize * paso + u];
                                a_and &= p[3];
                                let a = p[3] as f32 * K * pv;
                                sum[0] += p[0] as f32 * K * a;
                                sum[1] += p[1] as f32 * K * a;
                                sum[2] += p[2] as f32 * K * a;
                                sum[3] += a;
                            }
                            *s = if a_and == 255 { [sum[0], sum[1], sum[2], 1.0] } else { suelto(sum, 1.0) };
                        }
                        desde = f;
                    }
                    return;
                }
                for (s, &f) in sal.iter_mut().zip(fin) {
                    let f = f as usize;
                    if f == desde {
                        *s = [0.0; 4];
                        continue;
                    }
                    let mut sum = [0.0f32; 4];
                    let mut a_and = 255u8;
                    for &(v, pv) in &tv[desde - ini..f - ini] {
                        let base = v as usize * n.ancho;
                        let mut fu = [0.0f32; 4];
                        for &(u, pu) in cols_u.iter() {
                            let p = tex[base + u as usize];
                            a_and &= p[3];
                            let a = p[3] as f32 * K * pu;
                            fu[0] += p[0] as f32 * K * a;
                            fu[1] += p[1] as f32 * K * a;
                            fu[2] += p[2] as f32 * K * a;
                            fu[3] += a;
                        }
                        sum[0] += fu[0] * pv;
                        sum[1] += fu[1] * pv;
                        sum[2] += fu[2] * pv;
                        sum[3] += fu[3] * pv;
                    }
                    *s = if a_and == 255 { [sum[0], sum[1], sum[2], 1.0] } else { suelto(sum, 1.0) };
                    desde = f;
                }
            }
            Texeles::Reales(tex) => {
                for (s, &f) in sal.iter_mut().zip(fin) {
                    let f = f as usize;
                    if f == desde {
                        *s = [0.0; 4];
                        continue;
                    }
                    let mut sum = [0.0f32; 4];
                    for &(v, pv) in &tv[desde - ini..f - ini] {
                        let base = v as usize * n.ancho;
                        let mut fu = [0.0f32; 4];
                        for &(u, pu) in cols_u.iter() {
                            let p = tex[base + u as usize];
                            fu[0] += p[0] * pu;
                            fu[1] += p[1] * pu;
                            fu[2] += p[2] * pu;
                            fu[3] += p[3] * pu;
                        }
                        sum[0] += fu[0] * pv;
                        sum[1] += fu[1] * pv;
                        sum[2] += fu[2] * pv;
                        sum[3] += fu[3] * pv;
                    }
                    *s = suelto(sum, 1.0);
                    desde = f;
                }
            }
        }
    }

    /// Sin giro: área exacta, por ejes separados. Primero se juntan las filas de texeles que pisa la de
    /// píxeles, y luego las columnas de cada píxel.
    fn recta(&self, x0: usize, y: usize, sal: &mut [Px]) {
        let k = self.nivel_recto();
        let n = &self.t.niveles[k];
        let m = &self.inv;
        let esc = 1.0 / (1u64 << k) as f64;
        let mut filas = Vec::new();
        pesos(m.d * esc * y as f64 + m.f * esc, m.d * esc * (y as f64 + 1.0) + m.f * esc, n.alto, &mut filas);
        if filas.is_empty() {
            sal.fill([0.0; 4]);
            return;
        }
        let mut junta = Vec::new();
        self.recta_con_filas(k, x0, sal, &filas, &mut junta);
    }

    fn recta_con_filas(
        &self,
        k: usize,
        x0: usize,
        sal: &mut [Px],
        filas: &[(u32, f32)],
        junta: &mut Vec<[f32; 4]>,
    ) {
        let n = &self.t.niveles[k];
        let suya;
        let (c, sal) = match self.columnas.get_or_init(|| self.todas_nivel(k)) {
            Some(c) => {
                // Solo se limpian los márgenes fuera de la imagen; el rango activo se sobrescribe entero.
                let desde = c.x0.saturating_sub(x0).min(sal.len());
                let hasta = (c.x0 + c.fin.len()).saturating_sub(x0).clamp(desde, sal.len());
                sal[..desde].fill([0.0; 4]);
                sal[hasta..].fill([0.0; 4]);
                (c, &mut sal[desde..hasta])
            }
            None => {
                suya = self.columnas_nivel(k, x0, sal.len());
                (&suya, sal)
            }
        };
        if sal.is_empty() {
            return;
        }
        let i0 = x0.saturating_sub(c.x0);
        let fin = &c.fin[i0..][..sal.len()];
        let ini = if i0 > 0 { c.fin[i0 - 1] as usize } else { 0 };
        let t = &c.t[ini..fin.last().map_or(ini, |&f| f as usize)];
        // La imagen puede ir de derecha a izquierda, y dentro de cada píxel los texeles van al derecho.
        let (u0, u1) = t.iter().fold((u32::MAX, 0), |(a, b), t| (a.min(t.0), b.max(t.0 + 1)));
        if u0 >= u1 {
            sal.fill([0.0; 4]);
            return;
        }
        let (u0, u1) = (u0 as usize, u1 as usize);
        let ancho_u = u1 - u0;
        let alto: f32 = filas.iter().map(|f| f.1).sum();
        let inv_alto = 1.0 / alto;
        let mut opaca = false;

        match &n.t {
            Texeles::Bytes(tex) => {
                const K: f32 = 1.0 / 255.0;
                if filas.len() == 1 {
                    let v = filas[0].0 as usize;
                    let r = v * n.ancho + u0..v * n.ancho + u1;
                    junta.clear();
                    junta.reserve(ancho_u);
                    let mut a_and = 255u8;
                    for p in &tex[r] {
                        a_and &= p[3];
                        junta.push([p[0] as f32 * K, p[1] as f32 * K, p[2] as f32 * K, p[3] as f32 * K]);
                    }
                    opaca = a_and == 255;
                    if !opaca {
                        for s in junta.iter_mut() {
                            let a = s[3];
                            s[0] *= a;
                            s[1] *= a;
                            s[2] *= a;
                        }
                    }
                } else {
                    let mut a_and = 255u8;
                    for &(v, _) in filas {
                        let r = v as usize * n.ancho + u0..v as usize * n.ancho + u1;
                        for p in &tex[r] {
                            a_and &= p[3];
                        }
                    }
                    opaca = a_and == 255;
                    junta.clear();
                    junta.resize(ancho_u, [0.0f32; 4]);
                    if opaca {
                        for &(v, pv) in filas {
                            let wv = pv * inv_alto * K;
                            let r = v as usize * n.ancho + u0..v as usize * n.ancho + u1;
                            for (s, p) in junta.iter_mut().zip(&tex[r]) {
                                s[0] += p[0] as f32 * wv;
                                s[1] += p[1] as f32 * wv;
                                s[2] += p[2] as f32 * wv;
                                s[3] = 1.0;
                            }
                        }
                    } else {
                        for &(v, pv) in filas {
                            let wv = pv * inv_alto * K;
                            let r = v as usize * n.ancho + u0..v as usize * n.ancho + u1;
                            for (s, p) in junta.iter_mut().zip(&tex[r]) {
                                let a = p[3] as f32 * K * wv;
                                s[0] += p[0] as f32 * a;
                                s[1] += p[1] as f32 * a;
                                s[2] += p[2] as f32 * a;
                                s[3] += 255.0 * a;
                            }
                        }
                    }
                }
            }
            Texeles::Reales(tex) => {
                if filas.len() == 1 {
                    let v = filas[0].0 as usize;
                    let r = v * n.ancho + u0..v * n.ancho + u1;
                    junta.clear();
                    junta.extend_from_slice(&tex[r]);
                    opaca = junta.iter().all(|p| p[3] >= 1.0);
                } else {
                    junta.clear();
                    junta.resize(ancho_u, [0.0f32; 4]);
                    for &(v, pv) in filas {
                        let wv = pv * inv_alto;
                        let r = v as usize * n.ancho + u0..v as usize * n.ancho + u1;
                        for (s, p) in junta.iter_mut().zip(&tex[r]) {
                            s[0] += p[0] * wv;
                            s[1] += p[1] * wv;
                            s[2] += p[2] * wv;
                            s[3] += p[3] * wv;
                        }
                    }
                }
            }
        }

        let mut desde = ini;
        if opaca {
            for (s, &f) in sal.iter_mut().zip(fin) {
                let f = f as usize;
                let cuantos = f - desde;
                if cuantos == 1 {
                    let u = t[desde - ini].0 as usize - u0;
                    let j = junta[u];
                    *s = [j[0], j[1], j[2], 1.0];
                } else if cuantos == 0 {
                    *s = [0.0; 4];
                } else {
                    let mut c = [0.0f32; 3];
                    for &(u, pu) in &t[desde - ini..f - ini] {
                        let j = &junta[u as usize - u0];
                        c[0] += j[0] * pu;
                        c[1] += j[1] * pu;
                        c[2] += j[2] * pu;
                    }
                    *s = [c[0], c[1], c[2], 1.0];
                }
                desde = f;
            }
        } else {
            for (s, &f) in sal.iter_mut().zip(fin) {
                let f = f as usize;
                if f == desde {
                    *s = [0.0; 4];
                } else {
                    let mut c = [0.0f32; 4];
                    for &(u, pu) in &t[desde - ini..f - ini] {
                        let j = &junta[u as usize - u0];
                        c[0] += j[0] * pu;
                        c[1] += j[1] * pu;
                        c[2] += j[2] * pu;
                        c[3] += j[3] * pu;
                    }
                    *s = suelto(c, 1.0);
                }
                desde = f;
            }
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
                self.combinar(sal, &v);
            }
        }
    }

    fn bloque(&self, x0: usize, y0: usize, ancho: usize, alto: usize, sal: &mut [Px]) {
        self.alfa.bloque(x0, y0, ancho, alto, sal);
        match &self.color {
            Ok(c) => sal.iter_mut().for_each(|p| p[..3].copy_from_slice(c)),
            Err(q) => {
                let mut v = vec![[0.0; 4]; sal.len()];
                q.bloque(x0, y0, ancho, alto, &mut v);
                self.combinar(sal, &v);
            }
        }
    }
}

impl Calada {
    fn combinar(&self, sal: &mut [Px], color: &[Px]) {
        if let Some(m) = self.mate {
            for (p, &c) in sal.iter_mut().zip(color) {
                let a = p[3];
                if a > 0.0 {
                    let inv = 1.0 / a;
                    *p = [
                        (m[0] + (c[0] - m[0]) * inv).clamp(0.0, 1.0),
                        (m[1] + (c[1] - m[1]) * inv).clamp(0.0, 1.0),
                        (m[2] + (c[2] - m[2]) * inv).clamp(0.0, 1.0),
                        c[3] * a,
                    ];
                } else {
                    *p = [c[0], c[1], c[2], 0.0];
                }
            }
        } else {
            for (p, &c) in sal.iter_mut().zip(color) {
                *p = [c[0], c[1], c[2], c[3] * p[3]];
            }
        }
    }
}

#[cfg(test)]
mod pruebas {
    use super::*;

    #[test]
    fn alfa_subnormal_no_contamina_el_grupo() {
        let a = f32::from_bits(1);
        assert_eq!(suelto([a, 0.0, a, a], 1.0), [1.0, 0.0, 1.0, a]);
        assert_eq!(suelto([a, 0.0, a, a], a), [1.0, 0.0, 1.0, 1.0]);
    }

    #[test]
    fn transponer_con_ultima_franja_parcial() {
        let inverso = |n: usize, f: &(dyn Fn(usize) + Sync)| (0..n).rev().for_each(f);
        for (w, h) in [(1, 3), (64, 501), (137, 255)] {
            let v: Vec<_> = (0..w * h).map(|i| (i as u32).to_le_bytes()).collect();
            let t = Textura::sola(w, h, Texeles::Bytes(v)).transponer(&inverso);
            let n = &t.niveles[0];
            assert_eq!((n.ancho, n.alto), (h, w));
            let Texeles::Bytes(v) = &n.t else { panic!("esperaba bytes") };
            for (i, &p) in v.iter().enumerate() {
                assert_eq!(u32::from_le_bytes(p) as usize, (i % h) * w + i / h);
            }
        }
    }

    #[test]
    fn bloque_recto_y_girado_coinciden_con_fila() {
        let (w, h) = (12, 10);
        let mut bytes = Vec::with_capacity(w * h);
        for y in 0..h {
            for x in 0..w {
                bytes.push([(x * 20) as u8, (y * 25) as u8, ((x + y) * 10) as u8, 255]);
            }
        }
        let tex = Arc::new(Textura::sola(w, h, Texeles::Bytes(bytes)));
        // Ampliación recta (activa reutilización de fila y camino opaco).
        let m_recta = Matriz::new(37.0, 0.0, 0.0, 31.0, 2.3, 1.7);
        let Some(c) = Colocada::new(tex.clone(), &m_recta) else { panic!("matriz invertible") };
        let (bw, bh) = (44, 38);
        let mut blq = vec![[0.0; 4]; bw * bh];
        c.bloque(0, 0, bw, bh, &mut blq);
        let mut fila = vec![[0.0; 4]; bw];
        for y in 0..bh {
            c.fila(0, y, &mut fila);
            for x in 0..bw {
                for k in 0..4 {
                    assert!((blq[y * bw + x][k] - fila[x][k]).abs() < 1e-5);
                }
            }
        }
        // Ampliación girada 90°.
        let m_gir = Matriz::new(0.0, 35.0, -29.0, 0.0, 32.0, 1.5);
        let Some(cg) = Colocada::new(tex, &m_gir) else { panic!("matriz invertible") };
        cg.bloque(0, 0, bw, bh, &mut blq);
        for y in 0..bh {
            cg.fila(0, y, &mut fila);
            for x in 0..bw {
                for k in 0..4 {
                    assert!((blq[y * bw + x][k] - fila[x][k]).abs() < 1e-5);
                }
            }
        }
    }

    #[test]
    fn muestreo_4x4_interior_y_borde() {
        let (w, h) = (16, 16);
        let bytes = vec![[120u8, 60, 200, 255]; w * h];
        let tex = Arc::new(Textura::sola(w, h, Texeles::Bytes(bytes)));
        // Rotada 30°: cruza bordes y tiene zona interior.
        let (s, co) = (0.5f64, 0.8660254f64);
        let m = Matriz::new(20.0 * co, 20.0 * s, -20.0 * s, 20.0 * co, 15.0, 5.0);
        let Some(c) = Colocada::new(tex, &m) else { panic!("matriz invertible") };
        let mut fila = vec![[0.0; 4]; 40];
        c.fila(0, 15, &mut fila);
        let centro = fila[18];
        assert!((centro[0] - 120.0 / 255.0).abs() < 1e-4);
        assert!((centro[1] - 60.0 / 255.0).abs() < 1e-4);
        assert!((centro[2] - 200.0 / 255.0).abs() < 1e-4);
        assert!((centro[3] - 1.0).abs() < 1e-4);
    }
}
