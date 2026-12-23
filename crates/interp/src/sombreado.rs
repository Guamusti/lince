//! Sombreados (ISO 32000-1, 8.7.4.5) como pintores: un color por píxel.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};

use funciones::Funcion;
use raster::{Caja, Capa, Matriz, Pintor, Punto, Px, Reparto};
use sintaxis::{Documento, Objeto};

use crate::color::{Espacio, cargar_funcion, entero, numeros};
use crate::malla::Datos;

pub enum Clase {
    /// Tipo 1: una función de (x, y), con su dominio y su matriz.
    Funcion([f64; 4], Matriz),
    /// Tipos 2 y 3: coordenadas, dominio de t y si se prolonga por cada lado.
    Axial([f64; 4], [f64; 2], [bool; 2]),
    Radial([f64; 6], [f64; 2], [bool; 2]),
    Malla(Datos),
}

pub struct Sombreado {
    pub clase: Clase,
    pub espacio: Arc<Espacio>,
    pub funcion: Option<Arc<Funcion>>,
    pub fondo: Option<[f32; 3]>,
    pub caja: Option<Caja>,
    /// Píxeles calculados en total entre todas las llamadas a este sombreado.
    hechos: AtomicUsize,
    tabla: OnceLock<Option<Tabla>>,
}

impl Sombreado {
    /// `espacio` traduce `/ColorSpace`, que puede ser el nombre de un recurso.
    pub fn cargar(
        doc: &Documento,
        o: &Objeto,
        espacio: impl FnOnce(&Objeto) -> Option<Arc<Espacio>>,
        reparto: Reparto,
    ) -> Option<Sombreado> {
        let v = doc.resolver(o).ok()?;
        let d = v.como_dic()?;
        let espacio = espacio(d.get(b"ColorSpace")?)?;
        let tipo = entero(doc, d, b"ShadingType")?;
        let funcion = match d.get(b"Function") {
            Some(f) => Some(Arc::new(cargar_funcion(doc, f, 0)?)),
            None => None,
        };
        let entradas = if tipo == 1 { 2 } else { 1 };
        if let Some(f) = &funcion
            && (f.dominio.len() != entradas || f.salidas() < espacio.componentes())
        {
            return None;
        }
        if tipo <= 3 && funcion.is_none() {
            return None;
        }
        let nums = |k: &[u8]| numeros(doc, d.get(k));
        let dominio = nums(b"Domain");
        let t: [f64; 2] = dominio.first_chunk().copied().unwrap_or([0.0, 1.0]);
        let prolonga = {
            let v = d.get(b"Extend").and_then(|o| doc.resolver(o).ok());
            let lado = |i: usize| {
                let e = v.as_ref().and_then(|v| v.como_array()).and_then(|a| a.get(i));
                e.and_then(|o| doc.resolver(o).ok()).is_some_and(|b| matches!(*b, Objeto::Bool(true)))
            };
            [lado(0), lado(1)]
        };
        let clase = match tipo {
            1 => {
                let m = nums(b"Matrix");
                let m = match m[..] {
                    [a, b, c, d, e, f] => Matriz::new(a, b, c, d, e, f),
                    _ => Matriz::IDENTIDAD,
                };
                Clase::Funcion(dominio.try_into().unwrap_or([0.0, 1.0, 0.0, 1.0]), m)
            }
            2 => Clase::Axial(nums(b"Coords").try_into().ok()?, t, prolonga),
            3 => Clase::Radial(nums(b"Coords").try_into().ok()?, t, prolonga),
            4..=7 => {
                let Objeto::Flujo(f) = &*v else { return None };
                let nc = if funcion.is_some() { 1 } else { espacio.componentes() };
                Clase::Malla(Datos::cargar(doc, d, f, tipo, nc, reparto)?)
            }
            _ => return None,
        };
        let fondo = nums(b"Background");
        let caja = match nums(b"BBox")[..] {
            [a, b, c, d] => Some(Caja::new(a.min(c), b.min(d), a.max(c), b.max(d))),
            _ => None,
        };
        let fondo = (!fondo.is_empty()).then(|| espacio.rgb(&fondo));
        Some(Sombreado {
            clase,
            espacio,
            funcion,
            fondo,
            caja,
            hechos: AtomicUsize::new(0),
            tabla: OnceLock::new(),
        })
    }

