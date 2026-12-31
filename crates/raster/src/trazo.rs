//! Trazos: convierte un path y un grosor en polígonos que se rellenan con la regla no nula.
//!
//! Cada tramo sale como una tira (los dos lados desplazados medio grosor), y donde la tira no puede
//! doblar limpia se corta y se añade la unión como pieza aparte. Todas las piezas giran en el mismo
//! sentido, así que la regla no nula da la unión exacta.

use crate::{Caja, Matriz, Punto, Trayecto};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Remate {
    Plano,
    Redondo,
    Cuadrado,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Union {
    Inglete,
    Redonda,
    Bisel,
}

/// Cómo se traza, en unidades de usuario.
#[derive(Debug, Clone, PartialEq)]
pub struct Pluma {
    pub grosor: f64,
    pub remate: Remate,
    pub union: Union,
    pub limite_inglete: f64,
    /// Longitudes alternas de guion y hueco. Vacío: línea continua.
    pub guiones: Vec<f64>,
    pub fase: f64,
}

/// Desviación admitida en arcos y uniones, en píxeles.
const TOL: f64 = 0.02;
/// Por debajo de este periodo (en píxeles) los guiones se integran: la cobertura de un tramo es la
/// del trazo continuo por su fracción pintada, con un error menor que un periodo en cada extremo.
const PERIODO_MIN: f64 = 0.05;
/// Guiones que se dibujan uno a uno como mucho en un path; con más, se integran.
const TOPE_GUIONES: f64 = 2e6;

/// Memoria de trabajo que se reaprovecha de un trazo al siguiente.
#[derive(Default)]
pub struct Taller {
    izq: Vec<Punto>,
    der: Vec<Punto>,
    pieza: Vec<Punto>,
    pts: Vec<Punto>,
    idx: Vec<usize>,
    g_pts: Vec<Punto>,
    g_suaves: Vec<bool>,
}

struct Trazador<'a> {
    /// Medio grosor, en el espacio en que se traza.
    r: f64,
    /// Píxeles por unidad de ese espacio.
    esc: f64,
    pluma: &'a Pluma,
    /// Si hay que devolver los puntos al dispositivo.
    vuelta: Option<Matriz>,
    visible: Caja,
    izq: &'a mut Vec<Punto>,
    der: &'a mut Vec<Punto>,
    pieza: &'a mut Vec<Punto>,
    g_pts: &'a mut Vec<Punto>,
    g_suaves: &'a mut Vec<bool>,
    sal: &'a mut Trayecto,
    /// Lo último que ha salido es un anillo sin cortes.
    anillo: bool,
}

#[inline]
fn mas(a: Punto, b: Punto, k: f64) -> Punto {
    Punto::new(a.x + b.x * k, a.y + b.y * k)
}

#[inline]
fn largo(dx: f64, dy: f64) -> f64 {
    let s = dx * dx + dy * dy;
    if s > 1e-200 && s < 1e200 { s.sqrt() } else { dx.hypot(dy) }
}

/// Si todos los subpaths de un trazo son anillos sueltos: entonces el trazo entero es un path simple, y no hay que
/// buscar cruces para pintarlo. Se sabe por cómo se construyen, y porque sus cajas no se tocan.
struct Sueltos {
    /// Caja de los de la fila en curso y la de todos los anteriores: si vienen por filas (o por columnas), basta con
    /// comparar cada uno con las dos. Si no, se deja de mirar.
    fila: Caja,
    resto: Caja,
    por_columnas: Option<bool>,
    hay: bool,
}

impl Sueltos {
    /// Otro subpath, cuyo trazo ocupa `caja`.
    fn poner(&mut self, caja: &Caja, anillo: bool) {
        self.hay &= anillo && !caja.toca(&self.resto) && !caja.toca(&self.fila);
        if !self.hay {
            return;
        }
        if self.fila.es_vacia() {
            self.fila = *caja;
            return;
        }
        let misma_fila = caja.y0 < self.fila.y1 && caja.y1 > self.fila.y0;
        let sigue = if *self.por_columnas.get_or_insert(!misma_fila) {
            caja.x0 < self.fila.x1 && caja.x1 > self.fila.x0
        } else {
            misma_fila
        };
        if sigue {
            self.fila = self.fila.unir(caja);
        } else {
            self.resto = self.resto.unir(&self.fila);
            self.fila = *caja;
        }
    }
}

