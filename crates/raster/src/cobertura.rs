//! De aristas a cobertura, fila a fila, dentro de una banda de filas.
//!
//! Tres caminos que dan lo mismo donde los dos valen:
//!
//! - **Convexo**: la suma de áreas con signo de cada arista es la cobertura exacta.
//! - **Simple** (véase `simple`): lo mismo, con el signo que haga positiva el área de dentro. Se puede sumar en
//!   la misma fila que lo general.
//! - **General**: cada fila se parte en franjas entre vértices y cruces; dentro de una franja las
//!   aristas no se cortan, así que la regla de relleno decide qué trapecios están dentro y su área
//!   se suma exacta. Si una fila tiene demasiadas franjas y aristas, se pasa a una rejilla de
//!   `SUB_X` × `LINEAS` muestras por píxel, con el número de vueltas exacto en cada una.

use crate::Punto;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Regla {
    NoNulo,
    ParImpar,
}

impl Regla {
    #[inline]
    pub fn dentro(self, vueltas: i32) -> bool {
        match self {
            Regla::NoNulo => vueltas != 0,
            Regla::ParImpar => vueltas & 1 != 0,
        }
    }
}

/// Arista que baja de `y0` a `y1`; `dir` es +1 si el path la recorre hacia abajo.
#[derive(Debug, Clone, Copy)]
pub struct Arista {
    pub x0: f64,
    pub y0: f64,
    pub y1: f64,
    /// Avance de x por unidad de y.
    pub m: f64,
    pub dir: i32,
}

impl Arista {
    #[inline]
    pub fn entre(p: Punto, q: Punto) -> Option<Arista> {
        if p.y < q.y {
            Some(Arista { x0: p.x, y0: p.y, y1: q.y, m: (q.x - p.x) / (q.y - p.y), dir: 1 })
        } else if q.y < p.y {
            Some(Arista { x0: q.x, y0: q.y, y1: p.y, m: (p.x - q.x) / (p.y - q.y), dir: -1 })
        } else {
            None
        }
    }
    #[inline]
    pub fn x(&self, y: f64) -> f64 {
        self.x0 + self.m * (y - self.y0)
    }
}

/// Trabajo (aristas × franjas) a partir del cual una fila se resuelve por muestras.
const TOPE_FILA: usize = 1 << 15;
/// Cortes por cruces que se resuelven exactos en una franja.
const TOPE_CRUCES: usize = 256;
/// Rejilla de las filas densas.
const SUB_X: usize = 1024;
const LINEAS: usize = 16;
/// Píxeles por loseta horizontal en las filas densas: mantiene `delta` en caché L2.
const LOSETA_X: usize = 16;
/// Dónde cae dentro de su casilla la muestra de cada línea (secuencia de van der Corput centrada).
/// Repartidas así, un lado vertical se resuelve a `1 / (SUB_X * LINEAS)` de píxel.
const FASES: [f32; LINEAS] = {
    let mut f = [0.0; LINEAS];
    let bits = LINEAS.trailing_zeros();
    let inv = 1.0 / (2 * LINEAS) as f32;
    let mut l = 0;
    while l < LINEAS {
        let rev = (l as u32).reverse_bits() >> (32 - bits);
        f[l] = (2 * rev + 1) as f32 * inv;
        l += 1;
    }
    f
};
/// Posición estratificada dentro de cada subfila `[l/LINEAS, (l+1)/LINEAS)`: rompe el aliasing
/// periódico en Y con pasos coprimos de razón áurea, simétricos por mitades para conservar áreas
/// lineales sin sesgo (`media exacta = 0,5` en cada mitad).
const Y_OFF: [f32; LINEAS] = {
    const PASO: usize = SUB_X / LINEAS;
    const MULT: usize = ((PASO as f64 * 0.618_033_988_749_894_9) as usize) | 1;
    let mut y = [0.5; LINEAS];
    let q = LINEAS / 4;
    let mut k = 0;
    while k < q {
        let m0 = (k * MULT + MULT / 2) % PASO;
        let u0 = (m0 as f32 + 0.5) / PASO as f32;
        y[k] = u0;
        y[LINEAS / 2 - 1 - k] = 1.0 - u0;
        let m1 = ((k + q) * MULT + MULT / 2) % PASO;
        let u1 = (m1 as f32 + 0.5) / PASO as f32;
        y[LINEAS / 2 + k] = u1;
        y[LINEAS - 1 - k] = 1.0 - u1;
        k += 1;
    }
    y
};
/// Dos alturas más cercanas que esto son la misma.
const EPS: f64 = 1e-7;
/// Píxeles seguidos con la misma cobertura a partir de los que se dan juntos.
const LISO_MIN: usize = 8;

/// Coberturas de unos píxeles seguidos de una fila.
pub enum Trecho<'a> {
    Varios(&'a [f32]),
    /// Cuántos, y la de todos.
    Liso(usize, f32),
}

#[derive(Clone, Copy)]
struct Activa {
    xa: f64,
    xb: f64,
    dir: i32,
}

/// En las listas por fila, los índices de los lados horizontales llevan este bit.
const PLANA: u32 = 1 << 31;

/// Lo que ocupa una arista dentro de una fila.
#[derive(Clone, Copy)]
struct Trozo {
    min: f64,
    max: f64,
    ya: f64,
    yb: f64,
    i: u32,
}