    /// Un pintor con `m` de su espacio a píxeles. Las mallas se dibujan ya, en el `marco`.
    pub fn pintor(
        self: &Arc<Self>,
        m: &Matriz,
        marco: (usize, usize, usize, usize),
        con_fondo: bool,
        fino: usize,
        reparto: Reparto,
    ) -> Option<Arc<dyn Pintor>> {
        let capa = match &self.clase {
            Clase::Malla(d) => Some(d.pintar(m, marco, &self.espacio, self.funcion.as_deref(), fino, reparto)?),
            _ => None,
        };
        let m = if let Clase::Funcion(_, n) = &self.clase { m.tras(n) } else { *m };
        let inv = m.inversa()?;
        let fondo = self.fondo.filter(|_| con_fondo);
        Some(Arc::new(Continuo { s: self.clone(), inv, fondo, capa }))
    }
}

struct Continuo {
    s: Arc<Sombreado>,
    /// De píxeles al espacio del sombreado.
    inv: Matriz,
    fondo: Option<[f32; 3]>,
    capa: Option<Capa>,
}

/// Los colores de un sombreado axial o radial a lo largo de t, para no evaluar su función en cada píxel. Entre dos
/// entradas se interpola solo donde se ha comprobado que el error no pasa de [`ERROR_TABLA`].
struct Tabla {
    /// El color al principio de cada intervalo, con un 1 si se puede interpolar en él, y lo que cambia a lo largo.
    v: Vec<(Px, Px)>,
    ini: f64,
    por: f64,
}

const PASOS_TABLA: usize = 1024;
/// Un cuarto de nivel de 8 bits.
const ERROR_TABLA: f64 = 1.0 / 1024.0;
/// Píxeles a partir de los que compensa.
const MINIMO_TABLA: usize = 4096;

impl Tabla {
    fn new(s: &Sombreado) -> Option<Tabla> {
        let (Clase::Axial(_, [a, b], _) | Clase::Radial(_, [a, b], _)) = s.clase else { return None };
        let f = s.funcion.as_ref().filter(|_| b > a)?;
        let cortes = f.trozos_curvos(a)?;
        // Los extremos de los intervalos y, en medio, sus mitades.
        let n = 2 * PASOS_TABLA + 1;
        let paso = (b - a) / (2 * PASOS_TABLA) as f64;
        let t: Vec<f64> = (0..n).map(|i| if i + 1 < n { a + paso * i as f64 } else { b }).collect();
        let (mut c, mut px) = (Vec::new(), vec![[0.0; 4]; n]);
        f.evaluar(n, &[t], &mut c);
        s.espacio.rgb_lote(&c, &mut px);
        // En la última entrada solo cae el final. Se comprueba la linealidad ya en sRGB,
        // lo que habilita la tabla también para DeviceCMYK, DeviceN, Separation, Lab y CalRGB.
        let mut v: Vec<(Px, Px)> = (0..=PASOS_TABLA)
            .map(|i| {
                let p = px[2 * i];
                let q = if i < PASOS_TABLA { px[2 * i + 2] } else { p };
                let vale = i == PASOS_TABLA
                    || (0..3).all(|k| ((p[k] + q[k]) * 0.5 - px[2 * i + 1][k]).abs() as f64 <= ERROR_TABLA / 2.0);
                ([p[0], p[1], p[2], vale as u8 as f32], [q[0] - p[0], q[1] - p[1], q[2] - p[2], 0.0])
            })
            .collect();
        let por = PASOS_TABLA as f64 / (b - a);
        for x in cortes {
            // Por si el redondeo lo deja al otro lado, también los de al lado.
            let i = ((x - a) * por).floor().clamp(-2.0, PASOS_TABLA as f64 + 1.0) as i64;
            for (j, v) in v.iter_mut().enumerate() {
                if (j as i64 - i).abs() <= 1 {
                    v.0[3] = 0.0;
                }
            }
        }
        Some(Tabla { v, ini: a, por })
    }

