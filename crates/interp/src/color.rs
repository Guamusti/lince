//! Espacios de color (ISO 32000-1, 8.6) y carga de funciones (7.10).

use std::sync::Arc;

use funciones::{Clase, Funcion, Muestras, Programa, TOPE_DIM};
use raster::Px;
use sintaxis::{Dic, Documento, Objeto};

/// Muestras totales (`f32`) acumuladas al cargar un árbol de funciones (evita explosiones en tipo 3 repetido).
const TOPE_MUESTRAS_FUNCION: usize = 24 << 20;
/// Bytes decodificados totales al cargar un árbol de funciones.
const TOPE_DATOS_FUNCION: usize = 64 << 20;
/// Nodos máximos en un árbol de funciones.
const TOPE_NODOS_FUNCION: usize = 4096;
/// Funciones o espacios unos dentro de otros.
const TOPE_NIVEL: usize = 8;

#[derive(Default)]
struct PresupuestoFuncion {
    muestras: usize,
    datos: usize,
    nodos: usize,
}

/// Los números de un array, o vacío.
pub fn numeros(doc: &Documento, o: Option<&Objeto>) -> Vec<f64> {
    let Some(v) = o.and_then(|o| doc.resolver(o).ok()) else { return vec![] };
    v.como_array().map_or(vec![], |a| a.iter().filter_map(|x| doc.numero(x)).collect())
}

fn parejas(v: &[f64]) -> Vec<(f64, f64)> {
    v.as_chunks::<2>().0.iter().map(|p| (p[0], p[1])).collect()
}

pub fn entero(doc: &Documento, d: &Dic, k: &[u8]) -> Option<i64> {
    d.get(k).and_then(|o| doc.resolver(o).ok()).and_then(|v| v.como_entero())
}

pub fn booleano(doc: &Documento, d: &Dic, k: &[u8]) -> bool {
    d.get(k).and_then(|o| doc.resolver(o).ok()).is_some_and(|v| matches!(*v, Objeto::Bool(true)))
}

/// Carga una función, o un array de ellas con las mismas entradas.
pub fn cargar_funcion(doc: &Documento, o: &Objeto, nivel: usize) -> Option<Funcion> {
    let mut presupuesto = PresupuestoFuncion::default();
    cargar_funcion_en(doc, o, nivel, &mut presupuesto)
}

