//! FlateDecode (zlib, RFC 1950/1951), en streaming con `miniz_oxide`.

use miniz_oxide::inflate::stream::{InflateState, inflate};
use miniz_oxide::{DataFormat, MZError, MZFlush, MZStatus};

use crate::{ErrorFiltro, Origen};

const TAM_ENTRADA: usize = 64 * 1024;

/// Descomprime Flate de otro origen, trozo a trozo.
pub struct Flate<O: Origen> {
    origen: O,
    estado: Box<InflateState>,
    entrada: Box<[u8]>,
    ini: usize,
    fin: usize,
    origen_agotado: bool,
    terminado: bool,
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
            let flush = if self.origen_agotado { MZFlush::Finish } else { MZFlush::None };
            let r = inflate(&mut self.estado, &self.entrada[self.ini..self.fin], buf, flush);
            self.ini += r.bytes_consumed;
            match r.status {
                Ok(MZStatus::StreamEnd) => self.terminado = true,
                Ok(_) => {}
                // Sin progreso posible: si ya salió algo lo devolvemos; si no, el stream está
                // truncado y lo damos por terminado (como hacen los lectores tolerantes).
                Err(MZError::Buf) => {
                    if r.bytes_written == 0 && self.origen_agotado {
                        self.terminado = true;
                    }
                }
                Err(e) => {
                    if r.bytes_written > 0 {
                        self.terminado = true;
                        return Ok(r.bytes_written);
                    }
                    return Err(ErrorFiltro(format!("FlateDecode: datos corruptos ({e:?})")));
                }
            }
            if r.bytes_written > 0 {
                return Ok(r.bytes_written);
            }
            if self.origen_agotado && self.ini == self.fin && r.bytes_consumed == 0 {
                // Entrada agotada sin fin de stream: truncado.
                self.terminado = true;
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