/// La dirección con la que sale de `p` una curva aplanada, por sus dos puntos siguientes: la derivada en `p` de la
/// parábola que pasa por los tres, sin lo que [`Trayecto::curva`] separa los de dentro (`b` es de dentro o el final).
/// `None` si no están a la misma distancia más o menos: un guion ha cortado la curva.
fn tangente(p: Punto, a: Punto, b: Punto, dentro: bool) -> Option<Punto> {
    let (l1, l2) = (largo(a.x - p.x, a.y - p.y), largo(b.x - a.x, b.y - a.y));
    if !(l1 < 2.0 * l2 && l2 < 2.0 * l1) {
        return None;
    }
    let k = if dentro { 3.0 / 13.0 } else { 4.0 / 14.0 };
    let eje = |p: f64, a: f64, b: f64| 4.0 * a - 3.0 * p - b + k * (p - 2.0 * a + b);
    let (x, y) = (eje(p.x, a.x, b.x), eje(p.y, a.y, b.y));
    let l = largo(x, y);
    (l > 0.0).then(|| Punto::new(x / l, y / l))
}

impl Trazador<'_> {
    /// Saca el polígono que hay en `pieza` y la vacía.
    fn emitir(&mut self) {
        let v = self.vuelta;
        self.sal.poligono(self.pieza.drain(..).map(|p| v.map_or(p, |m| m.aplicar(p))));
    }

    /// Arco de centro `c` del vector `a` al `b` (ambos de longitud `r`), en el sentido `giro`. El
    /// polígono tiene la misma área que el sector. Va a `pieza`.
    fn arco(&mut self, c: Punto, a: Punto, angulo: f64) {
        let r_px = self.r * self.esc;
        let paso = if r_px > TOL { 2.0 * (1.0 - TOL / r_px).clamp(-1.0, 1.0).acos() } else { 1.6 };
        let n = (angulo.abs() / paso.min(0.8)).ceil().clamp(2.0, 512.0);
        let d = angulo / n;
        let k = (d / d.sin()).sqrt();
        let (s, co) = d.sin_cos();
        let mut q = a;
        for i in 0..=n as usize {
            self.pieza.push(mas(c, q, if i == 0 || i == n as usize { 1.0 } else { k }));
            q = Punto::new(q.x * co - q.y * s, q.x * s + q.y * co);
        }
    }

    fn cortar_tira(&mut self) {
        if self.izq.len() >= 2 {
            let v = self.vuelta;
            let p = self.izq.iter().chain(self.der.iter().rev());
            self.sal.poligono(p.map(|&p| v.map_or(p, |m| m.aplicar(p))));
        }
        self.izq.clear();
        self.der.clear();
    }

    fn remate(&mut self, p: Punto, dir: Punto) {
        if self.pluma.remate == Remate::Redondo {
            // Mismo sentido que `cortar_tira` (+1 en el interior) para que la unión no se anule al solaparse.
            let n = Punto::new(-dir.y * self.r, dir.x * self.r);
            self.arco(p, n, -std::f64::consts::PI);
            self.emitir();
        }
    }

    /// Unión como pieza aparte en `p`, entre las direcciones `u` y `v`.
    fn union(&mut self, p: Punto, u: Punto, v: Punto, suave: bool) {
        let cruz = u.x * v.y - u.y * v.x;
        let punto = u.x * v.x + u.y * v.y;
        if cruz.abs() < 1e-12 && punto > 0.0 {
            return;
        }
        // El lado de fuera es el contrario al giro.
        let s = if cruz > 0.0 { 1.0 } else { -1.0 };
        let n1 = Punto::new(u.y * self.r * s, -u.x * self.r * s);
        let n2 = Punto::new(v.y * self.r * s, -v.x * self.r * s);
        self.pieza.push(p);
        let redonda = suave || self.pluma.union == Union::Redonda;
        if redonda {
            // En media vuelta (cruz == 0, punto < 0) el signo del arco tiene que seguir a `s`.
            let ang = if s > 0.0 { cruz.abs().atan2(punto) } else { -cruz.abs().atan2(punto) };
            self.arco(p, n1, ang);
        } else {
            self.pieza.push(mas(p, n1, 1.0));
            // 1/sen(φ/2) con φ el ángulo interior: cos del medio giro.
            let c = ((1.0 + punto) * 0.5).max(0.0).sqrt();
            if self.pluma.union == Union::Inglete && c > 1e-9 && 1.0 / c <= self.pluma.limite_inglete {
                let m = Punto::new(n1.x + n2.x, n1.y + n2.y);
                self.pieza.push(mas(p, m, 0.5 / (c * c)));
            }
            self.pieza.push(mas(p, n2, 1.0));
        }
        if s > 0.0 {
            self.pieza.reverse();
        }
        self.emitir();
    }

    /// Un subpath: `pts` sin repetidos seguidos.
    fn sub(&mut self, pts: &[Punto], suaves: &dyn Fn(usize) -> bool, cerrado: bool) {
        let n = pts.len();
        if n == 1 {
            // Degenerado: solo se ve con remate redondo, y es un círculo (ISO 32000-1, 8.5.3.2).
            if self.pluma.remate == Remate::Redondo {
                self.arco(pts[0], Punto::new(self.r, 0.0), -std::f64::consts::TAU);
                self.pieza.pop();
                self.emitir();
            }
            return;
        }
        let (r, esc, pluma) = (self.r, self.esc, self.pluma);
        let tramos = if cerrado { n } else { n - 1 };
        let dir = |a: Punto, b: Punto| {
            let (dx, dy) = (b.x - a.x, b.y - a.y);
            let l = largo(dx, dy);
            let inv = 1.0 / l;
            (Punto::new(dx * inv, dy * inv), l)
        };
        // Desplazamiento del vértice entre los tramos i e i+1 si la tira puede doblar sin cortarse.
        let doblar = |u: Punto, lu: f64, v: Punto, lv: f64, suave: bool| -> Option<Punto> {
            let punto = u.x * v.x + u.y * v.y;
            let c2 = (1.0 + punto) * 0.5; // cos² del medio giro
            if c2 < 0.01 {
                return None;
            }
            let c = c2.sqrt();
            let inv_c = 1.0 / c;
            let tan = ((1.0 - c2).max(0.0) / c2).sqrt();
            if r * tan > 0.5 * lu.min(lv) {
                return None; // el lado de dentro se daría la vuelta
            }
            let pico = r * (inv_c - 1.0) * esc;
            let inglete = pluma.union == Union::Inglete && inv_c <= pluma.limite_inglete;
            if !(inglete || pico < TOL || (suave && pico < 4.0 * TOL)) {
                return None;
            }
            // Normal a la izquierda del avance, en el vértice.
            let k = 0.5 * r / c2;
            Some(Punto::new(-(u.y + v.y) * k, (u.x + v.x) * k))
        };
        let (d0, l0) = dir(pts[0], pts[1]);
        let normal = |d: Punto| Punto::new(-d.y * r, d.x * r);
        let cierre = if cerrado {
            let (dn, ln) = dir(pts[n - 1], pts[0]);
            doblar(dn, ln, d0, l0, suaves(0))
        } else {
            None
        };
        let ext = if !cerrado && self.pluma.remate == Remate::Cuadrado { r } else { 0.0 };
        let p0 = mas(pts[0], d0, -ext);
        let o = cierre.unwrap_or(normal(d0));
        self.izq.push(mas(p0, o, 1.0));
        self.der.push(mas(p0, o, -1.0));
        if !cerrado {
            self.remate(pts[0], Punto::new(-d0.x, -d0.y));
        }
        let (mut u, mut lu) = (d0, l0);
        let mut cortada = false;
        for i in 1..=tramos {
            let idx = if i == n { 0 } else { i };
            let p = pts[idx];
            let ultimo = i == tramos;
            if ultimo && !cerrado {
                let q = mas(p, u, ext);
                self.izq.push(mas(q, normal(u), 1.0));
                self.der.push(mas(q, normal(u), -1.0));
                self.cortar_tira();
                self.remate(p, u);
                break;
            }
            let (v, lv) = if ultimo {
                (d0, l0)
            } else {
                let sig = if i + 1 == n { pts[0] } else { pts[i + 1] };
                dir(p, sig)
            };
            let dob = if ultimo { cierre } else { doblar(u, lu, v, lv, suaves(i)) };
            if let Some(o) = dob {
                if ultimo && !cortada && self.izq.len() >= 3 {
                    // Anillo cerrado sin cortes: dos contornos sin la costura de vuelta, así
                    // las figuras sin cruces salen como paths simples.
                    let v = self.vuelta;
                    self.sal.poligono(self.izq.iter().map(|&p| v.map_or(p, |m| m.aplicar(p))));
                    self.sal.poligono(self.der.iter().rev().map(|&p| v.map_or(p, |m| m.aplicar(p))));
                    self.izq.clear();
                    self.der.clear();
                    self.anillo = true;
                } else {
                    self.izq.push(mas(p, o, 1.0));
                    self.der.push(mas(p, o, -1.0));
                    if ultimo {
                        self.cortar_tira();
                    }
                }
            } else {
                cortada = true;
                self.izq.push(mas(p, normal(u), 1.0));
                self.der.push(mas(p, normal(u), -1.0));
                self.cortar_tira();
                if suaves(idx) {
                    self.union(p, u, v, true);
                } else {
                    // En una esquina entre curvas mandan sus tangentes, no las cuerdas: un pico de inglete largo
                    // cambia mucho con el ángulo, y hasta puede dejar de pintarse.
                    let en = |k: isize| {
                        let j = idx as isize + k;
                        let j = if cerrado { j.rem_euclid(n as isize) } else { j };
                        usize::try_from(j).ok().filter(|&j| j < n)
                    };
                    let punta = |s: isize, d: Punto| {
                        let (Some(a), Some(b)) = (en(s), en(2 * s)) else { return d };
                        if suaves(a) { tangente(p, pts[a], pts[b], suaves(b)).unwrap_or(d) } else { d }
                    };
                    let (e, s) = (punta(-1, Punto::new(-u.x, -u.y)), punta(1, v));
                    self.union(p, Punto::new(-e.x, -e.y), s, false);
                }
                if !ultimo {
                    self.izq.push(mas(p, normal(v), 1.0));
                    self.der.push(mas(p, normal(v), -1.0));
                }
            }
            (u, lu) = (v, lv);
        }
        self.izq.clear();
        self.der.clear();
    }

    fn se_ve(&self, a: Punto, b: Punto, margen: f64) -> bool {
        let mut c = Caja::VACIA;
        c.meter(a);
        c.meter(b);
        c.crecer(margen).toca(&self.visible)
    }

    /// Reparte un subpath en guiones y traza cada uno.
    fn guiones(&mut self, pts: &[Punto], suaves: &dyn Fn(usize) -> bool, cerrado: bool, g: &[f64], periodo: f64) {
        let n = pts.len();
        if n < 2 {
            return self.sub(pts, suaves, cerrado);
        }
        let mut k = 0;
        let mut resto = self.pluma.fase.rem_euclid(periodo);
        if resto >= periodo {
            resto = 0.0;
        }
        // Con `resto == 0`, un guion inicial de longitud 0 no se salta (con remate redondo dibuja un punto).
        while resto > 0.0 && resto >= g[k] {
            resto -= g[k];
            k = (k + 1) % g.len();
        }
        struct Avance {
            k: usize,
            queda: f64,
            on: bool,
            empieza_on: bool,
            es_primero: bool,
            cerrado: bool,
            act: Vec<(Punto, bool)>,
            primero: Option<Vec<(Punto, bool)>>,
        }
        let mut av = Avance {
            k,
            queda: g[k] - resto,
            on: k.is_multiple_of(2),
            empieza_on: k.is_multiple_of(2),
            es_primero: true,
            cerrado,
            act: Vec::new(),
            primero: None,
        };
        if av.on {
            av.act.push((pts[0], suaves(0)));
        }
        let avanzar_fuera = |tz: &mut Self, av: &mut Avance, d: Punto, dist: f64, desde: Punto, hasta: Punto, suave_fin: bool| {
            if dist < av.queda {
                av.queda -= dist;
                return;
            }
            if av.on && !av.act.is_empty() {
                av.act.push((mas(desde, d, av.queda), false));
                if av.es_primero && av.cerrado && av.empieza_on {
                    av.primero = Some(std::mem::take(&mut av.act));
                } else {
                    tz.guion(&mut av.act);
                }
            }
            av.es_primero = false;
            // Una coordenada muy lejana puede tener menos precisión que el guion.
            // Reducir primero evita redondear la fase al restársela a la distancia.
            let mut r = (dist.rem_euclid(periodo) - av.queda).rem_euclid(periodo);
            if r >= periodo {
                r = 0.0;
            }
            av.on = !av.on;
            av.k = (av.k + 1) % g.len();
            while r > 0.0 && r >= g[av.k] {
                r -= g[av.k];
                av.on = !av.on;
                av.k = (av.k + 1) % g.len();
            }
            av.queda = g[av.k] - r;
            av.act.clear();
            if av.on {
                av.act.push((hasta, suave_fin));
            }
        };
        let margen = self.r * self.pluma.limite_inglete.clamp(1.5, 16.0);
        let tramos = if cerrado { n } else { n - 1 };
        for i in 0..tramos {
            let (a, b) = (pts[i], pts[if i + 1 == n { 0 } else { i + 1 }]);
            let (dx, dy) = (b.x - a.x, b.y - a.y);
            let l = largo(dx, dy);
            if !l.is_finite() || l == 0.0 {
                continue;
            }
            let inv = 1.0 / l;
            let d = Punto::new(dx * inv, dy * inv);
            // Parte del tramo cerca de lo visible: lo de fuera se salta en O(1) avanzando la fase,
            // y lo visible se recorre con parámetro local para no perder precisión si `a` está lejísimos.
            let (mut va, mut vb) = (0.0, l);
            if !self.se_ve(a, b, margen) {
                (va, vb) = (l, l);
            } else if l > 4.0 * periodo {
                let c = self.visible.crecer(margen + periodo);
                for (o, dd, lo, hi) in [(a.x, d.x, c.x0, c.x1), (a.y, d.y, c.y0, c.y1)] {
                    if dd != 0.0 {
                        let (t0, t1) = ((lo - o) / dd, (hi - o) / dd);
                        va = f64::max(va, t0.min(t1));
                        vb = f64::min(vb, t0.max(t1));
                    } else if o < lo || o > hi {
                        (va, vb) = (l, l);
                    }
                }
                if va >= vb {
                    (va, vb) = (l, l);
                }
            }
            let suave_fin = suaves((i + 1) % n);
            if va >= vb {
                if l < av.queda {
                    av.queda -= l;
                    if av.on {
                        av.act.push((b, suave_fin));
                    }
                } else {
                    avanzar_fuera(self, &mut av, d, l, a, b, suave_fin);
                }
                continue;
            }
            let p_ini = if va > 0.0 {
                let p_va = mas(a, d, va);
                avanzar_fuera(self, &mut av, d, va, a, p_va, false);
                p_va
            } else {
                a
            };
            let l_vis = vb - va;
            let mut t = 0.0;
            while t + av.queda <= l_vis {
                let sig = t + av.queda;
                if av.queda > 0.0 && sig == t {
                    break;
                }
                t = sig;
                let p = mas(p_ini, d, t);
                if av.on {
                    av.act.push((p, false));
                    if av.es_primero && av.cerrado && av.empieza_on {
                        av.primero = Some(std::mem::take(&mut av.act));
                    } else {
                        self.guion(&mut av.act);
                    }
                    av.es_primero = false;
                } else {
                    av.act.clear();
                    av.act.push((p, false));
                    av.es_primero = false;
                }
                av.on = !av.on;
                av.k = (av.k + 1) % g.len();
                av.queda = g[av.k];
            }
            av.queda -= l_vis - t;
            let resto_seg = l - vb;
            if resto_seg > 0.0 {
                if resto_seg < av.queda {
                    av.queda -= resto_seg;
                    if av.on {
                        av.act.push((b, suave_fin));
                    }
                } else {
                    avanzar_fuera(self, &mut av, d, resto_seg, mas(p_ini, d, l_vis), b, suave_fin);
                }
            } else if av.on {
                av.act.push((b, suave_fin));
            }
        }
        // En un subpath cerrado, el último guion sigue en el primero.
        if let Some(p) = av.primero {
            if av.on {
                av.act.extend(p.into_iter().skip(1));
                self.guion(&mut av.act);
            } else {
                let mut p = p;
                self.guion(&mut p);
            }
        } else if av.on {
            if av.es_primero && cerrado {
                return self.sub(pts, suaves, true); // un solo guion da toda la vuelta
            }
            self.guion(&mut av.act);
        }
    }

    fn guion(&mut self, act: &mut Vec<(Punto, bool)>) {
        act.dedup_by(|b, a| a.0 == b.0);
        let mut caja = Caja::VACIA;
        for p in act.iter() {
            caja.meter(p.0);
        }
        if !act.is_empty() && caja.crecer(self.r * 1.5).toca(&self.visible) {
            let mut pts = std::mem::take(self.g_pts);
            let mut s = std::mem::take(self.g_suaves);
            pts.clear();
            s.clear();
            pts.extend(act.iter().map(|p| p.0));
            s.extend(act.iter().map(|p| p.1));
            self.sub(&pts, &|i| s[i], false);
            *self.g_pts = pts;
            *self.g_suaves = s;
        }
        act.clear();
    }
}

