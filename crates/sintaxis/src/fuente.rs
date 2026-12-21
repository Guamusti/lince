//! E/S de acceso aleatorio. Nunca se carga el fichero entero.

use std::sync::Arc;

use filtros::{ErrorFiltro, Origen};

use crate::Resultado;

/// Bytes con acceso aleatorio: un fichero, un `Blob` del navegador o memoria.
pub trait Fuente: Send + Sync {
    /// Tamaño total en bytes.
    fn longitud(&self) -> u64;
    /// Lee a partir de `off` y devuelve cuántos bytes puso en `buf` (menos al final; 0 fuera).
    fn leer_en(&self, off: u64, buf: &mut [u8]) -> Resultado<usize>;
}

/// Una [`Fuente`] en memoria (tests, y PDFs pequeños en WASM).
pub struct FuenteMemoria(pub Vec<u8>);

impl Fuente for FuenteMemoria {
    fn longitud(&self) -> u64 {
        self.0.len() as u64
    }
    fn leer_en(&self, off: u64, buf: &mut [u8]) -> Resultado<usize> {
        let len = self.0.len() as u64;
        if off >= len {
            return Ok(0);
        }
        let ini = off as usize;
        let n = buf.len().min(self.0.len() - ini);
        buf[..n].copy_from_slice(&self.0[ini..ini + n]);
        Ok(n)
    }
}

/// Un tramo `[ini, fin)` de una fuente, leído en secuencia: es el [`Origen`] de un stream crudo.
pub struct Tramo {
    fuente: Arc<dyn Fuente>,
    pos: u64,
    fin: u64,
}

impl Tramo {
    pub fn new(fuente: Arc<dyn Fuente>, ini: u64, fin: u64) -> Self {
        let fin = fin.min(fuente.longitud());
        Self { fuente, pos: ini.min(fin), fin }
    }
}

impl Origen for Tramo {
    fn leer(&mut self, buf: &mut [u8]) -> Result<usize, ErrorFiltro> {
        let quedan = self.fin - self.pos;
        let n = (buf.len() as u64).min(quedan) as usize;
        if n == 0 {
            return Ok(0);
        }
        let leidos = self.fuente.leer_en(self.pos, &mut buf[..n])?;
        self.pos += leidos as u64;
        Ok(leidos)
    }
}
