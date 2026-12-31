//! JBIG2Decode (ITU T.88): imágenes de un bit con símbolos, medios tonos y refinamientos.
//!
//! A diferencia de los demás filtros, la página se compone entera en memoria: los segmentos pueden pintar
//! en cualquier sitio y en cualquier orden.

use std::cell::Cell;
use std::collections::HashMap;
use std::rc::Rc;

use crate::ccitt::{Fax, ParametrosFax};
use crate::mq::{Ctx, Mq};
use crate::simples::Golpe;
use crate::{ErrorFiltro, Origen, leer_todo};

/// Píxeles de una región como mucho.
const TOPE_AREA: u64 = 1 << 28;
/// Píxeles que se decodifican o se componen entre todos los segmentos.
const TOPE_TRABAJO: u64 = 1 << 32;
/// Símbolos de un diccionario, o instancias de una región de texto.
const TOPE_SIMBOLOS: usize = 1 << 20;
const TOPE_SIMBOLOS_TOTAL: usize = 2 << 20;
const TOPE_DATOS: usize = 1 << 28;

type R<T> = Result<T, ErrorFiltro>;
type EntradasSeg = (Vec<Rc<Mapa>>, Vec<Rc<Tabla>>);

fn error<T>(s: &str) -> R<T> {
    Err(ErrorFiltro(format!("JBIG2: {s}")))
}

/// Un mapa de bits, un byte por píxel.
#[derive(Clone, Default)]
struct Mapa {
    w: usize,
    h: usize,
    px: Vec<u8>,
}

impl Mapa {
    fn new(w: usize, h: usize, v: u8) -> R<Mapa> {
        if w as u64 * h as u64 > TOPE_AREA {
            return error("región demasiado grande");
        }
        Ok(Mapa { w, h, px: vec![v; w * h] })
    }

    #[inline]
    fn en(&self, x: i64, y: i64) -> u8 {
        if x < 0 || y < 0 || x >= self.w as i64 || y >= self.h as i64 { 0 } else { self.px[y as usize * self.w + x as usize] }
    }

    fn fila(&self, y: i64) -> &[u8] {
        if y < 0 || y >= self.h as i64 { &[] } else { &self.px[y as usize * self.w..][..self.w] }
    }

    /// Compone otro mapa encima: O, Y, O exclusivo, su contrario o sustituir.
    fn poner(&mut self, m: &Mapa, x: i64, y: i64, op: u8) {
        let (x0, x1) = (x.max(0), (x + m.w as i64).min(self.w as i64));
        if x0 >= x1 {
            return;
        }
        for j in y.max(0)..(y + m.h as i64).min(self.h as i64) {
            let o = &m.fila(j - y)[(x0 - x) as usize..(x1 - x) as usize];
            let d = &mut self.px[j as usize * self.w..][x0 as usize..x1 as usize];
            for (d, &o) in d.iter_mut().zip(o) {
                *d = match op {
                    0 => *d | o,
                    1 => *d & o,
                    2 => *d ^ o,
                    3 => 1 ^ *d ^ o,
                    _ => o,
                };
            }
        }
    }

    fn trozo(&self, x: usize, w: usize) -> Mapa {
        let px = if self.w == 0 { vec![] } else { self.px.chunks_exact(self.w).flat_map(|f| f[x..x + w].iter().copied()).collect() };
        Mapa { w, h: self.h, px }
    }
}

/// Lectura de bytes y de bits de los datos de un segmento.
struct Lee<'a> {
    d: &'a [u8],
    p: usize,
    /// Bits ya usados del byte en curso.
    b: u32,
}

impl<'a> Lee<'a> {
    fn new(d: &'a [u8]) -> Lee<'a> {
        Lee { d, p: 0, b: 0 }
    }
    fn u8(&mut self) -> R<u8> {
        self.p += 1;
        self.d.get(self.p - 1).copied().map_or_else(|| error("segmento cortado"), Ok)
    }
    fn u16(&mut self) -> R<u32> {
        Ok((self.u8()? as u32) << 8 | self.u8()? as u32)
    }
    fn u32(&mut self) -> R<u32> {
        Ok(self.u16()? << 16 | self.u16()?)
    }
    fn resto(&self) -> &'a [u8] {
        self.d.get(self.p..).unwrap_or(&[])
    }
    fn bits(&mut self, n: u32) -> R<u32> {
        let mut v = 0;
        for _ in 0..n {
            let Some(b) = self.d.get(self.p) else { return error("segmento cortado") };
            v = v << 1 | (b >> (7 - self.b) & 1) as u32;
            self.b += 1;
            if self.b == 8 {
                self.b = 0;
                self.p += 1;
            }
        }
        Ok(v)
    }
    fn alinear(&mut self) {
        if self.b > 0 {
            self.b = 0;
            self.p += 1;
        }
    }
    fn tomar(&mut self, n: usize) -> R<&'a [u8]> {
        let v = self.p.checked_add(n).and_then(|f| self.d.get(self.p..f));
        self.p = self.p.saturating_add(n);
        v.map_or_else(|| error("segmento cortado"), Ok)
    }
}

// --- Tablas de Huffman (anexo B) ---

#[derive(Clone, Copy)]
enum Linea {
    Normal,
    /// Rango abierto por abajo.
    Baja,
    /// Fuera de banda.
    Oob,
}

#[derive(Clone, Copy)]
struct Entrada {
    bajo: i32,
    extra: u8,
    tipo: Linea,
}

/// Tabla de Huffman canónica (anexo B): las entradas se agrupan por longitud de código
/// para decodificar cada bit en O(1) sin recorrer toda la tabla.
struct Tabla {
    entradas: Vec<Entrada>,
    /// Índice inicial en `entradas` de los códigos de longitud `l` (1..=32).
    inicio: [usize; 33],
    /// Número de códigos de longitud `l`.
    cantidad: [usize; 33],
    /// Primer código canónico de longitud `l` (en `u64` para evitar desbordamientos en largo 32).
    primer_codigo: [u64; 33],
    /// Longitud máxima presente en la tabla (0 si está vacía).
    largo_max: u32,
}

impl Tabla {
    fn new(v: Vec<(i32, u32, u32, Linea)>) -> Tabla {
        let mut cantidad = [0usize; 33];
        for &(_, largo, _, _) in &v {
            if (1..=32).contains(&largo) {
                cantidad[largo as usize] += 1;
            }
        }
        let mut inicio = [0usize; 33];
        let mut primer_codigo = [0u64; 33];
        let mut pos = 0usize;
        let mut codigo = 0u64;
        let mut largo_max = 0u32;
        for l in 1..=32 {
            codigo = codigo.saturating_mul(2);
            inicio[l] = pos;
            primer_codigo[l] = codigo;
            let n = cantidad[l];
            if n > 0 {
                largo_max = l as u32;
            }
            pos += n;
            codigo = codigo.saturating_add(n as u64);
        }
        let mut entradas = vec![Entrada { bajo: 0, extra: 0, tipo: Linea::Normal }; pos];
        let mut cursor = inicio;
        for (bajo, largo, extra, tipo) in v {
            if (1..=32).contains(&largo) {
                let idx = cursor[largo as usize];
                entradas[idx] = Entrada { bajo, extra: extra.min(32) as u8, tipo };
                cursor[largo as usize] = idx + 1;
            }
        }
        Tabla { entradas, inicio, cantidad, primer_codigo, largo_max }
    }

    /// `None` si sale fuera de banda.
    fn leer(&self, l: &mut Lee) -> R<Option<i32>> {
        let mut c = 0u64;
        for n in 1..=self.largo_max as usize {
            c = c << 1 | l.bits(1)? as u64;
            let cant = self.cantidad[n];
            if cant > 0 {
                let base = self.primer_codigo[n];
                if c >= base && c - base < cant as u64 {
                    let e = self.entradas[self.inicio[n] + (c - base) as usize];
                    let extra = l.bits(e.extra as u32)? as i32;
                    return Ok(match e.tipo {
                        Linea::Normal => Some(e.bajo.wrapping_add(extra)),
                        Linea::Baja => Some(e.bajo.wrapping_sub(extra)),
                        Linea::Oob => None,
                    });
                }
            }
        }
        error("código de Huffman desconocido")
    }

