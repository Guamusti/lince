//! CMaps: de los bytes de una cadena a códigos, y de códigos a CIDs o a texto Unicode.
//!
//! Los 153 CMaps predefinidos de Adobe (ISO 32000-1, tabla 118 y colecciones Adobe-Japan1/2,
//! Adobe-GB1, Adobe-CNS1 y Adobe-Korea1) proceden de `adobe-type-tools/cmap-resources`
//! (licencia BSD-3-Clause, véase `datos/LICENSE_ADOBE_CMAPS`) y se incluyen en `datos/cmaps.bin`
//! en formato compacto comprimido con zlib, descomprimido perezosamente al primer uso.

use std::sync::{Arc, OnceLock};

/// Rangos como mucho: un CMap hostil no se come la memoria.
const TOPE_RANGOS: usize = 1 << 20;

/// Centinela en las tablas delta de `cmaps.bin`: anula una entrada heredada del padre.
const BORRADO: u32 = u32::MAX;

#[derive(Debug, Clone, Copy)]
struct Rango {
    bytes: u8,
    a: u32,
    b: u32,
    cid: u32,
}

/// Modo de decodificación de los bytes de entrada de un CMap predefinido.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
enum ModoPre {
    Crudo = 0,
    Utf8 = 1,
    Utf16 = 2,
    Utf32 = 3,
    Ucs2 = 4,
}

impl ModoPre {
    fn de_u8(v: u8) -> Self {
        match v {
            1 => Self::Utf8,
            2 => Self::Utf16,
            3 => Self::Utf32,
            4 => Self::Ucs2,
            _ => Self::Crudo,
        }
    }

    fn es_unicode(self) -> bool {
        self != Self::Crudo
    }
}

/// Colección de caracteres CID de un CMap predefinido.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Coleccion {
    Identidad = 0,
    Japan1 = 1,
    Gb1 = 2,
    Cns1 = 3,
    Korea1 = 4,
    Japan2 = 5,
}

impl Coleccion {
    fn de_u8(v: u8) -> Self {
        match v {
            1 => Self::Japan1,
            2 => Self::Gb1,
            3 => Self::Cns1,
            4 => Self::Korea1,
            5 => Self::Japan2,
            _ => Self::Identidad,
        }
    }
}

struct EntradaPre {
    nombre: String,
    vertical: bool,
    modo: ModoPre,
    coleccion: Coleccion,
    padre: Option<usize>,
    espacios: Vec<(u8, u32, u32)>,
    notdefs: Vec<Rango>,
    rangos: Vec<Rango>,
}

struct BancoPre {
    entradas: Vec<EntradaPre>,
    /// Tablas inversas CID -> Unicode por colección (perezosas), para fuentes CJK sin incrustar.
    inversas: [OnceLock<Vec<u32>>; 6],
}

fn leer_varint(d: &[u8], i: &mut usize) -> Option<u32> {
    let mut res = 0u32;
    let mut desp = 0u32;
    loop {
        let b = *d.get(*i)?;
        *i += 1;
        res |= ((b & 0x7f) as u32) << desp;
        if b & 0x80 == 0 {
            return Some(res);
        }
        desp += 7;
        if desp >= 35 {
            return None;
        }
    }
}

fn deszigzag(v: u32) -> i64 {
    let v = v as u64;
    ((v >> 1) as i64) ^ -((v & 1) as i64)
}

