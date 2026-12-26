//! Predictores de LZW y Flate (ISO 32000-1, 7.4.4.4): TIFF 2 y PNG 10-15, fila a fila.

use crate::{ErrorFiltro, Origen};

/// Parámetros de `/DecodeParms` que afectan al predictor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Parametros {
    pub predictor: i64,
    pub colores: usize,
    pub bits: usize,
    pub columnas: usize,
}

impl Default for Parametros {
    fn default() -> Self {
        Self { predictor: 1, colores: 1, bits: 8, columnas: 1 }
    }
}

/// Tope de bytes de una fila: una fila absurda en un fichero hostil no reserva gigas.
const TOPE_FILA: usize = 1 << 28;

/// Deshace un predictor sobre otro origen.
pub struct Predictor<O: Origen> {
    origen: O,
    png: bool,
    /// Bytes por píxel completo (mínimo 1), para PNG.
    bpp: usize,
    p: Parametros,
    fila: Vec<u8>,
    previa: Vec<u8>,
    /// Búfer de lectura por lotes del origen (evita dos llamadas `leer` por fila).
    ent: Vec<u8>,
    ent_pos: usize,
    ent_len: usize,
    /// Bytes ya entregados de `fila`.
    entregados: usize,
    terminado: bool,
}

impl<O: Origen> Predictor<O> {
    pub fn new(origen: O, p: Parametros) -> Result<Self, ErrorFiltro> {
        let (colores, bits, columnas) = (p.colores.max(1), p.bits, p.columnas.max(1));
        if !matches!(bits, 1 | 2 | 4 | 8 | 16) {
            return Err(ErrorFiltro(format!("predictor con /BitsPerComponent {bits}")));
        }
        if colores > 64 {
            return Err(ErrorFiltro(format!("predictor con /Colors {colores}")));
        }
        let bits_fila = colores
            .checked_mul(bits)
            .and_then(|v| v.checked_mul(columnas))
            .ok_or_else(|| ErrorFiltro("predictor: fila demasiado larga".into()))?;
        let largo = bits_fila.div_ceil(8);
        if largo > TOPE_FILA {
            return Err(ErrorFiltro("predictor: fila demasiado larga".into()));
        }
        let png = p.predictor >= 10;
        if !png && p.predictor != 2 {
            return Err(ErrorFiltro(format!("predictor {} desconocido", p.predictor)));
        }
        Ok(Self {
            origen,
            png,
            bpp: (colores * bits).div_ceil(8).max(1),
            p: Parametros { colores, bits, columnas, ..p },
            fila: vec![0; largo],
            previa: vec![0; largo],
            ent: Vec::new(),
            ent_pos: 0,
            ent_len: 0,
            entregados: largo,
            terminado: false,
        })
    }

    /// Lee exactamente `buf.len()` bytes o los que queden; devuelve cuántos.
    fn llenar(&mut self, buf: &mut [u8]) -> Result<usize, ErrorFiltro> {
        const BLOQUE: usize = 1 << 16;
        let mut n = 0;
        while n < buf.len() {
            let disp = self.ent_len - self.ent_pos;
            if disp > 0 {
                let k = disp.min(buf.len() - n);
                buf[n..n + k].copy_from_slice(&self.ent[self.ent_pos..self.ent_pos + k]);
                self.ent_pos += k;
                n += k;
                continue;
            }
            if buf.len() - n >= BLOQUE {
                let k = self.origen.leer(&mut buf[n..])?;
                if k == 0 {
                    break;
                }
                n += k;
                continue;
            }
            if self.ent.len() < BLOQUE {
                self.ent.resize(BLOQUE, 0);
            }
            let k = self.origen.leer(&mut self.ent)?;
            self.ent_pos = 0;
            self.ent_len = k;
            if k == 0 {
                break;
            }
        }
        Ok(n)
    }

