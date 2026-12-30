//! Compact Font Format (Adobe TN 5176).

use std::collections::HashMap;

use crate::Contorno;
use crate::lee::{u8_en, u16_en};
use crate::nombres::{self, Codificacion};
use crate::type2::{Entorno, type2, type2_ancho};

/// Un INDEX: dónde están los desplazamientos y desde dónde cuentan.
#[derive(Clone, Copy, Default)]
struct Indice {
    n: usize,
    tam: usize,
    tabla: usize,
    base: usize,
    fin: usize,
}

impl Indice {
    fn leer(d: &[u8], i: usize) -> Option<Indice> {
        let n = u16_en(d, i)? as usize;
        if n == 0 {
            return Some(Indice { fin: i + 2, ..Default::default() });
        }
        let tam = u8_en(d, i + 2)? as usize;
        if !(1..=4).contains(&tam) {
            return None;
        }
        let tabla = i + 3;
        let mut x = Indice { n, tam, tabla, base: tabla + (n + 1) * tam - 1, fin: 0 };
        x.fin = x.base.checked_add(x.despl(d, n)?)?;
        Some(x)
    }

    fn despl(&self, d: &[u8], i: usize) -> Option<usize> {
        let a = self.tabla + i * self.tam;
        Some(d.get(a..a + self.tam)?.iter().fold(0, |v, &b| v << 8 | b as usize))
    }

    fn get<'a>(&self, d: &'a [u8], i: usize) -> Option<&'a [u8]> {
        if i >= self.n {
            return None;
        }
        d.get(self.base.checked_add(self.despl(d, i)?)?..self.base.checked_add(self.despl(d, i + 1)?)?)
    }
}

/// Un DICT: los de dos bytes llevan `0x0c` delante.
type DicCff = HashMap<u16, Vec<f64>>;

fn dic(d: &[u8]) -> DicCff {
    let mut m = DicCff::new();
    let mut v = Vec::new();
    let mut i = 0;
    while let Some(&b) = d.get(i) {
        i += 1;
        let at = |k: usize| d.get(k).copied().unwrap_or(0) as i32;
        match b {
            0..=21 => {
                let mut o = b as u16;
                if b == 12 {
                    o = 0x0c00 | at(i) as u16;
                    i += 1;
                }
                m.insert(o, std::mem::take(&mut v));
            }
            28 => {
                v.push((at(i) << 8 | at(i + 1)) as i16 as f64);
                i += 2;
            }
            29 => {
                v.push((at(i) << 24 | at(i + 1) << 16 | at(i + 2) << 8 | at(i + 3)) as f64);
                i += 4;
            }
            30 => {
                let mut s = String::new();
                'fuera: while let Some(&b) = d.get(i) {
                    i += 1;
                    for n in [b >> 4, b & 15] {
                        match n {
                            0..=9 => s.push((b'0' + n) as char),
                            10 => s.push('.'),
                            11 => s.push('E'),
                            12 => s.push_str("E-"),
                            14 => s.push('-'),
                            15 => break 'fuera,
                            _ => {}
                        }
                    }
                }
                v.push(s.parse().unwrap_or(0.0));
            }
            32..=246 => v.push(b as f64 - 139.0),
            247..=250 => {
                v.push(((b as i32 - 247) * 256 + at(i) + 108) as f64);
                i += 1;
            }
            251..=254 => {
                v.push((-(b as i32 - 251) * 256 - at(i) - 108) as f64);
                i += 1;
            }
            _ => {}
        }
        if v.len() > 64 {
            v.clear();
        }
    }
    m
}

/// Lo de un Private DICT.
#[derive(Default)]
struct Privado {
    subs: Indice,
    ancho: f64,
    nominal: f64,
    matriz: Option<[f64; 6]>,
}

