//! Recortes. El recorte vigente se guarda como intervalos exactos en x por subfila, y su cobertura no
//! se multiplica por la de cada pintura: dentro del recorte se pinta como si no lo hubiera, y lo que
//! va quedando fuera se aparta (`fuera`) con el color que tenía. Así, muchas pinturas con el mismo
//! borde, o muchos recortes encadenados, no dejan halos: cada píxel acaba con la suma exacta de lo que
//! se ve en cada una de sus partes.

use crate::cobertura::Arista;
use crate::{Punto, Px, Regla};

/// Subfilas por fila de píxeles.
pub const SUBS: usize = 16;

type Tramos = Option<Box<[(f32, f32)]>>;

/// Intervalos de una serie de subfilas, en píxeles de la banda. Vacía si `lo >= hi`.
#[derive(Default)]
pub struct Subs {
    pub lo: Vec<f32>,
    pub hi: Vec<f32>,
    /// Todos los intervalos de las subfilas que tienen más de uno (`lo` y `hi` son entonces los
    /// extremos). Vacío si no hay ninguna.
    pub mas: Vec<Tramos>,
}

impl Subs {
    fn limpiar(&mut self) {
        self.lo.clear();
        self.hi.clear();
        self.mas.clear();
    }

    fn varios(&self, i: usize) -> Option<&[(f32, f32)]> {
        self.mas.get(i).and_then(|m| m.as_deref())
    }

    fn poner(&mut self, i: usize, v: &[(f32, f32)]) {
        (self.lo[i], self.hi[i]) = match v {
            [] => (0.0, 0.0),
            _ => (v[0].0, v[v.len() - 1].1),
        };
        if v.len() > 1 {
            if self.mas.is_empty() {
                self.mas.resize(self.lo.len(), None);
            }
            self.mas[i] = Some(v.into());
        } else if let Some(m) = self.mas.get_mut(i) {
            *m = None;
        }
    }

    /// Corta la subfila `i` con la `j` de otra serie.
    fn cortar(&mut self, i: usize, o: &Subs, j: usize, tmp: &mut Vec<(f32, f32)>) {
        let (ma, mb) = (self.varios(i), o.varios(j));
        if ma.is_none() && mb.is_none() {
            let (lo, hi) = (self.lo[i].max(o.lo[j]), self.hi[i].min(o.hi[j]));
            (self.lo[i], self.hi[i]) = if lo < hi { (lo, hi) } else { (0.0, 0.0) };
            return;
        }
        tmp.clear();
        let (ua, ub) = ([(self.lo[i], self.hi[i])], [(o.lo[j], o.hi[j])]);
        let a = ma.unwrap_or(&ua);
        let b = mb.unwrap_or(&ub);
        let (mut p, mut q) = (0, 0);
        while p < a.len() && q < b.len() {
            let (lo, hi) = (a[p].0.max(b[q].0), a[p].1.min(b[q].1));
            if lo < hi {
                tmp.push((lo, hi));
            }
            if a[p].1 < b[q].1 {
                p += 1;
            } else {
                q += 1;
            }
        }
        let v = std::mem::take(tmp);
        self.poner(i, &v);
        *tmp = v;
    }
}

/// Un recorte vigente sobre una ventana de la banda.
pub struct Nivel {
    pub x0: usize,
    pub x1: usize,
    pub y0: usize,
    pub y1: usize,
    /// Profundidad de `Guardar` en que se creó.
    pub prof: u32,
    /// Fracción de cada píxel dentro del recorte.
    pub c: Vec<f32>,
    /// Lo que ha quedado fuera desde que se creó el nivel, ya ponderado por su área.
    pub fuera: Vec<Px>,
    pub subs: Subs,
    pub pesos: Vec<f32>,
    /// Filas en las que aún queda algo dentro.
    pub vivas: usize,
    /// Píxeles con algo dentro, por fila.
    pub filas: Vec<(usize, usize)>,
    /// Dónde ha cambiado `c` desde que se creó el nivel: hasta dos tramos por fila, sin solaparse, en
    /// píxeles de la banda. Fuera de ellos `fuera` está a cero.
    pub cambios: Vec<[(u32, u32); 2]>,
}

