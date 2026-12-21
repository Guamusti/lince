//! Geometría en f64 y rasterizado por cobertura analítica.
//!
//! Fase 1: relleno de paths de segmentos rectos (las curvas se aplanan al construir el path)
//! con el área exacta de cada celda, y composición de color opaco o con alfa sobre fondo
//! blanco. Los recortes, los trazos y el winding exacto con solapes llegan en la fase 3.

mod geom;
mod lienzo;
mod trayecto;

pub use geom::{Matriz, Punto};
pub use lienzo::{Lienzo, Regla};
pub use trayecto::Trayecto;