    /// Prepara la fila siguiente. `false` al final.
    fn siguiente_fila(&mut self) -> Result<bool, ErrorFiltro> {
        std::mem::swap(&mut self.fila, &mut self.previa);
        let tipo = if self.png {
            let mut t = [0u8];
            if self.llenar(&mut t)? == 0 {
                return Ok(false);
            }
            t[0]
        } else {
            0
        };
        let mut fila = std::mem::take(&mut self.fila);
        let n = self.llenar(&mut fila)?;
        if n == 0 {
            self.fila = fila;
            return Ok(false);
        }
        // Una última fila incompleta se rellena con ceros, como hacen los lectores habituales.
        fila[n..].fill(0);
        if self.png {
            let bpp = self.bpp;
            let prev = &self.previa;
            match tipo {
                0 => {}
                1 => png_sub(&mut fila, bpp),
                2 => {
                    for (b, &p) in fila.iter_mut().zip(prev) {
                        *b = b.wrapping_add(p);
                    }
                }
                3 => {
                    for i in 0..fila.len() {
                        let a = if i >= bpp { fila[i - bpp] as u16 } else { 0 };
                        fila[i] = fila[i].wrapping_add(((a + prev[i] as u16) / 2) as u8);
                    }
                }
                4 => {
                    for i in 0..fila.len() {
                        let a = if i >= bpp { fila[i - bpp] } else { 0 };
                        let c = if i >= bpp { prev[i - bpp] } else { 0 };
                        fila[i] = fila[i].wrapping_add(paeth(a, prev[i], c));
                    }
                }
                // Tipo de filtro desconocido: la fila tal cual (pdf.js hace lo mismo).
                _ => {}
            }
        } else {
            tiff2(&mut fila, self.p);
        }
        self.fila = fila;
        self.entregados = 0;
        Ok(true)
    }
}

fn png_sub(fila: &mut [u8], bpp: usize) {
    match bpp {
        1 => {
            let mut a = 0u8;
            for b in fila.iter_mut() {
                a = a.wrapping_add(*b);
                *b = a;
            }
        }
        2 => {
            let mut a = [0u8; 2];
            let (chunks, resto) = fila.as_chunks_mut::<2>();
            for c in chunks {
                a[0] = a[0].wrapping_add(c[0]);
                a[1] = a[1].wrapping_add(c[1]);
                *c = a;
            }
            for (r, prev) in resto.iter_mut().zip(a) {
                *r = r.wrapping_add(prev);
            }
        }
        3 => {
            let mut a = [0u8; 3];
            let (chunks, resto) = fila.as_chunks_mut::<3>();
            for c in chunks {
                a[0] = a[0].wrapping_add(c[0]);
                a[1] = a[1].wrapping_add(c[1]);
                a[2] = a[2].wrapping_add(c[2]);
                *c = a;
            }
            for (r, prev) in resto.iter_mut().zip(a) {
                *r = r.wrapping_add(prev);
            }
        }
        4 => {
            let mut a = [0u8; 4];
            let (chunks, resto) = fila.as_chunks_mut::<4>();
            for c in chunks {
                a[0] = a[0].wrapping_add(c[0]);
                a[1] = a[1].wrapping_add(c[1]);
                a[2] = a[2].wrapping_add(c[2]);
                a[3] = a[3].wrapping_add(c[3]);
                *c = a;
            }
            for (r, prev) in resto.iter_mut().zip(a) {
                *r = r.wrapping_add(prev);
            }
        }
        _ => {
            for i in bpp..fila.len() {
                fila[i] = fila[i].wrapping_add(fila[i - bpp]);
            }
        }
    }
}

fn paeth(a: u8, b: u8, c: u8) -> u8 {
    let p = a as i16 + b as i16 - c as i16;
    let (pa, pb, pc) = ((p - a as i16).abs(), (p - b as i16).abs(), (p - c as i16).abs());
    if pa <= pb && pa <= pc {
        a
    } else if pb <= pc {
        b
    } else {
        c
    }
}

/// TIFF predictor 2: cada componente es la diferencia con el mismo componente del píxel previo.
fn tiff2(fila: &mut [u8], p: Parametros) {
    let c = p.colores;
    match p.bits {
        8 => {
            for i in c..fila.len() {
                fila[i] = fila[i].wrapping_add(fila[i - c]);
            }
        }
        16 => {
            let paso = 2 * c;
            let mut i = paso;
            while i + 1 < fila.len() {
                let v = u16::from_be_bytes([fila[i], fila[i + 1]])
                    .wrapping_add(u16::from_be_bytes([fila[i - paso], fila[i - paso + 1]]));
                fila[i..i + 2].copy_from_slice(&v.to_be_bytes());
                i += 2;
            }
        }
        bits => {
            // 1, 2 o 4 bits: se trabaja componente a componente.
            let mascara = (1u16 << bits) - 1;
            let total = p.columnas * c;
            let leer = |f: &[u8], k: usize| -> u16 {
                let bit = k * bits;
                ((f[bit / 8] as u16) >> (8 - bits - bit % 8)) & mascara
            };
            for k in c..total {
                let v = (leer(fila, k) + leer(fila, k - c)) & mascara;
                let bit = k * bits;
                let desp = 8 - bits - bit % 8;
                let b = &mut fila[bit / 8];
                *b = (*b & !((mascara as u8) << desp)) | ((v as u8) << desp);
            }
        }
    }
}