pub struct Cff {
    d: Vec<u8>,
    globales: Indice,
    glifos: Indice,
    /// SID (o CID) de cada glifo.
    charset: Vec<u16>,
    cadenas: Indice,
    cid: bool,
    por_cid: HashMap<u16, u32>,
    nombres: HashMap<String, u32>,
    codigos: HashMap<u8, u32>,
    privados: Vec<Privado>,
    fd: Vec<u8>,
    matriz: [f64; 6],
}

fn matriz_de(d: &DicCff) -> Option<[f64; 6]> {
    let m: [f64; 6] = d.get(&0x0c07)?[..].try_into().ok()?;
    (m[0] * m[3] - m[1] * m[2] != 0.0).then_some(m)
}

fn privado(d: &[u8], t: &DicCff) -> Privado {
    let mut p = Privado { matriz: matriz_de(t), ..Default::default() };
    let Some(&[l, a]) = t.get(&18).and_then(|v| v.last_chunk::<2>()) else { return p };
    let (l, a) = (l.max(0.0) as usize, a.max(0.0) as usize);
    let Some(x) = d.get(a..a.saturating_add(l).min(d.len())) else { return p };
    let x = dic(x);
    let num = |k: u16| x.get(&k).and_then(|v| v.last().copied());
    p.ancho = num(20).unwrap_or(0.0);
    p.nominal = num(21).unwrap_or(0.0);
    p.subs = num(19).and_then(|s| Indice::leer(d, a + s.max(0.0) as usize)).unwrap_or_default();
    p
}