impl BancoPre {
    fn cargar() -> &'static Self {
        static BANCO: OnceLock<BancoPre> = OnceLock::new();
        BANCO.get_or_init(|| Self::decodificar(include_bytes!("../datos/cmaps.bin")).unwrap_or_else(Self::vacio))
    }

    fn vacio() -> Self {
        Self { entradas: Vec::new(), inversas: std::array::from_fn(|_| OnceLock::new()) }
    }

    fn decodificar(comprimido: &[u8]) -> Option<Self> {
        let d = filtros::inflar(comprimido, 2 << 20).ok()?;
        if d.get(..5)? != b"LCMP\x01" {
            return None;
        }
        let n = u16::from_le_bytes([*d.get(5)?, *d.get(6)?]) as usize;
        let mut i = 7usize;
        let mut entradas = Vec::with_capacity(n);
        for _ in 0..n {
            let ln = *d.get(i)? as usize;
            i += 1;
            let nombre = std::str::from_utf8(d.get(i..i + ln)?).ok()?.to_owned();
            i += ln;
            let flags = *d.get(i)?;
            i += 1;
            let vertical = flags & 1 != 0;
            let modo = ModoPre::de_u8((flags >> 1) & 7);
            let coleccion = Coleccion::de_u8((flags >> 4) & 7);
            let p_raw = u16::from_le_bytes([*d.get(i)?, *d.get(i + 1)?]);
            i += 2;
            let padre = (p_raw != u16::MAX).then_some(p_raw as usize);

            let n_cs = leer_varint(&d, &mut i)? as usize;
            let mut espacios = Vec::with_capacity(n_cs);
            for _ in 0..n_cs {
                let k = *d.get(i)?;
                i += 1;
                let a = leer_varint(&d, &mut i)?;
                let span = leer_varint(&d, &mut i)?;
                espacios.push((k, a, a.saturating_add(span)));
            }

            let n_nd = leer_varint(&d, &mut i)? as usize;
            let mut notdefs = Vec::with_capacity(n_nd);
            for _ in 0..n_nd {
                let k = *d.get(i)?;
                i += 1;
                let a = leer_varint(&d, &mut i)?;
                let span = leer_varint(&d, &mut i)?;
                let cid = leer_varint(&d, &mut i)?;
                notdefs.push(Rango { bytes: k, a, b: a.saturating_add(span), cid });
            }

            let n_r = leer_varint(&d, &mut i)? as usize;
            let mut rangos = Vec::with_capacity(n_r);
            let (mut prev_k, mut prev_b, mut prev_cid) = (255u8, 0u32, 0i64);
            for _ in 0..n_r {
                let tag = leer_varint(&d, &mut i)?;
                let k = (tag >> 2) as u8;
                let borrado = tag & 2 != 0;
                let tiene_span = tag & 1 != 0;
                let da = leer_varint(&d, &mut i)?;
                let a = if k != prev_k {
                    prev_k = k;
                    da
                } else {
                    prev_b.wrapping_add(1).wrapping_add(da)
                };
                let span = if tiene_span { leer_varint(&d, &mut i)? } else { 0 };
                let b = a.wrapping_add(span);
                let cid = if borrado {
                    BORRADO
                } else {
                    let dc = deszigzag(leer_varint(&d, &mut i)?);
                    let c = prev_cid + dc;
                    prev_cid = c + span as i64 + 1;
                    c as u32
                };
                prev_b = b;
                rangos.push(Rango { bytes: k, a, b, cid });
            }

            entradas.push(EntradaPre { nombre, vertical, modo, coleccion, padre, espacios, notdefs, rangos });
        }
        Some(Self { entradas, inversas: std::array::from_fn(|_| OnceLock::new()) })
    }

    fn buscar_nombre(&self, nombre: &str) -> Option<usize> {
        self.entradas.binary_search_by(|e| e.nombre.as_str().cmp(nombre)).ok()
    }

    fn espacios_de(&self, mut idx: usize) -> &[(u8, u32, u32)] {
        for _ in 0..16 {
            let e = &self.entradas[idx];
            if !e.espacios.is_empty() {
                return &e.espacios;
            }
            let Some(p) = e.padre else { break };
            idx = p;
        }
        &[]
    }

    fn buscar_cid(&self, mut idx: usize, k: u8, cod: u32) -> Option<u32> {
        for _ in 0..16 {
            let e = &self.entradas[idx];
            let i = e.rangos.partition_point(|r| (r.bytes, r.a) <= (k, cod));
            if let Some(r) = i.checked_sub(1).map(|i| e.rangos[i])
                && r.bytes == k
                && cod <= r.b
            {
                return if r.cid == BORRADO { None } else { Some(r.cid.wrapping_add(cod - r.a)) };
            }
            idx = e.padre?;
        }
        None
    }

    fn buscar_notdef(&self, mut idx: usize, k: u8, cod: u32) -> Option<u32> {
        for _ in 0..16 {
            let e = &self.entradas[idx];
            if let Some(cid) = buscar_notdef_en(&e.notdefs, k, cod) {
                return Some(cid);
            }
            idx = e.padre?;
        }
        None
    }

    fn cid_a_unicode(&self, col: Coleccion, cid: u32) -> Option<u32> {
        let slot = col as usize;
        if slot == 0 || slot >= self.inversas.len() {
            return None;
        }
        let tabla = self.inversas[slot].get_or_init(|| {
            let nombre_utf32 = match col {
                Coleccion::Japan1 => "UniJIS-UTF32-H",
                Coleccion::Gb1 => "UniGB-UTF32-H",
                Coleccion::Cns1 => "UniCNS-UTF32-H",
                Coleccion::Korea1 => "UniKS-UTF32-H",
                Coleccion::Japan2 => "UniHojo-UTF32-H",
                Coleccion::Identidad => return Vec::new(),
            };
            let Some(idx) = self.buscar_nombre(nombre_utf32) else { return Vec::new() };
            let rangos = &self.entradas[idx].rangos;
            let prioridad = |u: u32| -> u8 {
                match u {
                    0x0020..=0x2e7f | 0x3000..=0x9fff | 0xff00..=0xffef => 3,
                    0x2e80..=0x2fdf | 0xf900..=0xfaff => 1,
                    0..=0xffff => 2,
                    _ => 1,
                }
            };
            let max_cid = rangos
                .iter()
                .filter(|r| r.cid != BORRADO)
                .filter_map(|r| r.cid.checked_add(r.b.saturating_sub(r.a)))
                .filter(|&c| c < 65536)
                .max()
                .unwrap_or(0) as usize;
            let mut v = vec![0u32; max_cid + 1];
            let mut prio = vec![0u8; max_cid + 1];
            let mut rellenar = |rangos: &[Rango], base_prio: u8| {
                for r in rangos {
                    if r.cid == BORRADO {
                        continue;
                    }
                    let n = r.b.saturating_sub(r.a);
                    for k in 0..=n {
                        let Some(c) = r.cid.checked_add(k).map(|c| c as usize).filter(|&c| c < v.len()) else {
                            break;
                        };
                        let u = r.a + k;
                        if char::from_u32(u).is_some() {
                            let p = if base_prio > 0 { prioridad(u) } else { 0 };
                            if v[c] == 0 || (base_prio > 0 && p > prio[c]) {
                                v[c] = u;
                                prio[c] = p;
                            }
                        }
                    }
                }
            };
            rellenar(rangos, 1);
            // Completar variantes de media anchura o verticales que no aparecen en la tabla principal.
            let extras: &[&str] = match col {
                Coleccion::Japan1 => &["UniJIS-UCS2-HW-H", "UniJIS-UTF32-V"],
                Coleccion::Gb1 => &["UniGB-UTF32-V"],
                Coleccion::Cns1 => &["UniCNS-UTF32-V"],
                Coleccion::Korea1 => &["UniKS-UTF32-V"],
                _ => &[],
            };
            for &extra in extras {
                if let Some(eidx) = self.buscar_nombre(extra) {
                    rellenar(&self.entradas[eidx].rangos, 0);
                }
            }
            if col == Coleccion::Gb1 {
                if v.get(7716) == Some(&0) {
                    v[7716] = 0x20;
                }
                for c in 814..=907usize {
                    if v.get(c) == Some(&0) {
                        v[c] = (0x21 + (c - 814)) as u32;
                    }
                }
            }
            v
        });
        tabla.get(cid as usize).copied().filter(|&u| u != 0)
    }
}

