//! Referencias cruzadas (ISO 32000-1, 7.5.4 y 7.5.8): tabla clásica, xref streams y ficheros
//! híbridos (`/XRefStm`), con su cadena `/Prev`.

use std::collections::HashSet;
use std::sync::Arc;

use filtros::Origen;

use crate::flujos::{aplicar_filtros, fin_con_largo};
use crate::{Dic, Fuente, Lector, Lexer, Objeto, Parser, Resultado, Token, Tramo, error};


#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Entrada {
    Libre,
    EnUso { off: u64 },
    /// Dentro de un object stream: número del stream e índice dentro de él.
    Comprimido { stm: u32, idx: u32 },
}

#[derive(Debug, Default)]
pub struct Xref {
    pub entradas: Vec<Option<Entrada>>,
    pub trailer: Dic,
    /// Entradas libres que ha puesto la última tabla clásica leída (para /XRefStm).
    libres_seccion: Vec<u32>,
}

/// Cuántas secciones `/Prev` se siguen como mucho.
const TOPE_PREV: usize = 4096;
/// Tamaño mínimo de una entrada de la tabla clásica en el fichero: sirve de cota para no
/// reservar más entradas de las que caben.
const BYTES_POR_ENTRADA: u64 = 18;
/// Objetos como mucho (un `/Index` hostil no puede reservar gigas).
pub const TOPE_OBJETOS: u64 = 1 << 26;

impl Xref {
    pub fn get(&self, num: u32) -> Option<Entrada> {
        self.entradas.get(num as usize).copied().flatten()
    }