/// Trozo de arista en una fila y loseta concretas, ya recortado a sus líneas de muestreo `a..b`.
#[derive(Clone, Copy)]
struct Compacta {
    /// Posición x en casillas respecto al origen de la loseta en la línea `a`.
    x: f32,
    /// Avance de x en casillas por línea de muestreo.
    m: f32,
    a: u8,
    b: u8,
    dir: i8,
}

#[derive(Default)]
pub struct Escaner {
    pub aristas: Vec<Arista>,
    /// Las de los paths simples, con `dir` positiva a la izquierda de lo de dentro.
    simples: Vec<Arista>,
    /// Las vueltas del path simple que se está añadiendo; 0 si no lo es.
    pub vueltas: i32,
    /// Lados horizontales: y, x mínima y x máxima. No encierran área, pero unen en x lo que tienen a los lados.
    planas: Vec<[f64; 3]>,
    acc: Vec<f64>,
    cob: Vec<f32>,
    rango: Vec<(usize, usize)>,
    por_fila: Vec<Vec<u32>>,
    cortes: Vec<f64>,
    activas: Vec<Activa>,
    trozos: Vec<Trozo>,
    grupos: Vec<(usize, usize)>,
    delta: Vec<[i16; LINEAS]>,
    /// Acumulador de 32 bits asignado perezosamente solo en losetas con >= 32.767 aristas/vueltas.
    delta32: Vec<[i32; LINEAS]>,
    /// Aristas por fila y loseta horizontal (`f * nt + t`).
    compactas: Vec<Vec<Compacta>>,
    /// Aristas que cruzan toda la banda y tocan 1 o 2 losetas, separadas por dirección (`+1`, `-1`) y loseta.
    enteras: [Vec<Vec<[f32; 2]>>; 2],
    /// Vueltas acumuladas a la izquierda de cada loseta por aristas en `enteras`.
    enteras_v0: Vec<i32>,
    /// Vueltas acumuladas a la izquierda de cada `(fila, loseta)` por aristas en `compactas`.
    fila_v0: Vec<[i32; LINEAS]>,
    /// Número de losetas horizontales del último `compactar`.
    losetas_x: usize,
}

/// Suma a `acc` el área que deja a su derecha un tramo de recta de (`xa`) a (`xb`) que baja `d`
/// (con signo) dentro de una fila. `w` es el ancho; lo de la izquierda cuenta entero y lo de la
/// derecha, nada. Actualiza el rango de celdas tocadas.
#[inline]
pub(crate) fn sumar(acc: &mut [f64], w: usize, r: &mut (usize, usize), xa: f64, xb: f64, d: f64) {
    let (l, h) = if xa <= xb { (xa, xb) } else { (xb, xa) };
    let wf = w as f64;
    if l >= wf {
        return;
    }
    if h <= 0.0 {
        acc[0] += d;
        r.0 = 0;
        r.1 = r.1.max(1);
        return;
    }
    let (mut l, mut h, mut d) = (l, h, d);
    if l < 0.0 {
        let t = -l / (h - l);
        acc[0] += d * t;
        r.0 = 0;
        r.1 = r.1.max(1);
        d *= 1.0 - t;
        l = 0.0;
    }
    if h > wf {
        d *= (wf - l) / (h - l);
        h = wf;
    }
    let i = l as usize;
    let j = h as usize;
    r.0 = r.0.min(i);
    if j <= i {
        let f = 0.5 * (l + h) - i as f64;
        acc[i] += d * (1.0 - f);
        acc[i + 1] += d * f;
        r.1 = r.1.max(i + 2);
        return;
    }
    // Varias celdas: el área a la derecha de la recta en cada celda, por diferencias.
    let s = d / (h - l);
    let mut previo = 0.0;
    let mut x = l;
    for c in i..=j.min(w) {
        let fin = h.min((c + 1) as f64);
        if fin <= x && c > i {
            break;
        }
        // Altura ya recorrida que llena toda la celda, más el trapecio de este trozo.
        let t = (fin - x) * s;
        let ya = (x - l) * s;
        let area = ya + t * ((c + 1) as f64 - 0.5 * (x + fin));
        acc[c] += area - previo;
        previo = area;
        r.1 = r.1.max(c + 2);
        x = fin;
        if c + 1 > j || fin >= h {
            acc[c + 1] += d - previo;
            return;
        }
    }
    acc[(j + 1).min(w + 1)] += d - previo;
}

impl Escaner {
    /// Bytes que ocupa.
    pub(crate) fn peso(&self) -> usize {
        fn de<T>(v: &Vec<T>) -> usize {
            v.capacity() * size_of::<T>()
        }
        de(&self.aristas) + de(&self.simples) + de(&self.planas) + de(&self.acc) + de(&self.cob) + de(&self.rango)
            + de(&self.por_fila) + self.por_fila.iter().map(de).sum::<usize>()
            + de(&self.cortes) + de(&self.activas) + de(&self.trozos) + de(&self.grupos) + de(&self.delta) + de(&self.delta32)
            + de(&self.compactas) + self.compactas.iter().map(de).sum::<usize>()
            + self.enteras.iter().map(|v| de(v) + v.iter().map(de).sum::<usize>()).sum::<usize>()
            + de(&self.enteras_v0) + de(&self.fila_v0)
    }

