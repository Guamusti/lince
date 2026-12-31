//! Imágenes (ISO 32000-1, 8.9). Las grandes se reducen según se descomprimen, por área exacta, sin tener
//! nunca la imagen entera en memoria; las pequeñas se decodifican una vez y se guardan.

use std::sync::{Arc, Mutex};

use filtros::Origen;
use raster::Reparto;
use sintaxis::{Dic, Documento, Error, Flujo, Objeto, Resultado};

use crate::color::{Espacio, booleano, entero, numeros};
use crate::repartir::por_trozos;
use crate::textura::{Texeles, Textura};

/// Lado de una imagen: el producto de dos cabe de sobra en u64.
const TOPE_LADO: i64 = 1 << 24;
/// Píxeles que se admiten sin reducir.
const TOPE_ENTERA: usize = 64 << 20;
/// Bytes que se descomprimen por adelantado mientras se reduce el bloque anterior.
const BLOQUE: usize = 8 << 20;

/// Qué parte del destino pisa cada columna (o fila) del origen, para una reducción por área.
pub struct Eje {
    /// Celdas del destino.
    pub n: usize,
    /// De la coordenada del origen (0..largo) a la del destino.
    pub a: f64,
    pub b: f64,
}

impl Eje {
    /// (celda, peso en ella, peso en la siguiente) de la columna i.
    fn de(&self, i: usize) -> (usize, f32, f32) {
        let (x, y) = (self.a * i as f64 + self.b, self.a * (i + 1) as f64 + self.b);
        let (x, y) = (x.min(y).clamp(0.0, self.n as f64), x.max(y).clamp(0.0, self.n as f64));
        let c = (x.floor() as usize).min(self.n - 1);
        let corte = (c + 1) as f64;
        ((c), (y.min(corte) - x).max(0.0) as f32, (y - corte).max(0.0) as f32)
    }

    fn entero(n: usize, largo: usize) -> Eje {
        Eje { n, a: n as f64 / largo as f64, b: 0.0 }
    }
}

/// Cómo pasar una fila de muestras a RGB de 8 bits.
enum Conversion {
    /// Las muestras ya son RGB.
    Directa,
    /// CMYK de 8 bits (normal o invertido con `/Decode [1 0 1 0 1 0 1 0]`).
    Cmyk8 { inv: bool },
    /// Un componente de hasta 8 bits: una tabla.
    Tabla(Vec<[u8; 3]>),
    Calibrado8(Box<crate::color::Calibrado8>),
    /// Caso general.
    General(Vec<(f64, f64)>),
}

/// Camino especializado para reducir según el formato de la imagen.
enum Modo {
    /// 1 bit sin máscara de color: basta acumular el peso de los bits «activos» (1 float/celda).
    Bits1 { xor_mask: u8, base_c: [u8; 3], alt_c: [u8; 3], gris: bool },
    /// 8 bits gris sin máscara de color: un solo canal (1 float/celda).
    Gris8 { tabla: Option<Box<[u8; 256]>> },
    /// Sin máscara de color, en RGB (3 floats/celda; el peso total es `peso_x * peso_y`).
    RgbOpaco,
    /// Con máscara de color por clave (5 floats/celda: r·a, g·a, b·a, a, peso).
    ConClave,
}

/// Información horizontal precalculada para reducir filas.
struct EjeX {
    cols: Vec<(u32, f32, f32)>,
    tramos: Vec<(usize, usize, usize, f32)>, // celda, desde, hasta, peso
    bordes: Vec<(usize, usize, f32, f32)>,   // columna, celda, peso, peso siguiente
    peso_x: Vec<f32>,
}

impl EjeX {
    fn new(ancho: usize, ex: &Eje) -> EjeX {
        let mut cols = Vec::with_capacity(ancho);
        let mut tramos: Vec<(usize, usize, usize, f32)> = Vec::new();
        let mut bordes: Vec<(usize, usize, f32, f32)> = Vec::new();
        let mut peso_x = vec![0.0f32; ex.n];
        for i in 0..ancho {
            let (c, w, z) = ex.de(i);
            cols.push((c as u32, w, z));
            peso_x[c] += w;
            if z > 0.0 && c + 1 < ex.n {
                peso_x[c + 1] += z;
            }
            if z == 0.0 {
                match tramos.last_mut() {
                    Some(t) if t.0 == c && t.2 == i && t.3 == w => t.2 = i + 1,
                    _ => tramos.push((c, i, i + 1, w)),
                }
            } else {
                bordes.push((i, c, w, z));
            }
        }
        EjeX { cols, tramos, bordes, peso_x }
    }
}

/// Una imagen lista para leer.
pub struct Imagen {
    pub ancho: usize,
    pub alto: usize,
    bits: u32,
    nc: usize,
    espacio: Arc<Espacio>,
    conv: Conversion,
    /// Máscara de color: los valores de cada componente que no se pintan.
    clave: Option<Vec<(u32, u32)>>,
}

pub fn dimensiones(doc: &Documento, d: &Dic) -> Option<(usize, usize)> {
    let lado = |k: &[u8], c: &[u8]| {
        entero(doc, d, k).or_else(|| entero(doc, d, c)).filter(|v| (1..=TOPE_LADO).contains(v)).map(|v| v as usize)
    };
    Some((lado(b"Width", b"W")?, lado(b"Height", b"H")?))
}

/// Si es una máscara de 1 bit que se pinta con el color vigente.
pub fn es_mascara(doc: &Documento, d: &Dic) -> bool {
    booleano(doc, d, b"ImageMask") || booleano(doc, d, b"IM")
}