/// Busca el rango `notdef` más estrecho que cubra `(bytes, cod)` (Adobe TN 5014, §5.2).
fn buscar_notdef_en(notdefs: &[Rango], bytes: u8, cod: u32) -> Option<u32> {
    let mut mejor: Option<(u32, u32)> = None;
    for r in notdefs {
        if r.bytes == bytes && r.a <= cod && cod <= r.b {
            let ancho = r.b - r.a;
            if mejor.is_none_or(|(m, _)| ancho <= m) {
                mejor = Some((ancho, r.cid));
            }
        }
    }
    mejor.map(|(_, cid)| cid)
}

/// Decodifica el siguiente código según un conjunto de rangos `codespacerange`.
fn siguiente_en_espacios(espacios: &[(u8, u32, u32)], s: &[u8]) -> (u32, usize) {
    let mut c = 0u32;
    for n in 1..=s.len().min(4) {
        c = c << 8 | s[n - 1] as u32;
        let dentro = |&(k, a, b): &(u8, u32, u32)| {
            let x = |v: u32, j: usize| v >> (8 * j) & 0xff;
            k as usize == n && (0..n).all(|j| (x(a, j)..=x(b, j)).contains(&x(c, j)))
        };
        if espacios.iter().any(dentro) {
            return (c, n);
        }
    }
    // Fuera de todo rango: se come lo que mida el más corto.
    let n = espacios.iter().map(|e| e.0 as usize).min().unwrap_or(1).min(s.len());
    (valor(&s[..n]), n)
}

/// Decodifica el siguiente código para los cuatro modos Unicode predefinidos.
fn siguiente_unicode(modo: ModoPre, s: &[u8]) -> (u32, usize) {
    match modo {
        ModoPre::Utf8 => {
            let b0 = s[0];
            if b0 <= 0x7f {
                (b0 as u32, 1)
            } else if (0xc2..=0xdf).contains(&b0) && s.len() >= 2 && (0x80..=0xbf).contains(&s[1]) {
                (((b0 as u32) << 8) | s[1] as u32, 2)
            } else if s.len() >= 3
                && ((b0 == 0xe0 && (0xa0..=0xbf).contains(&s[1])) || ((0xe1..=0xef).contains(&b0) && (0x80..=0xbf).contains(&s[1])))
                && (0x80..=0xbf).contains(&s[2])
            {
                (((b0 as u32) << 16) | ((s[1] as u32) << 8) | s[2] as u32, 3)
            } else if s.len() >= 4
                && ((b0 == 0xf0 && (0x90..=0xbf).contains(&s[1]))
                    || ((0xf1..=0xf3).contains(&b0) && (0x80..=0xbf).contains(&s[1]))
                    || (b0 == 0xf4 && (0x80..=0x8f).contains(&s[1])))
                && (0x80..=0xbf).contains(&s[2])
                && (0x80..=0xbf).contains(&s[3])
            {
                (((b0 as u32) << 24) | ((s[1] as u32) << 16) | ((s[2] as u32) << 8) | s[3] as u32, 4)
            } else {
                (b0 as u32, 1)
            }
        }
        ModoPre::Utf16 => {
            if s.len() >= 4 && (0xd8..=0xdb).contains(&s[0]) && (0xdc..=0xdf).contains(&s[2]) {
                let c = ((s[0] as u32) << 24) | ((s[1] as u32) << 16) | ((s[2] as u32) << 8) | s[3] as u32;
                (c, 4)
            } else {
                let n = s.len().min(2);
                (valor(&s[..n]), n)
            }
        }
        ModoPre::Utf32 => {
            let n = s.len().min(4);
            (valor(&s[..n]), n)
        }
        ModoPre::Ucs2 => {
            let n = s.len().min(2);
            (valor(&s[..n]), n)
        }
        ModoPre::Crudo => (s[0] as u32, 1),
    }
}

/// Convierte un código en crudo (tal como sale de `siguiente_unicode`) en su escalar Unicode.
fn escalar_unicode(modo: ModoPre, cod: u32, bytes: usize) -> Option<u32> {
    match modo {
        ModoPre::Utf32 => (bytes == 4 && cod <= 0x10_ffff).then_some(cod),
        ModoPre::Ucs2 => (bytes == 2).then_some(cod),
        ModoPre::Utf16 => match bytes {
            2 => Some(cod),
            4 => {
                let hi = cod >> 16;
                let lo = cod & 0xffff;
                if (0xd800..=0xdbff).contains(&hi) && (0xdc00..=0xdfff).contains(&lo) {
                    Some(0x10000 + ((hi - 0xd800) << 10) + (lo - 0xdc00))
                } else {
                    None
                }
            }
            _ => None,
        },
        ModoPre::Utf8 => {
            let buf = cod.to_be_bytes();
            let slice = buf.get(4 - bytes.min(4)..)?;
            std::str::from_utf8(slice).ok()?.chars().next().map(|c| c as u32)
        }
        ModoPre::Crudo => None,
    }
}