    pub fn limpiar(&mut self) {
        self.aristas.clear();
        self.simples.clear();
        self.vueltas = 0;
        self.planas.clear();
    }

    /// Añade un polígono (se cierra solo) desplazado (`dx`, `dy`); solo lo que toca `0..alto`.
    pub fn poligono(&mut self, pts: impl Iterator<Item = Punto>, alto: f64) {
        let mut pts = pts;
        let Some(p0) = pts.next() else { return };
        let mut a = p0;
        for b in pts {
            self.arista(a, b, alto);
            a = b;
        }
        self.arista(a, p0, alto);
    }

    #[inline]
    fn arista(&mut self, a: Punto, b: Punto, alto: f64) {
        if (a.y <= 0.0 && b.y <= 0.0) || (a.y >= alto && b.y >= alto) {
            return;
        }
        if let Some(mut e) = Arista::entre(a, b) {
            if self.vueltas != 0 {
                e.dir *= self.vueltas;
                self.simples.push(e);
            } else {
                self.aristas.push(e);
            }
        } else if self.vueltas == 0 && a.x != b.x && a.y.fract() != 0.0 {
            self.planas.push([a.y, a.x.min(b.x), a.x.max(b.x)]);
        }
    }

    /// Rellena lo acumulado en una ventana de `ancho` × `alto` píxeles y llama a `salida(fila, x
    /// inicial, coberturas)` por cada trecho con algo, de izquierda a derecha.
    pub fn rellenar(
        &mut self,
        ancho: usize,
        alto: usize,
        regla: Regla,
        convexa: bool,
        mut salida: impl FnMut(usize, usize, Trecho),
    ) {
        if (self.aristas.is_empty() && self.simples.is_empty()) || ancho == 0 || alto == 0 {
            return;
        }
        let fila = ancho + 3;
        let mut compactadas = false;
        if self.cob.len() < fila {
            self.cob.resize(fila, 0.0);
        }
        // Lo que se suma sin más va a todas las filas a la vez.
        let mixta = !convexa && !self.simples.is_empty();
        let filas = if convexa || mixta { alto } else { 1 };
        if self.acc.len() < fila * filas {
            self.acc.resize(fila * filas, 0.0);
        }
        self.rango.clear();
        self.rango.resize(filas, (usize::MAX, 0));
        if convexa || mixta {
            let (mut fa, mut fb) = (alto, 0);
            for e in if convexa { &self.aristas } else { &self.simples } {
                let y0 = e.y0.max(0.0);
                let y1 = e.y1.min(alto as f64);
                let ya = y0 as usize;
                let yb = (y1.ceil() as usize).min(alto);
                fa = fa.min(ya);
                fb = fb.max(yb);
                let mut y = y0;
                let mut x = e.x(y0);
                for f in ya..yb {
                    let s = y1.min((f + 1) as f64);
                    let xs = e.x(s);
                    sumar(&mut self.acc[f * fila..][..fila], ancho, &mut self.rango[f], x, xs, (s - y) * e.dir as f64);
                    (x, y) = (xs, s);
                }
            }
            if convexa || self.aristas.is_empty() {
                for f in fa..fb {
                    let r = self.rango[f];
                    emitir(&mut self.acc[f * fila..][..fila], &mut self.cob, r, ancho, |x, c| salida(f, x, c));
                }
                return;
            }
        }
        if self.aristas.len() > TOPE_FILA / 4 {
            // Tantas aristas que casi todas las filas serán densas: sin listas por fila.
            self.compactar(alto, ancho);
            for f in 0..alto {
                self.fila_densa(f, regla, ancho);
                if mixta {
                    juntar(&mut self.acc[f * fila..][..fila], &mut self.cob[..ancho]);
                }
                salida(f, 0, Trecho::Varios(&self.cob[..ancho]));
            }
            return;
        }
        if self.por_fila.len() < alto {
            self.por_fila.resize_with(alto, Vec::new);
        }
        for v in &mut self.por_fila[..alto] {
            v.clear();
        }
        for (i, e) in self.aristas.iter().enumerate() {
            let ya = e.y0.max(0.0) as usize;
            let yb = (e.y1.ceil() as usize).min(alto);
            for v in &mut self.por_fila[ya..yb] {
                v.push(i as u32);
            }
        }
        for (i, p) in self.planas.iter().enumerate() {
            let v = &mut self.por_fila[p[0] as usize];
            if !v.is_empty() {
                v.push(i as u32 | PLANA);
            }
        }
        for f in 0..alto {
            let k = if mixta { f } else { 0 };
            let mut r = if mixta { self.rango[f] } else { (usize::MAX, 0) };
            if self.por_fila[f].is_empty() {
                if mixta {
                    emitir(&mut self.acc[k * fila..][..fila], &mut self.cob, r, ancho, |x, c| salida(f, x, c));
                }
                continue;
            }
            let idx = std::mem::take(&mut self.por_fila[f]);
            if self.fila_exacta(f as f64, &idx, regla, k * fila, ancho, &mut r) {
                emitir(&mut self.acc[k * fila..][..fila], &mut self.cob, r, ancho, |x, c| salida(f, x, c));
            } else {
                if !std::mem::replace(&mut compactadas, true) {
                    self.compactar(alto, ancho);
                }
                self.fila_densa(f, regla, ancho);
                if mixta {
                    juntar(&mut self.acc[k * fila..][..fila], &mut self.cob[..ancho]);
                }
                salida(f, 0, Trecho::Varios(&self.cob[..ancho]));
            }
            self.por_fila[f] = idx;
        }
    }

