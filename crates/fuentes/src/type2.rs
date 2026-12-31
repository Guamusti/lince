//! Intérpretes de charstrings: Type 2 (CFF) y Type 1.

use crate::{Contorno, Seg};

/// Subrutinas unas dentro de otras y operadores por glifo.
const TOPE_SUBS: usize = 16;
const TOPE_OPS: usize = 1 << 20;

/// Un lápiz que va juntando el contorno en unidades de glifo.
#[derive(Default)]
struct Lapiz {
    x: f64,
    y: f64,
    c: Contorno,
}

impl Lapiz {
    fn mover(&mut self, dx: f64, dy: f64) {
        (self.x, self.y) = (self.x + dx, self.y + dy);
        // Colapsar desplazamientos consecutivos evita acumular cientos de miles de `Mover` vacíos.
        if let Some(Seg::Mover(p)) = self.c.segs.last_mut() {
            *p = [self.x, self.y];
        } else {
            self.c.segs.push(Seg::Mover([self.x, self.y]));
        }
    }
    fn terminar(&mut self) {
        if matches!(self.c.segs.last(), Some(Seg::Mover(_))) {
            self.c.segs.pop();
        }
    }
    fn linea(&mut self, dx: f64, dy: f64) {
        (self.x, self.y) = (self.x + dx, self.y + dy);
        self.c.segs.push(Seg::Linea([self.x, self.y]));
    }
    fn curva(&mut self, d: [f64; 6]) {
        let (x1, y1) = (self.x + d[0], self.y + d[1]);
        let (x2, y2) = (x1 + d[2], y1 + d[3]);
        (self.x, self.y) = (x2 + d[4], y2 + d[5]);
        self.c.segs.push(Seg::Curva([x1, y1, x2, y2, self.x, self.y]));
    }
}

type Trozo<'a, K> = &'a dyn Fn(K) -> Option<&'a [u8]>;

/// Lo que necesita un charstring de Type 2 de su fuente.
pub struct Entorno<'a> {
    pub globales: Trozo<'a, usize>,
    pub n_globales: usize,
    pub locales: Trozo<'a, usize>,
    pub n_locales: usize,
    /// Glifo de un código de StandardEncoding, para los `endchar` con acento.
    pub estandar: Trozo<'a, u8>,
}

struct Dos<'a> {
    e: &'a Entorno<'a>,
    pila: Vec<f64>,
    l: Lapiz,
    pistas: usize,
    ancho: Option<f64>,
    visto: bool,
    ops: usize,
    transitorio: [f64; 32],
    en_acento: bool,
}

/// El contorno, y la diferencia de su ancho con `nominalWidthX` si la lleva.
pub fn type2<'a>(d: &[u8], e: &'a Entorno<'a>) -> (Contorno, Option<f64>) {
    let mut m = Dos {
        e,
        pila: Vec::with_capacity(48),
        l: Lapiz::default(),
        pistas: 0,
        ancho: None,
        visto: false,
        ops: 0,
        transitorio: [0.0; 32],
        en_acento: false,
    };
    let _ = m.correr::<false>(d, 0);
    m.l.terminar();
    (m.l.c, m.ancho)
}

/// Solo el delta de ancho respecto a `nominalWidthX`, deteniéndose en el primer operador que lo fija.
pub fn type2_ancho<'a>(d: &[u8], e: &'a Entorno<'a>) -> Option<f64> {
    let mut m = Dos {
        e,
        pila: Vec::with_capacity(24),
        l: Lapiz::default(),
        pistas: 0,
        ancho: None,
        visto: false,
        ops: 0,
        transitorio: [0.0; 32],
        en_acento: false,
    };
    let _ = m.correr::<true>(d, 0);
    m.ancho
}

fn sesgo(n: usize) -> i64 {
    match n {
        0..1240 => 107,
        1240..33900 => 1131,
        _ => 32768,
    }
}

enum Paso {
    Sigue,
    Vuelve,
    Acaba,
}

