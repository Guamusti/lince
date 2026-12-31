//! FlateDecode (zlib, RFC 1950/1951), en streaming.

use crate::inflador::{Inflador, MARGEN, Paso, RESGUARDO, VENTANA};
use crate::{ErrorFiltro, Origen};

const ENTRADA: usize = 64 << 10;
/// Salida que se junta antes de darla; con la ventana, que quepa en la caché.
const SALIDA: usize = 96 << 10;

/// Lo que ocupa la cabecera zlib, si lo es.
pub(crate) fn cabecera_zlib(d: &[u8]) -> Result<usize, ErrorFiltro> {
    if d.len() < 2 || d[0] & 15 == 8 { Ok(d.len().min(2)) } else { Err(corrupto()) }
}

fn corrupto() -> ErrorFiltro {
    ErrorFiltro("FlateDecode: datos corruptos".into())
}

/// Descomprime de una vez unos datos Flate que ya están en memoria, con un tope de salida. Da lo mismo que
/// leer [`Flate`] entero: si están cortados o estropeados, lo que haya salido hasta ahí.
pub fn inflar(datos: &[u8], tope: usize) -> Result<Vec<u8>, ErrorFiltro> {
    let mut inf = Inflador::new();
    let (mut pos, mut q) = (cabecera_zlib(datos)?, 0);
    let mut sal = vec![0u8; datos.len().saturating_mul(4).min(tope).min(1 << 28) + 2 * MARGEN];
    loop {
        match inf.avanzar(datos, &mut pos, true, &mut sal, &mut q) {
            Err(_) if q == 0 => return Err(corrupto()),
            Err(_) | Ok(Paso::Fin | Paso::Falta) => break,
            Ok(Paso::Lleno) if q <= tope => sal.resize(sal.len() * 2, 0),
            Ok(_) => {}
        }
        if q > tope {
            break;
        }
    }
    if q > tope {
        return Err(ErrorFiltro(format!("el stream pasa del tope de {tope} bytes")));
    }
    sal.truncate(q);
    Ok(sal)
}

fn adler32(datos: &[u8]) -> u32 {
    let (mut s1, mut s2) = (1u32, 0u32);
    for trozo in datos.chunks(5552) {
        for &b in trozo {
            s1 += b as u32;
            s2 += s1;
        }
        s1 %= 65521;
        s2 %= 65521;
    }
    (s2 << 16) | s1
}

/// Descomprime un flujo zlib en streaming desde `o` hasta su bloque final, devolviendo
/// `(datos_descomprimidos, bytes_leidos_de_mas)` para que un lector de imágenes en línea
/// pueda continuar justo en el byte posterior al flujo sin buscar `EI` en los datos.
pub fn inflar_con_sobrante<O: Origen>(o: O, tope: usize) -> Result<(Vec<u8>, Vec<u8>), ErrorFiltro> {
    let mut f = Flate::new(o);
    let mut sal = Vec::new();
    let mut buf = [0u8; 32 << 10];
    loop {
        let n = f.leer(&mut buf)?;
        if n == 0 {
            break;
        }
        if sal.len() + n > tope {
            return Err(ErrorFiltro(format!("el stream pasa del tope de {tope} bytes")));
        }
        sal.extend_from_slice(&buf[..n]);
    }
    let mut fin = f.inf.bit(f.pos).div_ceil(8).min(f.e.len());
    // Asegurar hasta 4 bytes por delante para comprobar el cierre Adler-32 de RFC 1950.
    while f.e.len().saturating_sub(fin) < 4 && !f.todo {
        let prev = f.e.len();
        f.e.resize(prev + 4, 0);
        match f.origen.leer(&mut f.e[prev..]) {
            Ok(0) | Err(_) => {
                f.e.truncate(prev);
                f.todo = true;
            }
            Ok(k) => f.e.truncate(prev + k),
        }
    }
    if f.e.len().saturating_sub(fin) >= 4 {
        let cola = u32::from_be_bytes([f.e[fin], f.e[fin + 1], f.e[fin + 2], f.e[fin + 3]]);
        if cola == adler32(&sal) {
            fin += 4;
        } else {
            let resto = &f.e[fin..];
            let es_ei = resto
                .iter()
                .position(|&b| !matches!(b, 0 | 9 | 10 | 12 | 13 | 32))
                .is_some_and(|k| resto[k..].starts_with(b"EI"));
            if !es_ei {
                fin += 4;
            }
        }
    }
    Ok((sal, f.e[fin..].to_vec()))
}