    /// `false` si la fila es demasiado densa y no se ha tocado nada.
    ///
    /// Las aristas se separan en grupos que no se tocan en x dentro de la fila, contando los lados horizontales.
    /// Entre dos grupos no pasa ningún lado, así que el número de vueltas es el mismo de arriba abajo y cada
    /// grupo se resuelve por su cuenta. `base`: dónde empieza en `acc` la fila.
    fn fila_exacta(
        &mut self,
        y: f64,
        idx: &[u32],
        regla: Regla,
        base: usize,
        w: usize,
        r: &mut (usize, usize),
    ) -> bool {
        if idx.len() > TOPE_FILA / 16 {
            return false;
        }
        self.trozos.clear();
        self.trozos.extend(idx.iter().map(|&i| {
            if i & PLANA != 0 {
                let [y, min, max] = self.planas[(i ^ PLANA) as usize];
                return Trozo { min, max, ya: y, yb: y, i };
            }
            let e = &self.aristas[i as usize];
            let (ya, yb) = (e.y0.max(y), e.y1.min(y + 1.0));
            let (xa, xb) = (e.x(ya), e.x(yb));
            Trozo { min: xa.min(xb), max: xa.max(xb), ya, yb, i }
        }));
        if self.trozos.len() <= 24 {
            for i in 1..self.trozos.len() {
                let mut j = i;
                while j > 0 && self.trozos[j - 1].min > self.trozos[j].min {
                    self.trozos.swap(j - 1, j);
                    j -= 1;
                }
            }
        } else {
            self.trozos.sort_unstable_by(|a, b| a.min.total_cmp(&b.min));
        }
        self.grupos.clear();
        let mut trabajo = 0;
        let (mut ini, mut max) = (0, f64::NEG_INFINITY);
        for (k, t) in self.trozos.iter().enumerate() {
            if t.min > max + EPS && k > ini {
                self.grupos.push((ini, k));
                trabajo += (k - ini) * (k - ini);
                ini = k;
            }
            max = max.max(t.max);
        }
        self.grupos.push((ini, self.trozos.len()));
        trabajo += (self.trozos.len() - ini).pow(2);
        if trabajo > TOPE_FILA / 2 {
            return false;
        }
        let mut cruces = 0;
        // Vueltas a la izquierda del grupo.
        let mut v0 = 0;
        for &(i, f) in &self.grupos {
            if self.trozos[i].min >= w as f64 {
                break;
            }
            // Los lados horizontales ya han hecho su papel.
            let mut n = i;
            for k in i..f {
                if self.trozos[k].i & PLANA == 0 {
                    self.trozos.swap(n, k);
                    n += 1;
                }
            }
            let g = &self.trozos[i..n];
            if g.is_empty() {
                continue;
            }
            let dir = self.aristas[g[0].i as usize].dir;
            let mismo = g.iter().all(|t| self.aristas[t.i as usize].dir == dir);
            let alto: f64 = g.iter().map(|t| t.yb - t.ya).sum();
            if mismo && (alto - 1.0).abs() < 1e-9 {
                // Una sola línea que baja o sube la fila entera.
                let (antes, ahora) = (regla.dentro(v0), regla.dentro(v0 + dir));
                if antes != ahora {
                    for t in g {
                        let e = &self.aristas[t.i as usize];
                        let d = t.yb - t.ya;
                        sumar(&mut self.acc[base..], w, r, e.x(t.ya), e.x(t.yb), if ahora { d } else { -d });
                    }
                }
                v0 += dir;
                continue;
            }
            let neto: f64 = g.iter().map(|t| (t.yb - t.ya) * self.aristas[t.i as usize].dir as f64).sum();
            self.cortes.clear();
            self.cortes.push(y);
            self.cortes.push(y + 1.0);
            self.cortes.extend(g.iter().flat_map(|t| [t.ya, t.yb]).filter(|&v| v > y && v < y + 1.0));
            if self.cortes.len() > 2 {
                self.cortes.sort_unstable_by(f64::total_cmp);
                self.cortes.dedup_by(|b, a| *b - *a < EPS);
            }
            for k in 0..self.cortes.len() - 1 {
                let (a, b) = (self.cortes[k], self.cortes[k + 1]);
                self.activas.clear();
                for t in g {
                    if t.ya <= a + EPS && t.yb >= b - EPS {
                        let e = &self.aristas[t.i as usize];
                        self.activas.push(Activa { xa: e.x(a), xb: e.x(b), dir: e.dir });
                    }
                }
                if !self.activas.is_empty() {
                    franja(&mut self.activas, a, b, regla, v0, &mut self.acc[base..], w, r, &mut cruces);
                }
            }
            v0 += neto.round() as i32;
        }
        true
    }