    /// Una tabla de un segmento de tablas (B.2).
    fn propia(d: &[u8]) -> R<Tabla> {
        let mut l = Lee::new(d);
        let f = l.u8()? as u32;
        let (ps, rs) = ((f >> 1 & 7) + 1, (f >> 4 & 7) + 1);
        let (bajo, alto) = (l.u32()? as i32, l.u32()? as i32);
        let mut v = Vec::new();
        let mut c = bajo as i64;
        while c < alto as i64 {
            let (p, r) = (l.bits(ps)?, l.bits(rs)?);
            if r > 32 || v.len() > 1 << 16 {
                return error("tabla mal formada");
            }
            v.push((c as i32, p, r, Linea::Normal));
            c += 1i64 << r;
        }
        v.push((bajo.wrapping_sub(1), l.bits(ps)?, 32, Linea::Baja));
        v.push((c as i32, l.bits(ps)?, 32, Linea::Normal));
        if f & 1 != 0 {
            v.push((0, l.bits(ps)?, 0, Linea::Oob));
        }
        Ok(Tabla::new(v))
    }

    /// Las estándar, B.1 a B.15.
    fn estandar(n: usize) -> Rc<Tabla> {
        // Al final: rango abierto por abajo, por arriba y fuera de banda (0 bits: no hay).
        #[rustfmt::skip]
        #[allow(clippy::type_complexity)]
        let (v, baja, alta, oob): (&[(i32, u32, u32)], (i32, u32), (i32, u32), u32) = match n {
            1 => (&[(0,1,4),(16,2,8),(272,3,16)], (0,0), (65808,3), 0),
            2 => (&[(0,1,0),(1,2,0),(2,3,0),(3,4,3),(11,5,6)], (0,0), (75,6), 6),
            3 => (&[(-256,8,8),(0,1,0),(1,2,0),(2,3,0),(3,4,3),(11,5,6)], (-257,8), (75,7), 6),
            4 => (&[(1,1,0),(2,2,0),(3,3,0),(4,4,3),(12,5,6)], (0,0), (76,5), 0),
            5 => (&[(-255,7,8),(1,1,0),(2,2,0),(3,3,0),(4,4,3),(12,5,6)], (-256,7), (76,6), 0),
            6 => (&[(-2048,5,10),(-1024,4,9),(-512,4,8),(-256,4,7),(-128,5,6),(-64,5,5),(-32,4,5),(0,2,7),(128,3,7),
                    (256,3,8),(512,4,9),(1024,4,10)], (-2049,6), (2048,6), 0),
            7 => (&[(-1024,4,9),(-512,3,8),(-256,4,7),(-128,5,6),(-64,5,5),(-32,4,5),(0,4,5),(32,5,5),(64,5,6),
                    (128,4,7),(256,3,8),(512,3,9),(1024,3,10)], (-1025,5), (2048,5), 0),
            8 => (&[(-15,8,3),(-7,9,1),(-5,8,1),(-3,9,0),(-2,7,0),(-1,4,0),(0,2,1),(2,5,0),(3,6,0),(4,3,4),(20,6,1),
                    (22,4,4),(38,4,5),(70,5,6),(134,5,7),(262,6,7),(390,7,8),(646,6,10)], (-16,9), (1670,9), 2),
            9 => (&[(-31,8,4),(-15,9,2),(-11,8,2),(-7,9,1),(-5,7,1),(-3,4,1),(-1,3,1),(1,3,1),(3,5,1),(5,6,1),(7,3,5),
                    (39,6,2),(43,4,5),(75,4,6),(139,5,7),(267,5,8),(523,6,8),(779,7,9),(1291,6,11)], (-32,9), (3339,9), 2),
            10 => (&[(-21,7,4),(-5,8,0),(-4,7,0),(-3,5,0),(-2,2,2),(2,5,0),(3,6,0),(4,7,0),(5,8,0),(6,2,6),(70,5,5),
                    (102,6,5),(134,6,6),(198,6,7),(326,6,8),(582,6,9),(1094,6,10),(2118,7,11)], (-22,8), (4166,8), 2),
            11 => (&[(1,1,0),(2,2,1),(4,4,0),(5,4,1),(7,5,1),(9,5,2),(13,6,2),(17,7,2),(21,7,3),(29,7,4),(45,7,5),
                    (77,7,6)], (0,0), (141,7), 0),
            12 => (&[(1,1,0),(2,2,0),(3,3,1),(5,5,0),(6,5,1),(8,6,1),(10,7,0),(11,7,1),(13,7,2),(17,7,3),(25,7,4),
                    (41,8,5)], (0,0), (73,8), 0),
            13 => (&[(1,1,0),(2,3,0),(3,4,0),(4,5,0),(5,4,1),(7,3,3),(15,6,1),(17,6,2),(21,6,3),(29,6,4),(45,6,5),
                    (77,7,6)], (0,0), (141,7), 0),
            14 => (&[(-2,3,0),(-1,3,0),(0,1,0),(1,3,0),(2,3,0)], (0,0), (0,0), 0),
            _ => (&[(-24,7,4),(-8,6,2),(-4,5,1),(-2,4,0),(-1,3,0),(0,1,0),(1,3,0),(2,4,0),(3,5,1),(5,6,2),(9,7,4)],
                    (-25,7), (25,7), 0),
        };
        let mut t: Vec<_> = v.iter().map(|&(a, b, c)| (a, b, c, Linea::Normal)).collect();
        t.push((baja.0, baja.1, 32, Linea::Baja));
        t.push((alta.0, alta.1, 32, Linea::Normal));
        t.push((0, oob, 0, Linea::Oob));
        Rc::new(Tabla::new(t))
    }
}

/// Las tablas propias a las que se refiere un segmento, en orden.
struct Propias<'a>(std::slice::Iter<'a, Rc<Tabla>>);

impl Propias<'_> {
    /// La que dice un campo de banderas: una de las estándar, o la siguiente propia si vale 3.
    fn una(&mut self, v: u32, estandar: &[usize]) -> R<Rc<Tabla>> {
        match estandar.get(v as usize) {
            Some(&n) => Ok(Tabla::estandar(n)),
            None => self.0.next().cloned().map_or_else(|| error("falta una tabla de Huffman"), Ok),
        }
    }
}

// --- Enteros con codificación aritmética (anexo A) ---

struct Entero(Vec<Ctx>);

impl Entero {
    fn new() -> Entero {
        Entero(vec![0; 512])
    }

    fn leer(&mut self, m: &mut Mq) -> Option<i32> {
        let mut prev = 1usize;
        let mut bit = |m: &mut Mq| {
            let b = m.bit(&mut self.0[prev]);
            prev = if prev < 256 { prev << 1 | b as usize } else { ((prev << 1 | b as usize) & 511) | 256 };
            b as u32
        };
        let s = bit(m);
        let (mut n, mut base) = (32, 4436u32);
        for (k, b) in [(2, 0), (4, 4), (6, 20), (8, 84), (12, 340)] {
            if bit(m) == 0 {
                (n, base) = (k, b);
                break;
            }
        }
        let v = (0..n).fold(0u32, |v, _| v << 1 | bit(m));
        let v = v.wrapping_add(base) as i32;
        match (s, v) {
            (0, v) => Some(v),
            (_, 0) => None,
            (_, v) => Some(v.wrapping_neg()),
        }
    }
}

fn leer_id(cx: &mut [Ctx], bits: u32, m: &mut Mq) -> usize {
    let p = (0..bits).fold(1usize, |p, _| p << 1 | m.bit(&mut cx[p]) as usize);
    p - (1 << bits)
}

/// Bits para numerar `n` cosas.
fn bits_para(n: usize) -> u32 {
    n.max(1).next_power_of_two().trailing_zeros()
}

// --- Regiones genéricas (6.2) ---

