//! Cadena de filtros de un stream y localización de su fin.

use std::sync::Arc;

use filtros::{MINIMO_PARALELO, A85, Bytes, Dct, Fax, Flate, FlateParalelo, Hex, Jbig2, Jpx, Lzw, Origen, Parametros, ParametrosFax, ParametrosJpx, PorGolpes, Predictor, Repartir, Tiradas};

use crate::xref::leer_exacto;
use crate::{Ejecutor, Fuente, Objeto, Resultado, error};

/// Nombre interno de un Flate que ya se ha aplicado: solo le falta el predictor.
pub const FLATE_HECHO: &[u8] = b"FlateDecode hecho";

pub fn es_flate(o: &Objeto) -> bool {
    o.es_nombre(b"FlateDecode") || o.es_nombre(b"Fl")
}

/// Un Flate grande de los bytes `[ini, fin)` del fichero, descomprimido entre todos los hilos. `None` si no compensa.
pub fn flate_repartido(fuente: &Arc<dyn Fuente>, ini: u64, fin: u64, ejecutor: &Arc<dyn Ejecutor>) -> Resultado<Option<Box<dyn Origen + Send>>> {
    let hilos = ejecutor.hilos();
    if hilos < 2 || fin - ini < MINIMO_PARALELO {
        return Ok(None);
    }
    let (fuente, ejecutor) = (fuente.clone(), ejecutor.clone());
    let leer = Arc::new(move |p: u64, b: &mut [u8]| {
        let n = (b.len() as u64).min((fin - ini).saturating_sub(p)) as usize;
        fuente.leer_en(ini + p, &mut b[..n]).unwrap_or(0)
    });
    let o = FlateParalelo::new(leer, fin - ini, Arc::new(move |n, g| ejecutor.para_cada(n, g)), hilos)?;
    Ok(Some(Box::new(o)))
}

/// Aplica `/Filter` y `/DecodeParms` (ya resueltos) sobre los bytes crudos de un stream.
pub fn aplicar_filtros(
    crudo: Box<dyn Origen + Send>,
    filtro: Option<&Objeto>,
    parms: Option<&Objeto>,
    repartir: Option<Repartir>,
) -> Resultado<Box<dyn Origen + Send>> {
    let filtros: Vec<&Objeto> = match filtro {
        None | Some(Objeto::Nulo) => vec![],
        Some(o @ Objeto::Nombre(_)) => vec![o],
        Some(Objeto::Array(a)) => a.iter().collect(),
        Some(_) => return Err(error!("/Filter no es un nombre ni un array")),
    };
    let parms: Vec<Option<&Objeto>> = match parms {
        Some(Objeto::Array(a)) => a.iter().map(Some).collect(),
        Some(o) => vec![Some(o)],
        None => vec![],
    };
    let mut o = crudo;
    for (i, f) in filtros.iter().enumerate() {
        let Some(nombre) = f.como_nombre() else { return Err(error!("filtro que no es un nombre")) };
        let dp = parms.get(i).copied().flatten().and_then(Objeto::como_dic);
        let ent = |k: &[u8], def: i64| dp.and_then(|d| d.get(k)).and_then(Objeto::como_entero).unwrap_or(def);
        let p = Parametros {
            predictor: ent(b"Predictor", 1),
            colores: ent(b"Colors", 1).clamp(1, 1 << 16) as usize,
            bits: ent(b"BitsPerComponent", 8).clamp(0, 64) as usize,
            columnas: ent(b"Columns", 1).clamp(1, 1 << 30) as usize,
        };
        let si = |k: &[u8]| matches!(dp.and_then(|d| d.get(k)), Some(Objeto::Bool(true)));
        let predecir = |z: Box<dyn Origen + Send>| -> Resultado<Box<dyn Origen + Send>> {
            Ok(if p.predictor > 1 { Box::new(Predictor::new(z, p)?) } else { z })
        };
        o = match nombre.bytes() {
            // Ya descomprimido en paralelo por `Documento::abrir_flujo`.
            FLATE_HECHO => predecir(o)?,
            b"FlateDecode" | b"Fl" => predecir(Box::new(Flate::new(o)))?,
            b"LZWDecode" | b"LZW" => predecir(Box::new(PorGolpes::new(Lzw::new(o, ent(b"EarlyChange", 1) != 0))))?,
            b"ASCIIHexDecode" | b"AHx" => Box::new(PorGolpes::new(Hex(Bytes::new(o)))),
            b"ASCII85Decode" | b"A85" => Box::new(PorGolpes::new(A85(Bytes::new(o)))),
            b"RunLengthDecode" | b"RL" => Box::new(PorGolpes::new(Tiradas(Bytes::new(o)))),
            b"DCTDecode" | b"DCT" => Box::new(Dct::con_reparto(
                o,
                dp.and_then(|d| d.get(b"ColorTransform")).and_then(Objeto::como_entero),
                ent(b"Reduccion", 0).clamp(0, 3) as u32,
                repartir.clone(),
            )),
            b"CCITTFaxDecode" | b"CCF" => Box::new(PorGolpes::new(Fax::new(
                o,
                ParametrosFax {
                    k: ent(b"K", 0),
                    columnas: ent(b"Columns", 1728).clamp(1, 1 << 20) as usize,
                    filas: ent(b"Rows", 0).max(0) as usize,
                    negro_es_uno: si(b"BlackIs1"),
                    alinear: si(b"EncodedByteAlign"),
                },
            ))),
            b"JBIG2Decode" => {
                let globales = match dp.and_then(|d| d.get(b"JBIG2Globals")) {
                    Some(Objeto::Cadena(s)) => s.clone(),
                    _ => vec![],
                };
                Box::new(Jbig2::new(o, globales))
            }
            // Estos parámetros no son de PDF: los pone el intérprete.
            b"JPXDecode" => Box::new(Jpx::con_reparto(
                o,
                ParametrosJpx {
                    opacidad: si(b"Opacidad"),
                    indices: si(b"Indices"),
                    colores: ent(b"Colores", 0).max(0) as usize,
                    reduccion: ent(b"Reduccion", 0).clamp(0, 32) as u32,
                },
                repartir.clone(),
            )),
            b"Crypt" => o,
            otro => return Err(error!("filtro /{} sin implementar todavía", String::from_utf8_lossy(otro))),
        };
    }
    Ok(o)
}

