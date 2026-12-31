//! Fuentes sfnt con contornos `glyf` (y el envoltorio de las OpenType con CFF).

mod instrucciones;

use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::OnceLock;

use crate::carta::{Carta, cartas};
use crate::lee::{i16_en, u8_en, u16_en, u32_en};
use crate::nombres::{Codificacion, mac, unicode_primer_de};
use crate::{Contorno, Seg};

/// Glifos compuestos unos dentro de otros, y componentes en total por glifo.
const TOPE_NIVEL: usize = 8;
const TOPE_COMPONENTES: usize = 512;

pub struct TrueType {
    d: Cow<'static, [u8]>,
    tablas: Vec<([u8; 4], usize, usize)>,
    cartas: Vec<Carta>,
    n: usize,
    em: f64,
    loca_larga: bool,
    metricas: usize,
    funciones: OnceLock<Option<instrucciones::Funciones>>,
    nombres: OnceLock<HashMap<Cow<'static, str>, u32>>,
}

impl TrueType {
    pub fn abrir(d: Cow<'static, [u8]>) -> Option<TrueType> {
        let base = if d.starts_with(b"ttcf") { u32_en(&d, 12)? as usize } else { 0 };
        let n = u16_en(&d, base + 4)? as usize;
        let mut tablas = Vec::with_capacity(n.min(64));
        for i in 0..n {
            let e = base + 12 + 16 * i;
            let Some(t) = d.get(e..e + 4) else { break };
            let (Some(a), Some(l)) = (u32_en(&d, e + 8), u32_en(&d, e + 12)) else {
                break;
            };
            let a = a as usize;
            // Una tabla cortada se usa hasta donde llegue.
            if a < d.len() {
                let tag = [t[0], t[1], t[2], t[3]];
                let len = (l as usize).min(d.len() - a);
                // Admitimos etiquetas repetidas. Buscar al insertar haría cuadrático el directorio.
                tablas.push((tag, a, len));
            }
        }
        let mut f = TrueType {
            d,
            tablas,
            cartas: vec![],
            n: 0,
            em: 1000.0,
            loca_larga: false,
            metricas: 0,
            funciones: OnceLock::new(),
            nombres: OnceLock::new(),
        };
        if let Some(h) = f.tabla(b"head") {
            let em = u16_en(h, 18).filter(|&e| e > 0).unwrap_or(1000) as f64;
            let larga = i16_en(h, 50) == Some(1);
            // Sin su número mágico ni un tamaño creíble, las tablas no están donde dicen.
            if u32_en(h, 12) != Some(0x5f0f_3cf5) && !u16_en(h, 18).is_some_and(|e| (16..=16384).contains(&e)) {
                return None;
            }
            (f.em, f.loca_larga) = (em, larga);
        }
        let por_loca = f
            .tabla(b"loca")
            .map_or(0, |t| (t.len() / if f.loca_larga { 4 } else { 2 }).saturating_sub(1));
        f.n = f.tabla(b"maxp").and_then(|t| u16_en(t, 4)).map_or(por_loca, |n| n as usize);
        // Hay fuentes que mienten sobre el formato de `loca`: manda su largo si solo cuadra con el otro.
        let largo = f.tabla(b"loca").map_or(0, <[u8]>::len);
        if largo == 4 * (f.n + 1) {
            f.loca_larga = true;
        } else if largo == 2 * (f.n + 1) {
            f.loca_larga = false;
        }
        f.metricas = f.tabla(b"hhea").and_then(|t| u16_en(t, 34)).unwrap_or(0) as usize;
        f.cartas = f.tabla(b"cmap").map(cartas).unwrap_or_default();
        let hay = |t: &[u8; 4]| f.tablas.iter().any(|x| &x.0 == t);
        ((hay(b"glyf") && hay(b"loca") && hay(b"head")) || hay(b"CFF ")).then_some(f)
    }

    pub fn tabla(&self, n: &[u8; 4]) -> Option<&[u8]> {
        let &(_, a, l) = self.tablas.iter().rfind(|x| &x.0 == n)?;
        self.d.get(a..a + l)
    }

    pub fn glifos(&self) -> usize {
        self.n
    }

    pub fn avance(&self, g: u32) -> Option<f64> {
        let i = (g as usize).min(self.metricas.checked_sub(1)?);
        Some(u16_en(self.tabla(b"hmtx")?, 4 * i)? as f64 / self.em)
    }

    fn carta(&self, p: u16, c: u16, x: u32) -> Option<u32> {
        let t = self.tabla(b"cmap")?;
        self.cartas
            .iter()
            .filter(|k| k.plataforma == p && k.codificacion == c)
            .find_map(|k| k.glifo(t, x))
    }

