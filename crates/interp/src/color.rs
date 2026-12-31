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
            if tam.len() != dominio.len() || rango.is_empty() || tam.len() > TOPE_DIM || tam.contains(&0) {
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

/// Ganancia de punto precalculada en compilación para las 256 entradas de 8 bits por canal (R, G, B) y tinta (C, M, Y, K).
/// Ocupa 12 KiB en `.rodata`, cabe en L1 y elimina cualquier inicialización en frío.
const CURVAS_CMYK: [[[f32; 256]; 4]; 3] = {
    let mut t = [[[0.0f32; 256]; 4]; 3];
    let mut i = 0;
    while i < 3 {
        let mut j = 0;
        while j < 4 {
            let [a, b] = GANANCIA[i][j];
            let mut v = 0;
            while v < 256 {
                let x = (v as f64 / 255.0) as f32;
                t[i][j][v] = x + x * (1.0 - x) * (a + b * (1.0 - 2.0 * x));
                v += 1;
            }
            j += 1;
        }
        i += 1;
    }
    t
};

/// Pares `(base, delta)` de [`MEZCLAS`] a lo largo de K para ahorrar restas en la interpolación por lotes.
const MEZCLAS_K: [[f32; 16]; 3] = {
    let mut d = [[0.0f32; 16]; 3];
    let mut i = 0;
    while i < 3 {
        let mut j = 0;
        while j < 8 {
            d[i][2 * j] = MEZCLAS[i][2 * j];
            d[i][2 * j + 1] = MEZCLAS[i][2 * j + 1] - MEZCLAS[i][2 * j];
            j += 1;
        }
        i += 1;
    }
    d
};

#[inline(always)]
fn cmyk8_canal(i: usize, pc: f32, pm: f32, py: f32, pk: f32) -> u8 {
    let m = &MEZCLAS_K[i];
    let k0 = m[0] + m[1] * pk;
    let k1 = m[2] + m[3] * pk;
    let k2 = m[4] + m[5] * pk;
    let k3 = m[6] + m[7] * pk;
    let k4 = m[8] + m[9] * pk;
    let k5 = m[10] + m[11] * pk;
    let k6 = m[12] + m[13] * pk;
    let k7 = m[14] + m[15] * pk;
    let y0 = k0 + (k1 - k0) * py;
    let y1 = k2 + (k3 - k2) * py;
    let y2 = k4 + (k5 - k4) * py;
    let y3 = k6 + (k7 - k6) * py;
    let m0 = y0 + (y1 - y0) * pm;
    let m1 = y2 + (y3 - y2) * pm;
    let v = (m0 + (m1 - m0) * pc).clamp(0.0, 1.0);
    (v * v * 255.0 + 0.5) as u8
}

#[inline(always)]
fn cmyk8_uno(p: [u8; 4]) -> [u8; 3] {
    let (p0, p1, p2, p3) = (p[0] as usize, p[1] as usize, p[2] as usize, p[3] as usize);
    [
        cmyk8_canal(0, CURVAS_CMYK[0][0][p0], CURVAS_CMYK[0][1][p1], CURVAS_CMYK[0][2][p2], CURVAS_CMYK[0][3][p3]),
        cmyk8_canal(1, CURVAS_CMYK[1][0][p0], CURVAS_CMYK[1][1][p1], CURVAS_CMYK[1][2][p2], CURVAS_CMYK[1][3][p3]),
        cmyk8_canal(2, CURVAS_CMYK[2][0][p0], CURVAS_CMYK[2][1][p1], CURVAS_CMYK[2][2][p2], CURVAS_CMYK[2][3][p3]),
    ]
}

/// Convierte una fila de muestras CMYK de 8 bits a RGB de 8 bits (con `inv`: `/Decode [1 0 1 0 1 0 1 0]`).
/// Evalúa exactamente [`de_cmyk`] en grupos de 4 píxeles (vectorizable en SSE/NEON/WASM) apoyado en
/// curvas 1D precalculadas en compilación: coste en frío 0 y resultado exacto.
pub fn cmyk8_a_rgb8(fila: &[u8], inv: bool, sal: &mut Vec<u8>) {
    let inv_mask = if inv { 0xffu8 } else { 0u8 };
    let (pares, _) = fila.as_chunks::<4>();
    let base_sal = sal.len();
    sal.resize(base_sal + pares.len() * 3, 0);
    let dst_todo = sal[base_sal..].as_chunks_mut::<3>().0;
    let (bloques_ent, resto_ent) = pares.as_chunks::<4>();
    let (bloques_sal, resto_sal) = dst_todo.as_chunks_mut::<4>();
    let mut ant_in = [u8::MAX; 4];
    let mut ant_out = [0u8; 3];
    let mut hay_ant = false;
    for (ent, dst) in bloques_ent.iter().zip(bloques_sal.iter_mut()) {
        let p0 = ent[0];
        if p0 == ent[1] && p0 == ent[2] && p0 == ent[3] {
            let q = [p0[0] ^ inv_mask, p0[1] ^ inv_mask, p0[2] ^ inv_mask, p0[3] ^ inv_mask];
            let rgb = if hay_ant && q == ant_in {
                ant_out
            } else {
                let r = cmyk8_uno(q);
                ant_in = q;
                ant_out = r;
                hay_ant = true;
                r
            };
            *dst = [rgb; 4];
            continue;
        }
        let c_idx = [
            (ent[0][0] ^ inv_mask) as usize,
            (ent[1][0] ^ inv_mask) as usize,
            (ent[2][0] ^ inv_mask) as usize,
            (ent[3][0] ^ inv_mask) as usize,
        ];
        let m_idx = [
            (ent[0][1] ^ inv_mask) as usize,
            (ent[1][1] ^ inv_mask) as usize,
            (ent[2][1] ^ inv_mask) as usize,
            (ent[3][1] ^ inv_mask) as usize,
        ];
        let y_idx = [
            (ent[0][2] ^ inv_mask) as usize,
            (ent[1][2] ^ inv_mask) as usize,
            (ent[2][2] ^ inv_mask) as usize,
            (ent[3][2] ^ inv_mask) as usize,
        ];
        let k_idx = [
            (ent[0][3] ^ inv_mask) as usize,
            (ent[1][3] ^ inv_mask) as usize,
            (ent[2][3] ^ inv_mask) as usize,
            (ent[3][3] ^ inv_mask) as usize,
        ];
        let mut canales = [[0u8; 4]; 3];
        for i in 0..3 {
            let pc = [
                CURVAS_CMYK[i][0][c_idx[0]],
                CURVAS_CMYK[i][0][c_idx[1]],
                CURVAS_CMYK[i][0][c_idx[2]],
                CURVAS_CMYK[i][0][c_idx[3]],
            ];
            let pm = [
                CURVAS_CMYK[i][1][m_idx[0]],
                CURVAS_CMYK[i][1][m_idx[1]],
                CURVAS_CMYK[i][1][m_idx[2]],
                CURVAS_CMYK[i][1][m_idx[3]],
            ];
            let py = [
                CURVAS_CMYK[i][2][y_idx[0]],
                CURVAS_CMYK[i][2][y_idx[1]],
                CURVAS_CMYK[i][2][y_idx[2]],
                CURVAS_CMYK[i][2][y_idx[3]],
            ];
            let pk = [
                CURVAS_CMYK[i][3][k_idx[0]],
                CURVAS_CMYK[i][3][k_idx[1]],
                CURVAS_CMYK[i][3][k_idx[2]],
                CURVAS_CMYK[i][3][k_idx[3]],
            ];
            for k in 0..4 {
                canales[i][k] = cmyk8_canal(i, pc[k], pm[k], py[k], pk[k]);
            }
        }
        for k in 0..4 {
            dst[k] = [canales[0][k], canales[1][k], canales[2][k]];
        }
    }
    for (px, dst) in resto_ent.iter().zip(resto_sal.iter_mut()) {
        *dst = cmyk8_uno([px[0] ^ inv_mask, px[1] ^ inv_mask, px[2] ^ inv_mask, px[3] ^ inv_mask]);
    }
}

fn curva_srgb(v: f64) -> f32 {
    let v = v.clamp(0.0, 1.0);
    (if v <= 0.003_130_8 { 12.92 * v } else { 1.055 * v.powf(1.0 / 2.4) - 0.055 }) as f32
}

fn rgb_lineal([x, y, z]: [f64; 3]) -> [f64; 3] {
    [
        3.240_454_2 * x - 1.537_138_5 * y - 0.498_531_4 * z,
        -0.969_266 * x + 1.876_010_8 * y + 0.041_556 * z,
        0.055_643_4 * x - 0.204_025_9 * y + 1.057_225_2 * z,
    ]
}

/// De XYZ con blanco D65 a sRGB.
fn de_xyz(xyz: [f64; 3]) -> [f32; 3] {
    rgb_lineal(xyz).map(curva_srgb)
}

/// Contribuciones XYZ de cada muestra. El orden de suma y el redondeo a f32
/// antes de elevar a gamma son los mismos que en Espacio::rgb.
pub(crate) struct Calibrado8([[[f64; 3]; 256]; 3]);

impl Calibrado8 {
    pub fn nuevo(espacio: &Espacio, dec: &[(f64, f64)], bits: u32) -> Option<Box<Self>> {
        let Espacio::Calibrado { gris: false, gamma, m } = espacio else { return None };
        if bits != 8 || dec.len() != 3 {
            return None;
        }
        let mut tabla = Box::new(Self([[[0.0; 3]; 256]; 3]));
        for (i, &(a, b)) in dec.iter().enumerate() {
            for (j, xyz) in tabla.0[i].iter_mut().enumerate() {
                let v = (a + j as f64 * (b - a) / 255.0).clamp(0.0, 1.0) as f32;
                let c = (v as f64).powf(gamma[i]);
                *xyz = std::array::from_fn(|k| m[3 * i + k] * c);
            }
        }
        Some(tabla)
    }

    pub fn convertir(&self, fila: &[u8], sal: &mut Vec<u8>) {
        // La curva cuantizada es monótona. Si ambos extremos dan el mismo
        // byte, todo el intervalo lo da. En las fronteras se evalúa la curva.
        const N: usize = 8192;
        let byte = |v| (curva_srgb(v) * 255.0 + 0.5) as u8;
        static LIMITES: std::sync::LazyLock<[u8; N + 1]> = std::sync::LazyLock::new(|| {
            std::array::from_fn(|i| (curva_srgb(i as f64 / N as f64) * 255.0 + 0.5) as u8)
        });
        let limites = &*LIMITES;
        sal.resize(fila.len(), 0);
        for (&[r, g, b], dst) in fila.as_chunks::<3>().0.iter().zip(sal.as_chunks_mut::<3>().0) {
            let [a, b, c] = [self.0[0][r as usize], self.0[1][g as usize], self.0[2][b as usize]];
            let xyz = std::array::from_fn(|i| a[i] + b[i] + c[i]);
            *dst = rgb_lineal(xyz).map(|v| {
                let i = ((v * N as f64) as usize).min(N - 1);
                if limites[i] == limites[i + 1] { limites[i] } else { byte(v) }
            });
        }
    }
}

/// Perfiles ICC RGB de matriz con curvas de potencia. El PCS de ICC es XYZ D50.
/// Las LUT, las curvas muestreadas y las tablas truncadas conservan el espacio alternativo.
fn perfil_rgb(datos: &[u8]) -> Option<Espacio> {
    let entero = |b: &[u8]| Some(u32::from_be_bytes(b.get(..4)?.try_into().ok()?) as usize);
    let d = datos.get(..entero(datos)?)?;
    if d.get(36..40)? != b"acsp" || d.get(16..24)? != b"RGB XYZ " {
        return None;
    }
    let n = entero(d.get(128..)?)?;
    if n > 256 {
        return None;
    }
    let tabla = d.get(132..132 + 12 * n)?;
    if tabla.as_chunks::<12>().0.iter().any(|t| matches!(&t[..4], b"A2B0" | b"A2B1" | b"A2B2" | b"D2B0")) {
        return None;
    }
    let etiqueta = |nombre: &[u8; 4]| {
        let t = tabla.as_chunks::<12>().0.iter().find(|t| &t[..4] == nombre)?;
        let inicio = entero(&t[4..])?;
        if inicio < 132 + tabla.len() {
            return None;
        }
        d.get(inicio..)?.get(..entero(&t[8..])?)
    };
    let fijo = |b: &[u8]| Some(i32::from_be_bytes(b.get(..4)?.try_into().ok()?) as f64 / 65536.0);
    let mut m = [0.0; 9];
    let mut gamma = [1.0; 3];
    for (i, canal) in b"rgb".iter().copied().enumerate() {
        let curva = etiqueta(&[canal, b'T', b'R', b'C'])?;
        gamma[i] = match curva.get(..4)? {
            b"curv" => match entero(curva.get(8..)?)? {
                0 => 1.0,
                1 => u16::from_be_bytes(curva.get(12..14)?.try_into().ok()?) as f64 / 256.0,
                _ => return None,
            },
            b"para" if curva.get(8..10)? == [0, 0] => fijo(curva.get(12..)?)?,
            _ => return None,
        };
        let xyz = etiqueta(&[canal, b'X', b'Y', b'Z'])?;
        if xyz.get(..4)? != b"XYZ " || gamma[i] <= 0.0 {
            return None;
        }
        let (x, y, z) = (fijo(xyz.get(8..)?)?, fijo(xyz.get(12..)?)?, fijo(xyz.get(16..)?)?);
        // Adaptación cromática de Bradford de D50 a D65, una vez por columna.
        m[3 * i] = 0.9555766 * x - 0.0230393 * y + 0.0631636 * z;
        m[3 * i + 1] = -0.0282895 * x + 1.0099416 * y + 0.0210077 * z;
        m[3 * i + 2] = 0.0122982 * x - 0.0204830 * y + 1.3299098 * z;
    }
    Some(Espacio::Calibrado { gris: false, gamma, m })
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

/// Espacios por defecto vigentes (`/DefaultGray`, `/DefaultRGB`, `/DefaultCMYK`, ISO 32000-1, 8.6.5.6).
#[derive(Clone, Default)]
pub struct Defectos {
    pub gris: Option<Arc<Espacio>>,
    pub rgb: Option<Arc<Espacio>>,
    pub cmyk: Option<Arc<Espacio>>,
}

impl Defectos {
    pub fn hay_alguno(&self) -> bool {
        self.gris.is_some() || self.rgb.is_some() || self.cmyk.is_some()
    }

    pub fn sustituir(&self, n: &[u8]) -> Option<Arc<Espacio>> {
        match n {
            b"DeviceGray" => self.gris.clone(),
            b"DeviceRGB" => self.rgb.clone(),
            b"DeviceCMYK" => self.cmyk.clone(),
            _ => None,
        }
    }
}

impl Espacio {
    /// Lee un espacio: un nombre de dispositivo o un array. Los nombres de recursos los resuelve quien llama.
    pub fn cargar(doc: &Documento, o: &Objeto, nivel: usize, defectos: &Defectos) -> Option<Arc<Espacio>> {
        if nivel > TOPE_NIVEL {
            return None;
        }
        let v = doc.resolver(o).ok()?;
        if let Some(n) = v.como_nombre() {
            if let Some(e) = defectos.sustituir(n.bytes()) {
                return Some(e);
            }
            return Espacio::de_nombre(n.bytes()).map(Arc::new);
        }
        let a = v.como_array()?;
        let tipo = doc.resolver(a.first()?).ok()?;
        let tipo = tipo.como_nombre()?.bytes();
        let dic = |i: usize| a.get(i).and_then(|o| doc.dic(o).ok().flatten());
        Some(Arc::new(match tipo {
            b"ICCBased" => {
                let v = dic(1)?;
                let d = v.como_dic()?;
                let alt = d.get(b"Alternate").and_then(|o| Espacio::cargar(doc, o, nivel + 1, defectos));
                match (entero(doc, d, b"N"), alt) {
                    (_, Some(e)) if matches!(*e, Espacio::Lab { .. }) => return Some(e),
                    (Some(1), _) => Espacio::Gris,
                    (Some(3), _) => {
                        let perfil = doc.resolver(a.get(1)?).ok()?;
                        if let Objeto::Flujo(f) = &*perfil
                            && let Ok(datos) = doc.decodificar_entero(f, 64 << 10)
                            && let Some(e) = perfil_rgb(&datos)
                        {
                            return Some(Arc::new(e));
                        }
                        Espacio::Rgb
                    }
                    (Some(4), _) => Espacio::Cmyk,
                    (_, Some(e)) => return Some(e),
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
                let base = Espacio::cargar(doc, a.get(1)?, nivel + 1, defectos)?;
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
                let alterno = Espacio::cargar(doc, a.get(2)?, nivel + 1, defectos)?;
                if n == 0 || n > TOPE_DIM || f.dominio.len() < n || f.salidas() < alterno.componentes() {
                    return None;
                }
                Espacio::Tintas { n, alterno, f: Arc::new(f), nada }
            }
            b"Pattern" => {
                Espacio::Patron(a.get(1).and_then(|o| Espacio::cargar(doc, o, nivel + 1, defectos)))
            }
            otro => {
                if let Some(e) = defectos.sustituir(otro) {
                    return Some(e);
                }
                return Espacio::de_nombre(otro).map(Arc::new);
            }
        }))
    }

    pub fn de_nombre(n: &[u8]) -> Option<Espacio> {
        Some(match n {
            b"DeviceGray" => Espacio::Gris,
            b"DeviceRGB" => Espacio::Rgb,
            b"DeviceCMYK" => Espacio::Cmyk,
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

    #[test]
    fn perfil_lineal_con_curva_compartida_y_datos_truncados() {
        let mut d = vec![0u8; 280];
        d[..4].copy_from_slice(&280u32.to_be_bytes());
        d[16..24].copy_from_slice(b"RGB XYZ ");
        d[36..40].copy_from_slice(b"acsp");
        d[128..132].copy_from_slice(&6u32.to_be_bytes());
        // Primarias de sRGB adaptadas a D50, con una curva lineal para los tres canales.
        let primarias = [[0.436075, 0.222505, 0.013932], [0.385065, 0.716879, 0.097105], [0.143080, 0.060617, 0.714173]];
        for (i, canal) in b"rgb".iter().copied().enumerate() {
            let t = 132 + i * 24;
            let a = 204 + 20 * i;
            d[t..t + 4].copy_from_slice(&[canal, b'X', b'Y', b'Z']);
            d[t + 4..t + 8].copy_from_slice(&(a as u32).to_be_bytes());
            d[t + 8..t + 12].copy_from_slice(&20u32.to_be_bytes());
            d[t + 12..t + 16].copy_from_slice(&[canal, b'T', b'R', b'C']);
            d[t + 16..t + 20].copy_from_slice(&264u32.to_be_bytes());
            d[t + 20..t + 24].copy_from_slice(&14u32.to_be_bytes());
            d[a..a + 4].copy_from_slice(b"XYZ ");
            for (j, v) in primarias[i].iter().enumerate() {
                let b = a + 8 + 4 * j;
                d[b..b + 4].copy_from_slice(&((v * 65536.0) as i32).to_be_bytes());
            }
        }
        d[264..268].copy_from_slice(b"curv");
        d[275] = 1;
        d[276] = 1;
        let e = perfil_rgb(&d).expect("perfil lineal");
        assert!(e.rgb(&[0.5; 3]).iter().all(|v| (v - 0.73536).abs() < 0.001));
        for n in 0..d.len() {
            assert!(perfil_rgb(&d[..n]).is_none());
        }
        d[275] = 2;
        assert!(perfil_rgb(&d).is_none());
        d[275] = 1;
        d[136..140].copy_from_slice(&u32::MAX.to_be_bytes());
        assert!(perfil_rgb(&d).is_none());
    }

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
    fn calibrado_de_ocho_bits_respeta_decode_y_redondeo() {
        let espacio = Espacio::Calibrado {
            gris: false,
            gamma: [2.2, 1.8, 1.0],
            m: [0.41, 0.21, 0.02, 0.36, 0.72, 0.12, 0.18, 0.07, 0.95],
        };
        let fila: Vec<_> = (0..=u16::MAX).flat_map(|i| [i as u8, (i >> 8) as u8, (i % 251) as u8]).collect();
        for dec in [[(0.0, 1.0); 3], [(1.0, 0.0), (-0.2, 1.2), (0.25, 0.8)]] {
            let mut sal = Vec::new();
            Calibrado8::nuevo(&espacio, &dec, 8).expect("espacio calibrado").convertir(&fila, &mut sal);
            for (p, s) in fila.as_chunks::<3>().0.iter().zip(sal.as_chunks::<3>().0) {
                let v: [f64; 3] = std::array::from_fn(|i| {
                    let (a, b) = dec[i];
                    a + p[i] as f64 * (b - a) / 255.0
                });
                assert_eq!(*s, espacio.rgb(&v).map(|x| (x * 255.0 + 0.5) as u8));
            }
            assert!(Calibrado8::nuevo(&espacio, &dec, 16).is_none());
            assert!(Calibrado8::nuevo(&Espacio::Rgb, &dec, 8).is_none());
        }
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
        // Tramo plano de 4+ píxeles iguales y cola de longitud no múltiplo de 4.
        for _ in 0..8 {
            fila.extend_from_slice(&[64, 85, 128, 50]);
        }
        fila.extend_from_slice(&[12, 34, 56, 78, 200, 100, 50, 25]);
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
