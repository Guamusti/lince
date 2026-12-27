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
        let pasos_funcion = match &self.clase {
            Clase::Funcion(_, n) => InversaAfin::de(m).zip(InversaAfin::de(n)),
            _ => None,
        };
        let m_tot = if let Clase::Funcion(_, n) = &self.clase { m.tras(n) } else { *m };
        let inv = m_tot.inversa()?;
        let fondo = self.fondo.filter(|_| con_fondo);
        Some(Arc::new(Continuo { s: self.clone(), inv, pasos_funcion, fondo, capa }))
    }
}

/// Inversa afín `p ↦ A⁻¹·(p − t)` evaluada restando primero la traslación y dividiendo directamente
/// para evitar cancelación catastrófica y el doble redondeo de multiplicar por `1/det`.
#[derive(Clone, Copy)]
enum InversaAfin {
    Diagonal { e: f64, f: f64, a: f64, d: f64 },
    AntiDiagonal { e: f64, f: f64, b: f64, c: f64 },
}

impl InversaAfin {
    fn de(m: &Matriz) -> Option<Self> {
        let det = m.det();
        if det == 0.0 || !det.is_finite() || !m.es_finita() {
            return None;
        }
        if m.b == 0.0 && m.c == 0.0 {
            if !(1.0 / m.a).is_finite() || !(1.0 / m.d).is_finite() {
                return None;
            }
            Some(Self::Diagonal { e: m.e, f: m.f, a: m.a, d: m.d })
        } else if m.a == 0.0 && m.d == 0.0 {
            if !(1.0 / m.b).is_finite() || !(1.0 / m.c).is_finite() {
                return None;
            }
            Some(Self::AntiDiagonal { e: m.e, f: m.f, b: m.b, c: m.c })
        } else {
            // Con cizalla o rotación arbitraria se usa la inversa compuesta.
            None
        }
    }

    #[inline(always)]
    fn aplicar(&self, p: Punto) -> Punto {
        match *self {
            Self::Diagonal { e, f, a, d } => Punto::new((p.x - e) / a, (p.y - f) / d),
            Self::AntiDiagonal { e, f, b, c } => Punto::new((p.y - f) / b, (p.x - e) / c),
        }
    }
}