    pub fn por_unicode(&self, u: u32) -> Option<u32> {
        let t = self.tabla(b"cmap")?;
        let unicode = |k: &&Carta| k.plataforma == 0 || (k.plataforma == 3 && matches!(k.codificacion, 1 | 10));
        self.cartas.iter().filter(unicode).find_map(|k| k.glifo(t, u))
    }

    /// Un código de una fuente simbólica.
    pub fn simbolo(&self, c: u8) -> Option<u32> {
        let c = c as u32;
        self.carta(3, 0, c)
            .or_else(|| [0xf000, 0xf100, 0xf200].iter().find_map(|b| self.carta(3, 0, b + c)))
            .or_else(|| self.carta(1, 0, c))
    }

    pub fn simple(&self, codigo: u8, nombre: Option<&str>, simbolica: bool) -> Option<u32> {
        let por_nombre = || {
            let n = nombre?;
            unicode_primer_de(n)
                .and_then(|u| self.por_unicode(u))
                .or_else(|| Codificacion::Mac.codigo(n).and_then(|c| self.carta(1, 0, c as u32)))
                .or_else(|| self.por_nombre(n))
                .or_else(|| glifo_numerico(n, self.n))
        };
        // Aunque lo suyo sea una vía, muchas fuentes solo tienen la otra.
        let g = if simbolica && !(nombre.is_some() && self.cartas.iter().all(|k| (k.plataforma, k.codificacion) == (3, 1))) {
            self.simbolo(codigo).or_else(por_nombre)
        } else {
            por_nombre().or_else(|| self.simbolo(codigo))
        };
        g.or_else(|| self.por_unicode(codigo as u32))
            // Sin `cmap` que valga, el código es el glifo.
            .or_else(|| (self.cartas.is_empty() && (codigo as usize) < self.n).then_some(codigo as u32))
    }

    pub fn por_nombre(&self, n: &str) -> Option<u32> {
        self.nombres
            .get_or_init(|| self.leer_post().unwrap_or_default())
            .get(n)
            .copied()
    }

    fn leer_post(&self) -> Option<HashMap<Cow<'static, str>, u32>> {
        let t = self.tabla(b"post")?;
        let mut m = HashMap::new();
        match u32_en(t, 0)? {
            0x10000 => m.extend(mac().iter().enumerate().map(|(i, &n)| (Cow::Borrowed(n), i as u32))),
            0x20000 => {
                let n = u16_en(t, 32)? as usize;
                let mut cadenas = Vec::new();
                let mut i = 34 + 2 * n;
                while let Some(l) = u8_en(t, i) {
                    let Some(s) = t.get(i + 1..i + 1 + l as usize) else { break };
                    cadenas.push(s);
                    i += 1 + l as usize;
                }
                m.reserve(n);
                for g in 0..n {
                    let k = u16_en(t, 34 + 2 * g)? as usize;
                    let s = match k.checked_sub(258) {
                        None => mac().get(k).map(|&s| Cow::Borrowed(s)),
                        Some(k) => cadenas.get(k).map(|s| Cow::Owned(String::from_utf8_lossy(s).into_owned())),
                    };
                    if let Some(s) = s {
                        m.entry(s).or_insert(g as u32);
                    }
                }
            }
            _ => {}
        }
        Some(m)
    }

    pub fn contorno(&self, g: u32) -> Contorno {
        let mut c = Contorno::default();
        let e = 1.0 / self.em;
        let mut forma = Forma::default();
        let _ = self.glifo(g, &[1.0, 0.0, 0.0, 1.0, 0.0, 0.0], 0, &mut 0, &mut forma);
        trazar(&forma, e, &mut c);
        c
    }

    fn datos(&self, g: u32) -> Option<&[u8]> {
        let l = self.tabla(b"loca")?;
        let g = g as usize;
        let (a, b) = if self.loca_larga {
            (u32_en(l, 4 * g)? as usize, u32_en(l, 4 * g + 4)? as usize)
        } else {
            (2 * u16_en(l, 2 * g)? as usize, 2 * u16_en(l, 2 * g + 2)? as usize)
        };
        let t = self.tabla(b"glyf")?;
        // Si `loca` no está en orden, hasta el final: el propio glifo dice cuánto ocupa.
        t.get(a..if b < a { t.len() } else { b.min(t.len()) })
    }

    fn glifo(&self, g: u32, m: &[f64; 6], nivel: usize, usados: &mut usize, sal: &mut Forma) -> Option<()> {
        let d = self.datos(g)?;
        let n = i16_en(d, 0)?;
        if n >= 0 {
            return simple(d, n as usize, m, sal);
        }
        let mut i = 10;
        let mut completo = true;
        loop {
            *usados += 1;
            if nivel >= TOPE_NIVEL || *usados > TOPE_COMPONENTES {
                return None;
            }
            let (banderas, hijo) = (u16_en(d, i)?, u16_en(d, i + 2)?);
            i += 4;
            let hay = |b: u16| banderas & b != 0;
            let (mut dx, mut dy) = if hay(1) {
                i += 4;
                (i16_en(d, i - 4)? as f64, i16_en(d, i - 2)? as f64)
            } else {
                i += 2;
                (u8_en(d, i - 2)? as i8 as f64, u8_en(d, i - 1)? as i8 as f64)
            };
            if !hay(2) {
                // Encajar por puntos: rarísimo; se deja sin mover.
                (dx, dy) = (0.0, 0.0);
            }
            let mut f = || {
                i += 2;
                i16_en(d, i - 2).map(|v| v as f64 / 16384.0)
            };
            let (a, b, c, e) = if hay(8) {
                let s = f()?;
                (s, 0.0, 0.0, s)
            } else if hay(0x40) {
                (f()?, 0.0, 0.0, f()?)
            } else if hay(0x80) {
                (f()?, f()?, f()?, f()?)
            } else {
                (1.0, 0.0, 0.0, 1.0)
            };
            if hay(0x800) {
                (dx, dy) = (dx * a.hypot(b), dy * c.hypot(e));
            }
            let h = [
                m[0] * a + m[2] * b,
                m[1] * a + m[3] * b,
                m[0] * c + m[2] * e,
                m[1] * c + m[3] * e,
                m[0] * dx + m[2] * dy + m[4],
                m[1] * dx + m[3] * dy + m[5],
            ];
            completo &= self.glifo(hijo as u32, &h, nivel + 1, usados, sal).is_some() && hay(2);
            if !hay(0x20) {
                if nivel == 0 && completo && hay(0x100) {
                    let largo = u16_en(d, i)? as usize;
                    if let Some(codigo) = d.get(i + 2..i + 2 + largo).filter(|c| !c.is_empty()) {
                        instrucciones::ajustar(self, codigo, sal);
                    }
                }
                return completo.then_some(());
            }
        }
    }
}

