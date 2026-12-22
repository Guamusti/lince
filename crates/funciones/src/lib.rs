//! Funciones de PDF (ISO 32000-1, 7.10): muestreadas (0), exponenciales (2), por tramos (3) y
//! PostScript (4). Todas se evalúan por lotes de puntos.
//!
//! El crate no sabe de objetos PDF: quien lo usa traduce el diccionario a [`Funcion`].

mod bucle;
mod maquina;
mod mezcla;
mod muestras;
mod num;
mod ps;
mod ssa;

pub use muestras::Muestras;
pub use ps::Programa;

/// Entradas o salidas que se admiten en una función.
pub const TOPE_DIM: usize = 64;

pub enum Clase {
    Muestras(Muestras),
    Exponencial { c0: Vec<f64>, c1: Vec<f64>, n: f64 },
    /// Funciones de una entrada, cada una en un tramo del dominio.
    Tramos { funciones: Vec<Funcion>, limites: Vec<f64>, codifica: Vec<(f64, f64)> },
    PostScript(Programa),
    /// Varias funciones de una salida con las mismas entradas (`/Function` con un array).
    Varias(Vec<Funcion>),
    /// La identidad.
    Identidad,
}

pub struct Funcion {
    pub dominio: Vec<(f64, f64)>,
    /// Vacío si no se recorta la salida.
    pub rango: Vec<(f64, f64)>,
    pub clase: Clase,
}

fn sujetar(v: &mut f64, (a, b): (f64, f64)) {
    // Un NaN acaba en el extremo inferior.
    *v = if *v > a { if *v < b { *v } else { b } } else { a };
}

impl Funcion {
    pub fn salidas(&self) -> usize {
        match &self.clase {
            Clase::Muestras(m) => m.salidas(),
            Clase::Exponencial { c0, .. } => c0.len(),
            Clase::Tramos { funciones, .. } => funciones.first().map_or(0, Funcion::salidas),
            Clase::PostScript(_) => self.rango.len(),
            Clase::Varias(v) => v.iter().map(Funcion::salidas).sum(),
            Clase::Identidad => self.dominio.len(),
        }
    }

    /// Evalúa `n` puntos: `ent[i][k]` es la entrada `i` del punto `k`. Las salidas quedan en `sal`, una
    /// lista por componente.
    pub fn evaluar(&self, n: usize, ent: &[Vec<f64>], sal: &mut Vec<Vec<f64>>) {
        let mut e: Vec<Vec<f64>> = ent.to_vec();
        for (v, &d) in e.iter_mut().zip(&self.dominio) {
            v.resize(n, 0.0);
            v.iter_mut().for_each(|x| sujetar(x, d));
        }
        sal.resize_with(self.salidas(), Vec::new);
        sal.truncate(self.salidas());
        for s in sal.iter_mut() {
            s.clear();
            s.resize(n, 0.0);
        }
        match &self.clase {
            Clase::Muestras(m) => m.evaluar(n, &e, &self.dominio, sal),
            Clase::Exponencial { c0, c1, n: exp } => {
                let vacia = vec![0.0; n];
                let x = e.first().unwrap_or(&vacia);
                for (k, s) in sal.iter_mut().enumerate() {
                    let (a, b) = (c0[k], c1.get(k).copied().unwrap_or(1.0));
                    for (y, &x) in s.iter_mut().zip(x) {
                        let p = if *exp == 1.0 { x } else { x.powf(*exp) };
                        *y = a + p * (b - a);
                    }
                }
            }
            Clase::Tramos { funciones, limites, codifica } => {
                let (Some(x), Some(&(d0, d1))) = (e.first(), self.dominio.first()) else { return };
                let mut por: Vec<Vec<usize>> = vec![Vec::new(); funciones.len()];
                for (i, &x) in x.iter().enumerate() {
                    let k = limites.iter().take_while(|&&l| x >= l).count().min(funciones.len() - 1);
                    por[k].push(i);
                }
                let mut tmp = Vec::new();
                for (k, f) in funciones.iter().enumerate() {
                    if por[k].is_empty() {
                        continue;
                    }
                    let a = if k == 0 { d0 } else { limites[k - 1] };
                    let b = limites.get(k).copied().unwrap_or(d1);
                    let (e0, e1) = codifica.get(k).copied().unwrap_or((0.0, 1.0));
                    let t = por[k].iter().map(|&i| if b > a { e0 + (x[i] - a) * (e1 - e0) / (b - a) } else { e0 }).collect();
                    f.evaluar(por[k].len(), &[t], &mut tmp);
                    for (s, t) in sal.iter_mut().zip(&tmp) {
                        for (&i, &v) in por[k].iter().zip(t) {
                            s[i] = v;
                        }
                    }
                }
            }
            Clase::PostScript(p) => p.evaluar(n, &e, sal),
            Clase::Varias(v) => {
                let mut tmp = Vec::new();
                let mut k = 0;
                for f in v {
                    f.evaluar(n, &e, &mut tmp);
                    for t in tmp.drain(..) {
                        sal[k] = t;
                        k += 1;
                    }
                }
            }
            Clase::Identidad => sal.iter_mut().zip(e).for_each(|(s, e)| *s = e),
        }
        for (s, &r) in sal.iter_mut().zip(&self.rango) {
            s.iter_mut().for_each(|v| sujetar(v, r));
        }
    }

    /// Si a partir de `desde` es a trozos una exponencial, de una entrada y con salidas entre 0 y 1: dónde cambia de trozo.
    /// Dentro de cada uno, cada salida es monótona y se curva siempre hacia el mismo lado, así que entre dos puntos
    /// se aparta de la cuerda como mucho el doble que en el medio.
    pub fn trozos_curvos(&self, desde: f64) -> Option<Vec<f64>> {
        let (&[(d0, d1)], true) = (&self.dominio[..], self.rango.iter().all(|r| r.0 <= 0.0 && r.1 >= 1.0)) else {
            return None;
        };
        // Fuera del dominio vale lo que en su borde.
        let mut v = vec![d0, d1];
        match &self.clase {
            Clase::Exponencial { c0, c1, .. } => {
                let bien = |v: &f64| (0.0..=1.0).contains(v);
                if desde.max(d0) < 0.0 || !c0.iter().chain(c1).all(bien) {
                    return None;
                }
            }
            Clase::Tramos { funciones, limites, codifica } => {
                for (k, f) in funciones.iter().enumerate() {
                    let (e0, e1) = codifica.get(k).copied().unwrap_or((0.0, 1.0));
                    let (e0, e1) = (e0.min(e1), e0.max(e1));
                    // Las de dentro, de un solo trozo.
                    if !matches!(f.clase, Clase::Exponencial { .. }) || f.dominio.first().is_none_or(|d| e0 < d.0 || e1 > d.1) {
                        return None;
                    }
                    f.trozos_curvos(e0)?;
                }
                v.extend(limites);
            }
            Clase::Varias(f) => {
                for f in f {
                    // Las de dentro son de una salida cada una, y no llevan otras varias dentro.
                    if matches!(f.clase, Clase::Varias(_)) {
                        return None;
                    }
                    v.extend(f.trozos_curvos(desde)?);
                }
            }
            _ => return None,
        }
        Some(v)
    }

    /// Un solo punto.
    pub fn en(&self, x: &[f64]) -> Vec<f64> {
        let ent: Vec<Vec<f64>> = x.iter().map(|&v| vec![v]).collect();
        let mut sal = Vec::new();
        self.evaluar(1, &ent, &mut sal);
        sal.iter().map(|s| s[0]).collect()
    }
}