fn cargar_funcion_en(doc: &Documento, o: &Objeto, nivel: usize, presupuesto: &mut PresupuestoFuncion) -> Option<Funcion> {
    if nivel > TOPE_NIVEL || presupuesto.nodos >= TOPE_NODOS_FUNCION {
        return None;
    }
    presupuesto.nodos += 1;
    let v = doc.resolver(o).ok()?;
    if let Some(a) = v.como_array() {
        if a.len() > TOPE_DIM {
            return None;
        }
        let mut fs: Vec<Funcion> = a
            .iter()
            .map(|x| cargar_funcion_en(doc, x, nivel + 1, presupuesto))
            .collect::<Option<_>>()?;
        if fs.len() == 1 {
            return fs.pop();
        }
        let dominio = fs.first()?.dominio.clone();
        return Some(Funcion { dominio, rango: vec![], clase: Clase::Varias(fs) });
    }
    if v.es_nombre(b"Identity") {
        return Some(Funcion { dominio: vec![(0.0, 1.0)], rango: vec![], clase: Clase::Identidad });
    }
    let d = v.como_dic()?;
    let dominio = parejas(&numeros(doc, d.get(b"Domain")));
    let rango = parejas(&numeros(doc, d.get(b"Range")));
    if dominio.is_empty() || dominio.len() > TOPE_DIM || rango.len() > TOPE_DIM {
        return None;
    }
    let datos = |presupuesto: &mut PresupuestoFuncion| match &*v {
        Objeto::Flujo(f) => {
            let tope = TOPE_DATOS_FUNCION.saturating_sub(presupuesto.datos);
            let bytes = doc.decodificar_entero(f, tope).ok()?;
            presupuesto.datos = presupuesto.datos.checked_add(bytes.len())?;
            Some(bytes)
        }
        _ => None,
    };
    let clase = match entero(doc, d, b"FunctionType")? {
        0 => {
            let tam: Vec<usize> = numeros(doc, d.get(b"Size")).iter().map(|&v| v.max(0.0) as usize).collect();
            if tam.len() != dominio.len() || rango.is_empty() || tam.len() > 8 || tam.contains(&0) {
                return None;
            }
            let n = tam.iter().try_fold(rango.len(), |a, &t| a.checked_mul(t))?;
            presupuesto.muestras = presupuesto.muestras.checked_add(n)?;
            if presupuesto.muestras > TOPE_MUESTRAS_FUNCION {
                return None;
            }
            let mut cod = parejas(&numeros(doc, d.get(b"Encode")));
            if cod.len() < tam.len() {
                cod = tam.iter().map(|&t| (0.0, t as f64 - 1.0)).collect();
            }
            let mut dec = parejas(&numeros(doc, d.get(b"Decode")));
            if dec.len() < rango.len() {
                dec = rango.clone();
            }
            dec.truncate(rango.len());
            let bits = entero(doc, d, b"BitsPerSample")? as usize;
            Clase::Muestras(Muestras::new(tam, bits, cod, &dec, &datos(presupuesto)?)?)
        }
        2 => {
            let o = |v: Vec<f64>, def| if v.is_empty() { vec![def] } else { v };
            let c0 = o(numeros(doc, d.get(b"C0")), 0.0);
            let mut c1 = o(numeros(doc, d.get(b"C1")), 1.0);
            c1.resize(c0.len(), 1.0);
            if c0.len() > TOPE_DIM {
                return None;
            }
            Clase::Exponencial { c0, c1, n: d.get(b"N").and_then(|n| doc.numero(n)).unwrap_or(1.0) }
        }
        3 => {
            let fs = doc.resolver(d.get(b"Functions")?).ok()?;
            let funciones: Vec<Funcion> = fs
                .como_array()?
                .iter()
                .map(|x| cargar_funcion_en(doc, x, nivel + 1, presupuesto))
                .collect::<Option<_>>()?;
            let limites = numeros(doc, d.get(b"Bounds"));
            let salidas = funciones.first()?.salidas();
            if limites.len() + 1 < funciones.len() || funciones.iter().any(|f| f.salidas() != salidas) {
                return None;
            }
            Clase::Tramos { funciones, limites, codifica: parejas(&numeros(doc, d.get(b"Encode"))) }
        }
        4 => {
            if rango.is_empty() {
                return None;
            }
            Clase::PostScript(Programa::new(&datos(presupuesto)?, &dominio, rango.len())?)
        }
        _ => return None,
    };
    Some(Funcion { dominio, rango, clase })
}

pub enum Espacio {
    Gris,
    Rgb,
    Cmyk,
    /// CalGray y CalRGB: gammas y matriz a XYZ (por columnas), ya adaptada al blanco D65.
    Calibrado { gris: bool, gamma: [f64; 3], m: [f64; 9] },
    Lab {
        rango: [f64; 4],
    },
    /// Paleta ya convertida a RGB.
    Indexado(Vec<[f32; 3]>),
    /// Separation y DeviceN: unas tintas que una función traduce a otro espacio.
    Tintas {
        n: usize,
        alterno: Arc<Espacio>,
        f: Arc<Funcion>,
        /// Todas las tintas son `/None`: no se ve.
        nada: bool,
    },
    /// Con el espacio de los mosaicos sin color, si lo hay.
    Patron(Option<Arc<Espacio>>),
}

/// Lo que engorda el punto de cada tinta (C, M, Y, K), visto por R, G y B: `x + x(1 − x)(a + b(1 − 2x))`.
const GANANCIA: [[[f32; 2]; 4]; 3] = [
    [[-0.9533, 0.4054], [0.458, 0.0894], [0.634, 0.3137], [-0.5439, 0.4282]],
    [[0.2345, -0.0269], [-0.7699, 0.6007], [0.2434, -0.3503], [-0.617, 0.4738]],
    [[0.8439, 0.1984], [-0.0275, -0.0273], [-0.6645, 0.4036], [-0.6498, 0.4688]],
];