/// Los programas de los compuestos numeran los puntos originales de todos sus componentes.
#[derive(Default)]
struct Forma {
    puntos: Vec<[f64; 2]>,
    banderas: Vec<u8>,
    fines: Vec<usize>,
}

/// Un glifo simple: contornos de cuadráticas con puntos implícitos.
fn simple(d: &[u8], n: usize, m: &[f64; 6], sal: &mut Forma) -> Option<()> {
    let mut fines = Vec::with_capacity(n);
    for i in 0..n {
        fines.push(u16_en(d, 10 + 2 * i)? as usize);
    }
    let total = fines.last().map_or(0, |f| f + 1);
    let base = sal.puntos.len();
    if base + total > 65536 || sal.fines.len() + n > 65536 || fines.windows(2).any(|par| par[0] >= par[1]) {
        return None;
    }
    let mut i = 12 + 2 * n + u16_en(d, 10 + 2 * n)? as usize;
    let mut banderas = Vec::with_capacity(total);
    while banderas.len() < total {
        let b = u8_en(d, i)?;
        i += 1;
        banderas.push(b);
        if b & 8 != 0 {
            let r = u8_en(d, i)?;
            i += 1;
            banderas.extend(std::iter::repeat_n(b, (r as usize).min(total - banderas.len())));
        }
    }
    let mut eje = |corto: u8, igual: u8| -> Option<Vec<f64>> {
        let mut v = 0i32;
        let mut s = Vec::with_capacity(total);
        for &b in &banderas {
            if b & corto != 0 {
                let x = u8_en(d, i)? as i32;
                i += 1;
                v += if b & igual != 0 { x } else { -x };
            } else if b & igual == 0 {
                v += i16_en(d, i)? as i32;
                i += 2;
            }
            s.push(v as f64);
        }
        Some(s)
    };
    let (x, y) = (eje(2, 16)?, eje(4, 32)?);
    let p = |i: usize| [m[0] * x[i] + m[2] * y[i] + m[4], m[1] * x[i] + m[3] * y[i] + m[5]];
    sal.puntos.extend((0..total).map(p));
    sal.banderas.extend(banderas);
    sal.fines.extend(fines.into_iter().map(|f| f + base));
    Some(())
}

