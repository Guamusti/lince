//! Lince: motor de PDF propio. API pública.
//!
//! ```no_run
//! # use std::sync::Arc;
//! # fn f(fuente: Arc<dyn lince::Fuente>) -> Result<(), lince::Error> {
//! let doc = lince::Documento::abrir(fuente)?;
//! let imagen = doc.dibujar(1, 1000)?; // página 1, lado mayor a 1000 px
//! # Ok(()) }
//! ```
//!
//! El núcleo no toca el sistema de ficheros ni crea hilos por su cuenta: lee mediante el trait
//! [`Fuente`] y, cuando dibuje en paralelo, lo hará mediante un [`Ejecutor`].

use std::sync::Arc;

use raster::{Lienzo, Matriz};

pub use interp::Avisos;
pub use sintaxis::{Error, Fuente, FuenteMemoria, Resultado};

/// Nombre y versión que el adaptador anuncia a la arena.
pub const NOMBRE: &str = "Lince";
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Lado máximo de la imagen pedida, en píxeles: protege de reservas absurdas.
pub const TOPE_LADO: u32 = 32_768;

/// Reparte trabajo independiente. En nativo, hilos con `std::thread::scope`; en WASM,
/// secuencial o Web Workers. Fase 1: aún no se usa (todo es secuencial).
pub trait Ejecutor: Sync {
    fn ejecutar(&self, tareas: Vec<Box<dyn FnOnce() + Send + '_>>);
}

/// Ejecuta las tareas una tras otra.
pub struct Secuencial;

impl Ejecutor for Secuencial {
    fn ejecutar(&self, tareas: Vec<Box<dyn FnOnce() + Send + '_>>) {
        for t in tareas {
            t();
        }
    }
}

/// Una página dibujada: RGB de 8 bits sobre fondo blanco, de arriba abajo.
pub struct Imagen {
    pub ancho: u32,
    pub alto: u32,
    pub rgb: Vec<u8>,
    /// Lo que la página usa y el motor aún no dibuja.
    pub avisos: Avisos,
}

impl Imagen {
    /// RGBA de 8 bits (opaco), para un `ImageData` del navegador.
    pub fn rgba(&self) -> Vec<u8> {
        self.rgb.as_chunks::<3>().0.iter().flat_map(|&[r, g, b]| [r, g, b, 255]).collect()
    }
}

/// Tamaño en píxeles con el lado mayor a `lado`: el `encajar()` de `comun.h` de la arena
/// (redondeo +0,5 y mínimo 1).
pub fn encajar(w: f64, h: f64, lado: u32) -> (u32, u32) {
    let l = lado as f64;
    let (wpx, hpx) = if w >= h { (l, (l * h / w + 0.5).floor()) } else { ((l * w / h + 0.5).floor(), l) };
    let a = |v: f64| if v.is_finite() && v >= 1.0 { v.min(u32::MAX as f64) as u32 } else { 1 };
    (a(wpx), a(hpx))
}

pub struct Documento {
    doc: sintaxis::Documento,
}

impl Documento {
    pub fn abrir(fuente: Arc<dyn Fuente>) -> Resultado<Self> {
        Ok(Self { doc: sintaxis::Documento::abrir(fuente)? })
    }

    /// Número de páginas.
    pub fn paginas(&self) -> Resultado<usize> {
        Ok(self.doc.paginas()?.len())
    }

    fn pagina(&self, n: usize) -> Resultado<&sintaxis::Pagina> {
        let ps = self.doc.paginas()?;
        n.checked_sub(1).and_then(|i| ps.get(i)).ok_or_else(|| Error::new("la página no existe"))
    }

    /// Tamaño de la página `n` (desde 1) en puntos, con `/Rotate` y `/UserUnit` aplicados.
    pub fn tamano_pt(&self, n: usize) -> Resultado<(f64, f64)> {
        Ok(self.pagina(n)?.tamano_pt())
    }

    /// Dibuja la página `n` (desde 1) con su lado mayor a `lado_px` píxeles.
    pub fn dibujar(&self, n: usize, lado_px: u32) -> Resultado<Imagen> {
        let p = self.pagina(n)?;
        if lado_px == 0 || lado_px > TOPE_LADO {
            return Err(Error::new(format!("lado de {lado_px} px fuera de 1..={TOPE_LADO}")));
        }
        let (wpt, hpt) = p.tamano_pt();
        let (wpx, hpx) = encajar(wpt, hpt, lado_px);
        let mut lienzo = Lienzo::new(wpx as usize, hpx as usize).ok_or_else(|| Error::new("sin memoria para el lienzo"))?;
        let base = matriz_dispositivo(p, wpx, hpx);
        let avisos = interp::dibujar_pagina(&self.doc, p, base, &mut lienzo)?;
        Ok(Imagen { ancho: wpx, alto: hpx, rgb: lienzo.rgb8(), avisos })
    }
}

/// De unidades de usuario a píxeles: caja visible, giro horario e y hacia abajo.
fn matriz_dispositivo(p: &sintaxis::Pagina, wpx: u32, hpx: u32) -> Matriz {
    let [x0, y0, x1, y1] = p.caja;
    let (w, h) = (x1 - x0, y1 - y0);
    let (dw, dh) = if p.giro % 180 == 90 { (h, w) } else { (w, h) };
    let sx = wpx as f64 / dw;
    let sy = hpx as f64 / dh;
    match p.giro {
        90 => Matriz::new(0.0, sy, sx, 0.0, -sx * y0, -sy * x0),
        180 => Matriz::new(-sx, 0.0, 0.0, sy, sx * x1, -sy * y0),
        270 => Matriz::new(0.0, -sy, -sx, 0.0, sx * y1, sy * x1),
        _ => Matriz::new(sx, 0.0, 0.0, -sy, -sx * x0, sy * y1),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encajar_como_comun_h() {
        assert_eq!(encajar(612.0, 792.0, 1000), (773, 1000));
        assert_eq!(encajar(792.0, 612.0, 1000), (1000, 773));
        assert_eq!(encajar(14400.0, 14400.0, 1000), (1000, 1000));
        assert_eq!(encajar(1.0, 1e9, 1000), (1, 1000));
    }
}