#[inline(always)]
fn a8(v: f32) -> u8 {
    (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8
}

#[inline(always)]
fn a8_255(v: f32) -> u8 {
    (v.clamp(0.0, 255.0) + 0.5) as u8
}

impl Imagen {
    /// `propias`: ancho y alto según los datos, que mandan sobre el diccionario y van con 8 bits.
    pub fn new(doc: &Documento, d: &Dic, espacio: Option<Arc<Espacio>>, propias: Option<(usize, usize)>) -> Option<Imagen> {
        let (ancho, alto) = match propias {
            Some((w, h)) if w > 0 && h > 0 => (w, h),
            _ => dimensiones(doc, d)?,
        };
        let mascara = es_mascara(doc, d);
        let bits = if propias.is_some() {
            8
        } else if mascara {
            1
        } else {
            entero(doc, d, b"BitsPerComponent").or_else(|| entero(doc, d, b"BPC")).unwrap_or(8) as u32
        };
        if !matches!(bits, 1 | 2 | 4 | 8 | 16) {
            return None;
        }
        let espacio = espacio.unwrap_or(Arc::new(Espacio::Gris));
        let nc = espacio.componentes();
        if nc == 0 {
            return None;
        }
        let defecto = espacio.decodifica(bits);
        let dec = numeros(doc, d.get(b"Decode").or_else(|| d.get(b"D")));
        let dec: Vec<(f64, f64)> =
            if dec.len() >= 2 * nc { dec.as_chunks::<2>().0[..nc].iter().map(|p| (p[0], p[1])).collect() } else { defecto.clone() };
        let conv = if bits == 8 && matches!(*espacio, Espacio::Rgb) && dec == defecto {
            Conversion::Directa
        } else if bits == 8 && matches!(*espacio, Espacio::Cmyk) && (dec == defecto || dec == [(1.0, 0.0); 4]) {
            Conversion::Cmyk8 { inv: dec != defecto }
        } else if nc == 1 && bits <= 8 {
            let max = ((1u32 << bits) - 1) as f64;
            let (a, b) = dec[0];
            Conversion::Tabla((0..1usize << bits).map(|i| espacio.rgb(&[a + i as f64 * (b - a) / max]).map(a8)).collect())
        } else if ancho.saturating_mul(alto) >= 4096
            && let Some(tabla) = crate::color::Calibrado8::nuevo(&espacio, &dec, bits)
        {
            Conversion::Calibrado8(tabla)
        } else {
            Conversion::General(dec)
        };
        // ISO 32000-1, tabla 89 y §11.6.5.3: si hay `/SMask` (o `/SMaskInData` 1|2), `/Mask` se ignora.
        let tiene_smask = d
            .get(b"SMask")
            .and_then(|o| doc.resolver(o).ok())
            .is_some_and(|v| matches!(*v, Objeto::Flujo(_)))
            || matches!(d.get(b"SMaskInData"), Some(Objeto::Entero(1 | 2)));
        let clave = if tiene_smask {
            None
        } else {
            d.get(b"Mask").and_then(|m| doc.resolver(m).ok()).and_then(|m| {
                let v: Vec<u32> = m.as_array_numeros(doc)?;
                (v.len() >= 2 * nc).then(|| v.as_chunks::<2>().0[..nc].iter().map(|p| (p[0], p[1])).collect())
            })
        };
        Some(Imagen { ancho, alto, bits, nc, espacio, conv, clave })
    }

    pub fn por_fila(&self) -> usize {
        (self.ancho * self.nc * self.bits as usize).div_ceil(8)
    }

    fn modo_reducir(&self) -> Modo {
        if self.clave.is_some() {
            return Modo::ConClave;
        }
        if self.bits == 1
            && self.nc == 1
            && let Conversion::Tabla(t) = &self.conv
            && t.len() >= 2
        {
            let (c0, c1) = (t[0], t[1]);
            let l0 = c0[0] as u32 + c0[1] as u32 + c0[2] as u32;
            let l1 = c1[0] as u32 + c1[1] as u32 + c1[2] as u32;
            // Acumula el bit menos frecuente (el más oscuro), para saltar bytes de fondo de golpe.
            let (xor_mask, base_c, alt_c) = if l1 > l0 { (0xFFu8, c1, c0) } else { (0x00u8, c0, c1) };
            let gris = base_c[0] == base_c[1]
                && base_c[1] == base_c[2]
                && alt_c[0] == alt_c[1]
                && alt_c[1] == alt_c[2];
            return Modo::Bits1 { xor_mask, base_c, alt_c, gris };
        }
        if self.bits == 8
            && self.nc == 1
            && let Conversion::Tabla(t) = &self.conv
            && t.len() == 256
            && t.iter().all(|p| p[0] == p[1] && p[1] == p[2])
        {
            let identidad = t.iter().enumerate().all(|(i, p)| p[0] as usize == i);
            let tabla = if identidad {
                None
            } else {
                let mut g = Box::new([0u8; 256]);
                for (i, p) in t.iter().enumerate() {
                    g[i] = p[0];
                }
                Some(g)
            };
            return Modo::Gris8 { tabla };
        }
        Modo::RgbOpaco
    }

    /// Convierte una fila a RGB y, si hay máscara de color, alfa.
    fn convertir(&self, fila: &[u8], sal: &mut Vec<u8>, alfa: &mut Vec<u8>) {
        sal.clear();
        let bits = self.bits;
        let muestra = |i: usize| -> u32 {
            match bits {
                8 => fila[i] as u32,
                16 => u16::from_be_bytes([fila[2 * i], fila[2 * i + 1]]) as u32,
                _ => {
                    let b = i * bits as usize;
                    (fila[b / 8] as u32 >> (8 - bits as usize - b % 8)) & ((1 << bits) - 1)
                }
            }
        };
        match &self.conv {
            Conversion::Directa => sal.extend_from_slice(&fila[..self.ancho * 3]),
            Conversion::Cmyk8 { inv } => crate::color::cmyk8_a_rgb8(&fila[..self.ancho * 4], *inv, sal),
            Conversion::Calibrado8(t) => t.convertir(&fila[..self.ancho * 3], sal),
            Conversion::Tabla(t) => {
                sal.reserve(self.ancho * 3);
                match bits {
                    8 => {
                        for &idx in &fila[..self.ancho] {
                            sal.extend_from_slice(&t[idx as usize]);
                        }
                    }
                    4 => {
                        let pares = self.ancho / 2;
                        for &b in &fila[..pares] {
                            sal.extend_from_slice(&t[(b >> 4) as usize]);
                            sal.extend_from_slice(&t[(b & 0x0f) as usize]);
                        }
                        if self.ancho & 1 != 0 {
                            sal.extend_from_slice(&t[(fila[pares] >> 4) as usize]);
                        }
                    }
                    1 => {
                        let full = self.ancho >> 3;
                        for &b in &fila[..full] {
                            for shift in (0..8).rev() {
                                sal.extend_from_slice(&t[((b >> shift) & 1) as usize]);
                            }
                        }
                        let rem = self.ancho & 7;
                        if rem != 0 {
                            let b = fila[full];
                            for shift in (8 - rem..8).rev() {
                                sal.extend_from_slice(&t[((b >> shift) & 1) as usize]);
                            }
                        }
                    }
                    _ => sal.extend((0..self.ancho).flat_map(|i| t[muestra(i) as usize])),
                }
            }
            Conversion::General(dec) => {
                let max = ((1u64 << bits) - 1) as f64;
                const LOTE: usize = 1024;
                let mut c = vec![Vec::with_capacity(LOTE); self.nc];
                let mut px = Vec::with_capacity(LOTE);
                for ini in (0..self.ancho).step_by(LOTE) {
                    let n = LOTE.min(self.ancho - ini);
                    for (j, c) in c.iter_mut().enumerate() {
                        let (a, b) = dec[j];
                        c.clear();
                        c.extend((ini..ini + n).map(|i| a + muestra(i * self.nc + j) as f64 * (b - a) / max));
                    }
                    px.clear();
                    px.resize(n, [0.0; 4]);
                    self.espacio.rgb_lote(&c, &mut px);
                    sal.extend(px.iter().flat_map(|p| [a8(p[0]), a8(p[1]), a8(p[2])]));
                }
            }
        }
        if let Some(clave) = &self.clave {
            alfa.clear();
            alfa.extend((0..self.ancho).map(|i| {
                let tapa = clave.iter().enumerate().all(|(j, &(a, b))| (a..=b).contains(&muestra(i * self.nc + j)));
                if tapa { 0 } else { 255 }
            }));
        }
    }

    /// Reduce una fila de 1 bit opaca a `fila` (largo `ex.n + 1`). Devuelve `false` si toda la fila es fondo.
    fn fila_bits1(&self, datos: &[u8], xor_mask: u8, cols: &[(u32, f32, f32)], fila: &mut [f32]) -> bool {
        let full = self.ancho >> 3;
        let rem = self.ancho & 7;
        let mut iniciada = false;
        let mut procesar_byte = |by: usize, mut b: u8| {
            if !iniciada {
                fila.fill(0.0);
                iniciada = true;
            }
            let i0 = by << 3;
            while b != 0 {
                let bit = b.leading_zeros() as usize;
                b ^= 0x80u8 >> bit;
                let (c, w, z) = cols[i0 + bit];
                let c = c as usize;
                fila[c] += w;
                fila[c + 1] += z;
            }
        };
        let xor64 = u64::from_ne_bytes([xor_mask; 8]);
        let (bloques, cola) = datos[..full].as_chunks::<8>();
        for (bi, ch) in bloques.iter().enumerate() {
            if u64::from_ne_bytes(*ch) == xor64 {
                continue;
            }
            let base = bi << 3;
            for (j, &raw) in ch.iter().enumerate() {
                let b = raw ^ xor_mask;
                if b != 0 {
                    procesar_byte(base + j, b);
                }
            }
        }
        let base_cola = bloques.len() << 3;
        for (j, &raw) in cola.iter().enumerate() {
            let b = raw ^ xor_mask;
            if b != 0 {
                procesar_byte(base_cola + j, b);
            }
        }
        if rem != 0 {
            let mask = 0xFFu8 << (8 - rem);
            let b = (datos[full] ^ xor_mask) & mask;
            if b != 0 {
                procesar_byte(full, b);
            }
        }
        iniciada
    }

    /// Reduce una fila de 8 bits gris opaca a `fila` (largo `ex.n + 1`).
    fn fila_gris8(&self, datos: &[u8], tabla: Option<&[u8; 256]>, ex: &EjeX, fila: &mut [f32]) {
        fila.fill(0.0);
        match tabla {
            None => {
                for &(c, a, b, w) in &ex.tramos {
                    let mut s = 0u32;
                    for &p in &datos[a..b] {
                        s += p as u32;
                    }
                    fila[c] += s as f32 * w;
                }
                for &(i, c, w, z) in &ex.bordes {
                    let g = datos[i] as f32;
                    fila[c] += g * w;
                    fila[c + 1] += g * z;
                }
            }
            Some(t) => {
                for &(c, a, b, w) in &ex.tramos {
                    let mut s = 0u32;
                    for &p in &datos[a..b] {
                        s += t[p as usize] as u32;
                    }
                    fila[c] += s as f32 * w;
                }
                for &(i, c, w, z) in &ex.bordes {
                    let g = t[datos[i] as usize] as f32;
                    fila[c] += g * w;
                    fila[c + 1] += g * z;
                }
            }
        }
    }

    /// Reduce una fila RGB opaca a `fila` (largo `ex.n + 1`).
    fn fila_rgb_opaco(
        &self,
        datos: &[u8],
        ex: &EjeX,
        fila: &mut [[f32; 3]],
        rgb_buf: &mut Vec<u8>,
        alfa: &mut Vec<u8>,
    ) {
        fila.fill([0.0; 3]);
        if self.bits == 8
            && self.nc == 1
            && let Conversion::Tabla(t) = &self.conv
        {
            for &(c, a, b, w) in &ex.tramos {
                let mut s = [0u32; 3];
                for &idx in &datos[a..b] {
                    let p = t[idx as usize];
                    s[0] += p[0] as u32;
                    s[1] += p[1] as u32;
                    s[2] += p[2] as u32;
                }
                let f = &mut fila[c];
                f[0] += s[0] as f32 * w;
                f[1] += s[1] as f32 * w;
                f[2] += s[2] as f32 * w;
            }
            for &(i, c, w, z) in &ex.bordes {
                let p = t[datos[i] as usize];
                let (r, g, b) = (p[0] as f32, p[1] as f32, p[2] as f32);
                let f0 = &mut fila[c];
                f0[0] += r * w;
                f0[1] += g * w;
                f0[2] += b * w;
                let f1 = &mut fila[c + 1];
                f1[0] += r * z;
                f1[1] += g * z;
                f1[2] += b * z;
            }
            return;
        }
        let rgb: &[u8] = if matches!(self.conv, Conversion::Directa) {
            datos
        } else {
            self.convertir(datos, rgb_buf, alfa);
            rgb_buf
        };
        for &(c, a, b, w) in &ex.tramos {
            let mut s = [0u32; 3];
            for p in rgb[3 * a..3 * b].as_chunks::<3>().0 {
                s[0] += p[0] as u32;
                s[1] += p[1] as u32;
                s[2] += p[2] as u32;
            }
            let f = &mut fila[c];
            f[0] += s[0] as f32 * w;
            f[1] += s[1] as f32 * w;
            f[2] += s[2] as f32 * w;
        }
        for &(i, c, w, z) in &ex.bordes {
            let p = &rgb[3 * i..3 * i + 3];
            let (r, g, b) = (p[0] as f32, p[1] as f32, p[2] as f32);
            let f0 = &mut fila[c];
            f0[0] += r * w;
            f0[1] += g * w;
            f0[2] += b * w;
            let f1 = &mut fila[c + 1];
            f1[0] += r * z;
            f1[1] += g * z;
            f1[2] += b * z;
        }
    }

    /// Lee la imagen reduciéndola a la rejilla `ex` × `ey`: color (sin premultiplicar) y alfa de cada celda.
    pub fn reducir(&self, mut o: Box<dyn Origen + Send>, ex: &Eje, ey: &Eje, reparto: Reparto) -> Resultado<Textura> {
        let sin = || Error::new("sin memoria para la imagen");
        let celdas = ex.n.checked_mul(ey.n).filter(|&n| n <= TOPE_ENTERA).ok_or_else(sin)?;
        let por = self.por_fila();
        // Si un RGB cabe en los dos bloques de la tubería, pedirlo entero. Así se puede
        // repartir por filas de salida sin reservar además el acumulador de toda la página.
        let filas = if self.clave.is_none() && matches!(self.conv, Conversion::Directa) && self.alto <= 2 * BLOQUE / por {
            self.alto
        } else {
            (BLOQUE / por).clamp(1, self.alto)
        };
        let largo = filas * por;
        let (mut actual, otro) = (Vec::new(), Vec::new());
        actual.try_reserve_exact(largo).map_err(|_| sin())?;
        actual.resize(largo, 0);
        // Lee detrás de lo que ya hay hasta tener una fila entera. Da cuánto queda, y si se ha acabado.
        let lee = |o: &mut Box<dyn Origen + Send>, b: &mut Vec<u8>, mut hay: usize| -> (usize, bool) {
            while hay < por {
                match o.anexar(b, hay, filas * por - hay) {
                    Ok(0) | Err(_) => return (hay, true),
                    Ok(k) => hay += k,
                }
            }
            (hay, false)
        };
        let (hay, fin) = lee(&mut o, &mut actual, 0);
        if hay == 0 {
            let mut v = Vec::new();
            v.try_reserve_exact(celdas).map_err(|_| sin())?;
            v.resize(celdas, [0; 4]);
            return Ok(Textura::sola(ex.n, ey.n, Texeles::Bytes(v)));
        }

        let ejex = EjeX::new(self.ancho, ex);
        let modo = self.modo_reducir();

        // Si toda la imagen cabe en el primer bloque y no lleva máscara por clave, se reduce por
        // franjas de filas de destino directamente en el búfer RGBA: sin búfer `sumas` ni `Mutex`.
        let mut n0 = (hay / por).min(self.alto);
        if fin && n0 * por < hay && n0 < self.alto {
            n0 += 1;
            if actual.len() < n0 * por {
                actual.resize(n0 * por, 0);
            }
            actual[hay..n0 * por].fill(0);
        }
        let sigue0 = n0 < self.alto && !fin;
        if !sigue0 && !matches!(modo, Modo::ConClave) {
            return self.reducir_directo(&actual, n0, &ejex, ex, ey, &modo, reparto);
        }

        // Imagen grande en varios bloques (streaming) o con máscara por clave.
        match modo {
            Modo::Bits1 { xor_mask, base_c, alt_c, gris } => {
                self.reducir_streaming_f1(o, actual, otro, hay, fin, &ejex, ex, ey, reparto, |datos, fila| {
                    self.fila_bits1(datos, xor_mask, &ejex.cols, fila)
                }, |sumas, peso_y, v| {
                    convertir_bits1(sumas, &ejex.peso_x, peso_y, ex.n, base_c, alt_c, gris, v, reparto);
                })
            }
            Modo::Gris8 { tabla } => {
                self.reducir_streaming_f1(o, actual, otro, hay, fin, &ejex, ex, ey, reparto, |datos, fila| {
                    self.fila_gris8(datos, tabla.as_deref(), &ejex, fila);
                    true
                }, |sumas, peso_y, v| {
                    convertir_gris8(sumas, &ejex.peso_x, peso_y, ex.n, v, reparto);
                })
            }
            Modo::RgbOpaco => self.reducir_streaming_rgb3(o, actual, otro, hay, fin, &ejex, ex, ey, reparto),
            Modo::ConClave => self.reducir_streaming_clave(o, actual, otro, hay, fin, &ejex, ex, ey, reparto),
        }
    }

    /// Camino sin búfer intermedio ni `Mutex`: toda la imagen ya está en `datos[..n * por]`.
    #[allow(clippy::too_many_arguments)]
    fn reducir_directo(
        &self,
        datos: &[u8],
        n_filas: usize,
        ejex: &EjeX,
        ex: &Eje,
        ey: &Eje,
        modo: &Modo,
        reparto: Reparto,
    ) -> Resultado<Textura> {
        let sin = || Error::new("sin memoria para la imagen");
        let celdas = ex.n.checked_mul(ey.n).filter(|&n| n <= TOPE_ENTERA).ok_or_else(sin)?;
        let mut v: Vec<[u8; 4]> = Vec::new();
        v.try_reserve_exact(celdas).map_err(|_| sin())?;
        v.resize(celdas, [0; 4]);

        let por = self.por_fila();
        let mut filas_y: Vec<(usize, f32, f32)> = Vec::with_capacity(n_filas);
        let mut peso_y = vec![0.0f32; ey.n];
        let mut rangos_y = vec![(usize::MAX, 0usize); ey.n];
        for sy in 0..n_filas {
            let (f, w, z) = ey.de(sy);
            filas_y.push((f, w, z));
            if w > 0.0 && f < ey.n {
                peso_y[f] += w;
                let r = &mut rangos_y[f];
                r.0 = r.0.min(sy);
                r.1 = r.1.max(sy + 1);
            }
            if z > 0.0 && f + 1 < ey.n {
                peso_y[f + 1] += z;
                let r = &mut rangos_y[f + 1];
                r.0 = r.0.min(sy);
                r.1 = r.1.max(sy + 1);
            }
        }

        let strip_filas = (ey.n / 32).clamp(4, 128);
        const SUB: usize = 16;

        match modo {
            Modo::Bits1 { xor_mask, base_c, alt_c, gris } => {
                let (xor_mask, base_c, alt_c, gris) = (*xor_mask, *base_c, *alt_c, *gris);
                por_trozos(&mut v, strip_filas * ex.n, reparto, |k, sal| {
                    let dy0 = k * strip_filas;
                    let dy1 = (dy0 + sal.len() / ex.n).min(ey.n);
                    let mut fila_h = vec![0.0f32; ex.n + 1];
                    let mut acum = vec![0.0f32; SUB * ex.n];
                    let mut s0 = dy0;
                    while s0 < dy1 {
                        let s1 = (s0 + SUB).min(dy1);
                        let filas_sub = s1 - s0;
                        let (mut sy_ini, mut sy_fin) = (usize::MAX, 0usize);
                        for &(a, b) in &rangos_y[s0..s1] {
                            sy_ini = sy_ini.min(a);
                            sy_fin = sy_fin.max(b);
                        }
                        let buf = &mut acum[..filas_sub * ex.n];
                        buf.fill(0.0);
                        if sy_ini < sy_fin {
                            for (sy, &(f, w, z)) in filas_y[sy_ini..sy_fin].iter().enumerate() {
                                let sy = sy_ini + sy;
                                let toca0 = w > 0.0 && f >= s0 && f < s1;
                                let toca1 = z > 0.0 && f + 1 >= s0 && f + 1 < s1;
                                if !toca0 && !toca1 {
                                    continue;
                                }
                                if !self.fila_bits1(&datos[sy * por..][..por], xor_mask, &ejex.cols, &mut fila_h) {
                                    continue;
                                }
                                if toca0 {
                                    let dst = &mut buf[(f - s0) * ex.n..][..ex.n];
                                    for (d, &h) in dst.iter_mut().zip(&fila_h[..ex.n]) {
                                        *d += h * w;
                                    }
                                }
                                if toca1 {
                                    let dst = &mut buf[(f + 1 - s0) * ex.n..][..ex.n];
                                    for (d, &h) in dst.iter_mut().zip(&fila_h[..ex.n]) {
                                        *d += h * z;
                                    }
                                }
                            }
                        }
                        let sal_sub = &mut sal[(s0 - dy0) * ex.n..(s1 - dy0) * ex.n];
                        escribir_bits1_franja(buf, &ejex.peso_x, &peso_y[s0..s1], ex.n, base_c, alt_c, gris, sal_sub);
                        s0 = s1;
                    }
                });
            }
            Modo::Gris8 { tabla } => {
                por_trozos(&mut v, strip_filas * ex.n, reparto, |k, sal| {
                    let dy0 = k * strip_filas;
                    let dy1 = (dy0 + sal.len() / ex.n).min(ey.n);
                    let mut fila_h = vec![0.0f32; ex.n + 1];
                    let mut acum = vec![0.0f32; SUB * ex.n];
                    let mut s0 = dy0;
                    while s0 < dy1 {
                        let s1 = (s0 + SUB).min(dy1);
                        let filas_sub = s1 - s0;
                        let (mut sy_ini, mut sy_fin) = (usize::MAX, 0usize);
                        for &(a, b) in &rangos_y[s0..s1] {
                            sy_ini = sy_ini.min(a);
                            sy_fin = sy_fin.max(b);
                        }
                        let buf = &mut acum[..filas_sub * ex.n];
                        buf.fill(0.0);
                        if sy_ini < sy_fin {
                            for (sy, &(f, w, z)) in filas_y[sy_ini..sy_fin].iter().enumerate() {
                                let sy = sy_ini + sy;
                                let toca0 = w > 0.0 && f >= s0 && f < s1;
                                let toca1 = z > 0.0 && f + 1 >= s0 && f + 1 < s1;
                                if !toca0 && !toca1 {
                                    continue;
                                }
                                self.fila_gris8(&datos[sy * por..][..por], tabla.as_deref(), ejex, &mut fila_h);
                                if toca0 {
                                    let dst = &mut buf[(f - s0) * ex.n..][..ex.n];
                                    for (d, &h) in dst.iter_mut().zip(&fila_h[..ex.n]) {
                                        *d += h * w;
                                    }
                                }
                                if toca1 {
                                    let dst = &mut buf[(f + 1 - s0) * ex.n..][..ex.n];
                                    for (d, &h) in dst.iter_mut().zip(&fila_h[..ex.n]) {
                                        *d += h * z;
                                    }
                                }
                            }
                        }
                        let sal_sub = &mut sal[(s0 - dy0) * ex.n..(s1 - dy0) * ex.n];
                        escribir_gris8_franja(buf, &ejex.peso_x, &peso_y[s0..s1], ex.n, sal_sub);
                        s0 = s1;
                    }
                });
            }
            Modo::RgbOpaco => {
                por_trozos(&mut v, strip_filas * ex.n, reparto, |k, sal| {
                    let dy0 = k * strip_filas;
                    let dy1 = (dy0 + sal.len() / ex.n).min(ey.n);
                    let mut fila_h = vec![[0.0f32; 3]; ex.n + 1];
                    let mut acum = vec![[0.0f32; 3]; SUB * ex.n];
                    let mut rgb_buf = Vec::new();
                    let mut alfa_buf = Vec::new();
                    let mut s0 = dy0;
                    while s0 < dy1 {
                        let s1 = (s0 + SUB).min(dy1);
                        let filas_sub = s1 - s0;
                        let (mut sy_ini, mut sy_fin) = (usize::MAX, 0usize);
                        for &(a, b) in &rangos_y[s0..s1] {
                            sy_ini = sy_ini.min(a);
                            sy_fin = sy_fin.max(b);
                        }
                        let buf = &mut acum[..filas_sub * ex.n];
                        buf.fill([0.0; 3]);
                        if sy_ini < sy_fin {
                            for (sy, &(f, w, z)) in filas_y[sy_ini..sy_fin].iter().enumerate() {
                                let sy = sy_ini + sy;
                                let toca0 = w > 0.0 && f >= s0 && f < s1;
                                let toca1 = z > 0.0 && f + 1 >= s0 && f + 1 < s1;
                                if !toca0 && !toca1 {
                                    continue;
                                }
                                self.fila_rgb_opaco(&datos[sy * por..][..por], ejex, &mut fila_h, &mut rgb_buf, &mut alfa_buf);
                                if toca0 {
                                    let dst = &mut buf[(f - s0) * ex.n..][..ex.n];
                                    for (d, h) in dst.iter_mut().zip(&fila_h[..ex.n]) {
                                        d[0] += h[0] * w;
                                        d[1] += h[1] * w;
                                        d[2] += h[2] * w;
                                    }
                                }
                                if toca1 {
                                    let dst = &mut buf[(f + 1 - s0) * ex.n..][..ex.n];
                                    for (d, h) in dst.iter_mut().zip(&fila_h[..ex.n]) {
                                        d[0] += h[0] * z;
                                        d[1] += h[1] * z;
                                        d[2] += h[2] * z;
                                    }
                                }
                            }
                        }
                        let sal_sub = &mut sal[(s0 - dy0) * ex.n..(s1 - dy0) * ex.n];
                        escribir_rgb3_franja(buf, &ejex.peso_x, &peso_y[s0..s1], ex.n, sal_sub);
                        s0 = s1;
                    }
                });
            }
            Modo::ConClave => return Err(Error::new("modo no admitido en reducción directa")),
        }
        Ok(Textura::sola(ex.n, ey.n, Texeles::Bytes(v)))
    }

    /// Streaming de 1 canal (`f32`) por franjas de `Mutex` sin contención global.
    #[allow(clippy::too_many_arguments)]
    fn reducir_streaming_f1(
        &self,
        mut o: Box<dyn Origen + Send>,
        mut actual: Vec<u8>,
        mut otro: Vec<u8>,
        mut hay: usize,
        mut fin: bool,
        _ejex: &EjeX,
        ex: &Eje,
        ey: &Eje,
        reparto: Reparto,
        fila_fn: impl Fn(&[u8], &mut [f32]) -> bool + Sync,
        convertir_fn: impl Fn(&[f32], &[f32], &mut [[u8; 4]]),
    ) -> Resultado<Textura> {
        let sin = || Error::new("sin memoria para la imagen");
        let celdas = ex.n.checked_mul(ey.n).filter(|&n| n <= TOPE_ENTERA).ok_or_else(sin)?;
        let por = self.por_fila();
        let filas = (BLOQUE / por).clamp(1, self.alto);
        let mut sumas = Vec::new();
        sumas.try_reserve_exact(celdas).map_err(|_| sin())?;
        sumas.resize(celdas, 0.0f32);
        let filas_franja = (4096 / ex.n).max(1);
        let suma: Vec<Mutex<&mut [f32]>> = sumas.chunks_mut(filas_franja * ex.n).map(Mutex::new).collect();
        struct Trabajo {
            fila: Vec<f32>,
            pend: Vec<(usize, Vec<f32>)>,
        }
        let talleres: Mutex<Vec<Trabajo>> = Mutex::new(Vec::new());
        let lee = |o: &mut Box<dyn Origen + Send>, b: &mut Vec<u8>, mut hay: usize| -> (usize, bool) {
            while hay < por {
                match o.anexar(b, hay, filas * por - hay) {
                    Ok(0) | Err(_) => return (hay, true),
                    Ok(k) => hay += k,
                }
            }
            (hay, false)
        };
        let mut peso_y = vec![0.0f32; ey.n];
        let mut y0 = 0;
        while y0 < self.alto && hay > 0 {
            let mut n = (hay / por).min(self.alto - y0);
            if fin && n * por < hay && y0 + n < self.alto {
                n += 1;
                if actual.len() < n * por {
                    actual.resize(n * por, 0);
                }
                actual[hay..n * por].fill(0);
            }
            for y in 0..n {
                let (f, w, z) = ey.de(y0 + y);
                if w > 0.0 && f < ey.n {
                    peso_y[f] += w;
                }
                if z > 0.0 && f + 1 < ey.n {
                    peso_y[f + 1] += z;
                }
            }
            let sigue = y0 + n < self.alto && !fin;
            let resto = if sigue { hay - n * por } else { 0 };
            // Mientras se reduce un bloque se lee el siguiente en otro búfer, salvo si leer ya ocupa todos los hilos.
            let a_la_vez = sigue && !o.reparte();
            if a_la_vez {
                if otro.len() < resto {
                    otro.resize(resto, 0);
                }
                otro[..resto].copy_from_slice(&actual[n * por..][..resto]);
            }
            let leido = Mutex::new((&mut o, &mut otro, (0, true)));
            let parte = (n / 32).clamp(8, 64);
            let partes = n.div_ceil(parte);
            reparto(partes + a_la_vez as usize, &|k| {
                let k = if a_la_vez {
                    if k == 0 {
                        if let Ok(mut l) = leido.lock() {
                            let (o, b, r) = &mut *l;
                            *r = lee(o, b, resto);
                        }
                        return;
                    }
                    k - 1
                } else {
                    k
                };
                let r = k * parte..((k + 1) * parte).min(n);
                let mut t = talleres.lock().ok().and_then(|mut v| v.pop()).unwrap_or_else(|| Trabajo {
                    fila: vec![0.0; ex.n + 1],
                    pend: Vec::new(),
                });
                let mut usadas = 0usize;
                for y in r {
                    if !fila_fn(&actual[y * por..][..por], &mut t.fila) {
                        continue;
                    }
                    let (f, w, z) = ey.de(y0 + y);
                    for (f, w) in [(f, w), (f + 1, z)] {
                        if w <= 0.0 || f >= ey.n {
                            continue;
                        }
                        let idx = t.pend[..usadas].iter().position(|p| p.0 == f).unwrap_or_else(|| {
                            if usadas == t.pend.len() {
                                t.pend.push((f, vec![0.0; ex.n]));
                            } else {
                                t.pend[usadas].0 = f;
                                t.pend[usadas].1.fill(0.0);
                            }
                            let idx = usadas;
                            usadas += 1;
                            idx
                        });
                        for (s, &v) in t.pend[idx].1.iter_mut().zip(&t.fila[..ex.n]) {
                            *s += v * w;
                        }
                    }
                }
                for &(f, ref v) in &t.pend[..usadas] {
                    if let Ok(mut s) = suma[f / filas_franja].lock() {
                        for (s, &v) in s[(f % filas_franja) * ex.n..].iter_mut().zip(v) {
                            *s += v;
                        }
                    }
                }
                if let Ok(mut v) = talleres.lock() {
                    v.push(t);
                }
            });
            if !sigue {
                break;
            }
            let Ok((o, b, r)) = leido.into_inner() else { break };
            if a_la_vez {
                (hay, fin) = r;
                std::mem::swap(&mut actual, b);
            } else {
                actual.copy_within(n * por..n * por + resto, 0);
                (hay, fin) = lee(o, &mut actual, resto);
            }
            y0 += n;
        }
        if suma.iter().any(Mutex::is_poisoned) {
            return Err(Error::new("error al reducir la imagen"));
        }
        drop(suma);
        let mut v = Vec::new();
        v.try_reserve_exact(celdas).map_err(|_| sin())?;
        v.resize(celdas, [0; 4]);
        convertir_fn(&sumas, &peso_y, &mut v);
        Ok(Textura::sola(ex.n, ey.n, Texeles::Bytes(v)))
    }

    /// Streaming RGB opaco (`[f32; 3]`) por franjas de `Mutex` sin contención global.
    #[allow(clippy::too_many_arguments)]
    fn reducir_streaming_rgb3(
        &self,
        mut o: Box<dyn Origen + Send>,
        mut actual: Vec<u8>,
        mut otro: Vec<u8>,
        mut hay: usize,
        mut fin: bool,
        ejex: &EjeX,
        ex: &Eje,
        ey: &Eje,
        reparto: Reparto,
    ) -> Resultado<Textura> {
        let sin = || Error::new("sin memoria para la imagen");
        let celdas = ex.n.checked_mul(ey.n).filter(|&n| n <= TOPE_ENTERA).ok_or_else(sin)?;
        let por = self.por_fila();
        let filas = (BLOQUE / por).clamp(1, self.alto);
        let mut sumas = Vec::new();
        sumas.try_reserve_exact(celdas).map_err(|_| sin())?;
        sumas.resize(celdas, [0.0f32; 3]);
        let filas_franja = (4096 / ex.n).max(1);
        let suma: Vec<Mutex<&mut [[f32; 3]]>> = sumas.chunks_mut(filas_franja * ex.n).map(Mutex::new).collect();
        struct Trabajo {
            fila: Vec<[f32; 3]>,
            pend: Vec<(usize, Vec<[f32; 3]>)>,
            rgb: Vec<u8>,
            alfa: Vec<u8>,
        }
        let talleres: Mutex<Vec<Trabajo>> = Mutex::new(Vec::new());
        let lee = |o: &mut Box<dyn Origen + Send>, b: &mut Vec<u8>, mut hay: usize| -> (usize, bool) {
            while hay < por {
                match o.anexar(b, hay, filas * por - hay) {
                    Ok(0) | Err(_) => return (hay, true),
                    Ok(k) => hay += k,
                }
            }
            (hay, false)
        };
        let mut peso_y = vec![0.0f32; ey.n];
        let mut y0 = 0;
        while y0 < self.alto && hay > 0 {
            let mut n = (hay / por).min(self.alto - y0);
            if fin && n * por < hay && y0 + n < self.alto {
                n += 1;
                if actual.len() < n * por {
                    actual.resize(n * por, 0);
                }
                actual[hay..n * por].fill(0);
            }
            for y in 0..n {
                let (f, w, z) = ey.de(y0 + y);
                if w > 0.0 && f < ey.n {
                    peso_y[f] += w;
                }
                if z > 0.0 && f + 1 < ey.n {
                    peso_y[f + 1] += z;
                }
            }
            let sigue = y0 + n < self.alto && !fin;
            let resto = if sigue { hay - n * por } else { 0 };
            // Mientras se reduce un bloque se lee el siguiente en otro búfer, salvo si leer ya ocupa todos los hilos.
            let a_la_vez = sigue && !o.reparte();
            if a_la_vez {
                if otro.len() < resto {
                    otro.resize(resto, 0);
                }
                otro[..resto].copy_from_slice(&actual[n * por..][..resto]);
            }
            let leido = Mutex::new((&mut o, &mut otro, (0, true)));
            let parte = (n / 32).clamp(8, 64);
            let partes = n.div_ceil(parte);
            reparto(partes + a_la_vez as usize, &|k| {
                let k = if a_la_vez {
                    if k == 0 {
                        if let Ok(mut l) = leido.lock() {
                            let (o, b, r) = &mut *l;
                            *r = lee(o, b, resto);
                        }
                        return;
                    }
                    k - 1
                } else {
                    k
                };
                let r = k * parte..((k + 1) * parte).min(n);
                let mut t = talleres.lock().ok().and_then(|mut v| v.pop()).unwrap_or_else(|| Trabajo {
                    fila: vec![[0.0; 3]; ex.n + 1],
                    pend: Vec::new(),
                    rgb: Vec::new(),
                    alfa: Vec::new(),
                });
                let mut usadas = 0usize;
                for y in r {
                    self.fila_rgb_opaco(&actual[y * por..][..por], ejex, &mut t.fila, &mut t.rgb, &mut t.alfa);
                    let (f, w, z) = ey.de(y0 + y);
                    for (f, w) in [(f, w), (f + 1, z)] {
                        if w <= 0.0 || f >= ey.n {
                            continue;
                        }
                        let idx = t.pend[..usadas].iter().position(|p| p.0 == f).unwrap_or_else(|| {
                            if usadas == t.pend.len() {
                                t.pend.push((f, vec![[0.0; 3]; ex.n]));
                            } else {
                                t.pend[usadas].0 = f;
                                t.pend[usadas].1.fill([0.0; 3]);
                            }
                            let idx = usadas;
                            usadas += 1;
                            idx
                        });
                        for (s, v) in t.pend[idx].1.iter_mut().zip(&t.fila[..ex.n]) {
                            s[0] += v[0] * w;
                            s[1] += v[1] * w;
                            s[2] += v[2] * w;
                        }
                    }
                }
                for &(f, ref v) in &t.pend[..usadas] {
                    if let Ok(mut s) = suma[f / filas_franja].lock() {
                        for (s, v) in s[(f % filas_franja) * ex.n..].iter_mut().zip(v) {
                            s[0] += v[0];
                            s[1] += v[1];
                            s[2] += v[2];
                        }
                    }
                }
                if let Ok(mut v) = talleres.lock() {
                    v.push(t);
                }
            });
            if !sigue {
                break;
            }
            let Ok((o, b, r)) = leido.into_inner() else { break };
            if a_la_vez {
                (hay, fin) = r;
                std::mem::swap(&mut actual, b);
            } else {
                actual.copy_within(n * por..n * por + resto, 0);
                (hay, fin) = lee(o, &mut actual, resto);
            }
            y0 += n;
        }
        if suma.iter().any(Mutex::is_poisoned) {
            return Err(Error::new("error al reducir la imagen"));
        }
        drop(suma);
        let mut v = Vec::new();
        v.try_reserve_exact(celdas).map_err(|_| sin())?;
        v.resize(celdas, [0; 4]);
        let strip = (ey.n / 32).clamp(4, 128);
        por_trozos(&mut v, strip * ex.n, reparto, |k, sal| {
            let dy0 = k * strip;
            let dy1 = (dy0 + sal.len() / ex.n).min(ey.n);
            escribir_rgb3_franja(&sumas[dy0 * ex.n..dy1 * ex.n], &ejex.peso_x, &peso_y[dy0..dy1], ex.n, sal);
        });
        Ok(Textura::sola(ex.n, ey.n, Texeles::Bytes(v)))
    }

    /// Streaming general con máscara de color por clave (`[f32; 5]`) por franjas de `Mutex`.
    #[allow(clippy::too_many_arguments)]
    fn reducir_streaming_clave(
        &self,
        mut o: Box<dyn Origen + Send>,
        mut actual: Vec<u8>,
        mut otro: Vec<u8>,
        mut hay: usize,
        mut fin: bool,
        ejex: &EjeX,
        ex: &Eje,
        ey: &Eje,
        reparto: Reparto,
    ) -> Resultado<Textura> {
        let sin = || Error::new("sin memoria para la imagen");
        let celdas = ex.n.checked_mul(ey.n).filter(|&n| n <= TOPE_ENTERA).ok_or_else(sin)?;
        let por = self.por_fila();
        let filas = (BLOQUE / por).clamp(1, self.alto);
        let mut sumas = Vec::new();
        sumas.try_reserve_exact(celdas).map_err(|_| sin())?;
        sumas.resize(celdas, [0.0f32; 5]);
        let filas_franja = (4096 / ex.n).max(1);
        let suma: Vec<Mutex<&mut [[f32; 5]]>> = sumas.chunks_mut(filas_franja * ex.n).map(Mutex::new).collect();
        struct Trabajo {
            fila: Vec<[f32; 5]>,
            pend: Vec<(usize, Vec<[f32; 5]>)>,
            rgb: Vec<u8>,
            alfa: Vec<u8>,
        }
        let talleres: Mutex<Vec<Trabajo>> = Mutex::new(Vec::new());
        let lee = |o: &mut Box<dyn Origen + Send>, b: &mut Vec<u8>, mut hay: usize| -> (usize, bool) {
            while hay < por {
                match o.anexar(b, hay, filas * por - hay) {
                    Ok(0) | Err(_) => return (hay, true),
                    Ok(k) => hay += k,
                }
            }
            (hay, false)
        };
        let mut y0 = 0;
        while y0 < self.alto && hay > 0 {
            let mut n = (hay / por).min(self.alto - y0);
            if fin && n * por < hay && y0 + n < self.alto {
                n += 1;
                if actual.len() < n * por {
                    actual.resize(n * por, 0);
                }
                actual[hay..n * por].fill(0);
            }
            let sigue = y0 + n < self.alto && !fin;
            let resto = if sigue { hay - n * por } else { 0 };
            // Mientras se reduce un bloque se lee el siguiente en otro búfer, salvo si leer ya ocupa todos los hilos.
            let a_la_vez = sigue && !o.reparte();
            if a_la_vez {
                if otro.len() < resto {
                    otro.resize(resto, 0);
                }
                otro[..resto].copy_from_slice(&actual[n * por..][..resto]);
            }
            let leido = Mutex::new((&mut o, &mut otro, (0, true)));
            let parte = (n / 32).clamp(8, 64);
            let partes = n.div_ceil(parte);
            reparto(partes + a_la_vez as usize, &|k| {
                let k = if a_la_vez {
                    if k == 0 {
                        if let Ok(mut l) = leido.lock() {
                            let (o, b, r) = &mut *l;
                            *r = lee(o, b, resto);
                        }
                        return;
                    }
                    k - 1
                } else {
                    k
                };
                let r = k * parte..((k + 1) * parte).min(n);
                let mut t = talleres.lock().ok().and_then(|mut v| v.pop()).unwrap_or_else(|| Trabajo {
                    fila: vec![[0.0; 5]; ex.n],
                    pend: Vec::new(),
                    rgb: Vec::new(),
                    alfa: Vec::new(),
                });
                let mut usadas = 0usize;
                for y in r {
                    let fila_datos = &actual[y * por..][..por];
                    t.fila.fill([0.0; 5]);
                    self.convertir(fila_datos, &mut t.rgb, &mut t.alfa);
                    for (i, &(c, w, z)) in ejex.cols.iter().enumerate() {
                        let c = c as usize;
                        let a = t.alfa[i] as f32 * (1.0 / 255.0);
                        let p = &t.rgb[3 * i..3 * i + 3];
                        let v = [p[0] as f32 * a, p[1] as f32 * a, p[2] as f32 * a, a, 1.0];
                        for (c, w) in [(c, w), (c + 1, z)] {
                            if w > 0.0 && c < ex.n {
                                t.fila[c].iter_mut().zip(v).for_each(|(f, v)| *f += v * w);
                            }
                        }
                    }
                    let (f, w, z) = ey.de(y0 + y);
                    for (f, w) in [(f, w), (f + 1, z)] {
                        if w <= 0.0 || f >= ey.n {
                            continue;
                        }
                        let idx = t.pend[..usadas].iter().position(|p| p.0 == f).unwrap_or_else(|| {
                            if usadas == t.pend.len() {
                                t.pend.push((f, vec![[0.0; 5]; ex.n]));
                            } else {
                                t.pend[usadas].0 = f;
                                t.pend[usadas].1.fill([0.0; 5]);
                            }
                            let idx = usadas;
                            usadas += 1;
                            idx
                        });
                        for (s, v) in t.pend[idx].1.iter_mut().zip(&t.fila) {
                            s[0] += v[0] * w;
                            s[1] += v[1] * w;
                            s[2] += v[2] * w;
                            s[3] += v[3] * w;
                            s[4] += v[4] * w;
                        }
                    }
                }
                for &(f, ref v) in &t.pend[..usadas] {
                    if let Ok(mut s) = suma[f / filas_franja].lock() {
                        for (s, v) in s[(f % filas_franja) * ex.n..].iter_mut().zip(v) {
                            s[0] += v[0];
                            s[1] += v[1];
                            s[2] += v[2];
                            s[3] += v[3];
                            s[4] += v[4];
                        }
                    }
                }
                if let Ok(mut v) = talleres.lock() {
                    v.push(t);
                }
            });
            if !sigue {
                break;
            }
            let Ok((o, b, r)) = leido.into_inner() else { break };
            if a_la_vez {
                (hay, fin) = r;
                std::mem::swap(&mut actual, b);
            } else {
                actual.copy_within(n * por..n * por + resto, 0);
                (hay, fin) = lee(o, &mut actual, resto);
            }
            y0 += n;
        }
        if suma.iter().any(Mutex::is_poisoned) {
            return Err(Error::new("error al reducir la imagen"));
        }
        drop(suma);
        let mut v = Vec::new();
        v.try_reserve_exact(celdas).map_err(|_| sin())?;
        v.resize(celdas, [0; 4]);
        const LOTE: usize = 8192;
        por_trozos(&mut v, LOTE, reparto, |k, t| {
            for (p, s) in t.iter_mut().zip(&sumas[k * LOTE..]) {
                if s[3] <= 0.0 || s[4] <= 0.0 {
                    continue;
                }
                let k = 1.0 / (s[3] * 255.0);
                *p = [a8(s[0] * k), a8(s[1] * k), a8(s[2] * k), a8(s[3] / s[4])];
            }
        });
        Ok(Textura::sola(ex.n, ey.n, Texeles::Bytes(v)))
    }

    /// Texel a texel, sin sumar nada. Las filas que falten quedan transparentes.
    fn entera(&self, mut o: Box<dyn Origen + Send>, reparto: Reparto) -> Resultado<Textura> {
        let sin = || Error::new("sin memoria para la imagen");
        let (por, w) = (self.por_fila(), self.ancho);
        let n = w.checked_mul(self.alto).filter(|&n| n <= TOPE_ENTERA).ok_or_else(sin)?;
        let mut v: Vec<[u8; 4]> = Vec::new();
        v.try_reserve_exact(n).map_err(|_| sin())?;
        v.resize(n, [0; 4]);
        const FILAS: usize = 16;
        let filas = (BLOQUE / por).clamp(1, self.alto);
        let mut datos = Vec::new();
        datos.try_reserve_exact(filas * por).map_err(|_| sin())?;
        datos.resize(filas * por, 0);
        let sin_clave = self.clave.is_none();
        for sal in v.chunks_mut(filas * w) {
            let quiere = sal.len() / w * por;
            let mut hay = 0;
            while hay < quiere {
                match o.leer(&mut datos[hay..quiere]) {
                    Ok(0) | Err(_) => break,
                    Ok(k) => hay += k,
                }
            }
            // Lo que falte de una fila cortada queda a cero.
            let n = hay.div_ceil(por);
            datos[hay..n * por].fill(0);
            let partes: Vec<Mutex<&mut [[u8; 4]]>> = sal[..n * w].chunks_mut(FILAS * w).map(Mutex::new).collect();
            reparto(partes.len(), &|k| {
                let Ok(mut sal) = partes[k].lock() else {
                    return;
                };
                if sin_clave {
                    match (&self.conv, self.bits) {
                        (Conversion::Directa, _) => {
                            for (sal, fila) in sal.chunks_exact_mut(w).zip(datos[k * FILAS * por..].chunks_exact(por)) {
                                for (s, p) in sal.iter_mut().zip(fila[..w * 3].as_chunks::<3>().0) {
                                    *s = [p[0], p[1], p[2], 255];
                                }
                            }
                            return;
                        }
                        (Conversion::Tabla(t), 8) => {
                            for (sal, fila) in sal.chunks_exact_mut(w).zip(datos[k * FILAS * por..].chunks_exact(por)) {
                                for (s, &idx) in sal.iter_mut().zip(&fila[..w]) {
                                    let p = t[idx as usize];
                                    *s = [p[0], p[1], p[2], 255];
                                }
                            }
                            return;
                        }
                        (Conversion::Tabla(t), 4) => {
                            let pares = w / 2;
                            for (sal, fila) in sal.chunks_exact_mut(w).zip(datos[k * FILAS * por..].chunks_exact(por)) {
                                for (par, &b) in sal[..pares * 2].as_chunks_mut::<2>().0.iter_mut().zip(&fila[..pares]) {
                                    let p0 = t[(b >> 4) as usize];
                                    let p1 = t[(b & 0x0f) as usize];
                                    par[0] = [p0[0], p0[1], p0[2], 255];
                                    par[1] = [p1[0], p1[1], p1[2], 255];
                                }
                                if w & 1 != 0 {
                                    let p0 = t[(fila[pares] >> 4) as usize];
                                    sal[pares * 2] = [p0[0], p0[1], p0[2], 255];
                                }
                            }
                            return;
                        }
                        (Conversion::Tabla(t), 1) if t.len() >= 2 => {
                            let c0 = [t[0][0], t[0][1], t[0][2], 255];
                            let c1 = [t[1][0], t[1][1], t[1][2], 255];
                            let full = w >> 3;
                            let rem = w & 7;
                            for (sal, fila) in sal.chunks_exact_mut(w).zip(datos[k * FILAS * por..].chunks_exact(por)) {
                                for (chunk, &b) in sal[..full << 3].as_chunks_mut::<8>().0.iter_mut().zip(&fila[..full]) {
                                    if b == 0 {
                                        chunk.fill(c0);
                                    } else if b == 0xFF {
                                        chunk.fill(c1);
                                    } else {
                                        for (bit, s) in chunk.iter_mut().enumerate() {
                                            *s = if (b >> (7 - bit)) & 1 != 0 { c1 } else { c0 };
                                        }
                                    }
                                }
                                if rem != 0 {
                                    let b = fila[full];
                                    for (bit, s) in sal[full << 3..].iter_mut().enumerate() {
                                        *s = if (b >> (7 - bit)) & 1 != 0 { c1 } else { c0 };
                                    }
                                }
                            }
                            return;
                        }
                        _ => {}
                    }
                }
                let (mut rgb, mut alfa) = (Vec::new(), Vec::new());
                for (sal, datos) in sal.chunks_exact_mut(w).zip(datos[k * FILAS * por..].chunks_exact(por)) {
                    let rgb: &[u8] = if matches!(self.conv, Conversion::Directa) && sin_clave {
                        datos
                    } else {
                        self.convertir(datos, &mut rgb, &mut alfa);
                        &rgb
                    };
                    for (s, p) in sal.iter_mut().zip(rgb.as_chunks::<3>().0) {
                        *s = [p[0], p[1], p[2], 255];
                    }
                    if !sin_clave {
                        // Lo que no se pinta tampoco deja su color.
                        sal.iter_mut().zip(&alfa).filter(|(_, a)| **a == 0).for_each(|(s, _)| *s = [0; 4]);
                    }
                }
            });
            if hay < quiere {
                break;
            }
        }
        Ok(Textura::sola(w, self.alto, Texeles::Bytes(v)))
    }

    /// Entera, o reducida un número entero de veces por lado.
    pub fn cargar(&self, o: Box<dyn Origen + Send>, entre: (usize, usize), reparto: Reparto) -> Resultado<Textura> {
        if entre == (1, 1) {
            return self.entera(o, reparto);
        }
        let (w, h) = (self.ancho.div_ceil(entre.0), self.alto.div_ceil(entre.1));
        self.reducir(o, &Eje::entero(w, self.ancho), &Eje::entero(h, self.alto), reparto)
    }
}

#[allow(clippy::too_many_arguments)]
fn escribir_bits1_franja(
    sumas: &[f32],
    peso_x: &[f32],
    peso_y: &[f32],
    w: usize,
    base_c: [u8; 3],
    alt_c: [u8; 3],
    gris: bool,
    sal: &mut [[u8; 4]],
) {
    let base_px = [base_c[0], base_c[1], base_c[2], 255];
    if gris {
        let g0 = base_c[0] as f32;
        let dg = alt_c[0] as f32 - g0;
        for ((fila_s, &py), fila_sal) in sumas.chunks_exact(w).zip(peso_y).zip(sal.chunks_exact_mut(w)) {
            if py <= 0.0 {
                continue;
            }
            let inv_py = 1.0 / py;
            for ((&s, &px), dst) in fila_s.iter().zip(peso_x).zip(fila_sal) {
                if px <= 0.0 {
                    continue;
                }
                if s == 0.0 {
                    *dst = base_px;
                } else {
                    let g = a8_255(g0 + (s * inv_py / px) * dg);
                    *dst = [g, g, g, 255];
                }
            }
        }
    } else {
        let b0 = base_c.map(f32::from);
        let db = [alt_c[0] as f32 - b0[0], alt_c[1] as f32 - b0[1], alt_c[2] as f32 - b0[2]];
        for ((fila_s, &py), fila_sal) in sumas.chunks_exact(w).zip(peso_y).zip(sal.chunks_exact_mut(w)) {
            if py <= 0.0 {
                continue;
            }
            let inv_py = 1.0 / py;
            for ((&s, &px), dst) in fila_s.iter().zip(peso_x).zip(fila_sal) {
                if px <= 0.0 {
                    continue;
                }
                if s == 0.0 {
                    *dst = base_px;
                } else {
                    let f = s * inv_py / px;
                    *dst = [a8_255(b0[0] + f * db[0]), a8_255(b0[1] + f * db[1]), a8_255(b0[2] + f * db[2]), 255];
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn convertir_bits1(
    sumas: &[f32],
    peso_x: &[f32],
    peso_y: &[f32],
    w: usize,
    base_c: [u8; 3],
    alt_c: [u8; 3],
    gris: bool,
    v: &mut [[u8; 4]],
    reparto: Reparto,
) {
    let ey_n = peso_y.len();
    let strip = (ey_n / 32).clamp(4, 128);
    por_trozos(v, strip * w, reparto, |k, sal| {
        let dy0 = k * strip;
        let dy1 = (dy0 + sal.len() / w).min(ey_n);
        escribir_bits1_franja(&sumas[dy0 * w..dy1 * w], peso_x, &peso_y[dy0..dy1], w, base_c, alt_c, gris, sal);
    });
}

fn escribir_gris8_franja(sumas: &[f32], peso_x: &[f32], peso_y: &[f32], w: usize, sal: &mut [[u8; 4]]) {
    for ((fila_s, &py), fila_sal) in sumas.chunks_exact(w).zip(peso_y).zip(sal.chunks_exact_mut(w)) {
        if py <= 0.0 {
            continue;
        }
        let inv_py = 1.0 / py;
        for ((&s, &px), dst) in fila_s.iter().zip(peso_x).zip(fila_sal) {
            if px <= 0.0 {
                continue;
            }
            let g = a8_255(s * inv_py / px);
            *dst = [g, g, g, 255];
        }
    }
}

fn convertir_gris8(sumas: &[f32], peso_x: &[f32], peso_y: &[f32], w: usize, v: &mut [[u8; 4]], reparto: Reparto) {
    let ey_n = peso_y.len();
    let strip = (ey_n / 32).clamp(4, 128);
    por_trozos(v, strip * w, reparto, |k, sal| {
        let dy0 = k * strip;
        let dy1 = (dy0 + sal.len() / w).min(ey_n);
        escribir_gris8_franja(&sumas[dy0 * w..dy1 * w], peso_x, &peso_y[dy0..dy1], w, sal);
    });
}

fn escribir_rgb3_franja(sumas: &[[f32; 3]], peso_x: &[f32], peso_y: &[f32], w: usize, sal: &mut [[u8; 4]]) {
    for ((fila_s, &py), fila_sal) in sumas.chunks_exact(w).zip(peso_y).zip(sal.chunks_exact_mut(w)) {
        if py <= 0.0 {
            continue;
        }
        let inv_py = 1.0 / py;
        for ((s, &px), dst) in fila_s.iter().zip(peso_x).zip(fila_sal) {
            if px <= 0.0 {
                continue;
            }
            let k = inv_py / px;
            *dst = [a8_255(s[0] * k), a8_255(s[1] * k), a8_255(s[2] * k), 255];
        }
    }
}

/// Abre los datos de una imagen.
pub fn abrir(doc: &Documento, f: &Flujo) -> Resultado<Box<dyn Origen + Send>> {
    doc.abrir_flujo(f)
}

trait ComoNumeros {
    fn as_array_numeros(&self, doc: &Documento) -> Option<Vec<u32>>;
}

impl ComoNumeros for Objeto {
    fn as_array_numeros(&self, doc: &Documento) -> Option<Vec<u32>> {
        Some(self.como_array()?.iter().filter_map(|o| doc.numero(o)).map(|v| v.max(0.0) as u32).collect())
    }
}

#[cfg(test)]
mod pruebas {
    use super::*;
    use filtros::Propio;

    fn uno(n: usize, f: &(dyn Fn(usize) + Sync)) {
        (0..n).for_each(f);
    }

    fn reducir_referencia(rgb: &[[u8; 3]], w: usize, h: usize, ex: &Eje, ey: &Eje) -> Vec<[u8; 4]> {
        let mut s = vec![[0.0f32; 4]; ex.n * ey.n];
        for y in 0..h {
            let (fy, wy, zy) = ey.de(y);
            for x in 0..w {
                let (fx, wx, zx) = ex.de(x);
                let p = rgb[y * w + x];
                for (f, wv) in [(fy, wy), (fy + 1, zy)] {
                    if wv <= 0.0 || f >= ey.n {
                        continue;
                    }
                    for (c, wh) in [(fx, wx), (fx + 1, zx)] {
                        if wh <= 0.0 || c >= ex.n {
                            continue;
                        }
                        let w = wv * wh;
                        let dst = &mut s[f * ex.n + c];
                        dst[0] += p[0] as f32 * w;
                        dst[1] += p[1] as f32 * w;
                        dst[2] += p[2] as f32 * w;
                        dst[3] += w;
                    }
                }
            }
        }
        s.into_iter()
            .map(|c| {
                if c[3] <= 0.0 {
                    [0; 4]
                } else {
                    let k = 1.0 / c[3];
                    [a8_255(c[0] * k), a8_255(c[1] * k), a8_255(c[2] * k), 255]
                }
            })
            .collect()
    }

    #[test]
    fn reducir_bits1_y_gris_coincide_con_referencia() {
        let (w, h): (usize, usize) = (37, 29);
        let por = w.div_ceil(8);
        let mut datos = vec![0u8; por * h];
        let mut rgb = vec![[0u8; 3]; w * h];
        let (c0, c1) = ([255u8, 255, 255], [0u8, 0, 0]);
        for y in 0..h {
            for x in 0..w {
                let bit = ((x * 7 + y * 13) % 5 == 0) as u8;
                if bit != 0 {
                    datos[y * por + (x >> 3)] |= 0x80 >> (x & 7);
                }
                rgb[y * w + x] = if bit != 0 { c1 } else { c0 };
            }
        }
        let img = Imagen {
            ancho: w,
            alto: h,
            bits: 1,
            nc: 1,
            espacio: Arc::new(Espacio::Gris),
            conv: Conversion::Tabla(vec![c0, c1]),
            clave: None,
        };
        let ex = Eje { n: 23, a: 23.0 / w as f64, b: 0.0 };
        let ey = Eje { n: 19, a: -(19.0 / h as f64), b: 19.0 };
        let tex = img.reducir(Box::new(Propio::new(datos)), &ex, &ey, &uno).ok();
        let Some(tex) = tex else { panic!("fallo al reducir") };
        let Texeles::Bytes(got) = &tex.niveles[0].t else { panic!("esperaba bytes") };
        let esp = reducir_referencia(&rgb, w, h, &ex, &ey);
        for (a, b) in got.iter().zip(&esp) {
            for k in 0..4 {
                assert!((a[k] as i16 - b[k] as i16).abs() <= 1, "dif {a:?} vs {b:?}");
            }
        }
    }

    #[test]
    fn rgb_entre_uno_y_dos_bloques_coincide_con_lecturas_parciales() {
        struct PorPartes(Propio);
        impl Origen for PorPartes {
            fn leer(&mut self, buf: &mut [u8]) -> Result<usize, filtros::ErrorFiltro> {
                self.0.leer(buf)
            }
            fn anexar(&mut self, buf: &mut Vec<u8>, n: usize, quiere: usize) -> Result<usize, filtros::ErrorFiltro> {
                // Cortar dentro de una fila obliga a conservar su extremo para la siguiente lectura.
                self.0.anexar(buf, n, quiere.min(65537))
            }
        }
        let (w, h) = (1700, 1700);
        let img = Imagen {
            ancho: w,
            alto: h,
            bits: 8,
            nc: 3,
            espacio: Arc::new(Espacio::Rgb),
            conv: Conversion::Directa,
            clave: None,
        };
        let ex = Eje { n: 170, a: 0.1, b: 0.0 };
        let ey = Eje { n: 170, a: -0.1, b: 170.0 };
        let datos: Vec<_> = (0..w * h * 3).map(|i| (i / 51 + i % 3 * 73) as u8).collect();
        let entero = img.reducir(Box::new(Propio::new(datos.clone())), &ex, &ey, &uno).expect("entero");
        let parcial = img.reducir(Box::new(PorPartes(Propio::new(datos))), &ex, &ey, &uno).expect("parcial");
        let (Texeles::Bytes(a), Texeles::Bytes(b)) = (&entero.niveles[0].t, &parcial.niveles[0].t) else {
            panic!("esperaba bytes");
        };
        assert_eq!(a.len(), ex.n * ey.n);
        assert_eq!(b.len(), a.len());
        // Al sumar los pesos por partes cambia la agrupación de las operaciones en f32.
        // Admitir el mismo redondeo que al comparar con la referencia por área.
        for (i, (p, q)) in a.iter().zip(b).enumerate() {
            assert_eq!((p[3], q[3]), (255, 255));
            for k in 0..3 {
                assert!(p[k].abs_diff(q[k]) <= 1, "píxel {i}: {p:?} frente a {q:?}");
            }
        }
    }

    #[test]
    fn reducir_rgb_coincide_con_referencia() {
        let (w, h) = (31, 25);
        let mut datos = Vec::with_capacity(w * h * 3);
        let mut rgb = Vec::with_capacity(w * h);
        for y in 0..h {
            for x in 0..w {
                let p = [((x * 19 + y * 3) % 256) as u8, ((x * 5 + y * 11) % 256) as u8, ((x + y * 7) % 256) as u8];
                datos.extend_from_slice(&p);
                rgb.push(p);
            }
        }
        let img = Imagen {
            ancho: w,
            alto: h,
            bits: 8,
            nc: 3,
            espacio: Arc::new(Espacio::Rgb),
            conv: Conversion::Directa,
            clave: None,
        };
        let ex = Eje { n: 29, a: 29.0 / w as f64, b: 0.0 };
        let ey = Eje { n: 17, a: 17.0 / h as f64, b: 0.0 };
        let tex = img.reducir(Box::new(Propio::new(datos)), &ex, &ey, &uno).ok();
        let Some(tex) = tex else { panic!("fallo al reducir") };
        let Texeles::Bytes(got) = &tex.niveles[0].t else { panic!("esperaba bytes") };
        let esp = reducir_referencia(&rgb, w, h, &ex, &ey);
        for (a, b) in got.iter().zip(&esp) {
            for k in 0..4 {
                assert!((a[k] as i16 - b[k] as i16).abs() <= 1, "dif {a:?} vs {b:?}");
            }
        }
    }
}