/// Píxeles de contexto de cada plantilla: en la fila de dos más arriba, en la de arriba (cuántos y hasta qué
/// columna a la derecha) y en la propia.
#[allow(clippy::type_complexity)]
const PLANTILLAS: [((u32, i64), (u32, i64), u32); 4] = [((5, 2), (7, 3), 4), ((4, 2), (6, 3), 3), ((3, 1), (5, 2), 2), ((0, 0), (6, 2), 4)];
/// Píxeles adaptables: el bit que ocupan y dónde están si no se mueven.
const ADAPTABLES: [&[(u32, i8, i8)]; 4] =
    [&[(4, 3, -1), (10, -3, -1), (11, 2, -2), (15, -2, -2)], &[(3, 3, -1)], &[(2, 2, -1)], &[(4, 2, -1)]];
/// Contexto del bit que dice si una fila es igual a la de arriba.
const IGUAL: [usize; 4] = [0x9b25, 0x0795, 0x00e5, 0x0195];

fn adaptables_de(plantilla: usize) -> Vec<(i8, i8)> {
    ADAPTABLES[plantilla].iter().map(|a| (a.1, a.2)).collect()
}

struct Generica<'a> {
    w: usize,
    h: usize,
    plantilla: usize,
    iguales: bool,
    at: &'a [(i8, i8)],
    salta: Option<&'a Mapa>,
}

impl Generica<'_> {
    fn contextos() -> Vec<Ctx> {
        vec![0; 1 << 16]
    }

    fn leer(&self, m: &mut Mq, cx: &mut [Ctx]) -> R<Mapa> {
        let mut r = Mapa::new(self.w, self.h, 0)?;
        let t = self.plantilla;
        let ((n2, d2), (n1, d1), n0) = PLANTILLAS[t];
        // Los adaptables que se han movido se leen uno a uno.
        let movidos: Vec<(u32, i64, i64)> = ADAPTABLES[t]
            .iter()
            .zip(self.at)
            .filter(|(a, b)| (a.1, a.2) != **b)
            .map(|(a, b)| (a.0, b.0 as i64, b.1 as i64))
            .collect();
        let quita = !movidos.iter().fold(0usize, |v, a| v | 1 << a.0);
        let (k2, k1, k0) = ((1usize << n2) - 1, (1usize << n1) - 1, (1usize << n0) - 1);
        let mut igual = 0;
        for y in 0..self.h {
            if self.iguales {
                igual ^= m.bit(&mut cx[IGUAL[t]]);
                if igual == 1 {
                    if y > 0 {
                        r.px.copy_within((y - 1) * self.w..y * self.w, y * self.w);
                    }
                    continue;
                }
            }
            if m.agotado() && y % 64 == 0 && y > 0 && self.h > 1 << 16 {
                return error("datos agotados");
            }
            let (antes, actual) = r.px.split_at_mut(y * self.w);
            let fila = |k: usize| if y >= k { &antes[(y - k) * self.w..(y - k + 1) * self.w] } else { &[][..] };
            let (f2, f1) = (fila(2), fila(1));
            let pix = |f: &[u8], x: i64| f.get(x as usize).copied().unwrap_or(0) as usize;
            let mut r2 = (0..d2).fold(0, |v, x| v << 1 | pix(f2, x));
            let mut r1 = (0..d1).fold(0, |v, x| v << 1 | pix(f1, x));
            let mut r0 = 0usize;
            let rapido = movidos.is_empty() && self.salta.is_none() && y >= 2;
            let mut x = 0usize;
            if rapido {
                let d_max = d2.max(d1) as usize;
                let w_fin = self.w.saturating_sub(d_max);
                while x < w_fin {
                    r2 = (r2 << 1 | f2[x + d2 as usize] as usize) & k2;
                    r1 = (r1 << 1 | f1[x + d1 as usize] as usize) & k1;
                    let c = (r2 << n1 | r1) << n0 | r0;
                    if c == 0 {
                        // Tirada de píxeles con contexto 0: mientras f2 y f1 sigan a 0, el contexto sigue siendo 0.
                        let disp = (w_fin - x).min(64);
                        let mut ceros = 1;
                        while ceros < disp && f2[x + ceros + d2 as usize] == 0 && f1[x + ceros + d1 as usize] == 0 {
                            ceros += 1;
                        }
                        if ceros >= 2 {
                            let k = m.saltar_ceros(&mut cx[0], ceros);
                            if k > 0 {
                                // `actual` ya está inicializado a 0, y `r2 = r1 = r0 = 0`.
                                x += k;
                                continue;
                            }
                        }
                    }
                    let b = m.bit(&mut cx[c]);
                    actual[x] = b;
                    r0 = (r0 << 1 | b as usize) & k0;
                    x += 1;
                }
            }
            while x < self.w {
                r2 = (r2 << 1 | pix(f2, x as i64 + d2)) & k2;
                r1 = (r1 << 1 | pix(f1, x as i64 + d1)) & k1;
                let mut c = (r2 << n1 | r1) << n0 | r0;
                if !movidos.is_empty() {
                    c &= quita;
                    for &(b, dx, dy) in &movidos {
                        let (u, v) = (x as i64 + dx, y as i64 + dy);
                        let p = if u < 0 || u >= self.w as i64 || v < 0 || v > y as i64 {
                            0
                        } else if v == y as i64 {
                            actual[u as usize]
                        } else {
                            antes[v as usize * self.w + u as usize]
                        };
                        c |= (p as usize) << b;
                    }
                }
                let b = if self.salta.is_some_and(|s| s.px[y * self.w + x] == 1) { 0 } else { m.bit(&mut cx[c]) };
                actual[x] = b;
                r0 = (r0 << 1 | b as usize) & k0;
                x += 1;
            }
        }
        Ok(r)
    }
}

/// Un origen que cuenta los bytes que da.
struct Contado<'a>(&'a [u8], Rc<Cell<usize>>);

impl Origen for Contado<'_> {
    fn leer(&mut self, buf: &mut [u8]) -> R<usize> {
        let p = self.1.get();
        let Some((s, &v)) = buf.first_mut().zip(self.0.get(p)) else { return Ok(0) };
        *s = v;
        self.1.set(p + 1);
        Ok(1)
    }
}

/// Una región codificada como fax del grupo 4. Da también los bytes que ocupa.
fn mmr(d: &[u8], w: usize, h: usize) -> R<(Mapa, usize)> {
    let mut r = Mapa::new(w, h, 0)?;
    if w == 0 || h == 0 {
        return Ok((r, 0));
    }
    let cuenta = Rc::new(Cell::new(0));
    let p = ParametrosFax { k: -1, columnas: w, filas: h, negro_es_uno: true, alinear: false };
    let mut f = Fax::new(Contado(d, cuenta.clone()), p);
    let mut fila = Vec::new();
    for y in 0..h {
        fila.clear();
        let sigue = f.golpe(&mut fila)?;
        if !fila.is_empty() {
            for (x, s) in r.px[y * w..][..w].iter_mut().enumerate() {
                *s = fila[x / 8] >> (7 - x % 8) & 1;
            }
        }
        if !sigue {
            break;
        }
    }
    let sobran = f.terminar()?;
    Ok((r, cuenta.get().saturating_sub(sobran)))
}

// --- Refinamiento (6.3) ---

/// Píxeles de contexto en la imagen nueva y en la de referencia.
type Vecinos = &'static [(i64, i64)];
const REFINA: [(Vecinos, Vecinos); 2] = [
    (&[(0, -1), (1, -1), (-1, 0)], &[(0, -1), (1, -1), (-1, 0), (0, 0), (1, 0), (-1, 1), (0, 1), (1, 1)]),
    (&[(-1, -1), (0, -1), (1, -1), (-1, 0)], &[(0, -1), (-1, 0), (0, 0), (1, 0), (0, 1), (1, 1)]),
];

struct Refinada<'a> {
    w: usize,
    h: usize,
    plantilla: usize,
    referencia: &'a Mapa,
    dx: i64,
    dy: i64,
    iguales: bool,
    at: &'a [(i8, i8)],
}