/// Mapas predefinidos (ISO 32000-1, tabla 118).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum Predefinido {
    #[default]
    Ninguno,
    /// Dos bytes por código y el CID es el código.
    Identidad,
    /// Índice dentro del banco `cmaps.bin`.
    Tabla(usize),
}

/// Un CMap.
#[derive(Debug, Clone, Default)]
pub struct CMap {
    pub vertical: bool,
    /// Espacios de códigos: (bytes, primero, último).
    espacios: Vec<(u8, u32, u32)>,
    /// Rangos de CID propios, ordenados y sin solapamientos.
    cids: Vec<Rango>,
    /// Rangos `notdef` propios (`beginnotdefchar` / `beginnotdefrange`, ISO 32000-1, 9.7.6.2).
    notdefs: Vec<Rango>,
    /// Códigos a texto (`bfchar` y `bfrange`): (a, b, texto del primero en UTF-16).
    textos: Vec<(u32, u32, Vec<u16>)>,
    /// CMap padre de `usecmap`, si lo hay.
    base: Option<Arc<CMap>>,
    pre: Predefinido,
}

#[derive(Debug, PartialEq)]
enum Pieza<'a> {
    Hexa(Vec<u8>),
    Palabra(&'a [u8]),
    Abre,
    Cierra,
}

struct Piezas<'a> {
    d: &'a [u8],
    i: usize,
}

fn corta(c: u8) -> bool {
    c.is_ascii_whitespace() || matches!(c, 0 | b'<' | b'>' | b'[' | b']' | b'/' | b'(' | b')' | b'%' | b'{' | b'}')
}

impl<'a> Iterator for Piezas<'a> {
    type Item = Pieza<'a>;
    fn next(&mut self) -> Option<Pieza<'a>> {
        loop {
            let c = *self.d.get(self.i)?;
            let ini = self.i;
            self.i += 1;
            match c {
                b'%' => {
                    while self.d.get(self.i).is_some_and(|c| !matches!(c, b'\n' | b'\r')) {
                        self.i += 1;
                    }
                }
                b'<' if self.d.get(self.i) == Some(&b'<') => self.i += 1,
                b'<' => return Some(Pieza::Hexa(self.hexa())),
                b'[' => return Some(Pieza::Abre),
                b']' => return Some(Pieza::Cierra),
                b'(' => {
                    // Las cadenas no hacen falta: se saltan enteras.
                    let mut n = 1;
                    while n > 0 {
                        match self.d.get(self.i)? {
                            b'\\' => self.i += 1,
                            b'(' => n += 1,
                            b')' => n -= 1,
                            _ => {}
                        }
                        self.i += 1;
                    }
                }
                c if c != b'/' && corta(c) => {}
                _ => {
                    while self.d.get(self.i).is_some_and(|&c| !corta(c)) {
                        self.i += 1;
                    }
                    return Some(Pieza::Palabra(&self.d[ini..self.i]));
                }
            }
        }
    }
}

impl Piezas<'_> {
    fn hexa(&mut self) -> Vec<u8> {
        let mut v = Vec::new();
        let mut medio = None;
        while let Some(&c) = self.d.get(self.i) {
            self.i += 1;
            if c == b'>' {
                break;
            }
            if let Some(h) = (c as char).to_digit(16) {
                match medio.take() {
                    None => medio = Some(h),
                    Some(a) => v.push((a << 4 | h) as u8),
                }
            }
        }
        v.extend(medio.map(|a| (a << 4) as u8));
        v
    }
}

fn valor(v: &[u8]) -> u32 {
    v.iter().take(4).fold(0, |a, &b| a << 8 | b as u32)
}

fn utf16(v: &[u8]) -> Vec<u16> {
    match v {
        [a] => vec![*a as u16],
        v => v.as_chunks::<2>().0.iter().take(64).map(|p| u16::from_be_bytes([p[0], p[1]])).collect(),
    }
}