struct Continuo {
    s: Arc<Sombreado>,
    /// De píxeles al espacio del sombreado.
    inv: Matriz,
    /// Inversas separadas (`ctm⁻¹` y `Matrix⁻¹`) para sombreados tipo 1 sin cancelación numérica.
    pasos_funcion: Option<(InversaAfin, InversaAfin)>,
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
    /// `true` cuando todos los intervalos de la tabla son válidos y nunca hace falta evaluar la función.
    toda_valida: bool,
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
            // Los extremos del dominio (`x <= a` o `x >= b`) no caen dentro de ningún intervalo abierto.
            if x <= a || x >= b {
                continue;
            }
            // Por si el redondeo lo deja al otro lado, también los de al lado.
            let i = ((x - a) * por).floor().clamp(-2.0, PASOS_TABLA as f64 + 1.0) as i64;
            for (j, v) in v.iter_mut().enumerate() {
                if (j as i64 - i).abs() <= 1 {
                    v.0[3] = 0.0;
                }
            }
        }
        let toda_valida = v.iter().all(|(a, _)| a[3] == 1.0);
        Some(Tabla { v, ini: a, por, toda_valida })
    }

    /// El color en `t`; con alfa 0 si ahí no se puede interpolar.
    #[inline(always)]
    fn color(&self, t: f64) -> Px {
        let x = ((t - self.ini) * self.por) as f32;
        let i = x as usize;
        let Some((a, d)) = self.v.get(i) else { return [0.0; 4] };
        let f = x - i as f32;
        [a[0] + d[0] * f, a[1] + d[1] * f, a[2] + d[2] * f, a[3]]
    }

    /// El color en `s ∈ [0, 1]` cuando `self.toda_valida` es verdadero.
    #[inline(always)]
    fn color_s(&self, s: f64) -> Px {
        let x = (s * PASOS_TABLA as f64) as f32;
        let i = (x as usize).min(PASOS_TABLA);
        let (a, d) = self.v[i];
        let f = x - i as f32;
        [a[0] + d[0] * f, a[1] + d[1] * f, a[2] + d[2] * f, 1.0]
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
                let [r, g, b] = raster::desmultiplicar(q);
                *p = [r, g, b, q[3]];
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

        // Camino rápido sin reservas de memoria cuando la tabla cubre todo el dominio.
        if let Some(b) = tabla
            && b.toda_valida
        {
            match &self.s.clase {
                Clase::Axial(c, _, e) => {
                    self.axial_tabla(c, e, b, x0, y0, ancho, alto, sal);
                    return;
                }
                Clase::Radial(c, _, e) => {
                    self.radial_tabla(c, e, b, x0, y0, ancho, alto, sal);
                    return;
                }
                _ => {}
            }
        }

        // Sin `Vec` de `ts` por banda: se avanza linealmente y solo se reservan `donde`/`ent` si hacen falta.
        let mut donde: Vec<u32> = Vec::new();
        let mut ent0: Vec<f64> = Vec::new();
        let mut ent1: Vec<f64> = Vec::new();
        if tabla.is_none() {
            donde.reserve(total);
            ent0.reserve(total);
            if matches!(self.s.clase, Clase::Funcion(..)) {
                ent1.reserve(total);
            }
        }
        let (dpx, dpy) = (self.inv.a, self.inv.b);
        match &self.s.clase {
            Clase::Funcion(d, _) => {
                for fy in 0..alto {
                    let y = (y0 + fy) as f64 + 0.5;
                    let base = fy * ancho;
                    for i in 0..ancho {
                        // Una función discontinua puede amplificar hasta el último bit del centro.
                        let centro = Punto::new((x0 + i) as f64 + 0.5, y);
                        let p = match self.pasos_funcion {
                            Some((ctm, matriz)) => matriz.aplicar(ctm.aplicar(centro)),
                            None => self.inv.aplicar(centro),
                        };
                        if p.x >= d[0] && p.x <= d[1] && p.y >= d[2] && p.y <= d[3] {
                            ent0.push(p.x);
                            ent1.push(p.y);
                            donde.push((base + i) as u32);
                        }
                    }
                }
            }
            Clase::Axial(c, d, prolonga) => {
                let (dx, dy) = (c[2] - c[0], c[3] - c[1]);
                let l = dx * dx + dy * dy;
                if l == 0.0 || !l.is_finite() {
                    sal.fill([0.0; 4]);
                    return;
                }
                let inv_l = 1.0 / l;
                let ds = (dpx * dx + dpy * dy) * inv_l;
                let (ini, fin) = limites(prolonga);
                let dt = d[1] - d[0];
                for fy in 0..alto {
                    let p0 = self.inv.aplicar(Punto::new(x0 as f64 + 0.5, (y0 + fy) as f64 + 0.5));
                    let mut s = ((p0.x - c[0]) * dx + (p0.y - c[1]) * dy) * inv_l;
                    let base = fy * ancho;
                    let fila = &mut sal[base..base + ancho];
                    for (i, px) in fila.iter_mut().enumerate() {
                        if s >= ini && s <= fin {
                            let t = d[0] + s.clamp(0.0, 1.0) * dt;
                            if let Some(b) = tabla {
                                let col = b.color(t);
                                if col[3] == 1.0 {
                                    *px = col;
                                    s += ds;
                                    continue;
                                }
                                *px = [0.0; 4];
                            }
                            ent0.push(t);
                            donde.push((base + i) as u32);
                        } else if tabla.is_some() {
                            *px = [0.0; 4];
                        }
                        s += ds;
                    }
                }
            }
            Clase::Radial(c, d, prolonga) => {
                let [cx0, cy0, r0, cx1, cy1, r1] = *c;
                let (dx, dy, dr) = (cx1 - cx0, cy1 - cy0, r1 - r0);
                let a = dx * dx + dy * dy - dr * dr;
                let deg = a.abs() <= 1e-12 * (dx * dx + dy * dy + dr * dr);
                let inv_a = if deg { 0.0 } else { 1.0 / a };
                let signo = a.signum();
                let db = dpx * dx + dpy * dy;
                let dp2 = dpx * dpx + dpy * dpy;
                let ddk = 2.0 * dp2;
                let r0_dr = r0 * dr;
                let r0_sq = r0 * r0;
                let (ini, fin) = limites(prolonga);
                let dt = d[1] - d[0];
                for fy in 0..alto {
                    let p0 = self.inv.aplicar(Punto::new(x0 as f64 + 0.5, (y0 + fy) as f64 + 0.5));
                    let (qx0, qy0) = (p0.x - cx0, p0.y - cy0);
                    let mut b_coef = qx0 * dx + qy0 * dy + r0_dr;
                    let mut k_coef = qx0 * qx0 + qy0 * qy0 - r0_sq;
                    let mut dk = 2.0 * (qx0 * dpx + qy0 * dpy) + dp2;
                    let base = fy * ancho;
                    let fila = &mut sal[base..base + ancho];
                    for (i, px) in fila.iter_mut().enumerate() {
                        let s = if deg {
                            radial_valida(k_coef / (2.0 * b_coef), r0, dr, ini, fin)
                        } else {
                            radial_raiz(b_coef, k_coef, a, inv_a, signo, r0, dr, ini, fin)
                        };
                        if let Some(sc) = s {
                            let t = d[0] + sc * dt;
                            if let Some(tb) = tabla {
                                let col = tb.color(t);
                                if col[3] == 1.0 {
                                    *px = col;
                                    b_coef += db;
                                    k_coef += dk;
                                    dk += ddk;
                                    continue;
                                }
                                *px = [0.0; 4];
                            }
                            ent0.push(t);
                            donde.push((base + i) as u32);
                        } else if tabla.is_some() {
                            *px = [0.0; 4];
                        }
                        b_coef += db;
                        k_coef += dk;
                        dk += ddk;
                    }
                }
            }
            Clase::Malla(_) => return,
        }

        if donde.is_empty() && tabla.is_some() {
            return;
        }
        let ent = if matches!(self.s.clase, Clase::Funcion(..)) { vec![ent0, ent1] } else { vec![ent0] };
        let mut comps = Vec::new();
        match &self.s.funcion {
            Some(f) if !donde.is_empty() => f.evaluar(donde.len(), &ent, &mut comps),
            _ => comps = ent,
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

    /// Axial directo sobre tabla completamente válida: cero reservas, avance lineal `s += ds`.
    #[allow(clippy::too_many_arguments)]
    fn axial_tabla(
        &self,
        c: &[f64; 4],
        prolonga: &[bool; 2],
        tabla: &Tabla,
        x0: usize,
        y0: usize,
        ancho: usize,
        alto: usize,
        sal: &mut [Px],
    ) {
        let (dx, dy) = (c[2] - c[0], c[3] - c[1]);
        let l = dx * dx + dy * dy;
        if l == 0.0 || !l.is_finite() {
            sal.fill([0.0; 4]);
            return;
        }
        let inv_l = 1.0 / l;
        let ds = (self.inv.a * dx + self.inv.b * dy) * inv_l;
        let ambos = prolonga[0] && prolonga[1];
        let (ini, fin) = limites(prolonga);
        for fy in 0..alto {
            let p0 = self.inv.aplicar(Punto::new(x0 as f64 + 0.5, (y0 + fy) as f64 + 0.5));
            let mut s = ((p0.x - c[0]) * dx + (p0.y - c[1]) * dy) * inv_l;
            let fila = &mut sal[fy * ancho..(fy + 1) * ancho];
            if ambos {
                for px in fila {
                    *px = tabla.color_s(s.clamp(0.0, 1.0));
                    s += ds;
                }
            } else {
                for px in fila {
                    *px = if s >= ini && s <= fin { tabla.color_s(s.clamp(0.0, 1.0)) } else { [0.0; 4] };
                    s += ds;
                }
            }
        }
    }

    /// Radial directo sobre tabla completamente válida: cero reservas, avance incremental `b += db; k += dk`.
    #[allow(clippy::too_many_arguments)]
    fn radial_tabla(
        &self,
        c: &[f64; 6],
        prolonga: &[bool; 2],
        tabla: &Tabla,
        x0: usize,
        y0: usize,
        ancho: usize,
        alto: usize,
        sal: &mut [Px],
    ) {
        let [cx0, cy0, r0, cx1, cy1, r1] = *c;
        let (dx, dy, dr) = (cx1 - cx0, cy1 - cy0, r1 - r0);
        let a = dx * dx + dy * dy - dr * dr;
        let deg = a.abs() <= 1e-12 * (dx * dx + dy * dy + dr * dr);
        let inv_a = if deg { 0.0 } else { 1.0 / a };
        let signo = a.signum();
        let (dpx, dpy) = (self.inv.a, self.inv.b);
        let db = dpx * dx + dpy * dy;
        let dp2 = dpx * dpx + dpy * dpy;
        let ddk = 2.0 * dp2;
        let r0_dr = r0 * dr;
        let r0_sq = r0 * r0;
        let (ini, fin) = limites(prolonga);
        for fy in 0..alto {
            let p0 = self.inv.aplicar(Punto::new(x0 as f64 + 0.5, (y0 + fy) as f64 + 0.5));
            let (qx0, qy0) = (p0.x - cx0, p0.y - cy0);
            let mut b_coef = qx0 * dx + qy0 * dy + r0_dr;
            let mut k_coef = qx0 * qx0 + qy0 * qy0 - r0_sq;
            let mut dk = 2.0 * (qx0 * dpx + qy0 * dpy) + dp2;
            let fila = &mut sal[fy * ancho..(fy + 1) * ancho];
            if deg {
                for px in fila {
                    *px = match radial_valida(k_coef / (2.0 * b_coef), r0, dr, ini, fin) {
                        Some(sc) => tabla.color_s(sc),
                        None => [0.0; 4],
                    };
                    b_coef += db;
                    k_coef += dk;
                    dk += ddk;
                }
            } else {
                for px in fila {
                    *px = match radial_raiz(b_coef, k_coef, a, inv_a, signo, r0, dr, ini, fin) {
                        Some(sc) => tabla.color_s(sc),
                        None => [0.0; 4],
                    };
                    b_coef += db;
                    k_coef += dk;
                    dk += ddk;
                }
            }
        }
    }
}

#[inline(always)]
fn limites(prolonga: &[bool; 2]) -> (f64, f64) {
    (if prolonga[0] { -f64::MAX } else { 0.0 }, if prolonga[1] { f64::MAX } else { 1.0 })
}

#[inline(always)]
fn radial_valida(s: f64, r0: f64, dr: f64, ini: f64, fin: f64) -> Option<f64> {
    if r0 + s * dr >= 0.0 && s >= ini && s <= fin { Some(s.clamp(0.0, 1.0)) } else { None }
}

#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn radial_raiz(b: f64, k: f64, a: f64, inv_a: f64, signo: f64, r0: f64, dr: f64, ini: f64, fin: f64) -> Option<f64> {
    let disc = b * b - a * k;
    if disc >= 0.0 {
        let q = disc.sqrt() * signo;
        if let Some(s) = radial_valida((b + q) * inv_a, r0, dr, ini, fin) {
            return Some(s);
        }
        radial_valida((b - q) * inv_a, r0, dr, ini, fin)
    } else {
        None
    }
}