impl Dos<'_> {
    /// El primer operador que vacía la pila puede llevar delante el ancho.
    fn ancho(&mut self, sobra: bool) {
        if !self.visto {
            self.visto = true;
            if sobra && !self.pila.is_empty() {
                let a = self.pila.remove(0);
                if !self.en_acento {
                    self.ancho = Some(a);
                }
            }
        }
    }

    fn pistas(&mut self) {
        self.ancho(self.pila.len() % 2 == 1);
        self.pistas += self.pila.len() / 2;
        self.pila.clear();
    }

    /// `Some(true)`: terminó el glifo.
    fn correr<const SOLO_ANCHO: bool>(&mut self, d: &[u8], nivel: usize) -> Option<bool> {
        if nivel > TOPE_SUBS {
            return None;
        }
        let mut i = 0;
        while let Some(&b) = d.get(i) {
            i += 1;
            self.ops += 1;
            if self.ops > TOPE_OPS || self.pila.len() > 513 {
                return None;
            }
            let v = match b {
                28 => {
                    i += 2;
                    i16::from_be_bytes([*d.get(i - 2)?, *d.get(i - 1)?]) as f64
                }
                32..=246 => b as f64 - 139.0,
                247..=250 => {
                    i += 1;
                    (b as f64 - 247.0) * 256.0 + *d.get(i - 1)? as f64 + 108.0
                }
                251..=254 => {
                    i += 1;
                    -(b as f64 - 251.0) * 256.0 - *d.get(i - 1)? as f64 - 108.0
                }
                255 => {
                    i += 4;
                    i32::from_be_bytes(d.get(i - 4..i)?.try_into().ok()?) as f64 / 65536.0
                }
                _ => {
                    match self.operador::<SOLO_ANCHO>(b, d, &mut i, nivel)? {
                        Paso::Sigue => {}
                        Paso::Vuelve => return Some(false),
                        Paso::Acaba => return Some(true),
                    }
                    continue;
                }
            };
            self.pila.push(v);
        }
        Some(false)
    }

    fn operador<const SOLO_ANCHO: bool>(&mut self, b: u8, d: &[u8], i: &mut usize, nivel: usize) -> Option<Paso> {
        match b {
            1 | 3 | 18 | 23 => {
                self.pistas();
                if SOLO_ANCHO {
                    return Some(Paso::Acaba);
                }
            }
            19 | 20 => {
                self.pistas();
                if SOLO_ANCHO {
                    return Some(Paso::Acaba);
                }
                *i += self.pistas.div_ceil(8);
            }
            21 => {
                self.ancho(self.pila.len() > 2);
                if SOLO_ANCHO {
                    return Some(Paso::Acaba);
                }
                let [x, y] = *self.pila.last_chunk::<2>()?;
                self.l.mover(x, y);
            }
            22 | 4 => {
                self.ancho(self.pila.len() > 1);
                if SOLO_ANCHO {
                    return Some(Paso::Acaba);
                }
                let v = *self.pila.last()?;
                if b == 22 { self.l.mover(v, 0.0) } else { self.l.mover(0.0, v) }
            }
            5 => self.pila.as_chunks::<2>().0.iter().for_each(|p| self.l.linea(p[0], p[1])),
            6 | 7 => {
                for (k, &v) in self.pila.iter().enumerate() {
                    if (k % 2 == 0) == (b == 6) { self.l.linea(v, 0.0) } else { self.l.linea(0.0, v) }
                }
            }
            8 => self.pila.as_chunks::<6>().0.iter().for_each(|p| self.l.curva([p[0], p[1], p[2], p[3], p[4], p[5]])),
            24 => {
                let n = self.pila.len().checked_sub(2)?;
                self.pila[..n].as_chunks::<6>().0.iter().for_each(|p| self.l.curva([p[0], p[1], p[2], p[3], p[4], p[5]]));
                self.l.linea(self.pila[n], self.pila[n + 1]);
            }
            25 => {
                let n = self.pila.len().checked_sub(6)?;
                self.pila[..n].as_chunks::<2>().0.iter().for_each(|p| self.l.linea(p[0], p[1]));
                let p: [f64; 6] = *self.pila.last_chunk::<6>()?;
                self.l.curva(p);
            }
            26 | 27 => {
                let mut r = &self.pila[..];
                let mut suelto = 0.0;
                if r.len() % 4 == 1 {
                    suelto = r[0];
                    r = &r[1..];
                }
                for p in r.as_chunks::<4>().0 {
                    let s = std::mem::take(&mut suelto);
                    self.l.curva(if b == 26 { [s, p[0], p[1], p[2], 0.0, p[3]] } else { [p[0], s, p[1], p[2], p[3], 0.0] });
                }
            }
            30 | 31 => {
                let mut r = &self.pila[..];
                let mut horizontal = b == 31;
                while r.len() >= 4 {
                    let u = if r.len() == 5 { r[4] } else { 0.0 };
                    self.l.curva(if horizontal {
                        [r[0], 0.0, r[1], r[2], u, r[3]]
                    } else {
                        [0.0, r[0], r[1], r[2], r[3], u]
                    });
                    horizontal = !horizontal;
                    r = &r[4..];
                }
            }
            10 | 29 => {
                let k = self.pila.pop()? as i64;
                let e = self.e;
                let (n, f) = if b == 10 { (e.n_locales, e.locales) } else { (e.n_globales, e.globales) };
                let s = f(usize::try_from(k + sesgo(n)).ok()?)?;
                return Some(if self.correr::<SOLO_ANCHO>(s, nivel + 1)? { Paso::Acaba } else { Paso::Sigue });
            }
            11 => return Some(Paso::Vuelve),
            14 => {
                self.ancho(matches!(self.pila.len(), 1 | 5));
                if SOLO_ANCHO {
                    return Some(Paso::Acaba);
                }
                if let Some(&[x, y, base, acento]) = self.pila.last_chunk::<4>()
                    && !self.en_acento
                {
                    self.en_acento = true;
                    for (c, x, y) in [(base, 0.0, 0.0), (acento, x, y)] {
                        if let Some(s) = (self.e.estandar)(c as u8) {
                            (self.l.x, self.l.y) = (x, y);
                            (self.visto, self.pistas) = (false, 0);
                            self.pila.clear();
                            self.correr::<false>(s, nivel + 1)?;
                        }
                    }
                }
                return Some(Paso::Acaba);
            }
            12 => {
                let o = *d.get(*i)?;
                *i += 1;
                return self.escape(o);
            }
            _ => {}
        }
        self.pila.clear();
        Some(Paso::Sigue)
    }

    fn escape(&mut self, o: u8) -> Option<Paso> {
        let p = &mut self.pila;
        match o {
            34 => {
                let q: [f64; 7] = *p.last_chunk()?;
                self.l.curva([q[0], 0.0, q[1], q[2], q[3], 0.0]);
                self.l.curva([q[4], 0.0, q[5], -q[2], q[6], 0.0]);
            }
            35 => {
                let q: [f64; 13] = *p.last_chunk()?;
                self.l.curva([q[0], q[1], q[2], q[3], q[4], q[5]]);
                self.l.curva([q[6], q[7], q[8], q[9], q[10], q[11]]);
            }
            36 => {
                let q: [f64; 9] = *p.last_chunk()?;
                self.l.curva([q[0], q[1], q[2], q[3], q[4], 0.0]);
                self.l.curva([q[5], 0.0, q[6], q[7], q[8], -(q[1] + q[3] + q[7])]);
            }
            37 => {
                let q: [f64; 11] = *p.last_chunk()?;
                let (dx, dy) = (q[0] + q[2] + q[4] + q[6] + q[8], q[1] + q[3] + q[5] + q[7] + q[9]);
                self.l.curva([q[0], q[1], q[2], q[3], q[4], q[5]]);
                let (x, y) = if dx.abs() > dy.abs() { (q[10], -dy) } else { (-dx, q[10]) };
                self.l.curva([q[6], q[7], q[8], q[9], x, y]);
            }
            _ => {
                aritmetica(o, p, &mut self.transitorio)?;
                return Some(Paso::Sigue);
            }
        }
        self.pila.clear();
        Some(Paso::Sigue)
    }
}