impl Refinada<'_> {
    fn contextos() -> Vec<Ctx> {
        vec![0; 1 << 13]
    }

    fn leer(&self, m: &mut Mq, cx: &mut [Ctx]) -> R<Mapa> {
        let mut r = Mapa::new(self.w, self.h, 0)?;
        let (nueva, vieja) = REFINA[self.plantilla];
        let par = |a: &(i8, i8)| (a.0 as i64, a.1 as i64);
        let extra = if self.plantilla == 0 { self.at.first().zip(self.at.get(1)).map(|(a, b)| (par(a), par(b))) } else { None };
        // El contexto con solo el píxel central de la referencia encendido.
        let centro = 1usize << (if self.plantilla == 0 { 5 } else { 3 });
        let mut igual = 0;
        for y in 0..self.h as i64 {
            if self.iguales {
                igual ^= m.bit(&mut cx[centro]);
            }
            for x in 0..self.w as i64 {
                let (u, v) = (x - self.dx, y - self.dy);
                let ref_en = |a: i64, b: i64| self.referencia.en(u + a, v + b);
                if igual == 1 {
                    let p = ref_en(0, 0);
                    if (-1..=1).all(|b| (-1..=1).all(|a| ref_en(a, b) == p)) {
                        r.px[y as usize * self.w + x as usize] = p;
                        continue;
                    }
                }
                let mut c = nueva.iter().fold(0, |c, &(a, b)| c << 1 | r.en(x + a, y + b) as usize);
                if let Some((a, _)) = extra {
                    c = c << 1 | r.en(x + a.0, y + a.1) as usize;
                }
                c = vieja.iter().fold(c, |c, &(a, b)| c << 1 | ref_en(a, b) as usize);
                if let Some((_, b)) = extra {
                    c = c << 1 | ref_en(b.0, b.1) as usize;
                }
                r.px[y as usize * self.w + x as usize] = m.bit(&mut cx[c]);
            }
        }
        Ok(r)
    }
}

// --- Regiones de texto (6.4) ---

struct EnterosTexto {
    dt: Entero,
    fs: Entero,
    ds: Entero,
    it: Entero,
    ri: Entero,
    rdw: Entero,
    rdh: Entero,
    rdx: Entero,
    rdy: Entero,
    id: Vec<Ctx>,
}

impl EnterosTexto {
    fn new(bits: u32) -> EnterosTexto {
        let e = Entero::new;
        EnterosTexto {
            dt: e(),
            fs: e(),
            ds: e(),
            it: e(),
            ri: e(),
            rdw: e(),
            rdh: e(),
            rdx: e(),
            rdy: e(),
            id: vec![0; 2 << bits],
        }
    }
}

struct TablasTexto {
    fs: Rc<Tabla>,
    ds: Rc<Tabla>,
    dt: Rc<Tabla>,
    rdw: Rc<Tabla>,
    rdh: Rc<Tabla>,
    rdx: Rc<Tabla>,
    rdy: Rc<Tabla>,
    rsize: Rc<Tabla>,
    /// Código de cada símbolo.
    id: Tabla,
}

struct Texto<'a> {
    w: usize,
    h: usize,
    n: usize,
    log_bandas: u32,
    esquina: u32,
    traspuesta: bool,
    op: u8,
    fondo: u8,
    ds: i32,
    refina: bool,
    rplantilla: usize,
    rat: &'a [(i8, i8)],
}

/// De dónde salen los números de una región de texto.
enum Fuente<'a, 'b, 'd> {
    Mq(&'a mut Mq<'d>, &'a mut EnterosTexto, u32),
    Huffman(&'a mut Lee<'d>, &'b TablasTexto),
}

fn exigir(v: Option<i32>) -> R<i32> {
    v.map_or_else(|| error("valor fuera de banda donde no puede"), Ok)
}

impl Texto<'_> {
    fn leer(&self, f: &mut Fuente, simbolos: &[Rc<Mapa>], rcx: &mut [Ctx], trabajo: &mut Trabajo) -> R<Mapa> {
        let mut r = Mapa::new(self.w, self.h, self.fondo)?;
        let bandas = 1i32 << self.log_bandas;
        macro_rules! numero {
            ($k:ident) => {
                match f {
                    Fuente::Mq(m, e, _) => e.$k.leer(m),
                    Fuente::Huffman(l, t) => t.$k.leer(l)?,
                }
            };
        }
        let mut banda = exigir(numero!(dt))?.wrapping_mul(bandas).wrapping_neg();
        let (mut primero, mut puestos) = (0i32, 0);
        while puestos < self.n {
            banda = banda.wrapping_add(exigir(numero!(dt))?.wrapping_mul(bandas));
            primero = primero.wrapping_add(exigir(numero!(fs))?);
            let mut s = primero;
            let mut nuevo = true;
            loop {
                if !nuevo {
                    let Some(d) = numero!(ds) else { break };
                    s = s.wrapping_add(d).wrapping_add(self.ds);
                }
                nuevo = false;
                if puestos >= self.n {
                    break;
                }
                let t = match f {
                    _ if bandas == 1 => 0,
                    Fuente::Mq(m, e, _) => exigir(e.it.leer(m))?,
                    Fuente::Huffman(l, _) => l.bits(self.log_bandas)? as i32,
                };
                let t = banda.wrapping_add(t) as i64;
                let id = match f {
                    Fuente::Mq(m, e, bits) => leer_id(&mut e.id, *bits, m),
                    Fuente::Huffman(l, t) => exigir(t.id.leer(l)?)? as usize,
                };
                let Some(sim) = simbolos.get(id) else { return error("símbolo que no existe") };
                let refinar = self.refina
                    && match f {
                        Fuente::Mq(m, e, _) => exigir(e.ri.leer(m))? != 0,
                        Fuente::Huffman(l, _) => l.bits(1)? != 0,
                    };
                let mut sim = sim.clone();
                if refinar {
                    let (dw, dh) = (exigir(numero!(rdw))?, exigir(numero!(rdh))?);
                    let (dx, dy) = (exigir(numero!(rdx))?, exigir(numero!(rdy))?);
                    let lado = |a: usize, d: i32| usize::try_from(a as i64 + d as i64).or_else(|_| error("tamaño negativo"));
                    let q = Refinada {
                        w: lado(sim.w, dw)?,
                        h: lado(sim.h, dh)?,
                        plantilla: self.rplantilla,
                        referencia: &sim.clone(),
                        dx: (dw >> 1) as i64 + dx as i64,
                        dy: (dh >> 1) as i64 + dy as i64,
                        iguales: false,
                        at: self.rat,
                    };
                    trabajo.gastar(q.w, q.h)?;
                    sim = Rc::new(match f {
                        Fuente::Mq(m, _, _) => q.leer(m, rcx)?,
                        Fuente::Huffman(l, t) => {
                            let n = exigir(t.rsize.leer(l)?)?;
                            l.alinear();
                            q.leer(&mut Mq::new(l.tomar(n.max(0) as usize)?), rcx)?
                        }
                    });
                }
                let (w, h) = (sim.w as i64, sim.h as i64);
                let (abajo, derecha) = (matches!(self.esquina, 0 | 2), matches!(self.esquina, 2 | 3));
                // Lo que avanza la línea de texto, antes o después de poner el símbolo.
                let (avance, antes) = if self.traspuesta { (h - 1, abajo) } else { (w - 1, derecha) };
                if antes {
                    s = s.wrapping_add(avance as i32);
                }
                let (x, y) = if self.traspuesta { (t, s as i64) } else { (s as i64, t) };
                let x = if derecha { x - w + 1 } else { x };
                let y = if abajo { y - h + 1 } else { y };
                trabajo.gastar(sim.w, sim.h)?;
                r.poner(&sim, x, y, self.op);
                if !antes {
                    s = s.wrapping_add(avance as i32);
                }
                puestos += 1;
            }
            if matches!(f, Fuente::Mq(m, ..) if m.agotado()) {
                trabajo.gastar(1 << 10, 1 << 10)?;
            }
        }
        Ok(r)
    }
}

/// Lo que queda por gastar antes de rendirse.
struct Trabajo(u64);

