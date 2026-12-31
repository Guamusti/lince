//! Funciones muestreadas (tipo 0): interpolación multilineal en una tabla de hasta `TOPE_DIM` entradas.

pub struct Muestras {
    tamanos: Vec<usize>,
    pasos: Vec<usize>,
    codifica: Vec<(f64, f64)>,
    salidas: usize,
    /// Valores ya pasados por `/Decode`: la primera entrada varía más rápido; las salidas, juntas.
    tabla: Vec<f32>,
}

/// Valores de la tabla como mucho.
const TOPE_TABLA: usize = 1 << 26;
/// Dimensiones con más de una muestra: `2^20` esquinas como máximo al interpolar.
const TOPE_DIMS_NO_TRIVIALES: usize = 20;

impl Muestras {
    /// `datos` son las muestras empaquetadas de `bits` bits. `None` si algo no cuadra.
    pub fn new(
        tamanos: Vec<usize>,
        bits: usize,
        codifica: Vec<(f64, f64)>,
        decodifica: &[(f64, f64)],
        datos: &[u8],
    ) -> Option<Muestras> {
        let salidas = decodifica.len();
        if tamanos.is_empty()
            || tamanos.len() > crate::TOPE_DIM
            || salidas == 0
            || tamanos.contains(&0)
            || codifica.len() < tamanos.len()
        {
            return None;
        }
        if tamanos.iter().filter(|&&t| t > 1).count() > TOPE_DIMS_NO_TRIVIALES {
            return None;
        }
        if !matches!(bits, 1 | 2 | 4 | 8 | 12 | 16 | 24 | 32) {
            return None;
        }
        let n = tamanos.iter().try_fold(salidas, |a, &t| a.checked_mul(t)).filter(|&n| n <= TOPE_TABLA)?;
        let mut pasos = Vec::with_capacity(tamanos.len());
        let mut paso = 1usize;
        for &t in &tamanos {
            pasos.push(paso);
            paso = paso.saturating_mul(t);
        }
        let max = ((1u64 << bits) - 1) as f64;
        let mut tabla = Vec::new();
        tabla.try_reserve_exact(n).ok()?;
        let mut acum = 0u64;
        let mut quedan = 0;
        let mut it = datos.iter();
        for i in 0..n {
            while quedan < bits {
                acum = (acum << 8) | *it.next().unwrap_or(&0) as u64;
                quedan += 8;
            }
            quedan -= bits;
            let v = (acum >> quedan) & ((1u64 << bits) - 1);
            let (a, b) = decodifica[i % salidas];
            tabla.push((a + v as f64 * (b - a) / max) as f32);
        }
        Some(Muestras { tamanos, pasos, codifica, salidas, tabla })
    }

    pub fn salidas(&self) -> usize {
        self.salidas
    }

    pub fn evaluar(&self, n: usize, ent: &[Vec<f64>], dominio: &[(f64, f64)], sal: &mut [Vec<f64>]) {
        let m = self.tamanos.len().min(ent.len());
        let mut activas = [(0usize, 0.0f64); TOPE_DIMS_NO_TRIVIALES];
        for p in 0..n {
            let mut base_idx = 0usize;
            let mut n_act = 0usize;
            for i in 0..m {
                let tam = self.tamanos[i];
                if tam <= 1 {
                    continue;
                }
                let (d0, d1) = dominio.get(i).copied().unwrap_or((0.0, 1.0));
                let (e0, e1) = self.codifica[i];
                let t = if d1 > d0 { (ent[i][p] - d0) / (d1 - d0) } else { 0.0 };
                let ult = (tam - 1) as f64;
                let e = (e0 + t * (e1 - e0)).clamp(0.0, ult);
                let s = e.floor().min((ult - 1.0).max(0.0));
                let si = s as usize;
                let f = e - s;
                if f <= 0.0 {
                    base_idx += si * self.pasos[i];
                } else if f >= 1.0 {
                    base_idx += (si + 1).min(tam - 1) * self.pasos[i];
                } else {
                    base_idx += si * self.pasos[i];
                    activas[n_act] = (self.pasos[i], f);
                    n_act += 1;
                }
            }
            let mut suma = [0f64; crate::TOPE_DIM];
            if n_act == 0 {
                let f = &self.tabla[base_idx * self.salidas..][..self.salidas];
                for (s, &v) in suma.iter_mut().zip(f) {
                    *s = v as f64;
                }
            } else {
                for esquina in 0..1usize << n_act {
                    let mut peso = 1.0;
                    let mut idx = base_idx;
                    for (j, &(paso, f)) in activas[..n_act].iter().enumerate() {
                        if (esquina >> j) & 1 != 0 {
                            peso *= f;
                            idx += paso;
                        } else {
                            peso *= 1.0 - f;
                        }
                    }
                    let f = &self.tabla[idx * self.salidas..][..self.salidas];
                    for (s, &v) in suma.iter_mut().zip(f) {
                        *s += peso * v as f64;
                    }
                }
            }
            for (s, v) in sal.iter_mut().zip(suma) {
                s[p] = v;
            }
        }
    }
}