    /// Clasifica las aristas para las filas densas en losetas horizontales de [`LOSETA_X`] píxeles.
    /// Así el acumulador `delta` cabe en caché L2 y cada fila solo recorre las aristas que la cruzan.
    fn compactar(&mut self, alto: usize, w: usize) {
        let nt = w.div_ceil(LOSETA_X);
        self.losetas_x = nt;
        let total = alto * nt;
        if self.compactas.len() < total {
            self.compactas.resize_with(total, Vec::new);
        }
        for v in &mut self.compactas[..total] {
            v.clear();
        }
        for lista in &mut self.enteras {
            if lista.len() < nt {
                lista.resize_with(nt, Vec::new);
            }
            for v in &mut lista[..nt] {
                v.clear();
            }
        }
        self.enteras_v0.clear();
        self.enteras_v0.resize(nt, 0);
        self.fila_v0.clear();
        self.fila_v0.resize(total, [0; LINEAS]);

        let k = SUB_X as f64;
        let inv_l = k / LINEAS as f64;
        let paso_y = 1.0 / LINEAS as f64;
        let margen = 1.0 / k;
        let h = alto as f64;
        let wf = w as f64;

        for e in &self.aristas {
            let dir32 = e.dir;
            if e.y0 <= 0.0 && e.y1 >= h {
                let xa = e.x(0.0);
                let xb = e.x(h);
                let xmin = xa.min(xb) - margen;
                let xmax = xa.max(xb) + margen;
                if xmax <= 0.0 {
                    self.enteras_v0[0] = self.enteras_v0[0].wrapping_add(dir32);
                    continue;
                }
                if xmin >= wf {
                    continue;
                }
                let t0 = ((xmin.max(0.0) as usize) / LOSETA_X).min(nt - 1);
                let t1 = ((xmax.min(wf) as usize) / LOSETA_X).min(nt - 1);
                if t1 - t0 <= 2 {
                    let idx_dir = (e.dir < 0) as usize;
                    let m = (e.m * inv_l) as f32;
                    for (t, lista) in self.enteras[idx_dir].iter_mut().enumerate().take(t1 + 1).skip(t0) {
                        let tx0 = (t * LOSETA_X) as f64;
                        lista.push([((xa - tx0) * k) as f32, m]);
                    }
                    if t1 + 1 < nt {
                        self.enteras_v0[t1 + 1] = self.enteras_v0[t1 + 1].wrapping_add(dir32);
                    }
                    continue;
                }
            }
            let y0 = e.y0.max(0.0);
            let y1 = e.y1.min(h);
            let fa = (y0 as usize).min(alto);
            let fb = (y1.ceil() as usize).min(alto);
            let m = (e.m * inv_l) as f32;
            let dir8 = e.dir as i8;
            for f in fa..fb {
                let yl = f as f64;
                let ra = y0.max(yl);
                let rb = y1.min(yl + 1.0);
                let fa_l = ((ra - yl) * LINEAS as f64).floor().clamp(0.0, (LINEAS - 1) as f64) as usize;
                let a = if yl + (fa_l as f64 + Y_OFF[fa_l] as f64) * paso_y >= ra { fa_l } else { fa_l + 1 };
                let b = if rb >= yl + 1.0 {
                    LINEAS
                } else {
                    let fb_l = ((rb - yl) * LINEAS as f64).floor().clamp(0.0, (LINEAS - 1) as f64) as usize;
                    if yl + (fb_l as f64 + Y_OFF[fb_l] as f64) * paso_y < rb { fb_l + 1 } else { fb_l }
                };
                if a >= b {
                    continue;
                }
                let ya_s = yl + (a as f64 + Y_OFF[a] as f64) * paso_y;
                let xa = e.x(ya_s);
                let xb = if b - a > 1 {
                    e.x(yl + ((b - 1) as f64 + Y_OFF[b - 1] as f64) * paso_y)
                } else {
                    xa
                };
                let xmin = xa.min(xb) - margen;
                let xmax = xa.max(xb) + margen;
                let base_f = f * nt;
                if xmax <= 0.0 {
                    let v = &mut self.fila_v0[base_f];
                    for vl in &mut v[a..b] {
                        *vl = vl.wrapping_add(dir32);
                    }
                    continue;
                }
                if xmin >= wf {
                    continue;
                }
                let t0 = ((xmin.max(0.0) as usize) / LOSETA_X).min(nt - 1);
                let t1 = ((xmax.min(wf) as usize) / LOSETA_X).min(nt - 1);
                if t1 - t0 > 1 {
                    // Una arista casi horizontal puede abarcar miles de losetas. Guardar solo la
                    // intersección de cada línea, con coste independiente del ancho de la página.
                    for l in a..b {
                        let x = e.x(yl + (l as f64 + Y_OFF[l] as f64) * paso_y);
                        if x >= wf {
                            continue;
                        }
                        let t = (x.max(0.0) as usize / LOSETA_X).min(nt - 1);
                        self.compactas[base_f + t].push(Compacta {
                            x: ((x - (t * LOSETA_X) as f64) * k) as f32,
                            m: 0.0,
                            a: l as u8,
                            b: (l + 1) as u8,
                            dir: dir8,
                        });
                        if t + 1 < nt {
                            let v = &mut self.fila_v0[base_f + t + 1][l];
                            *v = v.wrapping_add(dir32);
                        }
                    }
                    continue;
                }
                if t1 + 1 < nt {
                    let v = &mut self.fila_v0[base_f + t1 + 1];
                    for vl in &mut v[a..b] {
                        *vl = vl.wrapping_add(dir32);
                    }
                }
                let (x_ref, m_loc) = if b - a == 1 { (xa, 0.0) } else { (e.x(yl), m) };
                for t in t0..=t1 {
                    let tx0 = (t * LOSETA_X) as f64;
                    self.compactas[base_f + t].push(Compacta {
                        x: ((x_ref - tx0) * k) as f32,
                        m: m_loc,
                        a: a as u8,
                        b: b as u8,
                        dir: dir8,
                    });
                }
            }
        }
    }