/// Memoria de niveles acabados: `c`, toda a unos, y `fuera`, toda a ceros.
#[derive(Default)]
pub struct Libres(Vec<(Vec<f32>, Vec<Px>)>);

/// Añade un tramo a los cambios de una fila.
fn anotar(v: &mut [(u32, u32); 2], a: usize, b: usize) {
    let n = (a as u32, b as u32);
    let vacio = |t: (u32, u32)| t.0 >= t.1;
    let unir = |p: (u32, u32), q: (u32, u32)| (p.0.min(q.0), p.1.max(q.1));
    if vacio(v[0]) {
        v[0] = n;
    } else if n.0 <= v[0].1 && n.1 >= v[0].0 {
        v[0] = unir(v[0], n);
    } else if vacio(v[1]) {
        v[1] = n;
    } else {
        // Se junta con el que menos crezca.
        let crece = |p: (u32, u32)| unir(p, n).1 - unir(p, n).0 - (p.1 - p.0);
        let k = (crece(v[1]) < crece(v[0])) as usize;
        v[k] = unir(v[k], n);
    }
    if !vacio(v[1]) && v[1].0 <= v[0].1 && v[1].1 >= v[0].0 {
        *v = [unir(v[0], v[1]), (0, 0)];
    }
}

/// La forma nueva con la que se corta, por subfilas de la ventana.
#[derive(Default)]
pub struct Corte {
    pub subs: Subs,
    /// Factor del peso de cada subfila (rectángulos: borde superior e inferior exactos).
    pub pesos: Vec<f32>,
    /// Filas de píxeles en las que todos los pesos son 1.
    enteras: Vec<bool>,
    cruces: Vec<Vec<(f32, i32)>>,
}

impl Corte {
    /// Corte por un rectángulo, en píxeles de la banda; la ventana empieza en la fila `y0`.
    pub fn rect(&mut self, x: (f64, f64), y: (f64, f64), y0: usize, alto: usize) {
        self.subs.limpiar();
        self.pesos.clear();
        for s in 0..alto * SUBS {
            let a = y0 as f64 + s as f64 / SUBS as f64;
            let b = a + 1.0 / SUBS as f64;
            let p = ((b.min(y.1) - a.max(y.0)) * SUBS as f64).clamp(0.0, 1.0);
            self.pesos.push(p as f32);
            let (lo, hi) = if p > 0.0 && x.0 < x.1 { (x.0 as f32, x.1 as f32) } else { (0.0, 0.0) };
            self.subs.lo.push(lo);
            self.subs.hi.push(hi);
        }
        self.enteras.clear();
        self.enteras.extend(self.pesos.chunks(SUBS).map(|p| p.iter().all(|&p| p == 1.0)));
    }

    /// Corte por un polígono convexo ya en píxeles, sin construir la lista de aristas.
    /// Solo rellena las filas vivas `f_ini..f_fin`.
    pub fn convexa(&mut self, pts: &[Punto], ox: f64, oy: f64, f_ini: usize, f_fin: usize, alto: usize) {
        let n = alto * SUBS;
        let k = SUBS as f64;
        self.pesos.clear();
        self.subs.limpiar();
        self.subs.lo.resize(n, f32::INFINITY);
        self.subs.hi.resize(n, f32::NEG_INFINITY);
        let (s_ini, s_fin) = (f_ini * SUBS, f_fin * SUBS);
        let (y_min, y_max) = (oy + f_ini as f64, oy + f_fin as f64);
        let len = pts.len();
        if len < 2 {
            return;
        }
        let mut p = pts[len - 1];
        for &q in pts {
            if !((p.y <= y_min && q.y <= y_min) || (p.y >= y_max && q.y >= y_max)) && p.y != q.y {
                let (p0, p1) = if p.y < q.y { (p, q) } else { (q, p) };
                let y0 = p0.y - oy;
                let y1 = p1.y - oy;
                let a = ((y0 * k - 0.5).ceil().max(s_ini as f64) as usize).min(s_fin);
                let b = ((y1 * k - 0.5).ceil().max(s_ini as f64) as usize).min(s_fin);
                if a < b {
                    let m = (p1.x - p0.x) / (p1.y - p0.y);
                    let paso = m / k;
                    let x = (p0.x - ox) + m * ((a as f64 + 0.5) / k - y0);
                    for (i, (lo, hi)) in self.subs.lo[a..b].iter_mut().zip(&mut self.subs.hi[a..b]).enumerate() {
                        let v = (x + paso * i as f64) as f32;
                        *lo = lo.min(v);
                        *hi = hi.max(v);
                    }
                }
            }
            p = q;
        }
    }