    /// El color en `t`; con alfa 0 si ahí no se puede interpolar.
    #[inline(always)]
    fn color(&self, t: f64) -> Px {
        let x = ((t - self.ini) * self.por) as f32;
        let i = x as usize;
        let Some((a, d)) = self.v.get(i) else { return [0.0; 4] };
        let f = x - i as f32;
        std::array::from_fn(|k| a[k] + d[k] * f)
    }
}

impl Pintor for Continuo {
    fn fila(&self, x0: usize, y: usize, sal: &mut [Px]) {
        if let Some(c) = &self.capa {
            de_capa(c, x0, y, sal);
        } else {
            self.calcular(x0, y, sal.len(), 1, sal);
        }
        self.con_fondo(sal);
    }

    fn bloque(&self, x0: usize, y0: usize, ancho: usize, alto: usize, sal: &mut [Px]) {
        if let Some(c) = &self.capa {
            for f in 0..alto {
                de_capa(c, x0, y0 + f, &mut sal[f * ancho..(f + 1) * ancho]);
            }
        } else {
            self.calcular(x0, y0, ancho, alto, sal);
        }
        self.con_fondo(sal);
    }
}

/// Copia una fila de una capa premultiplicada, sin premultiplicar.
pub fn de_capa(c: &Capa, x0: usize, y: usize, sal: &mut [Px]) {
    for (i, p) in sal.iter_mut().enumerate() {
        let x = x0 + i;
        *p = [0.0; 4];
        if x >= c.x0 && y >= c.y0 && x - c.x0 < c.ancho && y - c.y0 < c.alto {
            let q = c.px[(y - c.y0) * c.ancho + x - c.x0];
            if q[3] > 0.0 {
                let k = 1.0 / q[3];
                *p = [q[0] * k, q[1] * k, q[2] * k, q[3]];
            }
        }
    }
}

impl Continuo {
    fn con_fondo(&self, sal: &mut [Px]) {
        if let Some(f) = self.fondo {
            for p in sal {
                let a = p[3];
                *p = [f[0] + (p[0] - f[0]) * a, f[1] + (p[1] - f[1]) * a, f[2] + (p[2] - f[2]) * a, 1.0];
            }
        }
    }

    fn calcular(&self, x0: usize, y0: usize, ancho: usize, alto: usize, sal: &mut [Px]) {
        let total = ancho * alto;
        let tabla = match self.s.tabla.get() {
            Some(t) => t.as_ref(),
            None if self.s.hechos.fetch_add(total, Ordering::Relaxed) < MINIMO_TABLA => None,
            None => self.s.tabla.get_or_init(|| Tabla::new(&self.s)).as_ref(),
        };
        if tabla.is_some() {
            sal.fill([0.0; 4]);
        }
        // Solo se evalúan los píxeles que caen dentro; con la tabla, casi ninguno.
        let sitio = if tabla.is_some() { 0 } else { total };
        let mut donde: Vec<u32> = Vec::with_capacity(sitio);
        let dos = matches!(self.s.clase, Clase::Funcion(..));
        let mut ent: Vec<Vec<f64>> = (0..if dos { 2 } else { 1 }).map(|_| Vec::with_capacity(sitio)).collect();
        let mut ts = vec![f64::NAN; if dos { 0 } else { ancho }];
        for fy in 0..alto {
            let y = (y0 + fy) as f64 + 0.5;
            let base = fy * ancho;
            let punto = |i: usize| self.inv.aplicar(Punto::new((x0 + i) as f64 + 0.5, y));
            let d = match &self.s.clase {
                Clase::Funcion(d, _) => {
                    for i in 0..ancho {
                        let p = punto(i);
                        if p.x >= d[0] && p.x <= d[1] && p.y >= d[2] && p.y <= d[3] {
                            ent[0].push(p.x);
                            ent[1].push(p.y);
                            donde.push((base + i) as u32);
                        }
                    }
                    continue;
                }
                Clase::Axial(c, d, e) => {
                    axial(c, e, punto, &mut ts);
                    d
                }
                Clase::Radial(c, d, e) => {
                    radial(c, e, punto, &mut ts);
                    d
                }
                Clase::Malla(_) => continue,
            };
            for (i, t) in ts.iter().enumerate() {
                if t.is_nan() {
                    continue;
                }
                let t = d[0] + t * (d[1] - d[0]);
                if let Some(b) = tabla {
                    let c = b.color(t);
                    if c[3] == 1.0 {
                        sal[base + i] = c;
                        continue;
                    }
                }
                ent[0].push(t);
                donde.push((base + i) as u32);
            }
        }
        let mut comps = Vec::new();
        match &self.s.funcion {
            Some(f) if !donde.is_empty() => f.evaluar(donde.len(), &ent, &mut comps),
            _ => comps = ent,
        }
        if donde.is_empty() && tabla.is_some() {
            return;
        }
        if donde.len() == sal.len() {
            return self.s.espacio.rgb_lote(&comps, sal);
        }
        let mut cols = vec![[0.0; 4]; donde.len()];
        self.s.espacio.rgb_lote(&comps, &mut cols);
        if tabla.is_none() {
            sal.fill([0.0; 4]);
        }
        for (&i, c) in donde.iter().zip(cols) {
            sal[i as usize] = c;
        }
    }
}