#[cfg(test)]
mod pruebas {
    use super::*;
    use funciones::Clase as ClaseFuncion;

    fn sombreado_prueba(clase: Clase) -> Arc<Sombreado> {
        let f = Funcion {
            dominio: vec![(0.0, 1.0)],
            rango: vec![(0.0, 1.0); 3],
            clase: ClaseFuncion::Exponencial { c0: vec![0.1, 0.2, 0.9], c1: vec![0.9, 0.5, 0.1], n: 1.0 },
        };
        Arc::new(Sombreado {
            clase,
            espacio: Arc::new(Espacio::Rgb),
            funcion: Some(Arc::new(f)),
            fondo: None,
            caja: None,
            hechos: AtomicUsize::new(0),
            tabla: OnceLock::new(),
        })
    }

    #[test]
    fn inversa_por_ejes_y_retorno_a_la_compuesta() {
        let giro = Matriz::new(0.0, -3.0, 5.0, 0.0, 7.0, 9.0);
        let p = InversaAfin::de(&giro).expect("giro").aplicar(Punto::new(17.0, 6.0));
        assert_eq!((p.x, p.y), (1.0, 2.0));
        let cizalla = Matriz::new(1.0, 0.0, 0.5, 1.0, 0.0, 0.0);
        assert!(InversaAfin::de(&cizalla).is_none());
        assert!(InversaAfin::de(&Matriz::escala(0.0)).is_none());
    }