    /// Corte por un path: sus aristas, con y relativa a la primera fila de la ventana.
    pub fn path(&mut self, aristas: &[Arista], regla: Regla, convexa: bool, alto: usize) {
        let n = alto * SUBS;
        let k = SUBS as f64;
        self.pesos.clear();
        self.subs.limpiar();
        if convexa {
            self.subs.lo.resize(n, f32::INFINITY);
            self.subs.hi.resize(n, f32::NEG_INFINITY);
        } else {
            self.subs.lo.resize(n, 0.0);
            self.subs.hi.resize(n, 0.0);
            if self.cruces.len() < n {
                self.cruces.resize_with(n, Vec::new);
            }
            self.cruces[..n].iter_mut().for_each(Vec::clear);
        }
        for e in aristas {
            // Subfilas cuyo centro cruza la arista.
            let a = (e.y0 * k - 0.5).ceil().max(0.0) as usize;
            let b = ((e.y1 * k - 0.5).ceil().max(0.0) as usize).min(n);
            let paso = e.m / k;
            let x = e.x((a as f64 + 0.5) / k);
            if a >= b {
                continue;
            }
            if convexa {
                for (i, (lo, hi)) in self.subs.lo[a..b].iter_mut().zip(&mut self.subs.hi[a..b]).enumerate() {
                    let v = (x + paso * i as f64) as f32;
                    *lo = lo.min(v);
                    *hi = hi.max(v);
                }
            } else {
                for (i, s) in self.cruces.iter_mut().take(b).skip(a).enumerate() {
                    s.push(((x + paso * i as f64) as f32, e.dir));
                }
            }
        }
        if convexa {
            return;
        }
        let mut v: Vec<(f32, f32)> = Vec::new();
        for (i, c) in self.cruces[..n].iter_mut().enumerate() {
            if c.is_empty() {
                continue;
            }
            c.sort_unstable_by(|a, b| a.0.total_cmp(&b.0));
            v.clear();
            let mut w = 0;
            let mut ini = 0.0;
            for &(x, d) in c.iter() {
                let antes = regla.dentro(w);
                w += d;
                match (antes, regla.dentro(w)) {
                    (false, true) => ini = x,
                    (true, false) if x > ini => match v.last_mut() {
                        Some(u) if u.1 >= ini => u.1 = x,
                        _ => v.push((ini, x)),
                    },
                    _ => {}
                }
            }
            self.subs.poner(i, &v);
        }
    }
}

#[inline]
fn escalon(acc: &mut [f32], w: f32, x: f32, p: f32) {
    if x >= w {
        return;
    }
    let x = x.max(0.0);
    let i = x as usize;
    let f = x - i as f32;
    acc[i] += p * (1.0 - f);
    acc[i + 1] += p * f;
}

/// Cobertura de los píxeles `x0..x0 + sal.len()` para las subfilas `r`.
fn cobertura(subs: &Subs, r: std::ops::Range<usize>, pesos: &[f32], x0: usize, sal: &mut [f32], acc: &mut Vec<f32>) {
    let w = sal.len();
    acc.clear();
    acc.resize(w + 2, 0.0);
    let o = x0 as f32;
    for (i, &p) in r.zip(pesos) {
        match subs.varios(i) {
            None if subs.lo[i] >= subs.hi[i] => {}
            None => {
                escalon(acc, w as f32, subs.lo[i] - o, p);
                escalon(acc, w as f32, subs.hi[i] - o, -p);
            }
            Some(v) => {
                for &(a, b) in v {
                    escalon(acc, w as f32, a - o, p);
                    escalon(acc, w as f32, b - o, -p);
                }
            }
        }
    }
    let mut t = 0.0;
    for (c, a) in sal.iter_mut().zip(acc.iter()) {
        t += a;
        *c = if t < 1e-6 {
            0.0
        } else if t > 1.0 - 1e-5 {
            1.0
        } else {
            t
        };
    }
}

