//! Imágenes (ISO 32000-1, 8.9). Las grandes se reducen según se descomprimen, por área exacta, sin tener
//! nunca la imagen entera en memoria; las pequeñas se decodifican una vez y se guardan.

use std::sync::{Arc, Mutex};

use filtros::Origen;
use raster::Reparto;
use sintaxis::{Dic, Documento, Error, Flujo, Objeto, Resultado};

use crate::color::{Espacio, booleano, entero, numeros};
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
    /// Alfa de una máscara: una tabla de un solo canal.
    General(Vec<(f64, f64)>),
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

fn a8(v: f32) -> u8 {
    (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8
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
        } else {
            Conversion::General(dec)
        };
        let clave = d.get(b"Mask").and_then(|m| doc.resolver(m).ok()).and_then(|m| {
            let v: Vec<u32> = m.as_array_numeros(doc)?;
            (v.len() >= 2 * nc).then(|| v.as_chunks::<2>().0[..nc].iter().map(|p| (p[0], p[1])).collect())
        });
        Some(Imagen { ancho, alto, bits, nc, espacio, conv, clave })
    }

    pub fn por_fila(&self) -> usize {
        (self.ancho * self.nc * self.bits as usize).div_ceil(8)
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
            Conversion::Tabla(t) => sal.extend((0..self.ancho).flat_map(|i| t[muestra(i) as usize])),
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

    /// Lee la imagen reduciéndola a la rejilla `ex` × `ey`: color (sin premultiplicar) y alfa de cada celda.
    pub fn reducir(&self, mut o: Box<dyn Origen + Send>, ex: &Eje, ey: &Eje, reparto: Reparto) -> Resultado<Textura> {
        let por = self.por_fila();
        let filas = (BLOQUE / por).clamp(1, self.alto);
        let sin = || Error::new("sin memoria para la imagen");
        let reservar = |n: usize| -> Resultado<Vec<u8>> {
            let mut v = Vec::new();
            v.try_reserve_exact(n).map_err(|_| sin())?;
            v.resize(n, 0);
            Ok(v)
        };
        let celdas = ex.n.checked_mul(ey.n).filter(|&n| n <= TOPE_ENTERA).ok_or_else(sin)?;
        // Suma de color por alfa, de alfa y de pesos.
        let suma: Mutex<Vec<[f32; 5]>> = Mutex::new(vec![[0.0; 5]; celdas]);
        let cols: Vec<(usize, f32, f32)> = (0..self.ancho).map(|i| ex.de(i)).collect();
        // Tramos de columnas que caen enteras en una celda: se suman en enteros, y aparte solo los bordes.
        let mut tramos: Vec<(usize, usize, usize, f32)> = Vec::new(); // celda, desde, hasta, peso
        let mut bordes: Vec<(usize, usize, f32, f32)> = Vec::new(); // columna, celda, peso, peso siguiente
        for (i, &(c, w, z)) in cols.iter().enumerate() {
            if z == 0.0 {
                match tramos.last_mut() {
                    Some(t) if t.0 == c && t.2 == i && t.3 == w => t.2 = i + 1,
                    _ => tramos.push((c, i, i + 1, w)),
                }
            } else {
                bordes.push((i, c, w, z));
            }
        }
        struct Trabajo {
            fila: Vec<[f32; 5]>,
            pend: Vec<(usize, Vec<[f32; 5]>)>,
            rgb: Vec<u8>,
            alfa: Vec<u8>,
        }
        let talleres: Mutex<Vec<Trabajo>> = Mutex::new(Vec::new());
        // Se pide sitio por adelantado para saber si lo hay; luego crece lo que pida cada lectura.
        let (mut actual, mut otro) = (reservar(filas * por)?, Vec::new());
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
        let (mut hay, mut fin) = lee(&mut o, &mut actual, 0);
        let mut y0 = 0;
        while y0 < self.alto && hay > 0 {
            let mut n = (hay / por).min(self.alto - y0);
            if fin && n * por < hay && y0 + n < self.alto {
                // Lo que falte de una fila cortada queda a cero.
                n += 1;
                if actual.len() < n * por {
                    actual.resize(n * por, 0);
                }
                actual[hay..n * por].fill(0);
            }
            let sigue = y0 + n < self.alto && !fin;
            // El trozo de fila que sobra va al principio de lo siguiente, que se lee mientras se suma esto.
            let resto = if sigue { hay - n * por } else { 0 };
            if otro.len() < resto {
                otro.resize(resto, 0);
            }
            otro[..resto].copy_from_slice(&actual[n * por..][..resto]);
            let a_la_vez = sigue && !o.reparte();
            let leido = Mutex::new((&mut o, &mut otro, (0, true)));
            const PARTE: usize = 4;
            let partes = n.div_ceil(PARTE);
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
                let r = k * PARTE..((k + 1) * PARTE).min(n);
                let mut t = talleres.lock().ok().and_then(|mut v| v.pop()).unwrap_or_else(|| Trabajo {
                    fila: vec![[0.0; 5]; ex.n],
                    pend: Vec::new(),
                    rgb: Vec::new(),
                    alfa: Vec::new(),
                });
                self.sumar(
                    &actual,
                    r,
                    y0,
                    &cols,
                    &tramos,
                    &bordes,
                    ex,
                    ey,
                    &suma,
                    &mut t.fila,
                    &mut t.pend,
                    &mut t.rgb,
                    &mut t.alfa,
                );
                if let Ok(mut v) = talleres.lock() {
                    v.push(t);
                }
            });
            if !sigue {
                break;
            }
            let Ok((o, b, r)) = leido.into_inner() else { break };
            (hay, fin) = if a_la_vez { r } else { lee(o, b, resto) };
            std::mem::swap(&mut actual, &mut otro);
            y0 += n;
        }
        let suma = suma.into_inner().map_err(|_| Error::new("error al reducir la imagen"))?;
        let v = suma
            .iter()
            .map(|s| {
                if s[3] <= 0.0 || s[4] <= 0.0 {
                    return [0; 4];
                }
                let k = 1.0 / (s[3] * 255.0);
                [a8(s[0] * k), a8(s[1] * k), a8(s[2] * k), a8(s[3] / s[4])]
            })
            .collect();
        Ok(Textura::sola(ex.n, ey.n, Texeles::Bytes(v)))
    }

    #[allow(clippy::too_many_arguments)]
    fn sumar(
        &self,
        datos: &[u8],
        filas: std::ops::Range<usize>,
        y0: usize,
        cols: &[(usize, f32, f32)],
        tramos: &[(usize, usize, usize, f32)],
        bordes: &[(usize, usize, f32, f32)],
        ex: &Eje,
        ey: &Eje,
        suma: &Mutex<Vec<[f32; 5]>>,
        fila: &mut [[f32; 5]],
        pend: &mut Vec<(usize, Vec<[f32; 5]>)>,
        rgb_buf: &mut Vec<u8>,
        alfa: &mut Vec<u8>,
    ) {
        let por = self.por_fila();
        let sin_clave = self.clave.is_none();
        let b1 = if self.bits == 1 && self.nc == 1 && sin_clave {
            match &self.conv {
                Conversion::Tabla(t) if t.len() >= 2 => Some((t[0], t[1])),
                _ => None,
            }
        } else {
            None
        };
        let mut usadas = 0usize;
        for y in filas {
            let datos = &datos[y * por..][..por];
            fila.fill([0.0; 5]);
            if let Some((c0, c1)) = b1 {
                let c0f = c0.map(f32::from);
                let c1f = c1.map(f32::from);
                for &(c, a, b, w) in tramos {
                    let unos = contar_unos(datos, a, b) as f32;
                    let n = (b - a) as f32;
                    let ceros = n - unos;
                    let f = &mut fila[c];
                    f[0] += (ceros * c0f[0] + unos * c1f[0]) * w;
                    f[1] += (ceros * c0f[1] + unos * c1f[1]) * w;
                    f[2] += (ceros * c0f[2] + unos * c1f[2]) * w;
                    f[3] += n * w;
                    f[4] += n * w;
                }
                for &(i, c, w, z) in bordes {
                    let p = if (datos[i >> 3] >> (7 - (i & 7))) & 1 != 0 { c1f } else { c0f };
                    if w > 0.0 && c < ex.n {
                        let f = &mut fila[c];
                        f[0] += p[0] * w;
                        f[1] += p[1] * w;
                        f[2] += p[2] * w;
                        f[3] += w;
                        f[4] += w;
                    }
                    if z > 0.0 && c + 1 < ex.n {
                        let f = &mut fila[c + 1];
                        f[0] += p[0] * z;
                        f[1] += p[1] * z;
                        f[2] += p[2] * z;
                        f[3] += z;
                        f[4] += z;
                    }
                }
            } else {
                let rgb: &[u8] = if matches!(self.conv, Conversion::Directa) && sin_clave {
                    datos
                } else {
                    self.convertir(datos, rgb_buf, alfa);
                    rgb_buf
                };
                if sin_clave {
                    for &(c, a, b, w) in tramos {
                        let mut s = [0u32; 3];
                        for p in rgb[3 * a..3 * b].as_chunks::<3>().0 {
                            s[0] += p[0] as u32;
                            s[1] += p[1] as u32;
                            s[2] += p[2] as u32;
                        }
                        let f = &mut fila[c];
                        let n = (b - a) as f32;
                        f[0] += s[0] as f32 * w;
                        f[1] += s[1] as f32 * w;
                        f[2] += s[2] as f32 * w;
                        f[3] += n * w;
                        f[4] += n * w;
                    }
                    for &(i, c, w, z) in bordes {
                        let p = &rgb[3 * i..3 * i + 3];
                        let (r, g, b) = (p[0] as f32, p[1] as f32, p[2] as f32);
                        if w > 0.0 && c < ex.n {
                            let f = &mut fila[c];
                            f[0] += r * w;
                            f[1] += g * w;
                            f[2] += b * w;
                            f[3] += w;
                            f[4] += w;
                        }
                        if z > 0.0 && c + 1 < ex.n {
                            let f = &mut fila[c + 1];
                            f[0] += r * z;
                            f[1] += g * z;
                            f[2] += b * z;
                            f[3] += z;
                            f[4] += z;
                        }
                    }
                } else {
                    for (i, &(c, w, z)) in cols.iter().enumerate() {
                        let a = alfa[i] as f32 * (1.0 / 255.0);
                        let p = &rgb[3 * i..3 * i + 3];
                        let v = [p[0] as f32 * a, p[1] as f32 * a, p[2] as f32 * a, a, 1.0];
                        for (c, w) in [(c, w), (c + 1, z)] {
                            if w > 0.0 && c < ex.n {
                                fila[c].iter_mut().zip(v).for_each(|(f, v)| *f += v * w);
                            }
                        }
                    }
                }
            }
            let (f, w, z) = ey.de(y0 + y);
            for (f, w) in [(f, w), (f + 1, z)] {
                if w <= 0.0 || f >= ey.n {
                    continue;
                }
                let k = pend[..usadas].iter().position(|p| p.0 == f).unwrap_or_else(|| {
                    if usadas == pend.len() {
                        pend.push((f, vec![[0.0; 5]; ex.n]));
                    } else {
                        pend[usadas].0 = f;
                        pend[usadas].1.fill([0.0; 5]);
                    }
                    let k = usadas;
                    usadas += 1;
                    k
                });
                for (s, v) in pend[k].1.iter_mut().zip(fila.iter()) {
                    s[0] += v[0] * w;
                    s[1] += v[1] * w;
                    s[2] += v[2] * w;
                    s[3] += v[3] * w;
                    s[4] += v[4] * w;
                }
            }
        }
        if let Ok(mut s) = suma.lock() {
            for (f, v) in &pend[..usadas] {
                for (s, v) in s[f * ex.n..].iter_mut().zip(v) {
                    s[0] += v[0];
                    s[1] += v[1];
                    s[2] += v[2];
                    s[3] += v[3];
                    s[4] += v[4];
                }
            }
        }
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
                let (mut rgb, mut alfa) = (Vec::new(), Vec::new());
                for (sal, datos) in sal.chunks_exact_mut(w).zip(datos[k * FILAS * por..].chunks_exact(por)) {
                    let rgb: &[u8] = if matches!(self.conv, Conversion::Directa) && self.clave.is_none() {
                        datos
                    } else {
                        self.convertir(datos, &mut rgb, &mut alfa);
                        &rgb
                    };
                    for (s, p) in sal.iter_mut().zip(rgb.as_chunks::<3>().0) {
                        *s = [p[0], p[1], p[2], 255];
                    }
                    if self.clave.is_some() {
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

/// Cuenta bits a 1 en el rango de bits `[a, b)` de una fila empaquetada MSB primero.
#[inline]
fn contar_unos(datos: &[u8], a: usize, b: usize) -> u32 {
    if a >= b {
        return 0;
    }
    let (ba, bb) = (a >> 3, (b - 1) >> 3);
    let ma = 0xffu8 >> (a & 7);
    let mb = 0xffu8 << (7 - ((b - 1) & 7));
    if ba == bb {
        return (datos[ba] & ma & mb).count_ones();
    }
    let mut s = (datos[ba] & ma).count_ones() + (datos[bb] & mb).count_ones();
    for &byte in &datos[ba + 1..bb] {
        s += byte.count_ones();
    }
    s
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
