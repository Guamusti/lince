//! Tabla de referencias cruzadas (ISO 32000-1, 7.5.4) y trailer.
//!
//! Fase 1: solo la tabla clásica (`xref` … `trailer`), con su cadena `/Prev`. Los xref streams
//! (7.5.8) y los object streams llegan en la fase 2.

use std::collections::HashSet;
use std::sync::Arc;

use crate::{Dic, Fuente, Lector, Lexer, Objeto, Parser, Resultado, Token, Tramo, error};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Entrada {
    Libre,
    EnUso { off: u64, generacion: u16 },
    /// Dentro de un object stream (fase 2: aún no se construye).
    #[allow(dead_code)]
    Comprimido { stm: u32, idx: u32 },
}

#[derive(Debug, Default)]
pub struct Xref {
    pub entradas: Vec<Option<Entrada>>,
    pub trailer: Dic,
}

/// Cuántas secciones `/Prev` se siguen como mucho.
const TOPE_PREV: usize = 4096;
/// Tamaño mínimo de una entrada de la tabla clásica en el fichero: sirve de cota para no
/// reservar más entradas de las que caben.
const BYTES_POR_ENTRADA: u64 = 18;

impl Xref {
    pub fn get(&self, num: u32) -> Option<Entrada> {
        self.entradas.get(num as usize).copied().flatten()
    }

    /// Lee la xref desde el `startxref` del final del fichero, siguiendo `/Prev`.
    pub fn leer(fuente: &Arc<dyn Fuente>) -> Resultado<Xref> {
        let inicio = buscar_startxref(fuente.as_ref())?;
        let mut xref = Xref::default();
        let mut vistos = HashSet::new();
        let mut siguiente = Some(inicio);
        let mut primero = true;
        while let Some(off) = siguiente.take() {
            if !vistos.insert(off) {
                break; // /Prev en bucle: con lo leído basta
            }
            if vistos.len() > TOPE_PREV {
                return Err(error!("más de {TOPE_PREV} secciones xref encadenadas"));
            }
            let trailer = match xref.leer_seccion(fuente, off) {
                Ok(t) => t,
                // Una sección /Prev rota no invalida las más nuevas, que ya están leídas.
                Err(e) if primero => return Err(e),
                Err(_) => break,
            };
            primero = false;
            siguiente = trailer.get(b"Prev").and_then(Objeto::como_entero).and_then(|p| u64::try_from(p).ok());
            // Las claves del trailer más nuevo mandan; las viejas solo rellenan huecos.
            for (k, v) in trailer.0 {
                if !xref.trailer.contiene(k.bytes()) && !k.es(b"Prev") {
                    xref.trailer.insertar(k, v);
                }
            }
        }
        Ok(xref)
    }

    fn leer_seccion(&mut self, fuente: &Arc<dyn Fuente>, off: u64) -> Resultado<Dic> {
        let largo = fuente.longitud();
        if off >= largo {
            return Err(error!("startxref apunta fuera del fichero ({off} ≥ {largo})"));
        }
        let mut p = Parser::new(Lexer::new(Lector::new(Tramo::new(fuente.clone(), off, largo), off)), true);
        match p.token()? {
            Token::Palabra(w) if w.es(b"xref") => {}
            Token::Entero(_) => return Err(error!("xref stream (PDF 1.5): llega en la fase 2")),
            t => return Err(error!("no hay tabla xref en {off}: {t:?}")),
        }
        let tope = (largo / BYTES_POR_ENTRADA + 1) as usize;
        loop {
            match p.token()? {
                Token::Entero(ini) => {
                    let Token::Entero(n) = p.token()? else { return Err(error!("subsección xref mal formada")) };
                    if ini < 0 || n < 0 || (n as u64) > largo / BYTES_POR_ENTRADA + 1 {
                        return Err(error!("subsección xref imposible: {ini} {n}"));
                    }
                    let (ini, n) = (ini as u64, n as u64);
                    let fin = ini + n;
                    if fin as usize > tope.max(self.entradas.len()) || fin > u32::MAX as u64 {
                        return Err(error!("xref con más objetos de los que caben en el fichero"));
                    }
                    if self.entradas.len() < fin as usize {
                        self.entradas
                            .try_reserve(fin as usize - self.entradas.len())
                            .map_err(|_| error!("sin memoria para la xref"))?;
                        self.entradas.resize(fin as usize, None);
                    }
                    for num in ini..fin {
                        let (Token::Entero(o), Token::Entero(g), Token::Palabra(t)) = (p.token()?, p.token()?, p.token()?)
                        else {
                            return Err(error!("entrada xref mal formada en el objeto {num}"));
                        };
                        let e = if t.es(b"n") {
                            if o <= 0 || !(0..=65535).contains(&g) {
                                Entrada::Libre // entradas «en uso» imposibles: como libres
                            } else {
                                Entrada::EnUso { off: o as u64, generacion: g as u16 }
                            }
                        } else if t.es(b"f") {
                            Entrada::Libre
                        } else {
                            return Err(error!("entrada xref con tipo desconocido en el objeto {num}"));
                        };
                        // La sección más nueva se lee primero y manda.
                        let hueco = &mut self.entradas[num as usize];
                        if hueco.is_none() {
                            *hueco = Some(e);
                        }
                    }
                }
                Token::Palabra(w) if w.es(b"trailer") => {
                    return match p.objeto()? {
                        Objeto::Dic(d) => Ok(d),
                        _ => Err(error!("el trailer no es un diccionario")),
                    };
                }
                t => return Err(error!("xref mal formada: {t:?}")),
            }
        }
    }
}

/// Busca el último `startxref` en el final del fichero y devuelve el número que le sigue.
fn buscar_startxref(f: &dyn Fuente) -> Resultado<u64> {
    let largo = f.longitud();
    // Hay ficheros con basura tras %%EOF: se busca en una cola cada vez mayor.
    for cola in [1024u64, 16 * 1024, 1024 * 1024] {
        let ini = largo.saturating_sub(cola);
        let mut buf = vec![0u8; (largo - ini) as usize];
        let n = leer_exacto(f, ini, &mut buf)?;
        buf.truncate(n);
        if let Some(i) = buscar_ultimo(&buf, b"startxref") {
            let resto = &buf[i + 9..];
            let cifras: Vec<u8> = resto
                .iter()
                .skip_while(|c| crate::lexer::es_blanco(**c))
                .take_while(|c| c.is_ascii_digit())
                .copied()
                .collect();
            return std::str::from_utf8(&cifras)
                .ok()
                .and_then(|s| s.parse().ok())
                .ok_or_else(|| error!("startxref sin número"));
        }
        if ini == 0 {
            break;
        }
    }
    Err(error!("no se encuentra startxref (reconstrucción de la xref: fase 8)"))
}

pub(crate) fn leer_exacto(f: &dyn Fuente, mut off: u64, buf: &mut [u8]) -> Resultado<usize> {
    let mut n = 0;
    while n < buf.len() {
        let k = f.leer_en(off, &mut buf[n..])?;
        if k == 0 {
            break;
        }
        n += k;
        off += k as u64;
    }
    Ok(n)
}

pub(crate) fn buscar_ultimo(h: &[u8], aguja: &[u8]) -> Option<usize> {
    if h.len() < aguja.len() {
        return None;
    }
    (0..=h.len() - aguja.len()).rev().find(|&i| &h[i..i + aguja.len()] == aguja)
}
