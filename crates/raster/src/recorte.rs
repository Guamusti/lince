//! Recortes. El recorte vigente se guarda como intervalos exactos en x por subfila, y su cobertura no
//! se multiplica por la de cada pintura: dentro del recorte se pinta como si no lo hubiera, y lo que
//! va quedando fuera se aparta (`fuera`) con el color que tenía. Así, muchas pinturas con el mismo
//! borde, o muchos recortes encadenados, no dejan halos: cada píxel acaba con la suma exacta de lo que
//! se ve en cada una de sus partes.

use crate::cobertura::Arista;
use crate::{Caja, Punto, Px, Regla};

/// Subfilas por fila de píxeles.
pub const SUBS: usize = 16;

/// Píxeles hasta los que cada cobertura se saca por su cuenta.
const CORTO: usize = 12;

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
    /// Caja exacta que acota la región viva del recorte en píxeles de la banda.
    pub caja: Caja,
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

impl Libres {
    /// Bytes que ocupa.
    pub fn peso(&self) -> usize {
        self.0.iter().map(|(c, f)| c.capacity() * 4 + f.capacity() * size_of::<Px>()).sum()
    }
}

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
    /// Filas que un polígono convexo no toca. Vacía en los demás cortes.
    quieta: Vec<bool>,
    lados: Vec<Lado>,
    cuerdas: Vec<[f64; 2]>,
}

/// Lado de un polígono, que baja de `y0` a `y1` desde `x0`, avanzando `m` por unidad de y.
#[derive(Clone, Copy)]
struct Lado {
    y0: f64,
    y1: f64,
    x0: f64,
    m: f64,
}

impl Corte {
    /// Bytes que ocupa.
    pub fn peso(&self) -> usize {
        let varios = |v: &[Tramos]| v.iter().flatten().map(|t| t.len() * 8).sum::<usize>();
        (self.subs.lo.capacity() + self.subs.hi.capacity() + self.pesos.capacity()) * 4
            + self.subs.mas.capacity() * size_of::<Tramos>() + varios(&self.subs.mas)
            + self.cruces.capacity() * size_of::<Vec<(f32, i32)>>()
            + self.cruces.iter().map(|c| c.capacity() * 8).sum::<usize>()
            + self.lados.capacity() * size_of::<Lado>() + self.cuerdas.capacity() * 16
    }