/// Si en `off` (saltando blancos) empieza `endstream`.
pub fn endstream_en(f: &dyn Fuente, off: u64) -> Resultado<bool> {
    let mut b = [0u8; 32];
    let n = leer_exacto(f, off, &mut b)?;
    let b = &b[..n];
    let i = b.iter().take_while(|c| crate::lexer::es_blanco(**c)).count();
    Ok(b[i..].starts_with(b"endstream"))
}

/// Fin de los datos de un stream que empieza en `desde`: el `endstream` siguiente, sin el fin de
/// línea que lo precede. Si no hay, el final del fichero.
pub fn buscar_endstream(f: &dyn Fuente, desde: u64) -> Resultado<u64> {
    const TROZO: usize = 1 << 20;
    let largo = f.longitud();
    let mut buf = vec![0u8; TROZO + 16];
    let mut off = desde;
    while off < largo {
        let n = leer_exacto(f, off, &mut buf)?;
        if n == 0 {
            break;
        }
        if let Some(i) = buf[..n].windows(9).position(|w| w == b"endstream") {
            let mut fin = off + i as u64;
            let mut j = i;
            while j > 0 && (buf[j - 1] == b'\n' || buf[j - 1] == b'\r') && fin > desde {
                j -= 1;
                fin -= 1;
            }
            return Ok(fin);
        }
        if n < buf.len() {
            break;
        }
        off += TROZO as u64; // solapa 16 bytes por si endstream cae entre dos trozos
    }
    Ok(largo)
}

/// Fin de los datos con un `/Length` ya conocido (o no): se usa si es creíble.
pub fn fin_con_largo(f: &Arc<dyn Fuente>, inicio: u64, largo: Option<i64>) -> Resultado<u64> {
    if let Some(l) = largo
        && l >= 0
        && let Some(fin) = inicio.checked_add(l as u64)
        && fin <= f.longitud()
        && endstream_en(f.as_ref(), fin)?
    {
        return Ok(fin);
    }
    buscar_endstream(f.as_ref(), inicio)
}