impl Trabajo {
    fn gastar(&mut self, w: usize, h: usize) -> R<()> {
        self.0 = match self.0.checked_sub((w as u64).saturating_mul(h as u64) + 16) {
            Some(v) => v,
            None => return error("demasiado trabajo"),
        };
        Ok(())
    }
}

// --- Segmentos (7) ---

/// Un diccionario de símbolos ya leído, y los contextos que deja a otros.
#[derive(Default)]
struct Diccionario {
    simbolos: Vec<Rc<Mapa>>,
    contextos: Option<(Vec<Ctx>, Vec<Ctx>)>,
}

enum Hecho {
    Simbolos(Diccionario),
    Patrones(Vec<Mapa>),
    Region(Mapa),
    Tabla(Rc<Tabla>),
}

struct Region {
    w: usize,
    h: usize,
    x: i64,
    y: i64,
    op: u8,
}

struct Cabecera {
    numero: u32,
    tipo: u8,
    refs: Vec<u32>,
    largo: u32,
}

struct Lector {
    hechos: HashMap<u32, Hecho>,
    pagina: Option<Mapa>,
    /// Alto que aún no se sabe: crece con las bandas. Con qué píxel.
    crece: Option<u8>,
    trabajo: Trabajo,
    /// Entradas de símbolos retenidas en total entre todos los diccionarios de la página.
    total_simbolos: usize,
}

fn leer_region(l: &mut Lee) -> R<Region> {
    let (w, h, x, y) = (l.u32()? as usize, l.u32()? as usize, l.u32()? as i32 as i64, l.u32()? as i32 as i64);
    Ok(Region { w, h, x, y, op: l.u8()? & 7 })
}

fn leer_at(l: &mut Lee, n: usize) -> R<Vec<(i8, i8)>> {
    (0..n).map(|_| Ok((l.u8()? as i8, l.u8()? as i8))).collect()
}

fn cabecera(l: &mut Lee) -> R<Cabecera> {
    let numero = l.u32()?;
    let f = l.u8()?;
    let c = l.u8()? as usize;
    let n = if c >> 5 == 7 {
        l.p -= 1;
        let n = (l.u32()? & 0x1fff_ffff) as usize;
        l.tomar((n + 1).div_ceil(8))?;
        n
    } else {
        c >> 5
    };
    if n > l.d.len() {
        return error("segmento con demasiadas referencias");
    }
    let refs = (0..n)
        .map(|_| match numero {
            0..=256 => l.u8().map(u32::from),
            257..=65536 => l.u16(),
            _ => l.u32(),
        })
        .collect::<R<_>>()?;
    if f & 0x40 != 0 {
        l.u32()?;
    } else {
        l.u8()?;
    }
    Ok(Cabecera { numero, tipo: f & 63, refs, largo: l.u32()? })
}

impl Lector {
    fn segmentos(&mut self, d: &[u8]) -> R<()> {
        let mut l = Lee::new(d);
        let mut al_azar = false;
        if d.starts_with(b"\x97JB2\r\n\x1a\n") {
            // Un fichero entero, con su cabecera.
            l.p = 8;
            let f = l.u8()?;
            al_azar = f & 1 == 0;
            if f & 2 == 0 {
                l.u32()?;
            }
        }
        let mut cabeceras = Vec::new();
        if al_azar {
            // Primero todas las cabeceras y luego todos los datos.
            loop {
                let c = cabecera(&mut l)?;
                let fin = c.tipo == 51;
                cabeceras.push(c);
                if fin {
                    break;
                }
            }
        }
        let mut cabeceras = cabeceras.into_iter();
        while l.p < d.len() {
            let c = match cabeceras.next() {
                Some(c) => c,
                None if al_azar => break,
                None => match cabecera(&mut l) {
                    Ok(c) => c,
                    // Restos tras el último segmento.
                    Err(_) => break,
                },
            };
            let resto = l.resto();
            let datos = if c.largo == u32::MAX {
                // Solo una región genérica inmediata puede no saber lo que mide: se busca su final.
                let marca = if resto.get(17).is_some_and(|f| f & 1 != 0) { [0, 0] } else { [0xff, 0xac] };
                let Some(i) = resto.get(18..).and_then(|r| r.windows(2).position(|w| w == marca)) else {
                    return error("región sin final");
                };
                &resto[..(18 + i + 6).min(resto.len())]
            } else {
                &resto[..(c.largo as usize).min(resto.len())]
            };
            l.p += datos.len();
            if c.tipo == 51 {
                break;
            }
            self.segmento(&c, datos)?;
        }
        Ok(())
    }

    fn poner(&mut self, g: &Region, m: Mapa) -> R<()> {
        let Some(p) = &mut self.pagina else { return error("región sin página") };
        if let Some(v) = self.crece {
            let h = (g.y + m.h as i64).max(0) as usize;
            if h > p.h {
                if p.w as u64 * h as u64 > TOPE_AREA {
                    return error("página demasiado grande");
                }
                p.px.resize(p.w * h, v);
                p.h = h;
            }
        }
        self.trabajo.gastar(m.w, m.h)?;
        p.poner(&m, g.x, g.y, g.op);
        Ok(())
    }

    fn segmento(&mut self, c: &Cabecera, d: &[u8]) -> R<()> {
        let mut l = Lee::new(d);
        // Las regiones inmediatas se pintan; las intermedias se guardan para refinarlas.
        let inmediata = matches!(c.tipo, 6 | 7 | 22 | 23 | 38 | 39 | 42 | 43);
        let hecho = match c.tipo {
            0 => Hecho::Simbolos(self.simbolos(c, &mut l)?),
            4 | 6 | 7 | 20 | 22 | 23 | 36 | 38 | 39 | 40 | 42 | 43 => {
                let mut g = leer_region(&mut l)?;
                if c.largo == u32::MAX && d.len() >= 4 {
                    // Al final va el alto de verdad.
                    g.h = g.h.min(Lee::new(&d[d.len() - 4..]).u32()? as usize);
                }
                self.trabajo.gastar(g.w, g.h)?;
                let m = match c.tipo {
                    4..=7 => self.texto(c, &g, &mut l)?,
                    20..=23 => self.medios_tonos(c, &g, &mut l)?,
                    36..=39 => generica(&g, &mut l)?,
                    _ => self.refinada(c, &g, &mut l)?,
                };
                if inmediata {
                    return self.poner(&g, m);
                }
                Hecho::Region(m)
            }
            16 => Hecho::Patrones(patrones(&mut l)?),
            48 => {
                let (w, h) = (l.u32()? as usize, l.u32()?);
                l.tomar(8)?;
                let f = l.u8()?;
                let v = f >> 2 & 1;
                self.crece = (h == u32::MAX).then_some(v);
                self.pagina = Some(Mapa::new(w, if h == u32::MAX { 0 } else { h as usize }, v)?);
                return Ok(());
            }
            53 => Hecho::Tabla(Rc::new(Tabla::propia(d)?)),
            _ => return Ok(()),
        };
        self.hechos.insert(c.numero, hecho);
        Ok(())
    }

    fn entrada(&self, c: &Cabecera) -> R<EntradasSeg> {
        let (mut s, mut t) = (vec![], vec![]);
        for r in &c.refs {
            match self.hechos.get(r) {
                Some(Hecho::Simbolos(d)) => {
                    if s.len().saturating_add(d.simbolos.len()) > TOPE_SIMBOLOS {
                        return error("demasiados símbolos heredados");
                    }
                    s.extend(d.simbolos.iter().cloned());
                }
                Some(Hecho::Tabla(x)) => t.push(x.clone()),
                _ => {}
            }
        }
        Ok((s, t))
    }