    #[test]
    fn funcion_discontinua_independiente_del_inicio_de_banda() {
        let mut s = sombreado_prueba(Clase::Funcion([0.0, 2.0, 0.0, 1.0], Matriz::IDENTIDAD));
        let dominio = vec![(0.0, 2.0), (0.0, 1.0)];
        let programa = funciones::Programa::new(b"{ pop 1.05 ge { 1 } { 0 } ifelse dup dup }", &dominio, 3)
            .expect("función de escalón");
        Arc::get_mut(&mut s).expect("sombreado único").funcion =
            Some(Arc::new(Funcion { dominio, rango: vec![(0.0, 1.0); 3], clase: ClaseFuncion::PostScript(programa) }));
        let cont =
            s.pintor(&Matriz::escala(10.0), (0, 0, 12, 1), false, 1, &|n, f| (0..n).for_each(f)).expect("pintor");
        let mut fila = [[0.0; 4]; 12];
        let mut tramo = [[0.0; 4]; 2];
        cont.fila(0, 0, &mut fila);
        cont.fila(10, 0, &mut tramo);
        assert_eq!(fila[9], [0.0, 0.0, 0.0, 1.0]);
        assert_eq!(tramo[0], [1.0; 4]);
        assert_eq!(fila[10..], tramo);

        // En y = 0,5 la cizalla y la traslación se compensan.
        let m = Matriz::new(10.0, 0.0, 5.0, 10.0, -0.25, 0.0);
        let general = s.pintor(&m, (0, 0, 12, 1), false, 1, &|n, f| (0..n).for_each(f)).expect("cizalla");
        general.fila(0, 0, &mut fila);
        assert_eq!(fila[10..], tramo);
    }