/// Raíz del color de las 16 superposiciones de tintas macizas, en el orden de los bits CMYK.
const MEZCLAS: [[f32; 16]; 3] = [
    [
        1.0, 0.3692, 1.0085, 0.3622, 0.9539, 0.3747, 0.9631, 0.3188, -0.4345, -0.3956, -0.0386, -0.3733, 0.3628, -0.0524,
        0.4231, -0.0575,
    ],
    [
        1.0, 0.3542, 0.973, 0.3376, 0.2949, -0.0988, 0.3407, -0.0721, 0.8222, 0.287, 0.8054, 0.2807, 0.4008, -0.1928,
        0.4499, -0.1307,
    ],
    [
        1.0, 0.3589, 0.3015, -0.03, 0.7417, 0.1988, 0.3552, -0.2295, 0.9622, 0.3726, 0.5145, 0.036, 0.7504, 0.2089, 0.4627,
        -0.1256,
    ],
];

/// CMYK a sRGB como se vería impreso en offset (SWOP), que es lo que enseñan los demás lectores; la conversión sin perfil
/// de 10.3.5 da colores chillones. Es el modelo de Neugebauer con la corrección de Yule-Nielsen (n = 2): cada punto es una
/// mezcla de las 16 superposiciones posibles. Los números están ajustados por mínimos cuadrados.
#[inline]
fn de_cmyk(t: [f32; 4]) -> [f32; 3] {
    std::array::from_fn(|i| {
        let p: [f32; 4] = std::array::from_fn(|j| {
            let ([a, b], x) = (GANANCIA[i][j], t[j]);
            x + x * (1.0 - x) * (a + b * (1.0 - 2.0 * x))
        });
        let mezcla = |a: f32, b: f32, p: f32| a + (b - a) * p;
        let m = &MEZCLAS[i];
        let k: [f32; 8] = std::array::from_fn(|j| mezcla(m[2 * j], m[2 * j + 1], p[3]));
        let y: [f32; 4] = std::array::from_fn(|j| mezcla(k[2 * j], k[2 * j + 1], p[2]));
        let v = mezcla(mezcla(y[0], y[1], p[1]), mezcla(y[2], y[3], p[1]), p[0]).clamp(0.0, 1.0);
        v * v
    })
}

/// Convierte una fila de muestras CMYK de 8 bits a RGB de 8 bits (con `inv`: `/Decode [1 0 1 0 1 0 1 0]`),
/// mediante una tabla 4D de 17⁴ puntos con interpolación simplicial (5 lecturas por píxel, error ≤ 1/255).
pub fn cmyk8_a_rgb8(fila: &[u8], inv: bool, sal: &mut Vec<u8>) {
    const N: usize = 17;
    const SC: usize = N * N * N;
    const SM: usize = N * N;
    const SY: usize = N;
    const SK: usize = 1;
    static TABLA: std::sync::OnceLock<Vec<[u8; 3]>> = std::sync::OnceLock::new();
    let tab = TABLA.get_or_init(|| {
        let mut v = Vec::with_capacity(N * N * N * N);
        let eje = |i: usize| ((i * 16).min(255) as f32) * (1.0 / 255.0);
        for c in 0..N {
            let fc = eje(c);
            for m in 0..N {
                let fm = eje(m);
                for y in 0..N {
                    let fy = eje(y);
                    for k in 0..N {
                        let rgb = de_cmyk([fc, fm, fy, eje(k)]);
                        v.push(rgb.map(|x| (x.clamp(0.0, 1.0) * 255.0 + 0.5) as u8));
                    }
                }
            }
        }
        v
    });
    // Índice de celda (0..15) y fracción (0..=256) exactos para nodos en 0, 16, ..., 240, 255.
    const IDX: [(u8, u16); 256] = {
        let mut a = [(0u8, 0u16); 256];
        let mut x = 0usize;
        while x < 256 {
            a[x] = if x < 240 {
                ((x >> 4) as u8, ((x & 15) * 16) as u16)
            } else {
                (15, (((x - 240) * 256 + 7) / 15) as u16)
            };
            x += 1;
        }
        a
    };
    let mut ant_in = [u8::MAX; 4];
    let mut ant_out = [0u8; 3];
    let mut hay_ant = false;
    let inv_mask = if inv { 0xffu8 } else { 0u8 };
    let (pares, _) = fila.as_chunks::<4>();
    let base_sal = sal.len();
    sal.resize(base_sal + pares.len() * 3, 0);
    for (px, dst) in pares.iter().zip(sal[base_sal..].as_chunks_mut::<3>().0) {
        let p = [px[0] ^ inv_mask, px[1] ^ inv_mask, px[2] ^ inv_mask, px[3] ^ inv_mask];
        if hay_ant && p == ant_in {
            *dst = ant_out;
            continue;
        }
        let (ic, fc) = IDX[p[0] as usize];
        let (im, fm) = IDX[p[1] as usize];
        let (iy, fy) = IDX[p[2] as usize];
        let (ik, fk) = IDX[p[3] as usize];
        let mut base = ic as usize * SC + im as usize * SM + iy as usize * SY + ik as usize * SK;
        // Ordenar las 4 fracciones de mayor a menor (red de 5 comparaciones) para elegir el símplice de Kuhn.
        let mut d = [(fc as u32, SC), (fm as u32, SM), (fy as u32, SY), (fk as u32, SK)];
        if d[0].0 < d[1].0 { d.swap(0, 1); }
        if d[2].0 < d[3].0 { d.swap(2, 3); }
        if d[0].0 < d[2].0 { d.swap(0, 2); }
        if d[1].0 < d[3].0 { d.swap(1, 3); }
        if d[1].0 < d[2].0 { d.swap(1, 2); }
        let w = [256 - d[0].0, d[0].0 - d[1].0, d[1].0 - d[2].0, d[2].0 - d[3].0, d[3].0];
        let v0 = tab[base];
        base += d[0].1;
        let v1 = tab[base];
        base += d[1].1;
        let v2 = tab[base];
        base += d[2].1;
        let v3 = tab[base];
        base += d[3].1;
        let v4 = tab[base];
        let rgb = [
            ((v0[0] as u32 * w[0] + v1[0] as u32 * w[1] + v2[0] as u32 * w[2] + v3[0] as u32 * w[3] + v4[0] as u32 * w[4] + 128) >> 8) as u8,
            ((v0[1] as u32 * w[0] + v1[1] as u32 * w[1] + v2[1] as u32 * w[2] + v3[1] as u32 * w[3] + v4[1] as u32 * w[4] + 128) >> 8) as u8,
            ((v0[2] as u32 * w[0] + v1[2] as u32 * w[1] + v2[2] as u32 * w[2] + v3[2] as u32 * w[3] + v4[2] as u32 * w[4] + 128) >> 8) as u8,
        ];
        ant_in = p;
        ant_out = rgb;
        hay_ant = true;
        *dst = rgb;
    }
}