fn trazar(forma: &Forma, e: f64, sal: &mut Contorno) {
    let banderas = &forma.banderas;
    let total = forma.puntos.len();
    let p = |i: usize| forma.puntos[i].map(|v| v * e);
    let medio = |a: [f64; 2], b: [f64; 2]| [(a[0] + b[0]) / 2.0, (a[1] + b[1]) / 2.0];
    let mut ini = 0;
    for &f in &forma.fines {
        if f < ini || f >= total {
            continue;
        }
        let k = f - ini + 1;
        let en = |i: usize| ini + i % k;
        let sobre = |i: usize| banderas[en(i)] & 1 != 0;
        // Se empieza en un punto de la curva; si no hay ninguno, en un punto implícito.
        let (primero, desde) = match (0..k).find(|&i| sobre(i)) {
            Some(i) => (p(en(i)), i + 1),
            None => (medio(p(en(0)), p(en(k - 1))), 0),
        };
        sal.segs.push(Seg::Mover(primero));
        let (mut actual, mut control) = (primero, None::<[f64; 2]>);
        for j in 0..k {
            let i = desde + j;
            let q = p(en(i));
            if sobre(i) {
                sal.segs.push(match control.take() {
                    None => Seg::Linea(q),
                    Some(c) => cuadratica(actual, c, q),
                });
                actual = q;
            } else {
                if let Some(c) = control {
                    let h = medio(c, q);
                    sal.segs.push(cuadratica(actual, c, h));
                    actual = h;
                }
                control = Some(q);
            }
        }
        if let Some(c) = control {
            sal.segs.push(cuadratica(actual, c, primero));
        }
        ini = f + 1;
    }
}

/// Nombres de glifo que designan directamente un índice de glifo (`g5167`, `gid123`, `glyph42`, `C12`).
fn glifo_numerico(n: &str, limite: usize) -> Option<u32> {
    let resto = n
        .strip_prefix("glyph")
        .or_else(|| n.strip_prefix("gid"))
        .or_else(|| n.strip_prefix('g'))
        .or_else(|| n.strip_prefix('G'))
        .or_else(|| n.strip_prefix('C'))?;
    if resto.is_empty() || !resto.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let gid = resto.parse::<u32>().ok()?;
    ((gid as usize) < limite).then_some(gid)
}

/// Una Bézier cuadrática escrita como cúbica.
fn cuadratica(a: [f64; 2], c: [f64; 2], b: [f64; 2]) -> Seg {
    let t = 2.0 / 3.0;
    let f = |p: [f64; 2], k: usize| p[k] + t * (c[k] - p[k]);
    Seg::Curva([f(a, 0), f(a, 1), f(b, 0), f(b, 1), b[0], b[1]])
}

#[cfg(test)]
mod pruebas {
    use super::*;

    #[test]
    fn directorio_grande_con_etiquetas_repetidas() {
        let n = u16::MAX as usize;
        let fin = 12 + n * 16;
        let mut d = vec![0; fin + 2];
        d[4..6].copy_from_slice(&u16::MAX.to_be_bytes());
        for (i, entrada) in d[12..fin].as_chunks_mut::<16>().0.iter_mut().enumerate() {
            let tag = if i == 0 || i == n - 1 { *b"CFF " } else { (i as u32).to_be_bytes() };
            entrada[..4].copy_from_slice(&tag);
            entrada[8..12].copy_from_slice(&((fin + usize::from(i != 0)) as u32).to_be_bytes());
            entrada[12..].copy_from_slice(&1u32.to_be_bytes());
        }
        d[fin + 1] = 42;
        let fuente = TrueType::abrir(d.into()).expect("directorio con CFF");
        assert_eq!(fuente.tabla(b"CFF "), Some(&[42][..]));
        assert_eq!(fuente.tabla(b"otra"), None);
    }

    #[test]
    fn nombres_numericos_de_glifo() {
        assert_eq!(glifo_numerico("g5167", 21991), Some(5167));
        assert_eq!(glifo_numerico("gid42", 100), Some(42));
        assert_eq!(glifo_numerico("glyph0", 10), Some(0));
        assert_eq!(glifo_numerico("C15", 20), Some(15));
        assert_eq!(glifo_numerico("g5167", 5000), None);
        assert_eq!(glifo_numerico("g", 100), None);
        assert_eq!(glifo_numerico("gamma", 100), None);
        assert_eq!(glifo_numerico("gid100", 100), None);
        assert_eq!(glifo_numerico("G4294967296", 100), None);
        assert_eq!(glifo_numerico("g+1", 100), None);
    }
}