impl Cff {
    pub fn abrir(d: Vec<u8>) -> Option<Cff> {
        let cabecera = u8_en(&d, 2)? as usize;
        let nombre = Indice::leer(&d, cabecera)?;
        let tops = Indice::leer(&d, nombre.fin)?;
        let cadenas = Indice::leer(&d, tops.fin)?;
        let globales = Indice::leer(&d, cadenas.fin).unwrap_or_default();
        let top = dic(tops.get(&d, 0)?);
        let num = |k: u16| top.get(&k).and_then(|v| v.last().copied()).filter(|v| *v >= 0.0).map(|v| v as usize);
        let glifos = Indice::leer(&d, num(17)?)?;
        let n = glifos.n;
        let cid = top.contains_key(&0x0c1e);
        let mut f = Cff {
            globales,
            glifos,
            charset: leer_charset(&d, num(15).unwrap_or(0), n, cid),
            cadenas,
            cid,
            por_cid: HashMap::new(),
            nombres: HashMap::new(),
            codigos: HashMap::new(),
            privados: vec![],
            fd: vec![],
            matriz: matriz_de(&top).unwrap_or([0.001, 0.0, 0.0, 0.001, 0.0, 0.0]),
            d,
        };
        if cid {
            for (g, &c) in f.charset.iter().enumerate() {
                f.por_cid.entry(c).or_insert(g as u32);
            }
            let fds = num(0x0c24).and_then(|i| Indice::leer(&f.d, i)).unwrap_or_default();
            f.privados = (0..fds.n).map(|i| privado(&f.d, &dic(fds.get(&f.d, i).unwrap_or(&[])))).collect();
            f.fd = num(0x0c25).and_then(|i| leer_fd(&f.d, i, n)).unwrap_or_default();
            // La matriz puede estar en el Top, en cada FD o repartida.
            if !top.contains_key(&0x0c07) && f.privados.iter().any(|p| p.matriz.is_some()) {
                f.matriz = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];
            }
        } else {
            f.privados = vec![Privado { matriz: None, ..privado(&f.d, &top) }];
            let nombres: Vec<String> = f.charset.iter().map(|&s| f.cadena(s)).collect();
            for (g, s) in nombres.into_iter().enumerate() {
                f.nombres.entry(s).or_insert(g as u32);
            }
            let _ = f.leer_codigos(num(16).unwrap_or(0));
        }
        Some(f)
    }

    fn cadena(&self, sid: u16) -> String {
        let (fijas, _) = nombres::cff();
        match fijas.get(sid as usize) {
            Some(s) => s.to_string(),
            None => match self.cadenas.get(&self.d, sid as usize - fijas.len()) {
                Some(b) => String::from_utf8_lossy(b).into_owned(),
                None => format!("sid{sid}"),
            },
        }
    }

    fn leer_codigos(&mut self, i: usize) -> Option<()> {
        if i == 1 {
            // ExpertEncoding (Adobe Technical Note 5176, apéndice B). El SID 0 es .notdef.
            const EXPERTA: [u16; 256] = [
                0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
                0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
                1, 229, 230, 0, 231, 232, 233, 234, 235, 236, 237, 238, 13, 14, 15, 99,
                239, 240, 241, 242, 243, 244, 245, 246, 247, 248, 27, 28, 249, 250, 251, 252,
                0, 253, 254, 255, 256, 257, 0, 0, 0, 258, 0, 0, 259, 260, 261, 262,
                0, 0, 263, 264, 265, 0, 266, 109, 110, 267, 268, 269, 0, 270, 271, 272,
                273, 274, 275, 276, 277, 278, 279, 280, 281, 282, 283, 284, 285, 286, 287, 288,
                289, 290, 291, 292, 293, 294, 295, 296, 297, 298, 299, 300, 301, 302, 303, 0,
                0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
                0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
                0, 304, 305, 306, 0, 0, 307, 308, 309, 310, 311, 0, 312, 0, 0, 313,
                0, 0, 314, 315, 0, 0, 316, 317, 318, 0, 0, 0, 158, 155, 163, 319,
                320, 321, 322, 323, 324, 325, 0, 0, 326, 150, 164, 169, 327, 328, 329, 330,
                331, 332, 333, 334, 335, 336, 337, 338, 339, 340, 341, 342, 343, 344, 345, 346,
                347, 348, 349, 350, 351, 352, 353, 354, 355, 356, 357, 358, 359, 360, 361, 362,
                363, 364, 365, 366, 367, 368, 369, 370, 371, 372, 373, 374, 375, 376, 377, 378,
            ];
            let cadenas = &nombres::cff().0;
            for (c, sid) in EXPERTA.into_iter().enumerate() {
                if sid != 0
                    && let Some(&nombre) = cadenas.get(sid as usize)
                    && let Some(&g) = self.nombres.get(nombre)
                {
                    self.codigos.insert(c as u8, g);
                }
            }
            return Some(());
        }
        if i == 0 {
            for c in 0..=255u8 {
                if let Some(&g) = Codificacion::Estandar.nombre(c).and_then(|n| self.nombres.get(n)) {
                    self.codigos.insert(c, g);
                }
            }
            return Some(());
        }
        let formato = u8_en(&self.d, i)?;
        let n = u8_en(&self.d, i + 1)? as usize;
        let mut j = i + 2;
        let mut g = 1u32;
        for _ in 0..n {
            let c = u8_en(&self.d, j)?;
            j += 1;
            let mut quedan = 0;
            if formato & 0x7f == 1 {
                quedan = u8_en(&self.d, j)?;
                j += 1;
            }
            for k in 0..=quedan {
                self.codigos.insert(c.wrapping_add(k), g);
                g += 1;
            }
        }
        if formato & 0x80 != 0 {
            let n = u8_en(&self.d, j)? as usize;
            for k in 0..n {
                let (c, s) = (u8_en(&self.d, j + 1 + 3 * k)?, u16_en(&self.d, j + 2 + 3 * k)?);
                if let Some(&g) = self.nombres.get(&self.cadena(s)) {
                    self.codigos.insert(c, g);
                }
            }
        }
        Some(())
    }

    pub fn glifos(&self) -> usize {
        self.glifos.n
    }

    pub fn por_nombre(&self, n: &str) -> Option<u32> {
        self.nombres.get(n).copied()
    }

    pub fn por_codigo(&self, c: u8) -> Option<u32> {
        self.codigos.get(&c).copied()
    }

    /// En una fuente sin CIDs, el CID es el número de glifo.
    pub fn por_cid(&self, cid: u32) -> Option<u32> {
        if self.cid { self.por_cid.get(&u16::try_from(cid).ok()?).copied() } else { Some(cid) }
    }

    fn privado(&self, g: u32) -> Option<&Privado> {
        self.privados.get(if self.cid { self.fd.get(g as usize).copied().unwrap_or(0) as usize } else { 0 })
    }

    fn correr(&self, g: u32) -> Option<(Contorno, Option<f64>)> {
        let s = self.glifos.get(&self.d, g as usize)?;
        let subs = self.privado(g).map(|p| p.subs).unwrap_or_default();
        Some(type2(
            s,
            &Entorno {
                globales: &|i| self.globales.get(&self.d, i),
                n_globales: self.globales.n,
                locales: &|i| subs.get(&self.d, i),
                n_locales: subs.n,
                estandar: &|c| {
                    let g = self.por_nombre(Codificacion::Estandar.nombre(c)?)?;
                    self.glifos.get(&self.d, g as usize)
                },
            },
        ))
    }

    pub fn contorno(&self, g: u32) -> Contorno {
        let Some((c, _)) = self.correr(g) else { return Contorno::default() };
        let c = match self.privado(g).and_then(|p| p.matriz) {
            Some(m) => c.por(&m),
            None => c,
        };
        c.por(&self.matriz)
    }

    pub fn avance(&self, g: u32) -> Option<f64> {
        let s = self.glifos.get(&self.d, g as usize)?;
        let p = self.privado(g)?;
        let subs = p.subs;
        let a = type2_ancho(
            s,
            &Entorno {
                globales: &|i| self.globales.get(&self.d, i),
                n_globales: self.globales.n,
                locales: &|i| subs.get(&self.d, i),
                n_locales: subs.n,
                estandar: &|c| {
                    let g = self.por_nombre(Codificacion::Estandar.nombre(c)?)?;
                    self.glifos.get(&self.d, g as usize)
                },
            },
        );
        let k = p.matriz.map_or(1.0, |m| m[0]) * self.matriz[0];
        Some(a.map_or(p.ancho, |a| a + p.nominal) * k)
    }
}