    /// Diccionario de símbolos (6.5 y 7.4.2).
    fn simbolos(&mut self, c: &Cabecera, l: &mut Lee) -> R<Diccionario> {
        let f = l.u16()?;
        let (huffman, agrega) = (f & 1 != 0, f & 2 != 0);
        let (plantilla, rplantilla) = ((f >> 10 & 3) as usize, (f >> 12 & 1) as usize);
        let at = if huffman { vec![] } else { leer_at(l, ADAPTABLES[plantilla].len())? };
        let rat = if agrega && rplantilla == 0 { leer_at(l, 2)? } else { vec![] };
        let (exporta, nuevos) = (l.u32()? as usize, l.u32()? as usize);
        let (mut todos, propias) = self.entrada(c)?;
        let entran = todos.len();
        if nuevos > TOPE_SIMBOLOS
            || entran.saturating_add(nuevos) > TOPE_SIMBOLOS
            || exporta > entran.saturating_add(nuevos)
            || exporta > TOPE_SIMBOLOS
            || self.total_simbolos.saturating_add(exporta) > TOPE_SIMBOLOS_TOTAL
        {
            return error("diccionario con demasiados símbolos");
        }
        let mut propias = Propias(propias.iter());
        let tdh = propias.una(if huffman { f >> 2 & 3 } else { 0 }, &[4, 5])?;
        let tdw = propias.una(if huffman { f >> 4 & 3 } else { 0 }, &[2, 3])?;
        let tbm = propias.una(if huffman { f >> 6 & 1 } else { 0 }, &[1])?;
        let tag = propias.una(if huffman { f >> 7 & 1 } else { 0 }, &[1])?;
        let uno = Tabla::estandar(1);
        let quince = Tabla::estandar(15);

        // Contextos, nuevos o los que dejó el último diccionario referido.
        let (mut gcx, mut rcx) = (Generica::contextos(), Refinada::contextos());
        if f & 0x100 != 0 {
            let dejado = c.refs.iter().rev().find_map(|r| match self.hechos.get(r) {
                Some(Hecho::Simbolos(d)) => Some(d.contextos.as_ref()),
                _ => None,
            });
            if let Some(Some((g, r))) = dejado {
                (gcx, rcx) = (g.clone(), r.clone());
            }
        }
        let bits = bits_para(entran + nuevos).max(huffman as u32);
        let mut m = Mq::new(if huffman { &[] } else { l.resto() });
        let [mut iadh, mut iadw, mut iaex, mut iaai] = std::array::from_fn(|_| Entero::new());
        let mut et = EnterosTexto::new(bits);
        let tablas = TablasTexto {
            fs: Tabla::estandar(6),
            ds: Tabla::estandar(8),
            dt: Tabla::estandar(11),
            rdw: quince.clone(),
            rdh: quince.clone(),
            rdx: quince.clone(),
            rdy: quince.clone(),
            rsize: uno.clone(),
            id: Tabla::new(if huffman && agrega {
                (0..(entran + nuevos) as i32).map(|i| (i, bits, 0, Linea::Normal)).collect()
            } else {
                vec![]
            }),
        };

        let mut alto = 0i32;
        while todos.len() < entran + nuevos {
            let d = if huffman { tdh.leer(l)? } else { iadh.leer(&mut m) };
            alto = alto.wrapping_add(exigir(d)?);
            let Ok(h) = usize::try_from(alto) else { return error("alto negativo") };
            let (mut ancho, mut total) = (0i32, 0usize);
            let mut anchos = Vec::new();
            loop {
                let d = if huffman { tdw.leer(l)? } else { iadw.leer(&mut m) };
                let Some(d) = d else { break };
                if todos.len() + anchos.len() >= entran + nuevos {
                    return error("símbolos de más");
                }
                ancho = ancho.wrapping_add(d);
                let Ok(w) = usize::try_from(ancho) else { return error("ancho negativo") };
                self.trabajo.gastar(w, h)?;
                if huffman && !agrega {
                    anchos.push(w);
                    total += w;
                    continue;
                }
                let s = if !agrega {
                    let g = Generica { w, h, plantilla, iguales: false, at: &at, salta: None };
                    g.leer(&mut m, &mut gcx)?
                } else {
                    let n = exigir(if huffman { tag.leer(l)? } else { iaai.leer(&mut m) })?;
                    if n == 1 {
                        // Un solo símbolo refinado.
                        let (id, dx, dy) = if huffman {
                            (l.bits(bits)? as usize, exigir(quince.leer(l)?)?, exigir(quince.leer(l)?)?)
                        } else {
                            let id = leer_id(&mut et.id, bits, &mut m);
                            (id, exigir(et.rdx.leer(&mut m))?, exigir(et.rdy.leer(&mut m))?)
                        };
                        let Some(referencia) = todos.get(id) else { return error("símbolo que no existe") };
                        let (dx, dy) = (dx as i64, dy as i64);
                        let q = Refinada { w, h, plantilla: rplantilla, referencia, dx, dy, iguales: false, at: &rat };
                        if huffman {
                            let n = exigir(uno.leer(l)?)?;
                            l.alinear();
                            q.leer(&mut Mq::new(l.tomar(n.max(0) as usize)?), &mut rcx)?
                        } else {
                            q.leer(&mut m, &mut rcx)?
                        }
                    } else {
                        let t = Texto {
                            w,
                            h,
                            n: (n.max(0) as usize).min(TOPE_SIMBOLOS),
                            log_bandas: 0,
                            esquina: 1,
                            traspuesta: false,
                            op: 0,
                            fondo: 0,
                            ds: 0,
                            refina: true,
                            rplantilla,
                            rat: &rat,
                        };
                        let mut fu =
                            if huffman { Fuente::Huffman(l, &tablas) } else { Fuente::Mq(&mut m, &mut et, bits) };
                        t.leer(&mut fu, &todos, &mut rcx, &mut self.trabajo)?
                    }
                };
                todos.push(Rc::new(s));
            }
            if huffman && !agrega {
                // Todos los de la misma altura van juntos en un mapa.
                let n = exigir(tbm.leer(l)?)?.max(0) as usize;
                l.alinear();
                let junto = if n == 0 {
                    let mut j = Mapa::new(total, h, 0)?;
                    let por = total.div_ceil(8);
                    let d = l.tomar(por * h)?;
                    for (i, p) in j.px.iter_mut().enumerate() {
                        let (x, y) = (i % total, i / total);
                        *p = d[y * por + x / 8] >> (7 - x % 8) & 1;
                    }
                    j
                } else {
                    mmr(l.tomar(n)?, total, h)?.0
                };
                let mut x = 0;
                for w in anchos {
                    todos.push(Rc::new(junto.trozo(x, w)));
                    x += w;
                }
            }
            if m.agotado() {
                self.trabajo.gastar(1 << 10, 1 << 10)?;
            }
        }

        // Cuáles se exportan, en tiradas alternas de no y sí.
        let mut simbolos = Vec::with_capacity(exporta);
        let (mut i, mut si) = (0, false);
        let mut ceros = 0;
        while i < todos.len() {
            let n = exigir(if huffman { uno.leer(l)? } else { iaex.leer(&mut m) })?;
            let n = usize::try_from(n).ok().filter(|n| *n <= todos.len() - i);
            let Some(n) = n else { return error("tirada de exportación imposible") };
            ceros = if n == 0 { ceros + 1 } else { 0 };
            if ceros > 4 {
                return error("tiradas de exportación vacías");
            }
            if si {
                if simbolos.len().saturating_add(n) > TOPE_SIMBOLOS
                    || self.total_simbolos.saturating_add(simbolos.len() + n) > TOPE_SIMBOLOS_TOTAL
                {
                    return error("demasiados símbolos exportados");
                }
                simbolos.extend_from_slice(&todos[i..i + n]);
            }
            i += n;
            si = !si;
        }
        self.total_simbolos = self.total_simbolos.saturating_add(simbolos.len());
        Ok(Diccionario { simbolos, contextos: (f & 0x200 != 0).then_some((gcx, rcx)) })
    }

