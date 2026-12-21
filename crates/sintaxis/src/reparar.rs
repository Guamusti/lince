//! Reconstrucción de la xref: cuando la tabla falta o miente, se buscan los objetos por el fichero.

use std::sync::Arc;

use crate::xref::{Entrada, TOPE_OBJETOS, Xref, leer_exacto};
use crate::{Dic, Fuente, Lector, Lexer, Objeto, Parser, Resultado, Tramo};

/// Lo que se encuentra al recorrer el fichero.
#[derive(Default)]
pub struct Hallado {
    pub xref: Xref,
    /// Object streams, por orden de aparición: hay que abrirlos para saber qué llevan.
    pub objstms: Vec<u32>,
}

const TROZO: usize = 4 << 20;
/// Lo que se solapa entre trozos: cabe de sobra `NNNNNNNNNN GGGGG obj`.
const SOLAPE: usize = 64;

/// Recorre todo el fichero buscando `n g obj` y `trailer`. El último de cada número manda.
pub fn recorrer(f: &Arc<dyn Fuente>) -> Resultado<Hallado> {
    let largo = f.longitud();
    let mut h = Hallado::default();
    let mut buf = vec![0u8; TROZO + SOLAPE];
    let mut trailers = Vec::new();
    let mut catalogo = None;
    let mut off = 0u64;
    while off < largo {
        let n = leer_exacto(f.as_ref(), off, &mut buf)?;
        let d = &buf[..n];
        let fin = n.min(TROZO);
        let mut i = 0;
        while let Some(k) = d[i..].iter().position(|&c| c == b'o' || c == b't') {
            i += k;
            // Lo que empiece en el solape se verá en el trozo siguiente.
            if i >= fin + SOLAPE / 2 && n > TROZO {
                break;
            }
            if d[i..].starts_with(b"trailer") {
                trailers.push(off + i as u64 + 7);
            } else if d[i..].starts_with(b"obj")
                && let Some((num, ini)) = cabecera(&d[..i])
                && num < TOPE_OBJETOS
            {
                let e = Some(Entrada::EnUso { off: off + ini as u64 });
                let v = &mut h.xref.entradas;
                if v.len() <= num as usize {
                    v.resize(num as usize + 1, None);
                }
                v[num as usize] = e;
                // El tipo, a ojo: basta con los primeros bytes del diccionario.
                let c = &d[i..(i + 400).min(n)];
                let c = &c[..c.windows(6).position(|w| w == b"stream" || w == b"endobj").unwrap_or(c.len())];
                let hay = |s: &[u8]| c.windows(s.len()).any(|w| w == s);
                if hay(b"/ObjStm") {
                    h.objstms.push(num as u32);
                } else if hay(b"/XRef") {
                    trailers.push(off + i as u64 + 3);
                } else if hay(b"/Catalog") {
                    catalogo = Some(num as u32);
                }
            }
            i += 1;
        }
        off += TROZO as u64;
    }
    // Claves de los trailers: mandan los últimos.
    let mut t = Dic::default();
    for &off in trailers.iter().rev().take(64) {
        let l = Lector::con_capacidad(Tramo::new(f.clone(), off, largo), off, 4096);
        if let Ok(Objeto::Dic(d)) = Parser::new(Lexer::new(l), true).objeto() {
            for (k, v) in d.0 {
                if [&b"Root"[..], b"Encrypt", b"ID", b"Info"].contains(&k.bytes()) && !t.contiene(k.bytes()) {
                    t.insertar(k, v);
                }
            }
        }
    }
    if let Some(num) = catalogo
        && !t.contiene(b"Root")
    {
        t.insertar(crate::Nombre::new(b"Root"), Objeto::Ref(crate::Ref { num, generacion: 0 }));
    }
    h.xref.trailer = t;
    Ok(h)
}

/// El número de objeto de `… n g ` y dónde empieza, leyendo hacia atrás desde `obj`.
fn cabecera(d: &[u8]) -> Option<(u64, usize)> {
    let mut i = d.len();
    let atras = |i: &mut usize, f: fn(&u8) -> bool| {
        let n = d[..*i].iter().rev().take(20).take_while(|c| f(c)).count();
        *i -= n;
        n
    };
    let blanco: fn(&u8) -> bool = |c| crate::lexer::es_blanco(*c);
    atras(&mut i, blanco);
    (atras(&mut i, u8::is_ascii_digit) > 0 && atras(&mut i, blanco) > 0).then_some(())?;
    let fin = i;
    (atras(&mut i, u8::is_ascii_digit) > 0).then_some(())?;
    Some((std::str::from_utf8(&d[i..fin]).ok()?.parse().ok()?, i))
}
