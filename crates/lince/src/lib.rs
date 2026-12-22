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
//! [`Fuente`] y reparte el trabajo mediante un [`Ejecutor`].

use std::sync::Arc;

use raster::Matriz;

use interp::CacheFuentes;
pub use interp::{Avisos, Opciones};
pub use sintaxis::{Ejecutor, Error, Fuente, FuenteMemoria, Ref, Resultado, Secuencial};

/// Nombre y versión que el adaptador anuncia a la arena.
pub const NOMBRE: &str = "Lince";
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Lado máximo de la imagen pedida, en píxeles: protege de reservas absurdas.
pub const TOPE_LADO: u32 = 32_768;

/// Reparte las tareas entre hilos con `std::thread::scope`: todos terminan antes de volver.
#[cfg(not(target_arch = "wasm32"))]
pub struct Hilos(pub usize);

#[cfg(not(target_arch = "wasm32"))]
impl Hilos {
    /// Tantos hilos como núcleos tenga la máquina.
    pub fn todos() -> Self {
        Hilos(std::thread::available_parallelism().map_or(1, |n| n.get()))
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl Ejecutor for Hilos {
    fn hilos(&self) -> usize {
        self.0.max(1)
    }
    fn para_cada(&self, n: usize, f: &(dyn Fn(usize) + Sync)) {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let hilos = self.hilos().min(n);
        if hilos <= 1 {
            return Secuencial.para_cada(n, f);
        }
        let siguiente = AtomicUsize::new(0);
        let correr = || {
            loop {
                let i = siguiente.fetch_add(1, Ordering::Relaxed);
                if i >= n {
                    break;
                }
                f(i);
            }
        };
        std::thread::scope(|s| {
            for _ in 1..hilos {
                s.spawn(correr);
            }
            correr();
        });
    }
}

/// El ejecutor por defecto: hilos en nativo, secuencial en WebAssembly.
pub fn ejecutor_por_defecto() -> Arc<dyn Ejecutor> {
    #[cfg(not(target_arch = "wasm32"))]
    {
        Arc::new(Hilos::todos())
    }
    #[cfg(target_arch = "wasm32")]
    {
        Arc::new(Secuencial)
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
    ejecutor: Arc<dyn Ejecutor>,
    fuentes: CacheFuentes,
}

impl Documento {
    /// Abre un PDF con el ejecutor por defecto.
    pub fn abrir(fuente: Arc<dyn Fuente>) -> Resultado<Self> {
        Self::abrir_con(fuente, ejecutor_por_defecto())
    }

    pub fn abrir_con(fuente: Arc<dyn Fuente>, ejecutor: Arc<dyn Ejecutor>) -> Resultado<Self> {
        Ok(Self {
            doc: sintaxis::Documento::abrir(fuente)?.con_ejecutor(ejecutor.clone()),
            ejecutor,
            fuentes: CacheFuentes::default(),
        })
    }

    /// Abre un PDF cifrado con su contraseña, la de usuario o la de propietario.
    pub fn abrir_con_clave(fuente: Arc<dyn Fuente>, clave: &[u8]) -> Resultado<Self> {
        let ejecutor = ejecutor_por_defecto();
        Ok(Self {
            doc: sintaxis::Documento::abrir_con_clave(fuente, clave)?.con_ejecutor(ejecutor.clone()),
            ejecutor,
            fuentes: CacheFuentes::default(),
        })
    }

    /// Número de páginas.
    pub fn paginas(&self) -> Resultado<usize> {
        self.doc.num_paginas()
    }

    fn pagina(&self, n: usize) -> Resultado<sintaxis::Pagina> {
        let i = n.checked_sub(1).ok_or_else(|| Error::new("la página no existe"))?;
        self.doc.pagina(i)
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
        let base = matriz_dispositivo(&p, wpx, hpx);
        let (rgb, avisos) = self.bytes::<3>(&p, base, wpx, hpx, &Opciones::default())?;
        Ok(Imagen { ancho: wpx, alto: hpx, rgb, avisos })
    }

    /// Dibuja lo que se ve de la página `n` en una ventana de `ancho` × `alto` píxeles, con `m`
    /// (`[a b c d e f]`) de unidades de usuario a píxeles. Da RGBA de 8 bits sobre fondo blanco.
    pub fn dibujar_ventana(&self, n: usize, m: [f64; 6], ancho: u32, alto: u32, o: &Opciones) -> Resultado<(Vec<u8>, Avisos)> {
        let p = self.pagina(n)?;
        let [a, b, c, d, e, f] = m;
        let m = Matriz::new(a, b, c, d, e, f);
        if ancho == 0 || alto == 0 || ancho.max(alto) > TOPE_LADO || !m.es_finita() {
            return Err(Error::new("ventana que no se puede dibujar"));
        }
        self.bytes::<4>(&p, m, ancho, alto, o)
    }

    fn bytes<const N: usize>(
        &self,
        p: &sintaxis::Pagina,
        m: Matriz,
        w: u32,
        h: u32,
        o: &Opciones,
    ) -> Resultado<(Vec<u8>, Avisos)> {
        let reparto = |n: usize, f: &(dyn Fn(usize) + Sync)| self.ejecutor.para_cada(n, f);
        let o = Opciones { hilos: self.ejecutor.hilos(), ..o.clone() };
        interp::dibujar_pagina::<N>(&self.doc, &self.fuentes, p, m, w as usize, h as usize, &o, &reparto)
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