    fn fila_densa(&mut self, f: usize, regla: Regla, w: usize) {
        let max_n = LOSETA_X.min(w) * SUB_X;
        if self.delta.len() < max_n + 1 {
            self.delta.resize(max_n + 1, [0; LINEAS]);
        }
        // Sumar 2^23 deja en los bits bajos el entero más cercano.
        const DOS23: f32 = 8388608.0;
        let fase: [f32; LINEAS] = std::array::from_fn(|l| FASES[l] - 0.5);
        let linea: [f32; LINEAS] = std::array::from_fn(|l| l as f32 + Y_OFF[l]);
        let ini = (f * LINEAS) as f32;
        let nt = self.losetas_x;
        let base_f = f * nt;
        let mut ve = 0i32;
        let mut vf = [0i32; LINEAS];

        for t in 0..nt {
            ve = ve.wrapping_add(self.enteras_v0[t]);
            let fv = self.fila_v0[base_f + t];
            for l in 0..LINEAS {
                vf[l] = vf[l].wrapping_add(fv[l]);
            }
            let v_ini: [i32; LINEAS] = std::array::from_fn(|l| vf[l].wrapping_add(ve));
            let tx0 = t * LOSETA_X;
            let tx1 = (tx0 + LOSETA_X).min(w);
            let tw = tx1 - tx0;
            let e0 = &self.enteras[0][t];
            let e1 = &self.enteras[1][t];
            let comp = &self.compactas[base_f + t];
            if e0.is_empty() && e1.is_empty() && comp.is_empty() {
                let dentro: usize = match regla {
                    Regla::NoNulo => v_ini.iter().map(|&v| (v != 0) as usize).sum(),
                    Regla::ParImpar => v_ini.iter().map(|&v| (v & 1) as usize).sum(),
                };
                self.cob[tx0..tx1].fill(dentro as f32 * (1.0 / LINEAS as f32));
                continue;
            }
            let n = tw * SUB_X;
            let tope = n as f32;
            let casilla = |x: f32| {
                let x = if x > 0.0 { x } else { 0.0 };
                let x = if x < tope { x } else { tope };
                ((x + DOS23).to_bits() & 0x7f_ffff) as usize
            };
            let max_v = ve
                .unsigned_abs()
                .saturating_add(vf.iter().map(|v| v.unsigned_abs()).max().unwrap_or(0))
                .saturating_add((e0.len() + e1.len() + comp.len()) as u32);
            if max_v < i16::MAX as u32 {
                let v_ini16: [i16; LINEAS] = v_ini.map(|v| v as i16);
                let delta = &mut self.delta[..n + 1];
                for (lista, dir) in [(e0, 1i16), (e1, -1i16)] {
                    for &[x0, m] in lista {
                        let x = x0 + m * ini;
                        let mut c = [0usize; LINEAS];
                        for l in 0..LINEAS {
                            c[l] = casilla(x + m * linea[l] + fase[l]);
                        }
                        for l in 0..LINEAS {
                            let d = &mut delta[c[l]][l];
                            *d = d.wrapping_add(dir);
                        }
                    }
                }
                for &c in comp {
                    let dir = c.dir as i16;
                    if c.a == 0 && c.b == LINEAS as u8 {
                        let mut idx = [0usize; LINEAS];
                        for l in 0..LINEAS {
                            idx[l] = casilla(c.x + c.m * linea[l] + fase[l]);
                        }
                        for l in 0..LINEAS {
                            let d = &mut delta[idx[l]][l];
                            *d = d.wrapping_add(dir);
                        }
                    } else {
                        let a = c.a as usize;
                        let b = c.b as usize;
                        for l in a..b {
                            let d = &mut delta[casilla(c.x + c.m * linea[l] + fase[l])][l];
                            *d = d.wrapping_add(dir);
                        }
                    }
                }
                match regla {
                    Regla::NoNulo => sumar_densa::<false>(delta, &mut self.cob[tx0..tx1], v_ini16),
                    Regla::ParImpar => sumar_densa::<true>(delta, &mut self.cob[tx0..tx1], v_ini16),
                }
            } else {
                if self.delta32.len() < max_n + 1 {
                    self.delta32.resize(max_n + 1, [0; LINEAS]);
                }
                let delta = &mut self.delta32[..n + 1];
                for (lista, dir) in [(e0, 1i32), (e1, -1i32)] {
                    for &[x0, m] in lista {
                        let x = x0 + m * ini;
                        let mut c = [0usize; LINEAS];
                        for l in 0..LINEAS {
                            c[l] = casilla(x + m * linea[l] + fase[l]);
                        }
                        for l in 0..LINEAS {
                            let d = &mut delta[c[l]][l];
                            *d = d.wrapping_add(dir);
                        }
                    }
                }
                for &c in comp {
                    let dir = c.dir as i32;
                    if c.a == 0 && c.b == LINEAS as u8 {
                        let mut idx = [0usize; LINEAS];
                        for l in 0..LINEAS {
                            idx[l] = casilla(c.x + c.m * linea[l] + fase[l]);
                        }
                        for l in 0..LINEAS {
                            let d = &mut delta[idx[l]][l];
                            *d = d.wrapping_add(dir);
                        }
                    } else {
                        let a = c.a as usize;
                        let b = c.b as usize;
                        for l in a..b {
                            let d = &mut delta[casilla(c.x + c.m * linea[l] + fase[l])][l];
                            *d = d.wrapping_add(dir);
                        }
                    }
                }
                match regla {
                    Regla::NoNulo => sumar_densa32::<false>(delta, &mut self.cob[tx0..tx1], v_ini),
                    Regla::ParImpar => sumar_densa32::<true>(delta, &mut self.cob[tx0..tx1], v_ini),
                }
            }
        }
    }
}

