//! Geometría en f64 y rasterizado por cobertura analítica.
//!
//! - [`Trayecto`]: paths en píxeles con las curvas aplanadas; [`trazar`] convierte trazos y guiones
//!   en polígonos.
//! - [`Lista`]: lo que hay que pintar. [`pintar_listas`] lo pinta por bandas de filas, en paralelo si
//!   quien llama lo reparte.
//! - `cobertura`: área exacta de cada píxel con cualquier regla de relleno y cualquier solape.
//! - `recorte`: recortes como intervalos por subfila, sin halos por muchos que se encadenen.
//! - `mezcla`: modos de fusión y composición.

mod banda;
mod cobertura;
mod costuras;
mod geom;
mod lista;
mod menudo;
mod mezcla;
mod recorte;
mod simple;
mod tabla;
mod trayecto;
mod trazo;

pub use banda::{
    Indice, Listas, Obra, RasterGlifo, Reparto, Talleres, cobertura_de, pintar_en_bytes, pintar_en_factores, pintar_listas,
};
pub use cobertura::Regla;
pub use geom::{Caja, Matriz, Punto};
pub use lista::{Capa, Celda, Estampa, Extra, Forma, Geo, GlifoRaster, Grupo, Lista, Mascara, Mota, Op, Pintor, RellenoPatron, Tinta};
pub use menudo::Menudo;
pub use mezcla::{Mezcla, Px, desmultiplicar, lum};
pub use simple::vueltas_de;
pub use trayecto::Trayecto;
pub use trazo::{Pluma, Remate, Taller, Union, trazar};