/// Operadores aritméticos de Type 2: casi nadie los usa.
fn aritmetica(o: u8, p: &mut Vec<f64>, t: &mut [f64; 32]) -> Option<()> {
    let bit = |b: bool| b as u8 as f64;
    match o {
        3 | 4 | 10 | 11 | 12 | 15 | 24 => {
            let (b, a) = (p.pop()?, p.pop()?);
            p.push(match o {
                3 => bit(a != 0.0 && b != 0.0),
                4 => bit(a != 0.0 || b != 0.0),
                10 => a + b,
                11 => a - b,
                12 => a / b,
                15 => bit(a == b),
                _ => a * b,
            });
        }
        5 | 9 | 14 | 26 => {
            let a = p.pop()?;
            p.push(match o {
                5 => bit(a == 0.0),
                9 => a.abs(),
                14 => -a,
                _ => a.max(0.0).sqrt(),
            });
        }
        18 => {
            p.pop()?;
        }
        20 => {
            let (i, v) = (p.pop()?, p.pop()?);
            *t.get_mut(i as usize)? = v;
        }
        21 => {
            let i = p.pop()?;
            p.push(*t.get(i as usize)?);
        }
        22 => {
            let (v2, v1, s2, s1) = (p.pop()?, p.pop()?, p.pop()?, p.pop()?);
            p.push(if v1 <= v2 { s1 } else { s2 });
        }
        23 => p.push(0.5),
        27 => p.push(*p.last()?),
        28 => {
            let n = p.len().checked_sub(2)?;
            p.swap(n, n + 1);
        }
        29 => {
            let i = p.pop()?.max(0.0) as usize;
            p.push(*p.get(p.len().checked_sub(i.checked_add(1)?)?)?);
        }
        30 => {
            let (j, n) = (p.pop()? as i64, p.pop()?.max(0.0) as usize);
            let ini = p.len().checked_sub(n)?;
            if n > 0 {
                p[ini..].rotate_right(j.rem_euclid(n as i64) as usize);
            }
        }
        _ => p.clear(),
    }
    Some(())
}