/// Cuenta las muestras de dentro de cada píxel (ruta rápida en 16 bits) y deja las casillas a cero.
fn sumar_densa<const PAR_IMPAR: bool>(delta: &mut [[i16; LINEAS]], cob: &mut [f32], mut v: [i16; LINEAS]) {
    for (c, bloque) in cob.iter_mut().zip(delta.as_chunks_mut::<SUB_X>().0) {
        let mut m = [0i16; LINEAS];
        for d in bloque.iter_mut() {
            let dv = *d;
            *d = [0; LINEAS];
            for l in 0..LINEAS {
                v[l] = v[l].wrapping_add(dv[l]);
                m[l] += if PAR_IMPAR { v[l] & 1 } else { (v[l] != 0) as i16 };
            }
        }
        *c = m.iter().map(|&m| m as i32).sum::<i32>() as f32 * (1.0 / (SUB_X * LINEAS) as f32);
    }
    if let Some(d) = delta.last_mut() {
        *d = [0; LINEAS];
    }
}

/// Cuenta las muestras de dentro de cada píxel en 32 bits cuando las vueltas pueden superar 16 bits.
fn sumar_densa32<const PAR_IMPAR: bool>(delta: &mut [[i32; LINEAS]], cob: &mut [f32], mut v: [i32; LINEAS]) {
    for (c, bloque) in cob.iter_mut().zip(delta.as_chunks_mut::<SUB_X>().0) {
        let mut m = [0i32; LINEAS];
        for d in bloque.iter_mut() {
            let dv = *d;
            *d = [0; LINEAS];
            for l in 0..LINEAS {
                v[l] = v[l].wrapping_add(dv[l]);
                m[l] += if PAR_IMPAR { v[l] & 1 } else { (v[l] != 0) as i32 };
            }
        }
        *c = m.iter().sum::<i32>() as f32 * (1.0 / (SUB_X * LINEAS) as f32);
    }
    // Lo que cae más allá del borde.
    if let Some(d) = delta.last_mut() {
        *d = [0; LINEAS];
    }
}

/// Rellena la franja [a, b], que ninguna arista empieza ni acaba por dentro. Los cruces la parten. `v0`: las
/// vueltas que hay a su izquierda.
#[allow(clippy::too_many_arguments)]
fn franja(
    act: &mut [Activa],
    a: f64,
    b: f64,
    regla: Regla,
    v0: i32,
    acc: &mut [f64],
    w: usize,
    r: &mut (usize, usize),
    cruces: &mut usize,
) {
    if act.len() <= 32 {
        // Inserción: casi siempre vienen ya ordenadas o casi.
        for i in 1..act.len() {
            let mut j = i;
            while j > 0 && act[j - 1].xa + act[j - 1].xb > act[j].xa + act[j].xb {
                act.swap(j - 1, j);
                j -= 1;
            }
        }
    } else {
        act.sort_unstable_by(|p, q| (p.xa + p.xb).total_cmp(&(q.xa + q.xb)));
    }
    const E: f64 = 1e-6;
    if *cruces < TOPE_CRUCES {
        // Con el orden de la mitad, un par vecino invertido arriba o abajo es un cruce.
        let mut t = 1.0f64;
        for p in act.windows(2) {
            let (da, db) = (p[1].xa - p[0].xa, p[1].xb - p[0].xb);
            if (da < -E && db > E) || (db < -E && da > E) {
                t = t.min(da / (da - db));
            }
        }
        if t > 1e-6 && t < 1.0 - 1e-6 {
            *cruces += 1;
            let m = a + (b - a) * t;
            if m > a && m < b {
                let mut abajo: Vec<Activa> = Vec::with_capacity(act.len());
                for e in act.iter_mut() {
                    let xm = e.xa + (e.xb - e.xa) * t;
                    abajo.push(Activa { xa: xm, xb: e.xb, dir: e.dir });
                    e.xb = xm;
                }
                franja(act, a, m, regla, v0, acc, w, r, cruces);
                return franja(&mut abajo, m, b, regla, v0, acc, w, r, cruces);
            }
        }
    }
    let d = b - a;
    let mut v = v0;
    for e in act.iter() {
        let antes = regla.dentro(v);
        v += e.dir;
        let ahora = regla.dentro(v);
        if antes != ahora {
            sumar(acc, w, r, e.xa, e.xb, if ahora { d } else { -d });
        }
    }
}

