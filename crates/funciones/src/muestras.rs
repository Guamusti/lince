//! Funciones muestreadas (tipo 0): interpolación lineal en una tabla de hasta 8 entradas.

pub struct Muestras {
    tamanos: Vec<usize>,
    codifica: Vec<(f64, f64)>,
    salidas: usize,
    /// Valores ya pasados por `/Decode`: la primera entrada varía más rápido; las salidas, juntas.
    tabla: Vec<f32>,
}

/// Valores de la tabla como mucho.
const TOPE_TABLA: usize = 1 << 26;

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
        if tamanos.is_empty() || tamanos.len() > 8 || salidas == 0 || tamanos.contains(&0) || codifica.len() < tamanos.len() {
            return None;
        }
        if !matches!(bits, 1 | 2 | 4 | 8 | 12 | 16 | 24 | 32) {
            return None;
        }
        let n = tamanos.iter().try_fold(salidas, |a, &t| a.checked_mul(t)).filter(|&n| n <= TOPE_TABLA)?;
        let max = ((1u64 << bits) - 1) as f64;
        let mut tabla = Vec::with_capacity(n);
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
        Some(Muestras { tamanos, codifica, salidas, tabla })
    }

    pub fn salidas(&self) -> usize {
        self.salidas
    }

    pub fn evaluar(&self, n: usize, ent: &[Vec<f64>], dominio: &[(f64, f64)], sal: &mut [Vec<f64>]) {
        let m = self.tamanos.len().min(ent.len());
        let mut suelo = [0usize; 8];
        let mut frac = [0f64; 8];
        for p in 0..n {
            for i in 0..m {
                let (d0, d1) = dominio.get(i).copied().unwrap_or((0.0, 1.0));
                let (e0, e1) = self.codifica[i];
                let t = if d1 > d0 { (ent[i][p] - d0) / (d1 - d0) } else { 0.0 };
                let ult = (self.tamanos[i] - 1) as f64;
                let e = (e0 + t * (e1 - e0)).clamp(0.0, ult);
                let s = e.floor().min((ult - 1.0).max(0.0));
                suelo[i] = s as usize;
                frac[i] = e - s;
            }
            let mut suma = [0f64; crate::TOPE_DIM];
            for esquina in 0..1usize << m {
                let mut peso = 1.0;
                let mut idx = 0;
                let mut paso = 1;
                for i in 0..self.tamanos.len() {
                    if i < m {
                        let arriba = esquina >> i & 1;
                        peso *= if arriba == 1 { frac[i] } else { 1.0 - frac[i] };
                        idx += (suelo[i] + arriba).min(self.tamanos[i] - 1) * paso;
                    }
                    paso *= self.tamanos[i];
                }
                if peso > 0.0 {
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