/// Lo que necesita un charstring de Type 1.
pub struct EntornoT1<'a> {
    pub subs: Trozo<'a, usize>,
    pub estandar: Trozo<'a, u8>,
}

struct Uno<'a> {
    e: &'a EntornoT1<'a>,
    pila: Vec<f64>,
    /// La pila de PostScript, para `callothersubr` y `pop`.
    ps: Vec<f64>,
    l: Lapiz,
    /// Puntos del flex en curso.
    flex: Option<Vec<[f64; 2]>>,
    lado: f64,
    ancho: Option<f64>,
    ops: usize,
    en_acento: bool,
}

/// El contorno y el ancho de `hsbw`.
pub fn type1<'a>(d: &[u8], e: &'a EntornoT1<'a>) -> (Contorno, Option<f64>) {
    let mut m = Uno {
        e,
        pila: Vec::with_capacity(24),
        ps: Vec::new(),
        l: Lapiz::default(),
        flex: None,
        lado: 0.0,
        ancho: None,
        ops: 0,
        en_acento: false,
    };
    let _ = m.correr::<false>(d, 0);
    m.l.terminar();
    (m.l.c, m.ancho)
}

/// Solo el ancho de `hsbw`/`sbw`, sin construir el contorno.
pub fn type1_ancho<'a>(d: &[u8], e: &'a EntornoT1<'a>) -> Option<f64> {
    let mut m = Uno {
        e,
        pila: Vec::with_capacity(8),
        ps: Vec::new(),
        l: Lapiz::default(),
        flex: None,
        lado: 0.0,
        ancho: None,
        ops: 0,
        en_acento: false,
    };
    let _ = m.correr::<true>(d, 0);
    m.ancho
}

/// Los operadores de dos bytes se numeran desde aquí.
const ESCAPE: usize = 256;