    /// Región de texto (7.4.3).
    fn texto(&mut self, c: &Cabecera, g: &Region, l: &mut Lee) -> R<Mapa> {
        let f = l.u16()?;
        let huffman = f & 1 != 0;
        let refina = f & 2 != 0;
        let rplantilla = (f >> 15 & 1) as usize;
        let hf = if huffman { l.u16()? } else { 0 };
        let rat = if refina && rplantilla == 0 { leer_at(l, 2)? } else { vec![] };
        let n = l.u32()? as usize;
        let (simbolos, propias) = self.entrada(c)?;
        let t = Texto {
            w: g.w,
            h: g.h,
            n: if n > TOPE_SIMBOLOS { return error("demasiadas instancias") } else { n },
            log_bandas: f >> 2 & 3,
            esquina: f >> 4 & 3,
            traspuesta: f & 0x40 != 0,
            op: (f >> 7 & 3) as u8,
            fondo: (f >> 9 & 1) as u8,
            // Cinco bits con signo.
            ds: ((f >> 10 & 31) as i32) << 27 >> 27,
            refina,
            rplantilla,
            rat: &rat,
        };
        let mut rcx = Refinada::contextos();
        if !huffman {
            let bits = bits_para(simbolos.len());
            let mut m = Mq::new(l.resto());
            let mut e = EnterosTexto::new(bits);
            return t.leer(&mut Fuente::Mq(&mut m, &mut e, bits), &simbolos, &mut rcx, &mut self.trabajo);
        }
        let mut p = Propias(propias.iter());
        let mut tablas = TablasTexto {
            fs: p.una(hf & 3, &[6, 7])?,
            ds: p.una(hf >> 2 & 3, &[8, 9, 10])?,
            dt: p.una(hf >> 4 & 3, &[11, 12, 13])?,
            rdw: p.una(hf >> 6 & 3, &[14, 15])?,
            rdh: p.una(hf >> 8 & 3, &[14, 15])?,
            rdx: p.una(hf >> 10 & 3, &[14, 15])?,
            rdy: p.una(hf >> 12 & 3, &[14, 15])?,
            rsize: p.una(hf >> 14 & 1, &[1])?,
            id: Tabla::new(vec![]),
        };
        tablas.id = codigos_de_simbolo(l, simbolos.len())?;
        t.leer(&mut Fuente::Huffman(l, &tablas), &simbolos, &mut rcx, &mut self.trabajo)
    }

    /// Región de medios tonos (6.6 y 7.4.5).
    fn medios_tonos(&mut self, c: &Cabecera, g: &Region, l: &mut Lee) -> R<Mapa> {
        let f = l.u8()?;
        let plantilla = (f >> 1 & 3) as usize;
        let (gw, gh) = (l.u32()? as usize, l.u32()? as usize);
        let (gx, gy) = (l.u32()? as i32 as i64, l.u32()? as i32 as i64);
        let (rx, ry) = (l.u16()? as i64, l.u16()? as i64);
        let Some(pats) = c.refs.iter().find_map(|r| match self.hechos.get(r) {
            Some(Hecho::Patrones(p)) if !p.is_empty() => Some(p),
            _ => None,
        }) else {
            return error("medios tonos sin patrones");
        };
        let (pw, ph) = (pats[0].w, pats[0].h);
        let donde = |i: usize| {
            let (n, m) = ((i % gw) as i64, (i / gw) as i64);
            (
                gx.wrapping_add(m.wrapping_mul(ry)).wrapping_add(n.wrapping_mul(rx)) >> 8,
                gy.wrapping_add(m.wrapping_mul(rx)).wrapping_sub(n.wrapping_mul(ry)) >> 8,
            )
        };
        let mut r = Mapa::new(g.w, g.h, f >> 7)?;
        let mut valores = {
            let v = Mapa::new(gw, gh, 0)?;
            vec![0u32; v.px.len()]
        };
        let mut salta = None;
        if f & 8 != 0 {
            let mut s = Mapa::new(gw, gh, 0)?;
            for (i, s) in s.px.iter_mut().enumerate() {
                let (x, y) = donde(i);
                *s = (x + pw as i64 <= 0 || x >= g.w as i64 || y + ph as i64 <= 0 || y >= g.h as i64) as u8;
            }
            salta = Some(s);
        }
        // Los planos de bits van del más alto al más bajo, en código Gray.
        let at = [(if plantilla <= 1 { 3 } else { 2 }, -1), (-3, -1), (2, -2), (-2, -2)];
        let mut m = Mq::new(l.resto());
        let mut cx = Generica::contextos();
        let mut anterior: Option<Mapa> = None;
        for _ in 0..bits_para(pats.len()) {
            self.trabajo.gastar(gw, gh)?;
            let mut p = if f & 1 != 0 {
                let (p, n) = mmr(l.resto(), gw, gh)?;
                l.p += n;
                p
            } else {
                let q = Generica { w: gw, h: gh, plantilla, iguales: false, at: &at, salta: salta.as_ref() };
                q.leer(&mut m, &mut cx)?
            };
            if let Some(a) = &anterior {
                p.px.iter_mut().zip(&a.px).for_each(|(p, a)| *p ^= a);
            }
            valores.iter_mut().zip(&p.px).for_each(|(v, &p)| *v = *v << 1 | p as u32);
            anterior = Some(p);
        }
        self.trabajo.gastar(valores.len(), pw * ph)?;
        for (i, &v) in valores.iter().enumerate() {
            let (x, y) = donde(i);
            r.poner(&pats[(v as usize).min(pats.len() - 1)], x, y, f >> 4 & 7);
        }
        Ok(r)
    }

    /// Región de refinamiento (7.4.7): de otra región, o de lo que ya hay en la página.
    fn refinada(&mut self, c: &Cabecera, g: &Region, l: &mut Lee) -> R<Mapa> {
        let f = l.u8()?;
        let plantilla = (f & 1) as usize;
        let at = if plantilla == 0 { leer_at(l, 2)? } else { vec![] };
        let otra = c.refs.iter().find_map(|r| match self.hechos.get(r) {
            Some(Hecho::Region(m)) => Some(m),
            _ => None,
        });
        let propia;
        let referencia = match (otra, &self.pagina) {
            (Some(m), _) => m,
            (None, Some(p)) => {
                let mut m = Mapa::new(g.w, g.h, 0)?;
                m.poner(p, -g.x, -g.y, 4);
                propia = m;
                &propia
            }
            _ => return error("refinamiento sin referencia"),
        };
        let q = Refinada { w: g.w, h: g.h, plantilla, referencia, dx: 0, dy: 0, iguales: f & 2 != 0, at: &at };
        q.leer(&mut Mq::new(l.resto()), &mut Refinada::contextos())
    }
}

/// Región genérica (7.4.6).
fn generica(g: &Region, l: &mut Lee) -> R<Mapa> {
    let f = l.u8()?;
    if f & 1 != 0 {
        return Ok(mmr(l.resto(), g.w, g.h)?.0);
    }
    let plantilla = (f >> 1 & 3) as usize;
    let at = leer_at(l, ADAPTABLES[plantilla].len())?;
    let q = Generica { w: g.w, h: g.h, plantilla, iguales: f & 8 != 0, at: &at, salta: None };
    q.leer(&mut Mq::new(l.resto()), &mut Generica::contextos())
}

/// Diccionario de patrones (6.7 y 7.4.4): todos van en fila en un mapa.
fn patrones(l: &mut Lee) -> R<Vec<Mapa>> {
    let f = l.u8()?;
    let (w, h) = (l.u8()? as usize, l.u8()? as usize);
    let n = l.u32()? as usize + 1;
    if w == 0 || h == 0 || n > TOPE_SIMBOLOS {
        return error("diccionario de patrones imposible");
    }
    let junto = if f & 1 != 0 {
        mmr(l.resto(), n * w, h)?.0
    } else {
        let plantilla = (f >> 1 & 3) as usize;
        let mut at = adaptables_de(plantilla);
        at[0] = ((w as u8).wrapping_neg() as i8, 0);
        let q = Generica { w: n * w, h, plantilla, iguales: false, at: &at, salta: None };
        q.leer(&mut Mq::new(l.resto()), &mut Generica::contextos())?
    };
    Ok((0..n).map(|i| junto.trozo(i * w, w)).collect())
}

