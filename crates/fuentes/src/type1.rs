//! Fuentes Type 1: la parte en claro, la cifrada con `eexec` y sus charstrings.

use std::collections::HashMap;

use crate::Contorno;
use crate::nombres::Codificacion;
use crate::type2::{EntornoT1, type1};

/// Subrutinas como mucho: un índice disparatado no reserva memoria.
const TOPE_SUBS: usize = 1 << 16;

pub struct Type1 {
    subs: Vec<Vec<u8>>,
    glifos: Vec<Vec<u8>>,
    nombres: HashMap<String, u32>,
    codigos: HashMap<u8, String>,
    matriz: [f64; 6],
}

/// Quita las cabeceras de segmento de un `.pfb`.
fn sin_pfb(d: &[u8]) -> Vec<u8> {
    let mut v = Vec::with_capacity(d.len());
    let mut r = d;
    while let [0x80, 1 | 2, a, b, c, e, q @ ..] = r {
        let n = (u32::from_le_bytes([*a, *b, *c, *e]) as usize).min(q.len());
        v.extend_from_slice(&q[..n]);
        r = &q[n..];
    }
    v
}

fn descifrar(d: impl Iterator<Item = u8>, mut r: u16, salta: usize) -> Vec<u8> {
    let f = |c: u8| {
        let p = c ^ (r >> 8) as u8;
        r = (c as u16).wrapping_add(r).wrapping_mul(52845).wrapping_add(22719);
        p
    };
    d.map(f).skip(salta).collect()
}

fn buscar(d: &[u8], q: &[u8]) -> Option<usize> {
    d.windows(q.len()).position(|w| w == q)
}

fn blanco(c: u8) -> bool {
    matches!(c, b' ' | b'\n' | b'\r' | b'\t' | 0 | 12)
}

/// Palabras de PostScript, lo justo: separa por blancos y por delimitadores.
struct Palabras<'a> {
    d: &'a [u8],
    i: usize,
}

impl<'a> Iterator for Palabras<'a> {
    type Item = &'a [u8];
    fn next(&mut self) -> Option<&'a [u8]> {
        loop {
            while blanco(*self.d.get(self.i)?) {
                self.i += 1;
            }
            if self.d[self.i] != b'%' {
                break;
            }
            while !matches!(*self.d.get(self.i)?, b'\n' | b'\r') {
                self.i += 1;
            }
        }
        let ini = self.i;
        let corta = |c: u8| blanco(c) || matches!(c, b'/' | b'[' | b']' | b'{' | b'}' | b'(' | b')' | b'%');
        self.i += 1;
        if self.d[ini] == b'/' || !corta(self.d[ini]) {
            while self.i < self.d.len() && !corta(self.d[self.i]) {
                self.i += 1;
            }
        }
        Some(&self.d[ini..self.i])
    }
}

fn numero(p: &[u8]) -> Option<f64> {
    std::str::from_utf8(p).ok()?.parse().ok()
}

fn entero(p: &[u8]) -> Option<usize> {
    let s = std::str::from_utf8(p).ok()?;
    match s.split_once('#') {
        Some((b, n)) => usize::from_str_radix(n, b.parse().ok().filter(|b| (2..=36).contains(b))?).ok(),
        None => s.parse().ok(),
    }
}

impl Type1 {
    pub fn abrir(d: &[u8]) -> Option<Type1> {
        let propio;
        let d = if d.first() == Some(&0x80) {
            propio = sin_pfb(d);
            &propio
        } else {
            d
        };
        let fin = buscar(d, b"eexec").map(|i| i + 5);
        let claro = &d[..fin.unwrap_or(d.len())];
        let privado = match fin {
            Some(mut i) => {
                while i < d.len() && blanco(d[i]) {
                    i += 1;
                }
                let c = &d[i..];
                // En hexadecimal si los cuatro primeros lo son.
                if c.len() > 4 && c[..4].iter().all(u8::is_ascii_hexdigit) {
                    let h: Vec<u8> = c.iter().filter_map(|c| (*c as char).to_digit(16)).map(|v| v as u8).collect();
                    descifrar(h.as_chunks::<2>().0.iter().map(|p| p[0] << 4 | p[1]), 55665, 4)
                } else {
                    descifrar(c.iter().copied(), 55665, 4)
                }
            }
            None => d.to_vec(),
        };
        let mut f = Type1 {
            subs: vec![],
            glifos: vec![],
            nombres: HashMap::new(),
            codigos: HashMap::new(),
            matriz: [0.001, 0.0, 0.0, 0.001, 0.0, 0.0],
        };
        f.leer_claro(claro);
        f.leer_privado(&privado);
        (!f.glifos.is_empty()).then_some(f)
    }