fn leer_charset(d: &[u8], i: usize, n: usize, cid: bool) -> Vec<u16> {
    if i <= 2 {
        // Los predefinidos: ISOAdobe, Expert y ExpertSubset.
        let mut v: Vec<u16> = match i {
            0 => (0..if cid { n } else { 229 }).map(|s| s as u16).collect(),
            _ => nombres::cff().1[i - 1].clone(),
        };
        v.truncate(n);
        return v;
    }
    let mut v = vec![0u16];
    let formato = u8_en(d, i);
    let mut j = i + 1;
    while v.len() < n {
        let Some(s) = u16_en(d, j) else { break };
        j += 2;
        let mut quedan = 0;
        match formato {
            Some(1) => {
                quedan = u8_en(d, j).unwrap_or(0) as usize;
                j += 1;
            }
            Some(2) => {
                quedan = u16_en(d, j).unwrap_or(0) as usize;
                j += 2;
            }
            _ => {}
        }
        let k = (quedan + 1).min(n - v.len());
        v.extend((0..k).map(|k| s.wrapping_add(k as u16)));
    }
    v
}

fn leer_fd(d: &[u8], i: usize, n: usize) -> Option<Vec<u8>> {
    match u8_en(d, i)? {
        0 => d.get(i + 1..i + 1 + n).map(<[u8]>::to_vec),
        3 => {
            let r = u16_en(d, i + 1)? as usize;
            let mut v = vec![0; n];
            for k in 0..r {
                let e = i + 3 + 3 * k;
                let (a, f, b) = (u16_en(d, e)? as usize, u8_en(d, e + 2)?, u16_en(d, e + 3)? as usize);
                v.get_mut(a..b.min(n))?.fill(f);
            }
            Some(v)
        }
        _ => None,
    }
}

