//! Intérprete de content streams (ISO 32000-1, 8 y 9).
//!
//! Fase 1: estado gráfico (`q`/`Q`, `cm`), construcción de paths (`m l c v y h re`), relleno
//! (`f F f* B B* b b*`) y color de dispositivo (gris, RGB y CMYK con `g rg k` y `cs/sc/scn`).
//! Lo que aún no se dibuja (trazos, recortes, texto, imágenes, sombreados, XObjects) se lee
//! bien y se anota como aviso, para que el resto de la página salga.

mod contenido;
mod estado;

pub use contenido::{Avisos, dibujar_pagina};
pub use estado::{Color, Estado};