/// Ordena los rangos CID y resuelve posibles solapamientos dando preferencia al más reciente.
fn normalizar_rangos(v: &mut Vec<Rango>) {
    if v.len() <= 1 {
        return;
    }
    let ordenado_sin_solape = |s: &[Rango]| {
        s.windows(2).all(|w| (w[0].bytes, w[0].a) <= (w[1].bytes, w[1].a) && (w[0].bytes != w[1].bytes || w[0].b < w[1].a))
    };
    if ordenado_sin_solape(v) {
        return;
    }
    // Etiquetamos el orden de inserción antes de ordenar.
    let mut con_ord: Vec<(Rango, usize)> = v.drain(..).enumerate().map(|(i, r)| (r, i)).collect();
    con_ord.sort_by_key(|&(r, i)| (r.bytes, r.a, i));
    let hay_solape = con_ord.windows(2).any(|w| w[0].0.bytes == w[1].0.bytes && w[0].0.b >= w[1].0.a);
    if !hay_solape {
        v.extend(con_ord.into_iter().map(|(r, _)| r));
        return;
    }
    // Caso poco frecuente con solapes: cortamos los rangos más antiguos alrededor de los nuevos.
    // Como máximo `TOPE_RANGOS` elementos.
    let mut sal: Vec<(Rango, usize)> = Vec::with_capacity(con_ord.len());
    for (nuevo, ord_n) in con_ord {
        let mut trozos = vec![(nuevo, ord_n)];
        // Desplazar cualquier rango previo que se solape con `nuevo`.
        let mut i = sal.len();
        while i > 0 && sal[i - 1].0.bytes == nuevo.bytes && sal[i - 1].0.b >= nuevo.a {
            i -= 1;
        }
        let afectados: Vec<(Rango, usize)> = sal.drain(i..).collect();
        for (ant, ord_a) in afectados {
            let mut sig = Vec::new();
            for (cur, ord_c) in trozos {
                if cur.b < ant.a || cur.a > ant.b {
                    sig.push((cur, ord_c));
                    continue;
                }
                if ord_c >= ord_a {
                    // `cur` pisa a `ant`: recortar `ant` fuera de `cur`.
                    if ant.a < cur.a {
                        sal.push((Rango { bytes: ant.bytes, a: ant.a, b: cur.a - 1, cid: ant.cid }, ord_a));
                    }
                    sig.push((cur, ord_c));
                    if ant.b > cur.b {
                        let d = cur.b + 1 - ant.a;
                        sig.push((Rango { bytes: ant.bytes, a: cur.b + 1, b: ant.b, cid: ant.cid.wrapping_add(d) }, ord_a));
                    }
                } else {
                    // `ant` pisa a `cur`: conservar `ant` y recortar `cur`.
                    if cur.a < ant.a {
                        sig.push((Rango { bytes: cur.bytes, a: cur.a, b: ant.a - 1, cid: cur.cid }, ord_c));
                    }
                    sal.push((ant, ord_a));
                    if cur.b > ant.b {
                        let d = ant.b + 1 - cur.a;
                        sig.push((Rango { bytes: cur.bytes, a: ant.b + 1, b: cur.b, cid: cur.cid.wrapping_add(d) }, ord_c));
                    }
                }
            }
            trozos = sig;
            if sal.len() + trozos.len() >= TOPE_RANGOS {
                break;
            }
        }
        sal.extend(trozos);
        sal.sort_by_key(|&(r, _)| (r.bytes, r.a));
        if sal.len() >= TOPE_RANGOS {
            break;
        }
    }
    v.extend(sal.into_iter().map(|(r, _)| r));
}

impl CMap {
    pub fn identidad(vertical: bool) -> CMap {
        CMap { vertical, pre: Predefinido::Identidad, ..Default::default() }
    }

    /// Uno predefinido por su nombre, si se admite. El segundo valor dice si sus
    /// códigos son Unicode (UTF-8, UTF-16, UTF-32 o UCS-2) en vez de heredados o CIDs.
    pub fn predefinido(n: &str) -> Option<(CMap, bool)> {
        let vertical = n.ends_with("-V") || n == "V";
        if matches!(n, "Identity-H" | "Identity-V") {
            return Some((CMap::identidad(vertical), false));
        }
        let banco = BancoPre::cargar();
        if let Some(idx) = banco.buscar_nombre(n) {
            let e = &banco.entradas[idx];
            return Some((CMap { vertical: e.vertical, pre: Predefinido::Tabla(idx), ..Default::default() }, e.modo.es_unicode()));
        }
        (n.contains("UCS2") || n.contains("UTF16")).then(|| (CMap::identidad(vertical), true))
    }

    /// Lee un CMap incrustado o un `/ToUnicode`. `base`: el de `usecmap`, si lo hay.
    pub fn leer(d: &[u8], base: Option<CMap>) -> CMap {
        let mut m = CMap {
            vertical: base.as_ref().is_some_and(|b| b.vertical),
            base: base.map(Arc::new),
            ..Default::default()
        };
        let mut p = Piezas { d, i: 0 };
        let mut anterior = Pieza::Abre;
        while let Some(x) = p.next() {
            match &x {
                Pieza::Palabra(b"begincodespacerange") => m.pares(&mut p, |m, a, b| {
                    if a.len() == b.len() && (1..=4).contains(&a.len()) {
                        m.espacios.push((a.len() as u8, valor(a), valor(b)));
                    }
                }),
                Pieza::Palabra(b"begincidrange") => m.con_numero(&mut p, true, false),
                Pieza::Palabra(b"begincidchar") => m.con_numero(&mut p, false, false),
                Pieza::Palabra(b"beginnotdefrange") => m.con_numero(&mut p, true, true),
                Pieza::Palabra(b"beginnotdefchar") => m.con_numero(&mut p, false, true),
                Pieza::Palabra(b"beginbfchar") => m.pares(&mut p, |m, a, b| m.textos.push((valor(a), valor(a), utf16(b)))),
                Pieza::Palabra(b"beginbfrange") => m.rangos_de_texto(&mut p),
                Pieza::Palabra(n) if anterior == Pieza::Palabra(b"/WMode") => m.vertical = *n == b"1",
                _ => {}
            }
            anterior = x;
        }
        normalizar_rangos(&mut m.cids);
        m.textos.sort_by_key(|r| r.0);
        m
    }

    fn cabe(&self) -> bool {
        self.espacios.len() + self.cids.len() + self.notdefs.len() + self.textos.len() < TOPE_RANGOS
    }

    fn pares(&mut self, p: &mut Piezas, mut f: impl FnMut(&mut CMap, &[u8], &[u8])) {
        while let Some(Pieza::Hexa(a)) = p.next() {
            let Some(Pieza::Hexa(b)) = p.next() else { return };
            if self.cabe() {
                f(self, &a, &b);
            }
        }
    }