/// La `s` de cada punto de una fila a lo largo del eje, entre 0 y 1; NaN donde no se pinta.
fn axial(c: &[f64; 4], prolonga: &[bool; 2], punto: impl Fn(usize) -> Punto, sal: &mut [f64]) {
    let (dx, dy) = (c[2] - c[0], c[3] - c[1]);
    let l = dx * dx + dy * dy;
    let vale = dentro(prolonga);
    for (i, s) in sal.iter_mut().enumerate() {
        let p = punto(i);
        // Con los dos extremos en el mismo sitio sale infinito o NaN, y no se pinta.
        *s = vale(((p.x - c[0]) * dx + (p.y - c[1]) * dy) / l);
    }
}

/// Lleva `s` al intervalo [0, 1] si el sombreado se prolonga por ese lado; si no, NaN.
#[inline(always)]
fn dentro(prolonga: &[bool; 2]) -> impl Fn(f64) -> f64 {
    let ini = if prolonga[0] { -f64::MAX } else { 0.0 };
    let fin = if prolonga[1] { f64::MAX } else { 1.0 };
    move |s| if (s >= ini) & (s <= fin) { s.clamp(0.0, 1.0) } else { f64::NAN }
}

/// Lo mismo con la circunferencia de mayor `s` que pasa por cada punto, de las que valen.
fn radial(c: &[f64; 6], prolonga: &[bool; 2], punto: impl Fn(usize) -> Punto, sal: &mut [f64]) {
    let [x0, y0, r0, x1, y1, r1] = *c;
    let (dx, dy, dr) = (x1 - x0, y1 - y0, r1 - r0);
    // |p − s·d| = r0 + s·dr
    let a = dx * dx + dy * dy - dr * dr;
    let dentro = dentro(prolonga);
    let vale = |s: f64| if r0 + s * dr >= 0.0 { dentro(s) } else { f64::NAN };
    let coefs = |i: usize| {
        let p = punto(i);
        let (px, py) = (p.x - x0, p.y - y0);
        (px * dx + py * dy + r0 * dr, px * px + py * py - r0 * r0)
    };
    if a.abs() <= 1e-12 * (dx * dx + dy * dy + dr * dr) {
        for (i, s) in sal.iter_mut().enumerate() {
            let (b, k) = coefs(i);
            *s = vale(k / (2.0 * b));
        }
        return;
    }
    // La raíz mayor es la de +√ si a > 0.
    let signo = a.signum();
    for (i, s) in sal.iter_mut().enumerate() {
        let (b, k) = coefs(i);
        // Sin solución la raíz es NaN, y las dos lo son.
        let q = (b * b - a * k).sqrt() * signo;
        let (mayor, menor) = (vale((b + q) / a), vale((b - q) / a));
        *s = if mayor.is_nan() { menor } else { mayor };
    }
}