    #[test]
    fn axial_y_radial_con_tabla_coinciden_sin_tabla() {
        for clase in [
            Clase::Axial([10.0, 5.0, 90.0, 45.0], [0.0, 1.0], [true, false]),
            Clase::Radial([30.0, 30.0, 5.0, 60.0, 40.0, 35.0], [0.0, 1.0], [false, true]),
            Clase::Radial([20.0, 20.0, 5.0, 50.0, 20.0, 35.0], [0.0, 1.0], [true, true]),
        ] {
            let s = sombreado_prueba(clase);
            let cont = Continuo { s: s.clone(), inv: Matriz::IDENTIDAD, pasos_funcion: None, fondo: None, capa: None };
            // Primero sin tabla (total < MINIMO_TABLA).
            let (w, h) = (64, 32);
            let mut sin_t = vec![[0.0; 4]; w * h];
            cont.calcular(0, 0, w, h, &mut sin_t);
            // Ahora fuerza la tabla y comprueba que toda_valida se activa y coincide.
            s.hechos.store(MINIMO_TABLA, Ordering::Relaxed);
            let mut con_t = vec![[0.0; 4]; w * h];
            cont.calcular(0, 0, w, h, &mut con_t);
            assert!(s.tabla.get().and_then(|t| t.as_ref()).is_some_and(|t| t.toda_valida));
            for (a, b) in sin_t.iter().zip(&con_t) {
                for k in 0..4 {
                    assert!((a[k] - b[k]).abs() <= 2e-3, "dif {a:?} vs {b:?}");
                }
            }
        }
    }
}