impl<O: Origen> Origen for Predictor<O> {
    fn reparte(&self) -> bool {
        self.origen.reparte()
    }

    fn leer(&mut self, buf: &mut [u8]) -> Result<usize, ErrorFiltro> {
        if self.terminado || buf.is_empty() {
            return Ok(0);
        }
        if self.entregados >= self.fila.len() && !self.siguiente_fila()? {
            self.terminado = true;
            return Ok(0);
        }
        let n = buf.len().min(self.fila.len() - self.entregados);
        buf[..n].copy_from_slice(&self.fila[self.entregados..self.entregados + n]);
        self.entregados += n;
        Ok(n)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{EnMemoria, leer_todo};

    fn decodificar(datos: &[u8], p: Parametros) -> Vec<u8> {
        let mut o = Predictor::new(EnMemoria::new(datos), p).expect("predictor");
        leer_todo(&mut o, usize::MAX).expect("leer")
    }

    #[test]
    fn png_up_como_en_las_xref_streams() {
        // /Columns 3 /Predictor 12: filas de 3 bytes con filtro Up (2).
        let p = Parametros { predictor: 12, colores: 1, bits: 8, columnas: 3 };
        let datos = [2, 1, 0, 16, 2, 0, 1, 1, 2, 255, 0, 0];
        assert_eq!(decodificar(&datos, p), vec![1, 0, 16, 1, 1, 17, 0, 1, 17]);
    }

    #[test]
    fn png_sub_average_paeth() {
        let p = Parametros { predictor: 15, colores: 1, bits: 8, columnas: 4 };
        // Fila 1 Sub: 10 10 10 10 → 10 20 30 40. Fila 2 Average: con a=izq, b=arriba.
        // Fila 3 Paeth.
        let datos = [1, 10, 10, 10, 10, 3, 5, 0, 0, 0, 4, 1, 1, 1, 1];
        let r = decodificar(&datos, p);
        assert_eq!(&r[..4], &[10, 20, 30, 40]);
        // Average: x0 = 5 + (0+10)/2 = 10; x1 = 0 + (10+20)/2 = 15; x2 = (15+30)/2 = 22; x3 = (22+40)/2 = 31.
        assert_eq!(&r[4..8], &[10, 15, 22, 31]);
        // Paeth: x0 = 1 + paeth(0,10,0)=10 → 11; x1 = 1 + paeth(11,15,10) → p=16: pa=5,pb=1,pc=6 → 15 → 16;
        // x2 = 1 + paeth(16,22,15) → p=23: pa=7,pb=1,pc=8 → 22 → 23; x3 = 1 + paeth(23,31,22) → p=32 → 31 → 32.
        assert_eq!(&r[8..12], &[11, 16, 23, 32]);
    }

    #[test]
    fn tiff_8_y_4_bits() {
        let p = Parametros { predictor: 2, colores: 1, bits: 8, columnas: 4 };
        assert_eq!(decodificar(&[1, 1, 1, 1], p), vec![1, 2, 3, 4]);
        let p = Parametros { predictor: 2, colores: 1, bits: 4, columnas: 4 };
        // Nibbles 1 1 1 1 → 1 2 3 4.
        assert_eq!(decodificar(&[0x11, 0x11], p), vec![0x12, 0x34]);
    }

    #[test]
    fn parametros_absurdos_dan_error() {
        let p = Parametros { predictor: 12, colores: 1, bits: 8, columnas: usize::MAX / 2 };
        assert!(Predictor::new(EnMemoria::new(&[]), p).is_err());
        let p = Parametros { predictor: 12, colores: 1, bits: 7, columnas: 1 };
        assert!(Predictor::new(EnMemoria::new(&[]), p).is_err());
    }
}