/// Descomprime Flate de otro origen, trozo a trozo.
pub struct Flate<O: Origen> {
    origen: O,
    inf: Inflador,
    /// Entrada: lo leído, por dónde va y si ya no hay más.
    e: Vec<u8>,
    pos: usize,
    todo: bool,
    /// Salida: `ini..q` está por entregar; lo de antes es la ventana.
    s: Vec<u8>,
    ini: usize,
    q: usize,
    empezado: bool,
    acabado: bool,
    algo: bool,
}

impl<O: Origen> Flate<O> {
    pub fn new(origen: O) -> Self {
        Self {
            origen,
            inf: Inflador::new(),
            e: vec![],
            pos: 0,
            todo: false,
            s: vec![0; VENTANA + SALIDA],
            ini: 0,
            q: 0,
            empezado: false,
            acabado: false,
            algo: false,
        }
    }

    /// Sigue un stream ya empezado: el origen da desde el byte donde empieza un bloque, en su bit `bit`, y
    /// `ventana` es lo último que salió.
    pub(crate) fn desde(origen: O, bit: usize, ventana: &[u8]) -> Self {
        let mut f = Self::new(origen);
        f.s[..ventana.len()].copy_from_slice(ventana);
        (f.ini, f.q, f.empezado, f.algo) = (ventana.len(), ventana.len(), true, true);
        if f.cargar().is_ok() {
            f.inf.empezar(&f.e, bit, &mut f.pos);
        }
        f
    }

    /// Trae más entrada, conservando algo de lo ya usado.
    fn cargar(&mut self) -> Result<(), ErrorFiltro> {
        let quita = self.pos.saturating_sub(RESGUARDO);
        self.e.drain(..quita);
        self.pos -= quita;
        let hay = self.e.len();
        self.e.resize(hay + ENTRADA, 0);
        let r = self.origen.leer(&mut self.e[hay..]);
        self.e.truncate(hay + r.as_ref().map_or(0, |&n| n));
        self.todo = r? == 0;
        Ok(())
    }
}

impl<O: Origen> Origen for Flate<O> {
    fn leer(&mut self, buf: &mut [u8]) -> Result<usize, ErrorFiltro> {
        if buf.is_empty() {
            return Ok(0);
        }
        while self.ini == self.q {
            if self.acabado {
                return Ok(0);
            }
            if !self.empezado {
                while self.e.len() < 2 && !self.todo {
                    self.cargar()?;
                }
                self.pos = cabecera_zlib(&self.e)?;
                self.empezado = true;
            }
            // También si está justo en el límite: un bloque sin comprimir llega hasta él y de ahí no pasa.
            if self.q + MARGEN >= self.s.len() {
                self.s.copy_within(self.q - VENTANA..self.q, 0);
                (self.ini, self.q) = (VENTANA, VENTANA);
            }
            loop {
                match self.inf.avanzar(&self.e, &mut self.pos, self.todo, &mut self.s, &mut self.q) {
                    // Lo que haya salido antes de estropearse vale; si no salió nada, error.
                    Err(_) if self.q == self.ini && !self.algo => return Err(corrupto()),
                    Err(_) | Ok(Paso::Fin) => self.acabado = true,
                    Ok(Paso::Falta) if self.todo => self.acabado = true,
                    Ok(Paso::Falta) => match self.cargar() {
                        Err(e) if !self.algo && self.q == self.ini => return Err(e),
                        Err(_) => self.acabado = true,
                        Ok(()) => continue,
                    },
                    Ok(Paso::Bloque) => continue,
                    Ok(Paso::Lleno) => {}
                }
                break;
            }
            self.algo |= self.q > self.ini;
        }
        let n = buf.len().min(self.q - self.ini);
        buf[..n].copy_from_slice(&self.s[self.ini..self.ini + n]);
        self.ini += n;
        Ok(n)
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

    /// Bloques sin comprimir, que llenan la salida justo hasta el límite.
    #[test]
    fn sin_comprimir_por_trozos() {
        let datos: Vec<u8> = (0..700_000u32).map(|i| (i.wrapping_mul(2_654_435_761) >> 24) as u8).collect();
        let mut comp = vec![0x78, 1];
        for (i, t) in datos.chunks(65_535).enumerate() {
            let n = t.len() as u16;
            comp.push(((i + 1) * 65_535 >= datos.len()) as u8);
            comp.extend(n.to_le_bytes());
            comp.extend((!n).to_le_bytes());
            comp.extend(t);
        }
        let mut f = Flate::new(EnMemoria::new(&comp));
        let (mut sal, mut buf) = (Vec::new(), [0; 1000]);
        for _ in 0..datos.len() {
            match f.leer(&mut buf).expect("flate") {
                0 => break,
                n => sal.extend_from_slice(&buf[..n]),
            }
        }
        assert!(sal == datos);
        assert!(inflar(&comp, usize::MAX).expect("inflar") == datos);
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