/// De XYZ con blanco D65 a sRGB.
fn de_xyz([x, y, z]: [f64; 3]) -> [f32; 3] {
    let s = |v: f64| {
        let v = v.clamp(0.0, 1.0);
        (if v <= 0.003_130_8 { 12.92 * v } else { 1.055 * v.powf(1.0 / 2.4) - 0.055 }) as f32
    };
    [
        s(3.240_454_2 * x - 1.537_138_5 * y - 0.498_531_4 * z),
        s(-0.969_266 * x + 1.876_010_8 * y + 0.041_556 * z),
        s(0.055_643_4 * x - 0.204_025_9 * y + 1.057_225_2 * z),
    ]
}

/// CalGray (10.3.2) y CalRGB (10.3.3). El blanco del espacio se lleva al de sRGB escalando XYZ.
fn calibrado(doc: &Documento, d: &Dic, gris: bool) -> Espacio {
    let blanco: [f64; 3] = numeros(doc, d.get(b"WhitePoint")).try_into().unwrap_or(D65);
    let blanco = if blanco.iter().all(|v| *v > 0.0) { blanco } else { D65 };
    let gamma = if gris {
        [d.get(b"Gamma").and_then(|o| doc.numero(o)).unwrap_or(1.0); 3]
    } else {
        numeros(doc, d.get(b"Gamma")).try_into().unwrap_or([1.0; 3])
    };
    let gamma = gamma.map(|g| if g > 0.0 { g } else { 1.0 });
    let m: [f64; 9] = numeros(doc, d.get(b"Matrix")).try_into().unwrap_or([1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0]);
    Espacio::Calibrado { gris, gamma, m: std::array::from_fn(|i| m[i] * D65[i % 3] / blanco[i % 3]) }
}

const D65: [f64; 3] = [0.950_47, 1.0, 1.088_83];