#[derive(Default)]
pub struct Tmp {
    nueva: Vec<f32>,
    acc: Vec<f32>,
    ints: Vec<(f32, f32)>,
}

impl Nivel {
    /// Un nivel nuevo sobre la ventana, dentro de `padre` (o de la banda entera).
    pub fn new(padre: Option<&Nivel>, v: (usize, usize, usize, usize), prof: u32, libres: &mut Libres) -> Nivel {
        let (x0, y0, x1, y1) = v;
        let (w, h) = (x1 - x0, y1 - y0);
        let (mut subs, mut pesos, mut filas);
        let (mut c, mut fuera) = libres.0.pop().unwrap_or_default();
        // Siempre crecen: así lo que ya había sigue a unos y a ceros.
        if fuera.len() < w * h {
            c.resize(w * h, 1.0);
            fuera.resize(w * h, [0.0; 4]);
        }
        match padre {
            None => {
                subs = Subs { lo: vec![x0 as f32; h * SUBS], hi: vec![x1 as f32; h * SUBS], mas: vec![] };
                pesos = vec![1.0 / SUBS as f32; h * SUBS];
                filas = vec![(x0, x1); h];
            }
            Some(p) => {
                (subs, pesos, filas) = (Subs::default(), Vec::new(), Vec::with_capacity(h));
                for (f, y) in (y0..y1).enumerate() {
                    let i = (y - p.y0) * (p.x1 - p.x0) + x0 - p.x0;
                    c[f * w..][..w].copy_from_slice(&p.c[i..i + w]);
                    let (a, b) = p.filas[y - p.y0];
                    filas.push((a.max(x0), b.min(x1)));
                }
                let r = (y0 - p.y0) * SUBS..(y1 - p.y0) * SUBS;
                subs.lo.extend_from_slice(&p.subs.lo[r.clone()]);
                subs.hi.extend_from_slice(&p.subs.hi[r.clone()]);
                if !p.subs.mas.is_empty() {
                    subs.mas.extend_from_slice(&p.subs.mas[r.clone()]);
                }
                pesos.extend_from_slice(&p.pesos[r]);
            }
        }
        let vivas = filas.iter().filter(|f| f.0 < f.1).count();
        Nivel { x0, x1, y0, y1, prof, vivas, c, fuera, subs, pesos, filas, cambios: vec![[(0, 0); 2]; h] }
    }

    /// Devuelve la memoria. `raiz`: si no tenía padre, y solo hay que rehacer lo que cambió.
    pub fn soltar(mut self, raiz: bool, libres: &mut Libres) {
        let w = self.x1 - self.x0;
        for (f, v) in self.cambios.iter().enumerate() {
            for &(a, b) in v.iter().filter(|t| t.0 < t.1) {
                let r = f * w + a as usize - self.x0..f * w + b as usize - self.x0;
                self.fuera[r.clone()].fill([0.0; 4]);
                self.c[r].fill(1.0);
            }
        }
        if !raiz {
            let n = w * (self.y1 - self.y0);
            self.c[..n].fill(1.0);
        }
        libres.0.push((self.c, self.fuera));
    }

    /// Deja la fila `f` vacía, apartando en `fuera` todo lo que aún quedaba dentro.
    pub fn vaciar_fila(&mut self, f: usize, dentro: impl Fn(usize) -> Px) {
        let (e0, e1) = self.filas[f];
        if e0 >= e1 {
            return;
        }
        let w = self.x1 - self.x0;
        let base = f * w;
        anotar(&mut self.cambios[f], e0, e1);
        for x in e0..e1 {
            let i = base + x - self.x0;
            let d = self.c[i];
            if d > 0.0 {
                let p = dentro(x);
                let q = &mut self.fuera[i];
                for k in 0..4 {
                    q[k] += d * p[k];
                }
                self.c[i] = 0.0;
            }
        }
        let r = f * SUBS..(f + 1) * SUBS;
        self.subs.lo[r.clone()].fill(0.0);
        self.subs.hi[r.clone()].fill(0.0);
        if !self.subs.mas.is_empty() {
            for m in &mut self.subs.mas[r] {
                *m = None;
            }
        }
        self.filas[f] = (e0, e0);
        self.vivas -= 1;
    }

