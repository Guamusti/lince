//! Geometría en f64 y rasterizado por cobertura analítica.
//!
//! - [`Trayecto`]: paths en píxeles con las curvas aplanadas; [`trazar`] convierte trazos y guiones
//!   en polígonos.
//! - [`Lista`]: lo que hay que pintar. [`pintar_lista`] lo pinta por bandas de filas, en paralelo si
//!   quien llama lo reparte.
//! - `cobertura`: área exacta de cada píxel con cualquier regla de relleno y cualquier solape.
//! - `recorte`: recortes como intervalos por subfila, sin halos por muchos que se encadenen.
//! - `mezcla`: modos de fusión y composición.

mod banda;
mod cobertura;
mod geom;
mod lista;
mod mezcla;
mod recorte;
mod simple;
mod tabla;
mod trayecto;
mod trazo;

pub use banda::{Reparto, cobertura_de, pintar_en_bytes, pintar_lista};
pub use cobertura::Regla;
pub use geom::{Caja, Matriz, Punto};
pub use lista::{Capa, Celda, Extra, Forma, Geo, Grupo, Lista, Mascara, Op, Pintor, RellenoPatron, Tinta};
pub use mezcla::{Mezcla, Px, lum};
pub use simple::vueltas_de;
pub use trayecto::Trayecto;
pub use trazo::{Pluma, Remate, Taller, Union, trazar};