    fn leer_claro(&mut self, d: &[u8]) {
        if let Some(i) = buscar(d, b"/FontMatrix") {
            let n: Vec<f64> = Palabras { d, i: i + 11 }.skip(1).map_while(numero).take(6).collect();
            if let Ok(m) = <[f64; 6]>::try_from(n)
                && m[0] * m[3] - m[1] * m[2] != 0.0
            {
                self.matriz = m;
            }
        }
        let Some(i) = buscar(d, b"/Encoding") else { return };
        let mut p = Palabras { d, i: i + 9 };
        let Some(primera) = p.next() else { return };
        if primera == b"StandardEncoding" {
            let e = Codificacion::Estandar;
            self.codigos = (0..=255).filter_map(|c| Some((c, e.nombre(c)?.to_string()))).collect();
            return;
        }
        // dup CÓDIGO /nombre put
        let mut anterior: &[u8] = b"";
        for w in p {
            if let Some(n) = w.strip_prefix(b"/")
                && let Some(c) = entero(anterior).and_then(|c| u8::try_from(c).ok())
            {
                self.codigos.insert(c, String::from_utf8_lossy(n).into_owned());
            } else if w == b"def" || w == b"readonly" {
                break;
            }
            anterior = w;
        }
    }

    fn leer_privado(&mut self, d: &[u8]) {
        let salta = buscar(d, b"/lenIV").and_then(|i| Palabras { d, i: i + 6 }.next().and_then(numero)).unwrap_or(4.0);
        let abrir = |v: &[u8]| {
            // lenIV negativo: sin cifrar.
            if salta < 0.0 { v.to_vec() } else { descifrar(v.iter().copied(), 4330, salta as usize) }
        };
        let cs = buscar(d, b"/CharStrings").unwrap_or(d.len());
        // Tras `N RD ` vienen N bytes.
        let datos = |p: &mut Palabras, n: usize| -> Option<Vec<u8>> {
            p.next()?;
            let v = d.get(p.i + 1..(p.i + 1).checked_add(n)?)?;
            p.i += 1 + n;
            Some(abrir(v))
        };
        if let Some(i) = buscar(d, b"/Subrs") {
            let mut p = Palabras { d, i: i + 6 };
            while let Some(w) = p.next() {
                if w == b"/CharStrings" || (i < cs && p.i > cs) {
                    break;
                }
                if w != b"dup" {
                    continue;
                }
                let (Some(k), Some(n)) = (p.next().and_then(entero), p.next().and_then(entero)) else { continue };
                let Some(v) = datos(&mut p, n) else { break };
                if k < TOPE_SUBS {
                    if self.subs.len() <= k {
                        self.subs.resize(k + 1, vec![]);
                    }
                    // Las fuentes con dos juegos de subrutinas llevan primero el de alta resolución.
                    if self.subs[k].is_empty() {
                        self.subs[k] = v;
                    }
                }
            }
        }
        let mut p = Palabras { d, i: (cs + 12).min(d.len()) };
        while let Some(w) = p.next() {
            if w == b"end" && !self.glifos.is_empty() {
                break;
            }
            let Some(nombre) = w.strip_prefix(b"/") else { continue };
            let Some(n) = p.next().and_then(entero) else { continue };
            let Some(v) = datos(&mut p, n) else { break };
            let g = self.glifos.len() as u32;
            self.nombres.entry(String::from_utf8_lossy(nombre).into_owned()).or_insert(g);
            self.glifos.push(v);
        }
    }

    pub fn glifos(&self) -> usize {
        self.glifos.len()
    }

    pub fn por_nombre(&self, n: &str) -> Option<u32> {
        self.nombres.get(n).copied()
    }

    pub fn por_codigo(&self, c: u8) -> Option<u32> {
        self.por_nombre(self.codigos.get(&c)?)
    }

    fn correr(&self, g: u32) -> Option<(Contorno, Option<f64>)> {
        Some(type1(
            self.glifos.get(g as usize)?,
            &EntornoT1 {
                subs: &|i| self.subs.get(i).map(Vec::as_slice),
                estandar: &|c| {
                    let g = self.por_nombre(Codificacion::Estandar.nombre(c)?)?;
                    self.glifos.get(g as usize).map(Vec::as_slice)
                },
            },
        ))
    }

    pub fn contorno(&self, g: u32) -> Contorno {
        self.correr(g).map(|(c, _)| c.por(&self.matriz)).unwrap_or_default()
    }

    pub fn avance(&self, g: u32) -> Option<f64> {
        Some(self.correr(g)?.1? * self.matriz[0])
    }
}
