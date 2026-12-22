//! Sombreados (ISO 32000-1, 8.7.4.5) como pintores: un color por píxel.

use std::sync::Arc;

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
        Some(Sombreado { clase, espacio, funcion, fondo, caja })
    }

    /// Un pintor con `m` de su espacio a píxeles. Las mallas se dibujan ya, en el `marco`.
    pub fn pintor(
        self: &Arc<Self>,
        m: &Matriz,
        marco: (usize, usize, usize, usize),
        con_fondo: bool,
        reparto: Reparto,
    ) -> Option<Arc<dyn Pintor>> {
        let capa = match &self.clase {
            Clase::Malla(d) => Some(d.pintar(m, marco, &self.espacio, self.funcion.as_deref(), reparto)?),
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
        // Solo se evalúan los píxeles que caen dentro.
        let mut donde: Vec<u32> = Vec::with_capacity(total);
        let dos = matches!(self.s.clase, Clase::Funcion(..));
        let mut ent = vec![Vec::with_capacity(total); if dos { 2 } else { 1 }];
        for fy in 0..alto {
            let y = (y0 + fy) as f64 + 0.5;
            let base = fy * ancho;
            for i in 0..ancho {
                let p = self.inv.aplicar(Punto::new((x0 + i) as f64 + 0.5, y));
                let t = match &self.s.clase {
                    Clase::Funcion(d, _) => {
                        if p.x >= d[0] && p.x <= d[1] && p.y >= d[2] && p.y <= d[3] {
                            ent[0].push(p.x);
                            ent[1].push(p.y);
                            donde.push((base + i) as u32);
                        }
                        continue;
                    }
                    Clase::Axial(c, d, e) => axial(c, e, p).map(|t| d[0] + t * (d[1] - d[0])),
                    Clase::Radial(c, d, e) => radial(c, e, p).map(|t| d[0] + t * (d[1] - d[0])),
                    Clase::Malla(_) => None,
                };
                if let Some(t) = t {
                    ent[0].push(t);
                    donde.push((base + i) as u32);
                }
            }
        }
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
        sal.fill([0.0; 4]);
        for (&i, c) in donde.iter().zip(cols) {
            sal[i as usize] = c;
        }
    }
}

fn axial(c: &[f64; 4], prolonga: &[bool; 2], p: Punto) -> Option<f64> {
    let (dx, dy) = (c[2] - c[0], c[3] - c[1]);
    let l = dx * dx + dy * dy;
    if l == 0.0 {
        return None;
    }
    let t = ((p.x - c[0]) * dx + (p.y - c[1]) * dy) / l;
    if t < 0.0 {
        prolonga[0].then_some(0.0)
    } else if t > 1.0 {
        prolonga[1].then_some(1.0)
    } else {
        Some(t)
    }
}

/// La circunferencia de mayor t que pasa por el punto, de las que valen.
fn radial(c: &[f64; 6], prolonga: &[bool; 2], p: Punto) -> Option<f64> {
    let [x0, y0, r0, x1, y1, r1] = *c;
    let (dx, dy, dr) = (x1 - x0, y1 - y0, r1 - r0);
    let (px, py) = (p.x - x0, p.y - y0);
    // |p − s·d| = r0 + s·dr
    let a = dx * dx + dy * dy - dr * dr;
    let b = px * dx + py * dy + r0 * dr;
    let k = px * px + py * py - r0 * r0;
    let vale = |s: f64| {
        if !s.is_finite() || r0 + s * dr < 0.0 {
            None
        } else if s < 0.0 {
            prolonga[0].then_some(0.0)
        } else if s > 1.0 {
            prolonga[1].then_some(1.0)
        } else {
            Some(s)
        }
    };
    if a.abs() <= 1e-12 * (dx * dx + dy * dy + dr * dr) {
        return vale(k / (2.0 * b));
    }
    let q = b * b - a * k;
    if q < 0.0 {
        return None;
    }
    let q = q.sqrt();
    let (s, t) = ((b + q) / a, (b - q) / a);
    vale(s.max(t)).or_else(|| vale(s.min(t)))
}