fn de_lab(c: [f64; 3], r: &[f64; 4]) -> [f32; 3] {
    let m = (c[0].clamp(0.0, 100.0) + 16.0) / 116.0;
    let l = m + c[1].clamp(r[0], r[1].max(r[0])) / 500.0;
    let n = m - c[2].clamp(r[2], r[3].max(r[2])) / 200.0;
    let g = |x: f64| if x >= 6.0 / 29.0 { x * x * x } else { 108.0 / 841.0 * (x - 4.0 / 29.0) };
    // Se adapta al blanco de sRGB (D65) escalando XYZ.
    let (x, y, z) = (g(l) * 0.950_47, g(m), g(n) * 1.088_83);
    de_xyz([x, y, z])
}

impl Espacio {
    /// Lee un espacio: un nombre de dispositivo o un array. Los nombres de recursos los resuelve quien llama.
    pub fn cargar(doc: &Documento, o: &Objeto, nivel: usize) -> Option<Espacio> {
        if nivel > TOPE_NIVEL {
            return None;
        }
        let v = doc.resolver(o).ok()?;
        if let Some(n) = v.como_nombre() {
            return Espacio::de_nombre(n.bytes());
        }
        let a = v.como_array()?;
        let tipo = doc.resolver(a.first()?).ok()?;
        let tipo = tipo.como_nombre()?.bytes();
        let dic = |i: usize| a.get(i).and_then(|o| doc.dic(o).ok().flatten());
        Some(match tipo {
            b"ICCBased" => {
                let v = dic(1)?;
                let d = v.como_dic()?;
                let alt = d.get(b"Alternate").and_then(|o| Espacio::cargar(doc, o, nivel + 1));
                match (entero(doc, d, b"N"), alt) {
                    (_, Some(e @ Espacio::Lab { .. })) => e,
                    (Some(1), _) => Espacio::Gris,
                    (Some(3), _) => Espacio::Rgb,
                    (Some(4), _) => Espacio::Cmyk,
                    (_, Some(e)) => e,
                    _ => return None,
                }
            }
            b"CalGray" | b"CalRGB" if a.len() > 1 => {
                calibrado(doc, dic(1)?.como_dic()?, tipo == b"CalGray")
            }
            b"Lab" => {
                let v = dic(1)?;
                let d = v.como_dic()?;
                Espacio::Lab {
                    rango: numeros(doc, d.get(b"Range")).try_into().unwrap_or([-100.0, 100.0, -100.0, 100.0]),
                }
            }
            b"Indexed" | b"I" => {
                let base = Espacio::cargar(doc, a.get(1)?, nivel + 1)?;
                let tope = doc.numero(a.get(2)?)?.clamp(0.0, 255.0) as usize;
                let t = doc.resolver(a.get(3)?).ok()?;
                let bytes = match &*t {
                    Objeto::Cadena(s) => s.clone(),
                    Objeto::Flujo(f) => doc.decodificar_entero(f, 1 << 20).ok()?,
                    _ => return None,
                };
                let k = base.componentes();
                let dec = base.decodifica(8);
                let paleta = (0..=tope)
                    .map(|i| {
                        let c: Vec<f64> = (0..k)
                            .map(|j| {
                                let b = bytes.get(i * k + j).copied().unwrap_or(0) as f64 / 255.0;
                                dec[j].0 + b * (dec[j].1 - dec[j].0)
                            })
                            .collect();
                        base.rgb(&c)
                    })
                    .collect();
                Espacio::Indexado(paleta)
            }
            b"Separation" | b"DeviceN" => {
                let nombres = doc.resolver(a.get(1)?).ok()?;
                let (n, nada) = match &*nombres {
                    Objeto::Array(v) => (v.len(), v.iter().all(|o| o.es_nombre(b"None"))),
                    o => (1, o.es_nombre(b"None")),
                };
                let f = cargar_funcion(doc, a.get(3)?, 0)?;
                let alterno = Arc::new(Espacio::cargar(doc, a.get(2)?, nivel + 1)?);
                if n == 0 || n > TOPE_DIM || f.dominio.len() < n || f.salidas() < alterno.componentes() {
                    return None;
                }
                Espacio::Tintas { n, alterno, f: Arc::new(f), nada }
            }
            b"Pattern" => {
                Espacio::Patron(a.get(1).and_then(|o| Espacio::cargar(doc, o, nivel + 1)).map(Arc::new))
            }
            otro => return Espacio::de_nombre(otro),
        })
    }

