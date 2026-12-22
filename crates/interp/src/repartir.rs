//! Reparto de un vector entre tareas.

use std::sync::Mutex;

use raster::Reparto;

/// Elementos por debajo de los que no compensa repartir.
const MINIMO: usize = 1 << 14;

/// Llama a `f(k, trozo)` con cada trozo de `n` elementos.
pub fn por_trozos<T: Send>(v: &mut [T], n: usize, reparto: Reparto, f: impl Fn(usize, &mut [T]) + Sync) {
    if v.len() < MINIMO {
        return v.chunks_mut(n).enumerate().for_each(|(k, t)| f(k, t));
    }
    let trozos: Vec<_> = v.chunks_mut(n).map(Mutex::new).collect();
    reparto(trozos.len(), &|k| {
        if let Ok(mut t) = trozos[k].lock() {
            f(k, &mut t);
        }
    });
}