    fn con_numero(&mut self, p: &mut Piezas, rango: bool, notdef: bool) {
        while let Some(Pieza::Hexa(a)) = p.next() {
            let b = if rango {
                let Some(Pieza::Hexa(b)) = p.next() else { return };
                b
            } else {
                a.clone()
            };
            let Some(Pieza::Palabra(n)) = p.next() else { return };
            let Some(cid) = std::str::from_utf8(n).ok().and_then(|s| s.parse().ok()) else { return };
            if self.cabe() && a.len() == b.len() {
                let r = Rango { bytes: a.len() as u8, a: valor(&a), b: valor(&b), cid };
                if notdef {
                    self.notdefs.push(r);
                } else {
                    self.cids.push(r);
                }
            }
        }
    }

    fn rangos_de_texto(&mut self, p: &mut Piezas) {
        while let Some(Pieza::Hexa(a)) = p.next() {
            let Some(Pieza::Hexa(b)) = p.next() else { return };
            let (a, b) = (valor(&a), valor(&b));
            match p.next() {
                Some(Pieza::Hexa(t)) => {
                    if self.cabe() {
                        self.textos.push((a, b, utf16(&t)));
                    }
                }
                Some(Pieza::Abre) => {
                    let mut c = a;
                    while let Some(Pieza::Hexa(t)) = p.next() {
                        if c <= b && self.cabe() {
                            self.textos.push((c, c, utf16(&t)));
                        }
                        c = c.saturating_add(1);
                    }
                }
                _ => return,
            }
        }
    }

    /// El siguiente código de una cadena: (código, bytes que ocupa).
    pub fn siguiente(&self, s: &[u8]) -> (u32, usize) {
        if s.is_empty() {
            return (0, 0);
        }
        if !self.espacios.is_empty() {
            return siguiente_en_espacios(&self.espacios, s);
        }
        if let Some(base) = &self.base {
            return base.siguiente(s);
        }
        match self.pre {
            Predefinido::Tabla(idx) => {
                let banco = BancoPre::cargar();
                let e = &banco.entradas[idx];
                if e.modo.es_unicode() {
                    siguiente_unicode(e.modo, s)
                } else {
                    let cs = banco.espacios_de(idx);
                    if cs.is_empty() { (s[0] as u32, 1) } else { siguiente_en_espacios(cs, s) }
                }
            }
            Predefinido::Identidad | Predefinido::Ninguno => {
                let n = s.len().min(2);
                (valor(&s[..n]), n)
            }
        }
    }

    /// Invierte `UniJIS-UTF32-H` para obtener el carácter Unicode canónico de un CID de Adobe-Japan1.
    pub fn unijis_a_unicode(cid: u32) -> Option<u32> {
        Self::cid_a_unicode(Coleccion::Japan1, cid)
    }

    /// Convierte un CID de una colección CJK estándar de Adobe a su carácter Unicode canónico.
    pub fn cid_a_unicode(col: Coleccion, cid: u32) -> Option<u32> {
        BancoPre::cargar().cid_a_unicode(col, cid)
    }

    /// Si este CMap predefinido sabe traducir sus códigos a Unicode (directamente o vía CID).
    pub fn tiene_unicode(&self) -> bool {
        match self.pre {
            Predefinido::Tabla(idx) => {
                let e = &BancoPre::cargar().entradas[idx];
                e.modo.es_unicode() || e.coleccion != Coleccion::Identidad
            }
            _ => self.base.as_ref().is_some_and(|b| b.tiene_unicode()),
        }
    }

    /// Traduce un código de un CMap predefinido (Unicode o CJK heredado) a su carácter Unicode.
    pub fn unicode_predefinido(&self, codigo: u32, bytes: usize) -> Option<u32> {
        match self.pre {
            Predefinido::Tabla(idx) => {
                let banco = BancoPre::cargar();
                let e = &banco.entradas[idx];
                if e.modo.es_unicode() {
                    return escalar_unicode(e.modo, codigo, bytes);
                }
                let cid = self.buscar_cid_sin_notdef(codigo, bytes)?;
                banco.cid_a_unicode(e.coleccion, cid)
            }
            _ => self.base.as_ref().and_then(|b| b.unicode_predefinido(codigo, bytes)),
        }
    }

    /// En estos mapas los CID sirven también para buscar métricas y glifos incrustados.
    pub fn tiene_tabla_cid(&self) -> bool {
        matches!(self.pre, Predefinido::Tabla(_))
            || !self.cids.is_empty()
            || !self.notdefs.is_empty()
            || self.base.as_ref().is_some_and(|b| b.tiene_tabla_cid())
    }

    /// Busca el CID en las tablas propias y heredadas, sin consultar `notdef`.
    fn buscar_cid_sin_notdef(&self, codigo: u32, bytes: usize) -> Option<u32> {
        let i = self.cids.partition_point(|r| (r.bytes as usize, r.a) <= (bytes, codigo));
        if let Some(r) = i.checked_sub(1).map(|i| self.cids[i])
            && r.bytes as usize == bytes
            && codigo <= r.b
        {
            return Some(r.cid.wrapping_add(codigo - r.a));
        }
        if let Some(base) = &self.base
            && let Some(cid) = base.buscar_cid_sin_notdef(codigo, bytes)
        {
            return Some(cid);
        }
        match self.pre {
            Predefinido::Identidad => Some(codigo),
            Predefinido::Tabla(idx) => {
                let banco = BancoPre::cargar();
                let e = &banco.entradas[idx];
                if e.modo.es_unicode() {
                    let u = escalar_unicode(e.modo, codigo, bytes)?;
                    banco.buscar_cid(idx, 0, u)
                } else {
                    banco.buscar_cid(idx, bytes as u8, codigo)
                }
            }
            Predefinido::Ninguno => None,
        }
    }