    pub fn de_nombre(n: &[u8]) -> Option<Espacio> {
        Some(match n {
            b"DeviceGray" | b"G" | b"CalGray" => Espacio::Gris,
            b"DeviceRGB" | b"RGB" | b"CalRGB" => Espacio::Rgb,
            b"DeviceCMYK" | b"CMYK" | b"CalCMYK" => Espacio::Cmyk,
            b"Pattern" => Espacio::Patron(None),
            _ => return None,
        })
    }

    /// Si es una tinta `/None`: lo que se pinta con ella no se ve.
    pub fn es_nada(&self) -> bool {
        matches!(self, Espacio::Tintas { nada: true, .. })
    }

    pub fn componentes(&self) -> usize {
        match self {
            Espacio::Gris | Espacio::Indexado(_) | Espacio::Calibrado { gris: true, .. } => 1,
            Espacio::Rgb | Espacio::Lab { .. } | Espacio::Calibrado { .. } => 3,
            Espacio::Cmyk => 4,
            Espacio::Tintas { n, .. } => *n,
            Espacio::Patron(b) => b.as_ref().map_or(0, |b| b.componentes()),
        }
    }

    pub fn inicial(&self) -> [f32; 3] {
        match self {
            Espacio::Tintas { n, .. } => self.rgb(&vec![1.0; *n]),
            Espacio::Cmyk => de_cmyk([0.0, 0.0, 0.0, 1.0]),
            Espacio::Lab { rango, .. } => self.rgb(&[0.0, rango[0].max(0.0), rango[2].max(0.0)]),
            _ => self.rgb(&[0.0; 3]),
        }
    }

    /// `/Decode` por defecto de una imagen de `bits` bits.
    pub fn decodifica(&self, bits: u32) -> Vec<(f64, f64)> {
        match self {
            Espacio::Indexado(_) => vec![(0.0, ((1u64 << bits) - 1) as f64)],
            Espacio::Lab { rango: r, .. } => vec![(0.0, 100.0), (r[0], r[1]), (r[2], r[3])],
            _ => vec![(0.0, 1.0); self.componentes()],
        }
    }

    pub fn rgb(&self, c: &[f64]) -> [f32; 3] {
        let v = |i: usize| c.get(i).copied().unwrap_or(0.0).clamp(0.0, 1.0) as f32;
        match self {
            Espacio::Gris => [v(0); 3],
            Espacio::Rgb => [v(0), v(1), v(2)],
            Espacio::Cmyk => de_cmyk([v(0), v(1), v(2), v(3)]),
            Espacio::Calibrado { gris: true, gamma, .. } => {
                let y = (v(0) as f64).powf(gamma[0]);
                de_xyz(D65.map(|b| b * y))
            }
            Espacio::Calibrado { gamma, m, .. } => {
                let c: [f64; 3] = std::array::from_fn(|i| (v(i) as f64).powf(gamma[i]));
                de_xyz(std::array::from_fn(|k| (0..3).map(|i| m[3 * i + k] * c[i]).sum()))
            }
            Espacio::Lab { rango } => {
                let v = |i: usize| c.get(i).copied().unwrap_or(0.0);
                de_lab([v(0), v(1), v(2)], rango)
            }
            Espacio::Indexado(p) => {
                let i = c.first().map_or(0.0, |v| v.max(0.0)) as usize;
                p.get(i.min(p.len().saturating_sub(1))).copied().unwrap_or([0.0; 3])
            }
            Espacio::Tintas { n, alterno, f, .. } => {
                let mut c = c.to_vec();
                c.resize(*n, 0.0);
                alterno.rgb(&f.en(&c))
            }
            Espacio::Patron(b) => b.as_ref().map_or([0.0; 3], |b| b.rgb(c)),
        }
    }

