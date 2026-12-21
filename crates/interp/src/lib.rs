//! Intérprete de content streams (ISO 32000-1, 8 y 9): los traduce a una lista de dibujo de `raster`.

mod contenido;
mod estado;
mod grabar;

pub use contenido::{Avisos, dibujar_pagina};