#[cfg(test)]
mod pruebas {
    use super::*;

    /// Construye un INDEX CFF con desplazamientos de 1 byte.
    fn hacer_index(entradas: &[&[u8]]) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(&(entradas.len() as u16).to_be_bytes());
        if entradas.is_empty() {
            return out;
        }
        out.push(1); // offSize = 1
        let mut off = 1u8;
        out.push(off);
        for e in entradas {
            off = off.wrapping_add(e.len() as u8);
            out.push(off);
        }
        for e in entradas {
            out.extend_from_slice(e);
        }
        out
    }

    /// Construye una fuente CFF mínima con `encoding` (0 = estándar, 1 = experta) y `charset` (0 o 1).
    fn cff_minimo(encoding: u8, charset: u8, n_glifos: usize) -> Vec<u8> {
        // Cabecera: major=1, minor=0, hdrSize=4, offSize=1.
        let mut out = vec![1, 0, 4, 1];
        // Name INDEX.
        out.extend(hacer_index(&[b"Prueba"]));
        // Top DICT INDEX: fijamos primero la longitud para conocer el desplazamiento de CharStrings.
        let cod_enc = [139u8 + encoding, 16]; // Encoding
        let cod_cs = [139u8 + charset, 15]; // charset
        // Usaremos entero de 2 bytes (28 hi lo) para CharStrings (op 17): siempre 4 bytes.
        let top_len = cod_enc.len() + cod_cs.len() + 4;
        // Tamaño de Top DICT INDEX = 2 (count) + 1 (offSize) + 2 (offsets) + top_len.
        let tam_top_index = 5 + top_len;
        let string_index = hacer_index(&[]);
        let global_subr = hacer_index(&[]);
        let off_charstrings = out.len() + tam_top_index + string_index.len() + global_subr.len();

        let mut top = Vec::with_capacity(top_len);
        top.extend_from_slice(&cod_enc);
        top.extend_from_slice(&cod_cs);
        top.push(28);
        top.extend_from_slice(&(off_charstrings as i16).to_be_bytes());
        top.push(17); // CharStrings
        out.extend(hacer_index(&[&top]));
        out.extend(string_index);
        out.extend(global_subr);
        debug_assert_eq!(out.len(), off_charstrings);

        // CharStrings INDEX: todos `endchar` (14).
        let endchar: &[u8] = &[14];
        let glifos: Vec<&[u8]> = vec![endchar; n_glifos];
        out.extend(hacer_index(&glifos));
        out
    }

    #[test]
    fn codificacion_experta_cff() {
        // Charset Expert (1) contiene 166 glifos (incluido .notdef): space, exclamsmall, ..., Asmall, ..., Ydieresissmall.
        let f = Cff::abrir(cff_minimo(1, 1, 166)).expect("CFF válido con ExpertEncoding");
        assert_eq!(f.por_codigo(32), f.por_nombre("space"));
        assert_eq!(f.por_codigo(33), f.por_nombre("exclamsmall"));
        assert_eq!(f.por_codigo(97), f.por_nombre("Asmall"));
        assert_eq!(f.por_codigo(122), f.por_nombre("Zsmall"));
        assert_eq!(f.por_codigo(255), f.por_nombre("Ydieresissmall"));
        assert_eq!(f.por_codigo(0), None);
        assert_ne!(f.por_codigo(97), None);

        // StandardEncoding (0) con ISOAdobe (0) sigue mapeando 'a' -> código 97.
        let s = Cff::abrir(cff_minimo(0, 0, 128)).expect("CFF válido con StandardEncoding");
        assert_eq!(s.por_codigo(97), s.por_nombre("a"));
        assert_eq!(s.por_codigo(32), s.por_nombre("space"));
    }
}