    /// Busca un CID de reserva en `notdefchar`/`notdefrange` (propios y heredados).
    fn buscar_notdef(&self, codigo: u32, bytes: usize) -> Option<u32> {
        if let Some(cid) = buscar_notdef_en(&self.notdefs, bytes as u8, codigo) {
            return Some(cid);
        }
        if let Some(base) = &self.base
            && let Some(cid) = base.buscar_notdef(codigo, bytes)
        {
            return Some(cid);
        }
        if let Predefinido::Tabla(idx) = self.pre {
            let banco = BancoPre::cargar();
            let e = &banco.entradas[idx];
            if e.modo.es_unicode() {
                let u = escalar_unicode(e.modo, codigo, bytes)?;
                return banco.buscar_notdef(idx, 0, u);
            }
            return banco.buscar_notdef(idx, bytes as u8, codigo);
        }
        None
    }

    pub fn cid(&self, codigo: u32, bytes: usize) -> u32 {
        if let Some(cid) = self.buscar_cid_sin_notdef(codigo, bytes) {
            return cid;
        }
        if let Some(cid) = self.buscar_notdef(codigo, bytes) {
            return cid;
        }
        if self.pre == Predefinido::Ninguno && self.cids.is_empty() && self.base.is_none() {
            // Hay quien escribe los CIDs con `bfchar`.
            let i = self.textos.partition_point(|r| r.0 <= codigo);
            if let Some((a, b, t)) = i.checked_sub(1).map(|i| &self.textos[i])
                && codigo <= *b
            {
                return t.last().map_or(0, |&t| t as u32 + codigo - a);
            }
        }
        0
    }

    /// El texto de un código, si el CMap es de los que lo dan.
    pub fn texto(&self, codigo: u32) -> Option<String> {
        let i = self.textos.partition_point(|r| r.0 <= codigo);
        if let Some((a, b, t)) = i.checked_sub(1).map(|i| &self.textos[i])
            && codigo <= *b
        {
            let mut t = t.clone();
            let u = t.last_mut()?;
            *u = u.wrapping_add((codigo - a) as u16);
            return Some(String::from_utf16_lossy(&t));
        }
        self.base.as_ref().and_then(|b| b.texto(codigo))
    }
}

#[cfg(test)]
mod pruebas {
    use super::*;

    #[test]
    fn cmap_mixto() {
        let m = CMap::leer(
            b"/WMode 1 def 2 begincodespacerange <00> <80> <8140> <9ffc> endcodespacerange
              1 begincidrange <20> <7e> 1 endcidrange 2 begincidchar <8140> 633 <8142> 700 endcidchar
              1 beginbfrange <20> <7e> <0020> endbfrange 1 beginbfrange <8140> <8141> [<3000> <D83DDE00>] endbfrange",
            None,
        );
        assert!(m.vertical);
        assert_eq!(m.siguiente(b"A\x81\x40"), (0x41, 1));
        assert_eq!(m.siguiente(b"\x81\x40"), (0x8140, 2));
        assert_eq!(m.siguiente(b"\xff\x40"), (0xff, 1));
        assert_eq!((m.cid(0x41, 1), m.cid(0x8142, 2), m.cid(0x8141, 2)), (34, 700, 0));
        assert_eq!(m.texto(0x41).as_deref(), Some("A"));
        assert_eq!(m.texto(0x8141).as_deref(), Some("😀"));
    }

    #[test]
    fn notdef_y_solapes() {
        let base = CMap::leer(
            b"1 begincodespacerange <0000> <ffff> endcodespacerange
              1 begincidrange <0020> <007e> 1 endcidrange",
            None,
        );
        let hijo = CMap::leer(
            b"1 begincidchar <0041> 500 endcidchar
              2 beginnotdefrange <8000> <8fff> 42 <8100> <81ff> 99 endnotdefrange
              1 beginnotdefchar <8105> 77 endnotdefchar",
            Some(base),
        );
        // El padre sigue intacto a ambos lados de la sobreescritura.
        assert_eq!(hijo.cid(0x0040, 2), 33);
        assert_eq!(hijo.cid(0x0041, 2), 500);
        assert_eq!(hijo.cid(0x0042, 2), 35);
        // `notdef` elige siempre el rango más estrecho y devuelve un CID constante.
        assert_eq!(hijo.cid(0x8000, 2), 42);
        assert_eq!(hijo.cid(0x8abc, 2), 42);
        assert_eq!(hijo.cid(0x8120, 2), 99);
        assert_eq!(hijo.cid(0x8105, 2), 77);
        assert_eq!(hijo.cid(0x9000, 2), 0);
    }

    #[test]
    fn unijis_distingue_cid_y_unicode() {
        let (m, unicode) = CMap::predefinido("UniJIS-UTF16-H").expect("CMap japonés");
        assert!(unicode && m.tiene_tabla_cid());
        assert_eq!(m.cid(0x5c, 2), 97);
        assert_eq!(m.cid(0x3042, 2), 843);
        assert_eq!(m.siguiente(&[0xd8, 0x2c, 0xdd, 0x32, 0, 65]), (0xd82cdd32, 4));
        assert_eq!(m.cid(0xd82cdd32, 4), 12269);
        assert_eq!(m.siguiente(&[0xd8, 0x2c, 0, 65]).1, 2);
    }

