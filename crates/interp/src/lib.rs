//! Intérprete de content streams (ISO 32000-1, 8 y 9): los traduce a una lista de dibujo de `raster`.

mod anotaciones;
mod capas;
mod color;
mod contenido;
mod estado;
mod formas;
mod fuente;
mod grabar;
mod imagen;
mod malla;
mod objetos;
mod repartir;
mod sombreado;
mod texto;
mod textura;
mod trozos;

pub use contenido::{Avisos, Opciones, dibujar_pagina};
pub use fuente::CacheFuentes;