/// Los códigos de Huffman de cada símbolo (7.4.3.1.7): sus longitudes van a su vez en Huffman.
fn codigos_de_simbolo(l: &mut Lee, n: usize) -> R<Tabla> {
    let mut v = Vec::with_capacity(35);
    for i in 0..35 {
        v.push((i, l.bits(4)?, 0, Linea::Normal));
    }
    let t = Tabla::new(v);
    let mut largos: Vec<u32> = Vec::new();
    while largos.len() < n {
        let c = exigir(t.leer(l)?)? as u32;
        let (v, veces) = match c {
            0..=31 => (c, 1),
            32 => match largos.last() {
                Some(&v) => (v, l.bits(2)? + 3),
                None => return error("longitud repetida sin anterior"),
            },
            33 => (0, l.bits(3)? + 3),
            _ => (0, l.bits(7)? + 11),
        };
        largos.extend(std::iter::repeat_n(v, veces as usize));
    }
    l.alinear();
    Ok(Tabla::new(largos[..n].iter().enumerate().map(|(i, &b)| (i as i32, b, 0, Linea::Normal)).collect()))
}

/// Decodifica la página: filas de 1 bit, con el 0 negro como quiere PDF.
fn decodificar(globales: &[u8], d: &[u8]) -> R<Vec<u8>> {
    let mut l = Lector {
        hechos: HashMap::new(),
        pagina: None,
        crece: None,
        trabajo: Trabajo(TOPE_TRABAJO),
        total_simbolos: 0,
    };
    l.segmentos(globales)?;
    // Con un segmento roto se queda lo que haya salido bien.
    let r = l.segmentos(d);
    let p = match (l.pagina, r) {
        (Some(p), _) => p,
        (None, Err(e)) => return Err(e),
        (None, Ok(())) => return error("no hay página"),
    };
    let mut sal = Vec::with_capacity(p.w.div_ceil(8) * p.h);
    for f in p.px.chunks_exact(p.w.max(1)) {
        // Los de relleno del final de la fila, blancos.
        let (grupos, resto) = f.as_chunks::<8>();
        sal.extend(grupos.iter().map(|b| {
            !((b[0] << 7) | (b[1] << 6) | (b[2] << 5) | (b[3] << 4) | (b[4] << 3) | (b[5] << 2) | (b[6] << 1) | b[7])
        }));
        if !resto.is_empty() {
            sal.push(!resto.iter().enumerate().fold(0u8, |v, (i, &p)| v | p << (7 - i)));
        }
    }
    Ok(sal)
}

pub struct Jbig2<O: Origen> {
    origen: Option<O>,
    globales: Vec<u8>,
    sal: Vec<u8>,
    pos: usize,
}

impl<O: Origen> Jbig2<O> {
    /// `globales`: los segmentos de `/JBIG2Globals`, o vacío.
    pub fn new(origen: O, globales: Vec<u8>) -> Self {
        Jbig2 { origen: Some(origen), globales, sal: vec![], pos: 0 }
    }
}

impl<O: Origen> Origen for Jbig2<O> {
    fn leer(&mut self, buf: &mut [u8]) -> R<usize> {
        if let Some(mut o) = self.origen.take() {
            self.sal = decodificar(&self.globales, &leer_todo(&mut o, TOPE_DATOS)?)?;
        }
        let r = &self.sal[self.pos..];
        let n = r.len().min(buf.len());
        buf[..n].copy_from_slice(&r[..n]);
        self.pos += n;
        Ok(n)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn las_tablas_estandar_son_completas() {
        for n in 1..=15 {
            let t = Tabla::estandar(n);
            let s: u64 = (1..=32).map(|l| (t.cantidad[l] as u64) << (32 - l)).sum();
            assert_eq!(s, 1 << 32, "B.{n}");
        }
    }

    #[test]
    fn huffman_tabla_grande_es_canonica_y_rapida() {
        // 2^18 símbolos con códigos de 18 bits: con búsqueda lineal serían miles de millones de iteraciones.
        const N: usize = 1 << 18;
        const BITS: u32 = 18;
        const MUESTRAS: usize = 4096;
        let tabla = Tabla::new((0..N as i32).map(|i| (i, BITS, 0, Linea::Normal)).collect());
        let mut esperados = Vec::with_capacity(MUESTRAS);
        let mut bytes = Vec::with_capacity((MUESTRAS * BITS as usize).div_ceil(8));
        let (mut acum, mut usados) = (0u64, 0u32);
        let mut x = 0x1234_5678u32;
        for k in 0..MUESTRAS {
            let id = match k {
                0 => 0,
                1 => (N - 1) as i32,
                _ => {
                    x = x.wrapping_mul(1664525).wrapping_add(1013904223);
                    (x & (N as u32 - 1)) as i32
                }
            };
            esperados.push(id);
            acum = (acum << BITS) | (id as u64);
            usados += BITS;
            while usados >= 8 {
                usados -= 8;
                bytes.push((acum >> usados) as u8);
            }
        }
        if usados > 0 {
            bytes.push((acum << (8 - usados)) as u8);
        }
        let mut l = Lee::new(&bytes);
        for esperado in esperados {
            assert_eq!(tabla.leer(&mut l).ok().flatten(), Some(esperado));
        }
    }

    #[test]
    fn huffman_canonico_rangos_y_limites() {
        // Mezcla de longitudes (con un hueco de longitud 0 que debe ignorarse), rango bajo, OOB y código de 32 bits.
        let t = Tabla::new(vec![
            (10, 1, 2, Linea::Normal),    // código 0 + 2 bits -> 10..=13
            (99, 0, 0, Linea::Normal),    // sin código (PREFLEN = 0)
            (-1, 2, 3, Linea::Baja),      // código 10 + 3 bits -> -1 - e
            (0, 3, 0, Linea::Oob),        // código 110 -> None
            (1000, 32, 0, Linea::Normal), // código 1110...0 (0xe000_0000) -> 1000
        ]);
        // Secuencia de bits: 0_11 (13) | 10_101 (-6) | 110 (Oob) | 0xe000_0000 (1000).
        let bits_todos: &[(u64, u32)] = &[(0b011, 3), (0b10101, 5), (0b110, 3), (0xe000_0000, 32)];
        let mut bytes = Vec::new();
        let (mut acum, mut usados) = (0u64, 0u32);
        for &(val, n) in bits_todos {
            for i in (0..n).rev() {
                acum = (acum << 1) | ((val >> i) & 1);
                usados += 1;
                if usados == 8 {
                    bytes.push(acum as u8);
                    acum = 0;
                    usados = 0;
                }
            }
        }
        if usados > 0 {
            bytes.push((acum << (8 - usados)) as u8);
        }
        let mut l = Lee::new(&bytes);
        assert_eq!(t.leer(&mut l).ok(), Some(Some(13)));
        assert_eq!(t.leer(&mut l).ok(), Some(Some(-6)));
        assert_eq!(t.leer(&mut l).ok(), Some(None));
        assert_eq!(t.leer(&mut l).ok(), Some(Some(1000)));

        // Tabla vacía devuelve error limpio.
        let vacia = Tabla::new(vec![]);
        let mut l_vacia = Lee::new(&[0u8; 8]);
        assert!(vacia.leer(&mut l_vacia).is_err());
    }

    #[test]
    fn basura_no_rompe() {
        let mut x = 12345u32;
        for n in 0..400 {
            // Una página y un segmento de cada tipo con datos al azar.
            let mut d = vec![0, 0, 0, 0, 48, 0, 1, 0, 0, 0, 19, 0, 0, 0, 32, 0, 0, 0, 32, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
            for (i, t) in [0u8, 6, 16, 22, 38, 42, 53].into_iter().enumerate() {
                d.extend([0, 0, 0, i as u8 + 1, t, if i > 0 { 0x20 } else { 0 }]);
                d.extend((i > 0).then_some(i as u8));
                d.extend([1, 0, 0, 0, 60, 0, 0, 0, 20, 0, 0, 0, 20]);
                d.extend((0..52).map(|_| {
                    x = x.wrapping_mul(1664525).wrapping_add(1013904223);
                    if n % 2 == 0 && x >> 30 != 0 { 0 } else { (x >> 24) as u8 }
                }));
            }
            let _ = decodificar(&[], &d);
        }
    }
}