    /// Corte por un rectángulo, en píxeles de la banda; la ventana empieza en la fila `y0`.
    pub fn rect(&mut self, x: (f64, f64), y: (f64, f64), y0: usize, alto: usize) {
        self.subs.limpiar();
        self.pesos.clear();
        self.quieta.clear();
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

    /// Corte por un polígono convexo ya en píxeles, sin construir la lista de aristas. `cimas`: sus puntos más alto
    /// y más bajo. De un punto al otro la y no vuelve atrás por ninguno de los dos lados, así que se baja por ellos
    /// desde la primera fila que hace falta.
    ///
    /// Solo mira las filas `f_ini..`, de las que `filas` da los píxeles que quedan dentro. En las que no los toca
    /// no hace nada, y las apunta para [`Corte::toca`]: entre dos alturas, el lado izquierdo no se sale por la
    /// derecha de la cuerda que une sus extremos, ni el derecho por la izquierda.
    pub fn convexa(&mut self, pts: &[Punto], cimas: [u32; 2], o: Punto, f_ini: usize, filas: &[(usize, usize)], alto: usize) {
        let n = pts.len();
        let k = SUBS as f64;
        self.pesos.clear();
        self.subs.mas.clear();
        self.subs.lo.resize(alto * SUBS, 0.0);
        self.subs.hi.resize(alto * SUBS, 0.0);
        self.quieta.clear();
        self.quieta.resize(alto, false);
        self.lados.clear();
        let (arriba, abajo) = (cimas[0] as usize, cimas[1] as usize);
        if arriba >= n || abajo >= n {
            return self.vaciar(f_ini, filas.len());
        }
        let (y0, y1) = (o.y + f_ini as f64, o.y + (f_ini + filas.len()) as f64);
        // x de cada lado en lo alto de cada fila, y al final de la última.
        self.cuerdas.clear();
        self.cuerdas.resize(filas.len() + 1, [f64::NAN; 2]);
        for (lado, paso) in [1, n - 1].into_iter().enumerate() {
            let largo = if lado == 0 { (abajo + n - arriba) % n } else { (arriba + n - abajo) % n };
            let en = |i: usize| pts[(arriba + if lado == 0 { i } else { n - i }) % n];
            // El último punto que no pasa de la primera fila.
            let (mut a, mut b) = (0, largo);
            while b - a > 1 {
                let m = (a + b) / 2;
                if en(m).y <= y0 { a = m } else { b = m }
            }
            let mut j = (arriba + a * paso) % n;
            let mut p = pts[j];
            for _ in a..largo {
                if p.y >= y1 {
                    break;
                }
                j += paso;
                if j >= n {
                    j -= n;
                }
                let q = pts[j];
                if q.y > p.y && q.y > y0 {
                    let m = (q.x - p.x) / (q.y - p.y);
                    let x0 = p.x - o.x;
                    self.lados.push(Lado { y0: p.y - o.y, y1: q.y - o.y, x0, m });
                    let c0 = (p.y - y0).ceil().max(0.0) as usize;
                    let c1 = ((q.y - y0).floor() as usize).min(filas.len());
                    for (f, c) in self.cuerdas.iter_mut().enumerate().take(c1 + 1).skip(c0) {
                        c[lado] = x0 + m * (y0 + f as f64 - p.y);
                    }
                }
                p = q;
            }
        }
        for (f, &(e0, e1)) in filas.iter().enumerate() {
            let ([a, b], [c, d]) = (self.cuerdas[f], self.cuerdas[f + 1]);
            // Con un NaN, porque el polígono empieza o acaba en la fila, no se cumple.
            let cabe = |x: f64, y: f64| x.min(y) <= e0 as f64 && x.max(y) >= e1 as f64;
            let quieta = a + b + c + d < f64::INFINITY && cabe(a, b) && cabe(c, d);
            self.quieta[f_ini + f] = quieta || e0 >= e1;
        }
        // Las seguidas, de una vez.
        let mut f = f_ini;
        let fin = f_ini + filas.len();
        while f < fin {
            if self.quieta[f] {
                f += 1;
                continue;
            }
            let ini = f;
            while f < fin && !self.quieta[f] {
                f += 1;
            }
            let (sa, sb) = (ini * SUBS, f * SUBS);
            self.subs.lo[sa..sb].fill(f32::INFINITY);
            self.subs.hi[sa..sb].fill(f32::NEG_INFINITY);
            for l in &self.lados {
                let a = ((l.y0 * k - 0.5).ceil().max(sa as f64) as usize).min(sb);
                let b = ((l.y1 * k - 0.5).ceil().max(sa as f64) as usize).min(sb);
                if a < b {
                    let x = l.x0 + l.m * ((a as f64 + 0.5) / k - l.y0);
                    extremos(&mut self.subs.lo[a..b], &mut self.subs.hi[a..b], x, l.m / k);
                }
            }
        }
    }

    /// Un corte que no deja nada en `n` filas.
    fn vaciar(&mut self, f_ini: usize, n: usize) {
        self.subs.lo[f_ini * SUBS..][..n * SUBS].fill(f32::INFINITY);
        self.subs.hi[f_ini * SUBS..][..n * SUBS].fill(f32::NEG_INFINITY);
    }

    /// Si el corte puede cambiar algo en una fila.
    #[inline]
    pub fn toca(&self, f: usize) -> bool {
        !self.quieta.get(f).is_some_and(|q| *q)
    }

    /// Corte por un path: sus aristas, con y relativa a la primera fila de la ventana.
    pub fn path(&mut self, aristas: &[Arista], regla: Regla, convexa: bool, alto: usize) {
        let n = alto * SUBS;
        let k = SUBS as f64;
        self.pesos.clear();
        self.quieta.clear();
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
                extremos(&mut self.subs.lo[a..b], &mut self.subs.hi[a..b], x, paso);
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

    /// Corte por un path con muchísimos puntos, en streaming sin construir lista de aristas ni vectores de cruces.
    /// Acumula cambios de vueltas en una rejilla compacta que cabe en caché L2 y replica los intervalos a las subfilas.
    pub fn path_denso<'a>(
        &mut self,
        subs: impl Iterator<Item = &'a [Punto]>,
        o: Punto,
        m: Option<&crate::Matriz>,
        regla: Regla,
        (ancho, alto): (usize, usize),
        n_pts: usize,
    ) {
        // Para paths extremos (> 500k pts) muestreamos 1 línea/fila y 2 casillas/px (128 KB para 16 filas: cabe en L2);
        // para paths densos medianos, 4 líneas/fila y 4 casillas/px.
        let (sub_y, sub_x): (usize, usize) = if n_pts > 500_000 { (1, 2) } else { (4, 4) };
        let rep_y = SUBS / sub_y;
        let n = alto * SUBS;
        let ny = alto * sub_y;
        let ky = sub_y as f64;
        let alto_f = alto as f64;
        self.pesos.clear();
        self.quieta.clear();
        self.subs.limpiar();
        self.subs.lo.resize(n, 0.0);
        self.subs.hi.resize(n, 0.0);
        if ancho == 0 || alto == 0 {
            return;
        }
        let cols = ancho * sub_x + 2;
        let mut delta = vec![0i32; ny * cols];
        let max_bin = (cols - 1) as f64;
        let esc_x = sub_x as f64;
        for s in subs {
            let Some(&ult) = s.last() else { continue };
            let mut prev = m.map_or(ult, |m| m.aplicar(ult));
            prev = Punto::new(prev.x - o.x, prev.y - o.y);
            for &p in s {
                let mut act = m.map_or(p, |m| m.aplicar(p));
                act = Punto::new(act.x - o.x, act.y - o.y);
                if prev.y != act.y {
                    let ((y0, x0), (y1, x1), dir) = if prev.y < act.y {
                        ((prev.y, prev.x), (act.y, act.x), 1i32)
                    } else {
                        ((act.y, act.x), (prev.y, prev.x), -1i32)
                    };
                    if y1 > 0.0 && y0 < alto_f {
                        let a = (y0 * ky - 0.5).ceil().max(0.0) as usize;
                        let b = ((y1 * ky - 0.5).ceil().max(0.0) as usize).min(ny);
                        if a < b {
                            let slope = (x1 - x0) / (y1 - y0);
                            let paso = slope / ky;
                            let mut x = x0 + ((a as f64 + 0.5) / ky - y0) * slope;
                            for sf in a..b {
                                let bin = (x * esc_x).round().clamp(0.0, max_bin) as usize;
                                let cel = &mut delta[sf * cols + bin];
                                *cel = cel.wrapping_add(dir);
                                x += paso;
                            }
                        }
                    }
                }
                prev = act;
            }
        }
        let inv_esc = 1.0 / sub_x as f32;
        let mut v: Vec<(f32, f32)> = Vec::new();
        for sf in 0..ny {
            let fila = &delta[sf * cols..(sf + 1) * cols];
            v.clear();
            let mut w = 0i32;
            let mut ini = 0.0f32;
            for (b, &d) in fila[..cols - 1].iter().enumerate() {
                if d == 0 {
                    continue;
                }
                let antes = regla.dentro(w);
                w = w.wrapping_add(d);
                let x = b as f32 * inv_esc;
                match (antes, regla.dentro(w)) {
                    (false, true) => ini = x,
                    (true, false) if x > ini => match v.last_mut() {
                        Some(u) if u.1 >= ini => u.1 = x,
                        _ => v.push((ini, x)),
                    },
                    _ => {}
                }
            }
            if regla.dentro(w) && ancho as f32 > ini {
                v.push((ini, ancho as f32));
            }
            let base = sf * rep_y;
            for k in 0..rep_y {
                self.subs.poner(base + k, &v);
            }
        }
    }
}

#[inline]
fn menor(a: f32, b: f32) -> f32 {
    if a < b { a } else { b }
}

#[inline]
fn mayor(a: f32, b: f32) -> f32 {
    if a > b { a } else { b }
}

/// Lleva los extremos de unas subfilas seguidas hasta un lado que empieza en `x` y avanza `paso` en cada una.
#[inline]
fn extremos(lo: &mut [f32], hi: &mut [f32], x: f64, paso: f64) {
    let (x, paso) = (x as f32, paso as f32);
    for (i, (lo, hi)) in lo.iter_mut().zip(hi).enumerate() {
        let v = x + paso * (i as i32 as f32);
        *lo = menor(*lo, v);
        *hi = mayor(*hi, v);
    }
}

/// Las subfilas de una fila de píxeles.
type Fila = [f32; SUBS];

/// Lo mismo que [`cobertura`] para una fila de intervalos simples y pocos píxeles: cada uno por su cuenta.
fn cobertura_corta(lo: &Fila, hi: &Fila, pesos: &Fila, x0: usize, sal: &mut [f32]) {
    for (i, c) in sal.iter_mut().enumerate() {
        let x = (x0 + i + 1) as f32;
        let mut s: Fila = [0.0; SUBS];
        for k in 0..SUBS {
            let a = menor(mayor(x - lo[k], 0.0), 1.0);
            let b = menor(mayor(x - hi[k], 0.0), 1.0);
            s[k] = (a - b) * pesos[k];
        }
        let mut n = SUBS / 2;
        while n > 0 {
            for k in 0..n {
                s[k] += s[k + n];
            }
            n /= 2;
        }
        *c = redonda(s[0]);
    }
}

/// Quita los restos del redondeo.
#[inline]
fn redonda(t: f32) -> f32 {
    if t < 1e-6 {
        0.0
    } else if t > 1.0 - 1e-5 {
        1.0
    } else {
        t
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
        *c = redonda(t);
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
        let caja_v = Caja::new(x0 as f64, y0 as f64, x1 as f64, y1 as f64);
        let caja = padre.map_or(caja_v, |p| p.caja.cortar(&caja_v));
        Nivel { x0, x1, y0, y1, caja, prof, vivas, c, fuera, subs, pesos, filas, cambios: vec![[(0, 0); 2]; h] }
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
        // Acotar el pool de buffers de recorte para no retener cientos de MB entre hilos tras anidamientos profundos.
        let peso = self.c.capacity() * 4 + self.fuera.capacity() * size_of::<Px>();
        if libres.0.len() < 4 && peso <= (4 << 20) && libres.peso() + peso <= (8 << 20) {
            libres.0.push((self.c, self.fuera));
        }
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

    /// Comprueba si aplicar `corte` sobre las filas `f_ini..f_fin` modificaría alguna subfila viva de este nivel.
    pub fn cambiaria(&self, corte: &Corte, f_ini: usize, f_fin: usize) -> bool {
        for f in f_ini..f_fin {
            if !corte.toca(f) {
                continue;
            }
            let r = f * SUBS..(f + 1) * SUBS;
            let pesa = !corte.pesos.is_empty() && !corte.enteras[f];
            for i in r {
                if self.subs.lo[i] >= self.subs.hi[i] {
                    continue;
                }
                if pesa && corte.pesos[i] < 1.0 {
                    return true;
                }
                if corte.subs.varios(i).is_some() {
                    return true;
                }
                if corte.subs.lo[i] > self.subs.lo[i] || corte.subs.hi[i] < self.subs.hi[i] {
                    return true;
                }
            }
        }
        false
    }

    /// Fila `f` de la ventana: corta con `corte` y aparta en `fuera` lo que se pierde. `dentro(x)` da
    /// el contenido actual del píxel `x` de la banda. Da si ha cambiado algo.
    #[inline]
    pub fn cortar_fila(&mut self, f: usize, corte: &Corte, t: &mut Tmp, dentro: impl Fn(usize) -> Px) -> bool {
        let (e0, e1) = self.filas[f];
        if e0 >= e1 {
            return false;
        }
        let r = f * SUBS..(f + 1) * SUBS;
        let w = self.x1 - self.x0;
        // Camino rápido: todo intervalos simples y no vacíos; solo cambian los píxeles de los bordes.
        let pesa = !corte.pesos.is_empty() && !corte.enteras[f];
        let mut simple = !pesa && corte.subs.mas.is_empty() && self.subs.mas.is_empty();
        let (mut l0, mut l1, mut r0, mut r1) = (f32::INFINITY, 0.0f32, f32::INFINITY, 0.0f32);
        let (mut lo, mut hi) = (f32::INFINITY, 0.0f32);
        if simple {
            let fila = |s: &Vec<f32>| s.as_chunks::<SUBS>().0[f];
            let (nlo, nhi): (Fila, Fila) = (fila(&corte.subs.lo), fila(&corte.subs.hi));
            let (slo, shi) = (&mut self.subs.lo.as_chunks_mut::<SUBS>().0[f], &mut self.subs.hi.as_chunks_mut::<SUBS>().0[f]);
            let (mut cambia, mut vacia) = (0u32, 0u32);
            for k in 0..SUBS {
                cambia |= (nlo[k] > slo[k]) as u32 | (nhi[k] < shi[k]) as u32;
                vacia |= (mayor(nlo[k], slo[k]) >= menor(nhi[k], shi[k])) as u32;
            }
            if cambia == 0 {
                return false;
            }
            simple = vacia == 0;
            if simple {
                const NADA: f32 = f32::INFINITY;
                let mut v: [Fila; 6] = [[0.0; SUBS]; 6];
                let [vl0, vl1, vr0, vr1, a, b] = &mut v;
                for k in 0..SUBS {
                    a[k] = mayor(slo[k], nlo[k]);
                    b[k] = menor(shi[k], nhi[k]);
                    let (iz, de) = (a[k] > slo[k], b[k] < shi[k]);
                    vl0[k] = if iz { slo[k] } else { NADA };
                    vl1[k] = if iz { a[k] } else { 0.0 };
                    vr0[k] = if de { b[k] } else { NADA };
                    vr1[k] = if de { shi[k] } else { 0.0 };
                }
                (*slo, *shi) = (*a, *b);
                let minimo = |v: &Fila| v.iter().fold(NADA, |m, &x| menor(m, x));
                let maximo = |v: &Fila| v.iter().fold(0.0, |m, &x| mayor(m, x));
                (l0, l1, r0, r1) = (minimo(vl0), maximo(vl1), minimo(vr0), maximo(vr1));
                (lo, hi) = (minimo(a), maximo(b));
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
        let (subs, todos) = (&self.subs, &self.pesos);
        let base = f * w;
        let mut tramo = |a: usize, b: usize| {
            let (a, b) = (a.max(e0), b.min(e1));
            if a >= b {
                return;
            }
            anotar(&mut self.cambios[f], a, b);
            t.nueva.resize(b - a, 0.0);
            if simple && b - a <= CORTO {
                let fila = |s: &[f32]| s.as_chunks::<SUBS>().0[f];
                cobertura_corta(&fila(&subs.lo), &fila(&subs.hi), &fila(todos), a, &mut t.nueva);
            } else {
                cobertura(subs, r.clone(), &todos[r.clone()], a, &mut t.nueva, &mut t.acc);
            }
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
        true
    }
}
