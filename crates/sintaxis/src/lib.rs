//! Sintaxis de PDF (ISO 32000-1, capítulo 7): lexer, objetos, tabla xref, streams y árbol de
//! páginas.
//!
//! El crate no toca el sistema de ficheros: lee mediante el trait [`Fuente`], con acceso
//! aleatorio, para que el mismo código sirva en nativo (`pread`) y en WebAssembly (`Blob.slice`).
//! Nada aquí recurre sin tope: los objetos anidados, el árbol de páginas y las cadenas `/Prev`
//! se recorren con pilas explícitas y topes.

mod cifrado;
mod documento;
mod ejecutor;
mod error;
mod flujos;
mod fuente;
mod lector;
mod lexer;
mod objeto;
mod paginas;
mod parser;
mod reparar;
mod resumen;
mod xref;

pub use filtros::Cabecera;
pub use documento::{Documento, Topes, Valor};
pub use ejecutor::{Ejecutor, Secuencial};
pub use error::{Error, Resultado};
pub use fuente::{Fuente, FuenteMemoria, Tramo};
pub use lector::{ComoOrigen, Lector};
pub use lexer::{Lexer, Palabra, Token};
pub use objeto::{Dic, Flujo, Nombre, Objeto, Ref};
pub use paginas::Pagina;
pub use parser::Parser;