impl Uno<'_> {
    fn mover(&mut self, dx: f64, dy: f64) {
        match &mut self.flex {
            Some(f) => {
                (self.l.x, self.l.y) = (self.l.x + dx, self.l.y + dy);
                if f.len() < 7 {
                    f.push([self.l.x, self.l.y]);
                }
            }
            None => self.l.mover(dx, dy),
        }
    }

    fn correr<const SOLO_ANCHO: bool>(&mut self, d: &[u8], nivel: usize) -> Option<bool> {
        if nivel > TOPE_SUBS {
            return None;
        }
        let mut i = 0;
        while let Some(&b) = d.get(i) {
            i += 1;
            self.ops += 1;
            if self.ops > TOPE_OPS || self.pila.len() > 256 {
                return None;
            }
            let v = match b {
                32..=246 => b as f64 - 139.0,
                247..=250 => {
                    i += 1;
                    (b as f64 - 247.0) * 256.0 + *d.get(i - 1)? as f64 + 108.0
                }
                251..=254 => {
                    i += 1;
                    -(b as f64 - 251.0) * 256.0 - *d.get(i - 1)? as f64 - 108.0
                }
                255 => {
                    i += 4;
                    i32::from_be_bytes(d.get(i - 4..i)?.try_into().ok()?) as f64
                }
                _ => {
                    let mut o = b as usize;
                    if b == 12 {
                        i += 1;
                        o = ESCAPE + *d.get(i - 1)? as usize;
                    }
                    match self.operador::<SOLO_ANCHO>(o, nivel)? {
                        Paso::Sigue => {}
                        Paso::Vuelve => return Some(false),
                        Paso::Acaba => return Some(true),
                    }
                    continue;
                }
            };
            self.pila.push(v);
        }
        Some(false)
    }

    fn operador<const SOLO_ANCHO: bool>(&mut self, o: usize, nivel: usize) -> Option<Paso> {
        let p = &mut self.pila;
        match o {
            // hsbw y sbw
            13 => {
                let [x, w] = *p.last_chunk::<2>()?;
                self.poner_lado(x, 0.0, w);
                if SOLO_ANCHO {
                    return Some(Paso::Acaba);
                }
            }
            263 => {
                let [x, y, w, _] = *p.last_chunk::<4>()?;
                self.poner_lado(x, y, w);
                if SOLO_ANCHO {
                    return Some(Paso::Acaba);
                }
            }
            21 => {
                let [x, y] = *p.last_chunk::<2>()?;
                self.mover(x, y);
            }
            22 => {
                let x = *p.last()?;
                self.mover(x, 0.0);
            }
            4 => {
                let y = *p.last()?;
                self.mover(0.0, y);
            }
            5 => {
                let [x, y] = *p.last_chunk::<2>()?;
                self.l.linea(x, y);
            }
            6 => self.l.linea(*p.last()?, 0.0),
            7 => self.l.linea(0.0, *p.last()?),
            8 => self.l.curva(*p.last_chunk::<6>()?),
            30 => {
                let [a, b, c, d] = *p.last_chunk::<4>()?;
                self.l.curva([0.0, a, b, c, d, 0.0]);
            }
            31 => {
                let [a, b, c, d] = *p.last_chunk::<4>()?;
                self.l.curva([a, 0.0, b, c, 0.0, d]);
            }
            10 => {
                let k = p.pop()?;
                let s = (self.e.subs)(k as usize)?;
                return Some(if self.correr::<SOLO_ANCHO>(s, nivel + 1)? { Paso::Acaba } else { Paso::Sigue });
            }
            11 => return Some(Paso::Vuelve),
            14 => return Some(Paso::Acaba),
            // seac: una letra y su acento
            262 => {
                let [asb, x, y, base, acento] = *p.last_chunk::<5>()?;
                if self.en_acento {
                    return None;
                }
                self.en_acento = true;
                let (lado, ancho) = (self.lado, self.ancho);
                for (c, x, y) in [(base, 0.0, 0.0), (acento, lado + x - asb, y)] {
                    if let Some(s) = (self.e.estandar)(c as u8) {
                        self.pila.clear();
                        self.ps.clear();
                        let desde = self.l.c.segs.len();
                        self.correr::<false>(s, nivel + 1)?;
                        let trozo = Contorno { segs: self.l.c.segs.split_off(desde) };
                        self.l.c.segs.extend(trozo.por(&[1.0, 0.0, 0.0, 1.0, x, y]).segs);
                    }
                }
                self.ancho = ancho;
                return Some(Paso::Acaba);
            }
            // div
            268 => {
                let (b, a) = (p.pop()?, p.pop()?);
                p.push(a / b);
                return Some(Paso::Sigue);
            }
            // callothersubr y pop
            272 => {
                let (o, n) = (p.pop()? as i64, p.pop()?.max(0.0) as usize);
                let args = p.split_off(p.len().checked_sub(n)?);
                self.otra(o, args);
                return Some(Paso::Sigue);
            }
            273 => {
                p.push(self.ps.pop().unwrap_or(0.0));
                return Some(Paso::Sigue);
            }
            _ => {} // pistas, closepath, setcurrentpoint y lo que no se conoce
        }
        self.pila.clear();
        Some(Paso::Sigue)
    }

    fn poner_lado(&mut self, x: f64, y: f64, w: f64) {
        (self.lado, self.ancho) = (x, Some(w));
        (self.l.x, self.l.y) = (x, y);
    }

    fn otra(&mut self, o: i64, args: Vec<f64>) {
        match o {
            1 => self.flex = Some(Vec::new()),
            2 => {}
            0 => {
                if let Some(f) = self.flex.take()
                    && let [_, a, b, c, d, e, g] = f[..]
                {
                    // El primer punto es la referencia; los demás, dos curvas.
                    self.l.c.segs.push(Seg::Curva([a[0], a[1], b[0], b[1], c[0], c[1]]));
                    self.l.c.segs.push(Seg::Curva([d[0], d[1], e[0], e[1], g[0], g[1]]));
                }
                self.ps = vec![self.l.y, self.l.x];
            }
            // Cambio de pistas: devuelve la subrutina que hay que llamar.
            3 => self.ps = vec![3.0],
            _ => self.ps = args.into_iter().rev().collect(),
        }
    }
}