    /// Fila `f` de la ventana: corta con `corte` y aparta en `fuera` lo que se pierde. `dentro(x)` da
    /// el contenido actual del píxel `x` de la banda.
    pub fn cortar_fila(&mut self, f: usize, corte: &Corte, t: &mut Tmp, dentro: impl Fn(usize) -> Px) {
        let (e0, e1) = self.filas[f];
        if e0 >= e1 {
            return;
        }
        let r = f * SUBS..(f + 1) * SUBS;
        let w = self.x1 - self.x0;
        let (nlo, nhi) = (&corte.subs.lo[r.clone()], &corte.subs.hi[r.clone()]);
        // Camino rápido: todo intervalos simples y no vacíos; solo cambian los píxeles de los bordes.
        let pesa = !corte.pesos.is_empty() && !corte.enteras[f];
        let mut simple = !pesa && corte.subs.mas.is_empty() && self.subs.mas.is_empty();
        let (mut l0, mut l1, mut r0, mut r1) = (f32::INFINITY, 0.0f32, f32::INFINITY, 0.0f32);
        let (mut lo, mut hi) = (f32::INFINITY, 0.0f32);
        if simple {
            let (slo, shi) = (&mut self.subs.lo[r.clone()], &mut self.subs.hi[r.clone()]);
            let mut cambia = false;
            let mut vacia = false;
            for k in 0..SUBS {
                cambia |= (nlo[k] > slo[k]) | (nhi[k] < shi[k]);
                vacia |= nlo[k].max(slo[k]) >= nhi[k].min(shi[k]);
            }
            if !cambia {
                return;
            }
            simple = !vacia;
            if simple {
                for k in 0..SUBS {
                    let (a, b) = (slo[k].max(nlo[k]), shi[k].min(nhi[k]));
                    if a > slo[k] {
                        l0 = l0.min(slo[k]);
                        l1 = l1.max(a);
                    }
                    if b < shi[k] {
                        r0 = r0.min(b);
                        r1 = r1.max(shi[k]);
                    }
                    (slo[k], shi[k]) = (a, b);
                    lo = lo.min(a);
                    hi = hi.max(b);
                }
            }
        }
        if let Some(p) = corte.pesos.get(r.clone()).filter(|_| pesa) {
            for (a, b) in self.pesos[r.clone()].iter_mut().zip(p) {
                *a *= b;
            }
        }
        if !simple {
            for i in r.clone() {
                self.subs.cortar(i, &corte.subs, i, &mut t.ints);
                if self.subs.lo[i] < self.subs.hi[i] {
                    lo = lo.min(self.subs.lo[i]);
                    hi = hi.max(self.subs.hi[i]);
                }
            }
        }
        let (subs, pesos) = (&self.subs, &self.pesos[r.clone()]);
        let base = f * w;
        let mut tramo = |a: usize, b: usize| {
            let (a, b) = (a.max(e0), b.min(e1));
            if a >= b {
                return;
            }
            anotar(&mut self.cambios[f], a, b);
            t.nueva.resize(b - a, 0.0);
            cobertura(subs, r.clone(), pesos, a, &mut t.nueva, &mut t.acc);
            for (x, &n) in (a..b).zip(&t.nueva) {
                let i = base + x - self.x0;
                let d = self.c[i] - n;
                if d > 0.0 {
                    let p = dentro(x);
                    let q = &mut self.fuera[i];
                    for k in 0..4 {
                        q[k] += d * p[k];
                    }
                    self.c[i] = n;
                }
            }
        };
        if simple {
            let (a0, a1) = (l0.max(0.0) as usize, l1.ceil() as usize);
            let (b0, b1) = (r0.clamp(0.0, 1e9) as usize, r1.ceil() as usize);
            if a0 < a1 && b0 < b1 && a1 >= b0 {
                tramo(a0.min(b0), a1.max(b1));
            } else {
                if a0 < a1 {
                    tramo(a0, a1);
                }
                if b0 < b1 {
                    tramo(b0, b1);
                }
            }
        } else {
            tramo(e0, e1);
        }
        self.filas[f] = if lo < hi { (e0.max(lo.max(0.0) as usize), e1.min(hi.ceil() as usize)) } else { (e0, e0) };
        if self.filas[f].0 >= self.filas[f].1 {
            self.vivas -= 1;
        }
    }
}