    #[test]
    fn identidad() {
        let m = CMap::identidad(false);
        assert_eq!(m.siguiente(b"\x12\x34\x56"), (0x1234, 2));
        assert_eq!(m.cid(0x1234, 2), 0x1234);
    }

    #[test]
    fn cmaps_cjk_heredados() {
        // Shift-JIS horizontal y vertical (`90ms-RKSJ-H` / `90ms-RKSJ-V`)
        let (sjis, u) = CMap::predefinido("90ms-RKSJ-V").expect("Shift-JIS");
        assert!(!u && sjis.vertical && sjis.tiene_unicode());
        assert_eq!(sjis.siguiente(b"a\x82\xa0"), (0x61, 1));
        assert_eq!(sjis.unicode_predefinido(0x61, 1), Some('a' as u32));
        assert_eq!(sjis.cid(0x61, 1), 296);
        assert_eq!(sjis.siguiente(b"\x82\xa0"), (0x82a0, 2));
        assert_eq!(sjis.unicode_predefinido(0x82a0, 2), Some('あ' as u32));
        assert_eq!(sjis.cid(0x82a0, 2), 843);
        assert_eq!(sjis.siguiente(b"\xb1"), (0xb1, 1));
        assert_eq!(sjis.unicode_predefinido(0xb1, 1), Some('ｱ' as u32));
        assert_eq!(sjis.cid(0xb1, 1), 343);

        // EUC-JP (`EUC-H`)
        let (euc, _) = CMap::predefinido("EUC-H").expect("EUC-JP");
        assert!(!euc.vertical && euc.tiene_unicode());
        assert_eq!(euc.siguiente(b"\xa4\xa2\xa4\xa4"), (0xa4a2, 2));
        assert_eq!(euc.unicode_predefinido(0xa4a2, 2), Some('あ' as u32));
        assert_eq!(euc.cid(0xa4a2, 2), 843);
        assert_eq!(euc.siguiente(b"\x8e\xb1"), (0x8eb1, 2));
        assert_eq!(euc.unicode_predefinido(0x8eb1, 2), Some('ｱ' as u32));

        let (media, _) = CMap::predefinido("UniJIS-UCS2-HW-H").expect("UniJIS-HW");
        assert_eq!(media.cid(0x41, 2), 264);
        assert_eq!(media.cid(0x3042, 2), 843);
        assert_eq!(sjis.siguiente(&[]), (0, 0));

        // UniJIS vertical
        let (uv, uu) = CMap::predefinido("UniJIS-UTF16-V").expect("UniJIS-V");
        assert!(uv.vertical && uu && uv.tiene_tabla_cid());
        assert_eq!(uv.cid(0x3042, 2), 843);

        // GBK / GBKp-EUC-H
        let (gbk, _) = CMap::predefinido("GBKp-EUC-H").expect("GBKp");
        assert!(gbk.tiene_unicode());
        assert_eq!(gbk.siguiente(b"\xce\xd2"), (0xced2, 2));
        assert_eq!(gbk.unicode_predefinido(0xced2, 2), Some('我' as u32));
        assert_eq!(gbk.cid(0x20, 1), 1);
        let (gbk_hw, _) = CMap::predefinido("GBK-EUC-H").expect("GBK");
        assert_eq!(gbk_hw.cid(0x20, 1), 7716);
        assert_eq!(gbk_hw.cid(0x21, 1), 814);

        // Big5 / CNS / Korea / planos altos
        for nombre in [
            "ETen-B5-H", "ETenms-B5-H", "B5pc-H", "CNS-EUC-H", "HKscs-B5-H",
            "KSC-EUC-H", "KSCms-UHC-H", "KSCpc-EUC-H", "GBpc-EUC-H", "GBK2K-H",
            "83pv-RKSJ-H", "90pv-RKSJ-H", "Ext-RKSJ-H", "UniGB-UTF16-H", "UniCNS-UTF16-H",
            "UniKS-UTF16-H", "UniGB-UCS2-H", "UniCNS-UCS2-H", "UniKS-UCS2-H", "UniJIS-UCS2-H",
        ] {
            let (cm, _) = CMap::predefinido(nombre).unwrap_or_else(|| panic!("falta {nombre}"));
            assert!(cm.tiene_tabla_cid(), "{nombre}");
        }
    }

    #[test]
    fn unijis_inverso_cids_a_unicode() {
        assert_eq!(CMap::unijis_a_unicode(843), Some('あ' as u32));
        assert_eq!(CMap::unijis_a_unicode(3467), Some('備' as u32));
        assert_eq!(CMap::unijis_a_unicode(2015), Some('考' as u32));
        assert_eq!(CMap::unijis_a_unicode(639), Some('：' as u32));
        let (m, _) = CMap::predefinido("UniJIS-UTF16-H").expect("UniJIS");
        for kanji in ['日', '金', '行', '人', '見', '文'] {
            let cid = m.cid(kanji as u32, 2);
            assert_eq!(CMap::unijis_a_unicode(cid), Some(kanji as u32), "kanji {kanji} (cid {cid})");
        }
        assert_eq!(CMap::unijis_a_unicode(0), None);
        assert_eq!(CMap::unijis_a_unicode(999_999), None);
    }
}