    /// Cuántos números de objeto hay en la tabla (libres incluidos).
    pub fn len(&self) -> usize {
        self.entradas.len()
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
            // Fichero híbrido (7.5.8.4): los objetos comprimidos figuran como libres en la tabla
            // clásica y su sitio de verdad está en la xref stream de /XRefStm, que manda sobre
            // esas entradas libres de la misma sección (y sobre las de /Prev).
            if let Some(x) = trailer.get(b"XRefStm").and_then(Objeto::como_entero)
                && let Ok(x) = u64::try_from(x)
                && vistos.insert(x)
            {
                let libres = std::mem::take(&mut xref.libres_seccion);
                for &num in &libres {
                    xref.entradas[num as usize] = None;
                }
                // Si la xref stream falla, quedan como libres, igual que si no estuviera.
                let _ = xref.leer_seccion(fuente, x);
                for &num in &libres {
                    xref.poner(num as usize, Entrada::Libre);
                }
            }
            xref.libres_seccion.clear();
            siguiente = trailer.get(b"Prev").and_then(Objeto::como_entero).and_then(|p| u64::try_from(p).ok());
            // Las claves del trailer más nuevo mandan; las viejas solo rellenan huecos.
            for (k, v) in trailer.0 {
                if !xref.trailer.contiene(k.bytes()) && !k.es(b"Prev") && !k.es(b"XRefStm") {
                    xref.trailer.insertar(k, v);
                }
            }
        }
        Ok(xref)
    }

    /// Asegura sitio para los objetos `[0, fin)`.
    fn crecer(&mut self, fin: u64) -> Resultado<()> {
        if fin > TOPE_OBJETOS {
            return Err(error!("xref con {fin} objetos: más del tope de {TOPE_OBJETOS}"));
        }
        let fin = fin as usize;
        if self.entradas.len() < fin {
            self.entradas.try_reserve(fin - self.entradas.len()).map_err(|_| error!("sin memoria para la xref"))?;
            self.entradas.resize(fin, None);
        }
        Ok(())
    }

    /// La sección más nueva se lee primero y manda: solo se rellenan huecos.
    fn poner(&mut self, num: usize, e: Entrada) {
        let hueco = &mut self.entradas[num];
        if hueco.is_none() {
            *hueco = Some(e);
        }
    }

    fn leer_seccion(&mut self, fuente: &Arc<dyn Fuente>, off: u64) -> Resultado<Dic> {
        let largo = fuente.longitud();
        if off >= largo {
            return Err(error!("startxref apunta fuera del fichero ({off} ≥ {largo})"));
        }
        let mut p = Parser::new(Lexer::new(Lector::con_capacidad(Tramo::new(fuente.clone(), off, largo), off, 64 << 10)), true);
        match p.token()? {
            Token::Palabra(w) if w.es(b"xref") => self.leer_tabla(&mut p, largo),
            Token::Entero(_) => self.leer_stream(fuente, p),
            t => Err(error!("no hay tabla xref en {off}: {t:?}")),
        }
    }

    fn leer_tabla<O: Origen>(&mut self, p: &mut Parser<O>, largo: u64) -> Resultado<Dic> {
        let tope = largo / BYTES_POR_ENTRADA + 1;
        loop {
            match p.token()? {
                Token::Entero(ini) => {
                    let Token::Entero(n) = p.token()? else { return Err(error!("subsección xref mal formada")) };
                    if ini < 0 || n < 0 || n as u64 > tope {
                        return Err(error!("subsección xref imposible: {ini} {n}"));
                    }
                    let (mut ini, n) = (ini as u64, n as u64);
                    self.crecer(ini + n)?;
                    for i in 0..n {
                        let num = ini + i;
                        let (Token::Entero(o), Token::Entero(g), Token::Palabra(t)) = (p.token()?, p.token()?, p.token()?)
                        else {
                            return Err(error!("entrada xref mal formada en el objeto {num}"));
                        };
                        // La cabeza de la lista de libres es siempre el objeto 0: si aparece como el 1,
                        // la subsección está mal numerada.
                        let corrida = i == 0 && num == 1 && o == 0 && g == 65535 && t.es(b"f");
                        ini -= corrida as u64;
                        let num = num - corrida as u64;
                        let e = if t.es(b"n") {
                            if o <= 0 || !(0..=65535).contains(&g) {
                                Entrada::Libre // entradas «en uso» imposibles: como libres
                            } else {
                                Entrada::EnUso { off: o as u64 }
                            }
                        } else if t.es(b"f") {
                            Entrada::Libre
                        } else {
                            return Err(error!("entrada xref con tipo desconocido en el objeto {num}"));
                        };
                        if e == Entrada::Libre && self.entradas[num as usize].is_none() {
                            self.libres_seccion.push(num as u32);
                        }
                        self.poner(num as usize, e);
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

    /// Xref stream (7.5.8). Su diccionario hace de trailer. Como aún no hay xref, solo se
    /// admiten valores directos; un `/Length` indirecto se sustituye por buscar `endstream`.
    fn leer_stream(&mut self, fuente: &Arc<dyn Fuente>, mut p: Parser<Tramo>) -> Resultado<Dic> {
        match (p.token()?, p.token()?) {
            (Token::Entero(_), Token::Palabra(w)) if w.es(b"obj") => {}
            _ => return Err(error!("xref stream mal formada")),
        }
        let Objeto::Dic(d) = p.objeto()? else { return Err(error!("la xref stream no es un diccionario")) };
        if !matches!(p.token()?, Token::Palabra(w) if w.es(b"stream")) || p.hay_vista() {
            return Err(error!("la xref stream no tiene stream"));
        }
        let inicio = crate::documento::saltar_eol(&mut p.lexer.lector)?;
        let fin = fin_con_largo(fuente, inicio, d.get(b"Length").and_then(Objeto::como_entero))?;

        let w: Vec<u64> = d
            .get(b"W")
            .and_then(Objeto::como_array)
            .ok_or_else(|| error!("xref stream sin /W"))?
            .iter()
            .map(|x| x.como_entero().filter(|v| (0..=8).contains(v)).map(|v| v as u64))
            .collect::<Option<_>>()
            .ok_or_else(|| error!("/W de la xref stream no válido"))?;
        if w.len() < 3 || w.iter().sum::<u64>() == 0 {
            return Err(error!("/W de la xref stream no válido"));
        }
        let tam = d.get(b"Size").and_then(Objeto::como_entero).unwrap_or(0).max(0) as u64;
        let indice: Vec<(u64, u64)> = match d.get(b"Index").and_then(Objeto::como_array) {
            Some(a) => a
                .as_chunks::<2>()
                .0
                .iter()
                .map(|[a, b]| match (a.como_entero(), b.como_entero()) {
                    (Some(i), Some(n)) if i >= 0 && n >= 0 => Ok((i as u64, n as u64)),
                    _ => Err(error!("/Index de la xref stream no válido")),
                })
                .collect::<Resultado<_>>()?,
            None => vec![(0, tam)],
        };
        let ancho: usize = w.iter().sum::<u64>() as usize;
        // Decodificada entera, con tope: las entradas que puede traer /Index como mucho.
        let total: u64 = indice.iter().map(|&(_, n)| n).fold(0u64, |a, n| a.saturating_add(n));
        let tope = (total.min(TOPE_OBJETOS) as usize).saturating_mul(ancho).min(1 << 31);
        let mut datos = aplicar_filtros(Box::new(Tramo::new(fuente.clone(), inicio, fin)), d.get(b"Filter"), d.get(b"DecodeParms"))?;
        let datos = leer_hasta(&mut datos, tope)?;
        let mut filas = datos.chunks_exact(ancho);
        'secciones: for (ini, n) in indice {
            let Some(fin_sec) = ini.checked_add(n) else { return Err(error!("/Index desborda")) };
            if fin_sec > TOPE_OBJETOS {
                return Err(error!("xref stream con /Index hasta {fin_sec}: más del tope de {TOPE_OBJETOS}"));
            }
            // Solo se reserva lo que de verdad trae el stream.
            let hay = (datos.len() / ancho) as u64;
            self.crecer(ini.saturating_add(n.min(hay)))?;
            for num in ini..fin_sec {
                let Some(ent) = filas.next() else { break 'secciones };
                let mut campos = [0u64; 3];
                let mut k = 0;
                for (i, &wi) in w.iter().take(3).enumerate() {
                    let mut v = 0u64;
                    for _ in 0..wi {
                        v = v << 8 | ent[k] as u64;
                        k += 1;
                    }
                    campos[i] = v;
                }
                let tipo = if w[0] == 0 { 1 } else { campos[0] };
                let e = match tipo {
                    0 => Entrada::Libre,
                    1 if campos[1] > 0 => Entrada::EnUso { off: campos[1] },
                    2 if campos[1] <= u32::MAX as u64 && campos[2] <= u32::MAX as u64 => {
                        Entrada::Comprimido { stm: campos[1] as u32, idx: campos[2] as u32 }
                    }
                    // Tipos desconocidos: referencias a null (7.5.8.3).
                    _ => Entrada::Libre,
                };
                self.crecer(num + 1)?;
                self.poner(num as usize, e);
            }
        }
        Ok(d)
    }
}

/// Lee un origen hasta `tope` bytes; lo que pase del tope se descarta.
fn leer_hasta(o: &mut dyn Origen, tope: usize) -> Resultado<Vec<u8>> {
    let mut v = Vec::new();
    let mut buf = vec![0u8; 256 << 10];
    while v.len() < tope {
        let n = o.leer(&mut buf)?;
        if n == 0 {
            break;
        }
        v.extend_from_slice(&buf[..n.min(tope - v.len())]);
    }
    Ok(v)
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
