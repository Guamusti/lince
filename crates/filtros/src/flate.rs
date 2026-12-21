//! FlateDecode (zlib, RFC 1950/1951), en streaming con `miniz_oxide`.

use miniz_oxide::inflate::stream::{InflateState, inflate};
use miniz_oxide::{DataFormat, MZError, MZFlush, MZStatus};

use crate::{ErrorFiltro, Origen};

const TAM_ENTRADA: usize = 64 * 1024;

/// Descomprime de una vez unos datos Flate que ya están en memoria, con un tope de salida. Da
/// exactamente lo mismo que leer [`Flate`] entero: la descompresión de una vez solo se usa si el
/// stream está completo y bien formado; si está truncado o corrupto (ahí la de una vez rellena
/// con ceros e inventa datos), se descomprime por trozos.
pub fn inflar(datos: &[u8], tope: usize) -> Result<Vec<u8>, ErrorFiltro> {
    use miniz_oxide::inflate::{TINFLStatus, decompress_to_vec_zlib_with_limit};
    match decompress_to_vec_zlib_with_limit(datos, tope) {
        Ok(v) => Ok(v),
        Err(e) if e.status == TINFLStatus::HasMoreOutput => {
            Err(ErrorFiltro(format!("el stream pasa del tope de {tope} bytes")))
        }
        Err(_) => crate::leer_todo(&mut Flate::new(crate::EnMemoria::new(datos)), tope),
    }
}

/// Descomprime Flate de otro origen, trozo a trozo.
pub struct Flate<O: Origen> {
    origen: O,
    estado: Box<InflateState>,
    entrada: Box<[u8]>,
    ini: usize,
    fin: usize,
    origen_agotado: bool,
    terminado: bool,
    atascado: u32,
}

impl<O: Origen> Flate<O> {
    pub fn new(origen: O) -> Self {
        Self {
            origen,
            estado: InflateState::new_boxed(DataFormat::Zlib),
            entrada: vec![0u8; TAM_ENTRADA].into_boxed_slice(),
            ini: 0,
            fin: 0,
            origen_agotado: false,
            terminado: false,
            atascado: 0,
        }
    }
}

impl<O: Origen> Origen for Flate<O> {
    fn leer(&mut self, buf: &mut [u8]) -> Result<usize, ErrorFiltro> {
        if buf.is_empty() {
            return Ok(0);
        }
        loop {
            if self.terminado {
                return Ok(0);
            }
            if self.ini == self.fin && !self.origen_agotado {
                self.ini = 0;
                self.fin = self.origen.leer(&mut self.entrada)?;
                if self.fin == 0 {
                    self.origen_agotado = true;
                }
            }
            // Sin MZFlush::Finish: con la entrada truncada, Finish da error antes de entregar
            // todo lo que sí se puede descomprimir.
            let r = inflate(&mut self.estado, &self.entrada[self.ini..self.fin], buf, MZFlush::None);
            self.ini += r.bytes_consumed;
            match r.status {
                Ok(MZStatus::StreamEnd) => self.terminado = true,
                Ok(_) | Err(MZError::Buf) => {}
                Err(e) => {
                    // Datos corruptos: lo que haya salido vale; si no salió nada, error.
                    self.terminado = true;
                    if r.bytes_written == 0 {
                        return Err(ErrorFiltro(format!("FlateDecode: datos corruptos ({e:?})")));
                    }
                }
            }
            if r.bytes_written > 0 {
                return Ok(r.bytes_written);
            }
            if r.bytes_consumed == 0 && self.ini == self.fin && self.origen_agotado {
                // Entrada agotada sin fin de stream (truncado): se termina con lo entregado.
                self.terminado = true;
                continue;
            }
            if r.bytes_consumed == 0 && self.ini < self.fin {
                self.atascado += 1;
                if self.atascado > 4 {
                    self.terminado = true;
                }
            } else {
                self.atascado = 0;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{EnMemoria, leer_todo};

    #[test]
    fn descomprime_por_trozos() {
        let texto: Vec<u8> = (0..200_000u32).flat_map(|i| format!("{i} 0 m ").into_bytes()).collect();
        let comp = miniz_oxide::deflate::compress_to_vec_zlib(&texto, 6);
        let mut f = Flate::new(EnMemoria::new(&comp));
        let sal = leer_todo(&mut f, usize::MAX).expect("flate");
        assert_eq!(sal, texto);
    }

    #[test]
    fn truncado_devuelve_lo_que_hay() {
        let texto = vec![b'a'; 100_000];
        let comp = miniz_oxide::deflate::compress_to_vec_zlib(&texto, 6);
        let mut f = Flate::new(EnMemoria::new(&comp[..comp.len() / 2]));
        let sal = leer_todo(&mut f, usize::MAX).expect("flate truncado");
        assert!(sal.iter().all(|&b| b == b'a'));
    }

    #[test]
    fn de_una_vez_igual_que_por_trozos() {
        let texto: Vec<u8> = (0..50_000u32).flat_map(|i| format!("{i} 0 R ").into_bytes()).collect();
        let comp = miniz_oxide::deflate::compress_to_vec_zlib(&texto, 6);
        for corte in [comp.len(), comp.len() / 2, comp.len() / 7] {
            let trozos = leer_todo(&mut Flate::new(EnMemoria::new(&comp[..corte])), usize::MAX);
            let a = inflar(&comp[..corte], usize::MAX).expect("inflar");
            assert_eq!(Some(&a), trozos.as_ref().ok(), "corte {corte}");
            // Y nada inventado: lo que sale es un prefijo del original.
            assert!(texto.starts_with(&a), "corte {corte}");
        }
        assert!(inflar(&comp, 1000).is_err());
        assert!(inflar(b"basura", 1000).is_err());
    }

    #[test]
    fn basura_da_error_limpio() {
        let mut f = Flate::new(EnMemoria::new(b"esto no es zlib en absoluto"));
        assert!(leer_todo(&mut f, usize::MAX).is_err());
    }

    #[test]
    fn tope_corta_la_bomba() {
        let comp = miniz_oxide::deflate::compress_to_vec_zlib(&vec![0u8; 10_000_000], 9);
        let mut f = Flate::new(EnMemoria::new(&comp));
        assert!(leer_todo(&mut f, 1_000_000).is_err());
    }
}