/// Añade a unas coberturas ya hechas lo sumado en una fila, y la deja a cero.
fn juntar(acc: &mut [f64], cob: &mut [f32]) {
    let mut s = 0.0;
    for (a, c) in acc.iter_mut().zip(cob.iter_mut()) {
        s += *a;
        *c = (*c + s.abs() as f32).min(1.0);
    }
    acc.fill(0.0);
}

/// Suma acumulada de una fila, por trechos; la deja a cero. Donde no cambia (dentro y fuera del path) no se
/// escribe píxel a píxel.
#[inline]
fn emitir(acc: &mut [f64], cob: &mut [f32], r: (usize, usize), w: usize, mut salida: impl FnMut(usize, Trecho)) {
    const DE: usize = 8;
    if r.0 >= r.1 {
        return;
    }
    // El redondeo deja restos de 1e-16: se ignoran.
    let cubre = |s: f64| if (s.abs() as f32) < 1e-6 { 0.0 } else { (s.abs() as f32).min(1.0) };
    let ceros = |v: &[f64]| v.iter().fold(0, |a, v| a | v.to_bits() << 1) == 0;
    let mut s = 0.0;
    // Lo que va de `ini` a `x` está en `cob`, por salir.
    let (mut ini, mut x) = (r.0, r.0);
    while x < r.1 {
        let mut y = x;
        while y + DE <= r.1 && ceros(&acc[y..y + DE]) {
            y += DE;
        }
        if y - x >= LISO_MIN {
            if ini < x {
                salida(ini, Trecho::Varios(&cob[ini..x]));
            }
            if cubre(s) > 0.0 {
                salida(x, Trecho::Liso(y - x, cubre(s)));
            }
            (ini, x) = (y, y);
            continue;
        }
        cob[x..y].fill(cubre(s));
        x = (y + DE).min(r.1);
        for (a, c) in acc[y..x].iter_mut().zip(&mut cob[y..x]) {
            s += *a;
            *a = 0.0;
            *c = cubre(s);
        }
    }
    // Una celda más allá del borde guarda lo que ya no se ve.
    let fin = r.1.min(w);
    if ini < fin {
        salida(ini, Trecho::Varios(&cob[ini..fin]));
    }
    // Si queda área abierta a la derecha (lo de más allá del borde no se suma), llega hasta el final.
    if s.abs() > 1e-6 && r.1 < w {
        salida(r.1, Trecho::Liso(w - r.1, (s.abs() as f32).min(1.0)));
    }
}

#[cfg(test)]
mod pruebas {
    use super::*;

    #[test]
    fn las_vueltas_cruzan_losetas_y_el_ultimo_bloque_parcial() {
        let w = LOSETA_X * 4 + 7;
        let mut esc = Escaner::default();
        for _ in 0..2 {
            esc.poligono([Punto::new(-1.0, 0.0), Punto::new(w as f64 + 1.0, 1.0),
                Punto::new(-1.0, 1.0)].into_iter(), 1.0);
        }
        esc.cob.resize(w, 0.0);
        esc.compactar(1, w);
        assert!(esc.compactas.iter().map(Vec::len).sum::<usize>() <= 2 * LINEAS);
        for regla in [Regla::NoNulo, Regla::ParImpar] {
            esc.fila_densa(0, regla, w);
            for (x, &c) in esc.cob.iter().enumerate() {
                let area = match regla {
                    Regla::NoNulo => 1.0 - (x as f32 + 1.5) / (w + 2) as f32,
                    Regla::ParImpar => 0.0,
                };
                assert!((c - area).abs() <= 1.0 / LINEAS as f32, "x={x}, c={c}");
            }
        }
    }

    #[test]
    fn triangulos_cruzados_conservan_el_area_al_repetir_el_contorno() {
        let a = Punto::new(0.0, 0.0);
        let b = Punto::new(1.0, 0.0);
        let c = Punto::new(1.0, 1.0);
        let d = Punto::new(0.0, 1.0);
        // Ambos triángulos tienen área 1/2 y comparten el cuarto junto al lado derecho.
        // Un número impar de copias conserva también la paridad en la fila densa.
        for copias in [1, TOPE_FILA / 16 + 1] {
            let mut esc = Escaner::default();
            for _ in 0..copias {
                esc.poligono([a, b, c].into_iter(), 1.0);
                esc.poligono([d, b, c].into_iter(), 1.0);
            }
            for (regla, area) in [(Regla::NoNulo, 0.75), (Regla::ParImpar, 0.5)] {
                let mut cobertura = 0.0;
                esc.rellenar(1, 1, regla, false, |_, _, tramo| {
                    cobertura = match tramo {
                        Trecho::Varios(v) => v[0],
                        Trecho::Liso(_, valor) => valor,
                    };
                });
                assert_eq!(cobertura, area, "{copias} copias, {regla:?}");
            }
        }
    }
}
