//! Texto (ISO 32000-1, 9).

use sintaxis::{Objeto, Resultado};

use crate::contenido::Interprete;

#[derive(Clone, Default, PartialEq)]
pub struct EstadoTexto {}

#[derive(Default)]
pub struct Fuentes {}

impl Interprete<'_> {
    pub fn poner_fuente(&mut self, _f: &Objeto, _t: f64) {}

    pub fn texto(&mut self, _op: &[u8], _ver: bool) -> Resultado<()> {
        self.avisos.insert("texto (fase 7)");
        Ok(())
    }
}