    /// Convierte `sal.len()` colores, dados por componentes.
    pub fn rgb_lote(&self, c: &[Vec<f64>], sal: &mut [Px]) {
        let u = |v: f64| v.clamp(0.0, 1.0) as f32;
        match (self, c) {
            (Espacio::Gris, [g, ..]) => {
                for (s, &g) in sal.iter_mut().zip(g) {
                    *s = [u(g), u(g), u(g), 1.0];
                }
            }
            (Espacio::Rgb, [r, g, b, ..]) => {
                for (((s, &r), &g), &b) in sal.iter_mut().zip(r).zip(g).zip(b) {
                    *s = [u(r), u(g), u(b), 1.0];
                }
            }
            (Espacio::Cmyk, [c, m, y, k, ..]) => {
                for ((((s, &c), &m), &y), &k) in sal.iter_mut().zip(c).zip(m).zip(y).zip(k) {
                    let [r, g, b] = de_cmyk([u(c), u(m), u(y), u(k)]);
                    *s = [r, g, b, 1.0];
                }
            }
            (Espacio::Tintas { n, alterno, f, .. }, _) if c.len() >= *n => {
                let mut t = Vec::new();
                f.evaluar(sal.len(), &c[..*n], &mut t);
                alterno.rgb_lote(&t, sal);
            }
            _ => {
                let mut v = vec![0.0; c.len()];
                for (i, s) in sal.iter_mut().enumerate() {
                    for (v, c) in v.iter_mut().zip(c) {
                        *v = c[i];
                    }
                    let [r, g, b] = self.rgb(&v);
                    *s = [r, g, b, 1.0];
                }
            }
        }
    }

    /// Si promediar componentes y convertir es lo mismo que convertir y promediar.
    pub fn es_lineal(&self) -> bool {
        matches!(self, Espacio::Gris | Espacio::Rgb)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Los colores de una imprenta (SWOP), que es lo que enseñan los demás lectores.
    #[test]
    fn cmyk_como_impreso() {
        for (t, rgb) in [
            ([0, 0, 0, 0], [255, 255, 255]),
            ([0, 0, 0, 100], [35, 31, 32]),
            ([0, 0, 0, 50], [147, 149, 152]),
            ([100, 0, 0, 0], [0, 174, 239]),
            ([0, 100, 0, 0], [236, 0, 140]),
            ([0, 0, 100, 0], [255, 242, 0]),
            ([0, 100, 100, 0], [237, 28, 36]),
            ([100, 0, 100, 0], [0, 166, 81]),
            ([100, 100, 0, 0], [46, 49, 146]),
            ([100, 100, 100, 100], [0, 0, 0]),
        ] {
            let c = t.map(|v| v as f64 / 100.0);
            let r = Espacio::Cmyk.rgb(&c).map(|v| v * 255.0);
            assert!(r.iter().zip(rgb).all(|(a, b)| (a - b as f32).abs() < 25.0), "{t:?}: {r:?} y no {rgb:?}");
            // Por lotes, lo mismo.
            let mut s = [[0.0; 4]];
            Espacio::Cmyk.rgb_lote(&c.map(|v| vec![v]), &mut s);
            assert_eq!(s[0][..3], Espacio::Cmyk.rgb(&c));
        }
        // El papel y los grises del texto, casi clavados, y más tinta nunca aclara.
        assert_eq!(Espacio::Cmyk.rgb(&[0.0; 4]), [1.0; 3]);
        let gris: Vec<f32> = (0..=50).map(|k| Espacio::Cmyk.rgb(&[0.0, 0.0, 0.0, k as f64 / 50.0])[1]).collect();
        assert!(gris.windows(2).all(|g| g[1] < g[0]));
        assert!((gris[50] * 255.0 - 31.0).abs() < 2.0);
    }

    #[test]
    fn cmyk8_igual_que_general() {
        let mut fila = Vec::new();
        for c in [0u8, 64, 128, 192, 255] {
            for m in [0u8, 85, 170, 255] {
                for y in [0u8, 128, 255] {
                    for k in [0u8, 50, 200, 255] {
                        fila.extend_from_slice(&[c, m, y, k]);
                    }
                }
            }
        }
        fila.extend_from_slice(&[64, 85, 128, 50, 64, 85, 128, 50]);
        for inv in [false, true] {
            let mut sal = Vec::new();
            cmyk8_a_rgb8(&fila, inv, &mut sal);
            assert_eq!(sal.len(), fila.len() / 4 * 3);
            for (px, rgb) in fila.as_chunks::<4>().0.iter().zip(sal.as_chunks::<3>().0) {
                let c = px.map(|v| (if inv { 255 - v } else { v }) as f64 / 255.0);
                let ref_rgb = Espacio::Cmyk.rgb(&c).map(|v| (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8);
                for i in 0..3 {
                    assert!(rgb[i].abs_diff(ref_rgb[i]) <= 1, "{px:?} inv={inv}: {rgb:?} vs {ref_rgb:?}");
                }
            }
        }
    }
}