/// Traza `t` (en píxeles) con la pluma en unidades de usuario y `m` de usuario a píxeles, y añade
/// los polígonos a `sal`. Lo que cae fuera de `visible` se puede omitir. Devuelve la fracción de
/// tinta por la que hay que multiplicar la opacidad (menor que 1 con guiones integrados).
/// `subs` son los subpaths que se trazan: un path enorme se puede trazar por trozos.
pub fn trazar(
    t: &Trayecto,
    subs: std::ops::Range<usize>,
    m: &Matriz,
    pluma: &Pluma,
    visible: &Caja,
    taller: &mut Taller,
    sal: &mut Trayecto,
) -> f64 {
    let escala = m.escala_max();
    if !escala.is_finite() || t.subs[subs.clone()].iter().any(|&(i, f, _)| t.puntos[i..f].iter().any(|p| !p.es_finito())) {
        return 0.0;
    }
    let grosor = pluma.grosor.abs();
    // Grosor 0: la línea más fina del dispositivo, un píxel.
    let fina = grosor * escala == 0.0;
    let lineal = Matriz { e: 0.0, f: 0.0, ..*m };
    let (directo, inv) = if fina || m.es_semejanza() {
        (true, None)
    } else {
        let inv = lineal.inversa();
        (inv.is_none(), inv)
    };
    let (r, esc, k) = if fina {
        (0.5, 1.0, escala)
    } else if directo {
        (grosor * escala * 0.5, 1.0, escala)
    } else {
        (grosor * 0.5, escala, 1.0)
    };
    let (ida, vuelta) = if directo { (None, None) } else { (inv, Some(lineal)) };
    let visible = match ida {
        Some(i) => visible.por(&i),
        None => *visible,
    };

    let mut g: Vec<f64> = Vec::new();
    let mut periodo = 0.0;
    let mut factor = 1.0;
    let mut usa_guiones = false;
    if !pluma.guiones.is_empty() {
        g = pluma.guiones.iter().map(|v| v.max(0.0) * k).collect();
        if g.len() % 2 == 1 {
            g.extend_from_within(..);
        }
        periodo = g.iter().sum();
        usa_guiones = periodo > 0.0 && periodo.is_finite();
    }
    if usa_guiones {
        // Solo contamos la longitud que cae cerca de la caja visible: `tz.guiones()` salta en O(1)
        // todo lo que queda fuera, así que un tramo larguísimo que empieza lejos no genera millones de guiones.
        let p_px = periodo * esc;
        let margen_vis = (if fina { 0.5 } else { grosor * escala * 0.5 }) * pluma.limite_inglete.clamp(1.5, 16.0) + p_px;
        let vis_px = visible.crecer(margen_vis);
        let mut tot = 0.0;
        for &(i, f, _) in &t.subs[subs.clone()] {
            let pts = &t.puntos[i..f];
            for w in pts.windows(2) {
                let (a, b) = (w[0], w[1]);
                let (dx, dy) = (b.x - a.x, b.y - a.y);
                let l = largo(dx, dy);
                if !l.is_finite() || l == 0.0 {
                    continue;
                }
                let (mut t0, mut t1) = (0.0f64, 1.0f64);
                let mut ok = true;
                for (o, d, lo, hi) in [(a.x, dx, vis_px.x0, vis_px.x1), (a.y, dy, vis_px.y0, vis_px.y1)] {
                    if d != 0.0 {
                        let (u0, u1) = ((lo - o) / d, (hi - o) / d);
                        t0 = t0.max(u0.min(u1));
                        t1 = t1.min(u0.max(u1));
                    } else if o < lo || o > hi {
                        ok = false;
                        break;
                    }
                }
                if ok && t0 < t1 {
                    tot += (l * (t1 - t0)).min(1e5);
                }
            }
        }
        if p_px < PERIODO_MIN || tot / p_px * (g.len() as f64) > TOPE_GUIONES {
            // Los remates redondo y cuadrado alargan cada guion medio grosor por lado.
            let extra = if pluma.remate == Remate::Plano { 0.0 } else { 2.0 * r };
            let tinta: f64 = g.chunks(2).map(|c| c[0] + extra.min(c[1])).sum();
            factor = (tinta / periodo).clamp(0.0, 1.0);
            usa_guiones = false;
        }
    }
    let pl = Pluma {
        grosor: pluma.grosor,
        remate: pluma.remate,
        union: pluma.union,
        limite_inglete: pluma.limite_inglete,
        guiones: Vec::new(),
        fase: pluma.fase * k,
    };
    let Taller { izq, der, pieza, pts, idx, g_pts, g_suaves } = taller;
    izq.clear();
    der.clear();
    pieza.clear();
    let mut tz = Trazador { r, esc, pluma: &pl, vuelta, visible, izq, der, pieza, g_pts, g_suaves, sal, anillo: false };
    let mut sueltos = Sueltos { fila: Caja::VACIA, resto: Caja::VACIA, por_columnas: None, hay: !usa_guiones };
    let sub0 = tz.sal.subs.len();
    for &(ini, fin, cerrado) in &t.subs[subs] {
        pts.clear();
        idx.clear();
        for (i, &q) in t.puntos.iter().enumerate().take(fin).skip(ini) {
            let p = ida.map_or(q, |m| m.aplicar(q));
            if pts.last() != Some(&p) {
                pts.push(p);
                idx.push(i);
            }
        }
        let mut cerrado = cerrado;
        if cerrado && pts.len() > 1 && pts.first() == pts.last() {
            pts.pop();
        }
        if pts.is_empty() || (fin - ini == 1 && !cerrado) {
            continue; // un `m` suelto no traza nada
        }
        if pts.len() < 2 {
            cerrado = false;
        }
        let mut c = Caja::VACIA;
        for &p in pts.iter() {
            c.meter(p);
        }
        if !c.crecer(r * pl.limite_inglete.clamp(1.5, 1e4)).toca(&visible) {
            continue;
        }
        let s = |i: usize| t.suave(idx[i]);
        if usa_guiones {
            tz.guiones(pts, &s, cerrado, &g, periodo);
        } else {
            let ini = tz.sal.puntos.len();
            tz.anillo = false;
            tz.sub(pts, &s, cerrado);
            if sueltos.hay {
                let sal = &tz.sal.puntos[ini..];
                let mut c = Caja::VACIA;
                sal.iter().for_each(|&p| c.meter(p));
                // Desplazar los lados de un convexo sin que ninguno se dé la vuelta da otro convexo, dentro o fuera
                // de él: entre los dos hay una sola vuelta.
                let anillo = tz.anillo && !c.es_vacia() && pts.len() <= 64 && crate::lista::es_convexo(pts);
                sueltos.poner(&c, anillo);
            }
        }
    }
    if sueltos.hay {
        // El contorno de fuera va siempre en el mismo sentido, sea cual sea el del path.
        let n = tz.sal.subs.len();
        tz.sal.marcar(sub0..n, if vuelta.is_some_and(|m| m.det() < 0.0) { -1 } else { 1 });
    }
    factor
}
