//! Contenido opcional (ISO 32000-1, 8.11): qué capas están apagadas al abrir el documento.

use std::collections::HashSet;

use sintaxis::{Documento, Objeto, Ref};

#[derive(Default, PartialEq)]
pub struct Ocultos {
    apagadas: HashSet<Ref>,
    /// Todas apagadas salvo estas (`/BaseState /OFF`).
    solo: Option<HashSet<Ref>>,
    /// Las ha elegido quien llama: no se mira lo que cada grupo diga de sí mismo.
    fijas: bool,
}

impl Ocultos {
    pub fn fijas(apagadas: &[Ref]) -> Ocultos {
        Ocultos { apagadas: apagadas.iter().copied().collect(), solo: None, fijas: true }
    }

    pub fn cargar(doc: &Documento) -> Ocultos {
        Self::leer(doc).unwrap_or_default()
    }

    fn leer(doc: &Documento) -> Option<Ocultos> {
        let cat = doc.catalogo().ok()?;
        let oc = doc.resolver(cat.como_dic()?.get(b"OCProperties")?).ok()?;
        let d = doc.resolver(oc.como_dic()?.get(b"D")?).ok()?;
        let d = d.como_dic()?;
        let refs = |k: &[u8]| -> HashSet<Ref> {
            let v = d.get(k).and_then(|o| doc.resolver(o).ok());
            v.as_ref().and_then(|v| v.como_array()).map_or(HashSet::new(), |a| a.iter().filter_map(Objeto::como_ref).collect())
        };
        let base = d.get(b"BaseState").and_then(|o| doc.resolver(o).ok()).is_some_and(|b| b.es_nombre(b"OFF"));
        Some(Ocultos { apagadas: refs(b"OFF"), solo: base.then(|| refs(b"ON")), fijas: false })
    }

    fn apagada(&self, r: &Ref) -> bool {
        self.apagadas.contains(r) || self.solo.as_ref().is_some_and(|s| !s.contains(r))
    }

    /// Si un grupo (OCG) o una combinación de ellos (OCMD) no se ve.
    pub fn oculta(&self, doc: &Documento, o: &Objeto) -> bool {
        // Un grupo puede decir que no es para pantalla.
        let no_en_pantalla = |o: &Objeto| -> Option<bool> {
            let v = doc.resolver(o).ok()?;
            let u = doc.resolver(v.como_dic()?.get(b"Usage")?).ok()?;
            let w = doc.resolver(u.como_dic()?.get(b"View")?).ok()?;
            Some(doc.resolver(w.como_dic()?.get(b"ViewState")?).ok()?.es_nombre(b"OFF"))
        };
        if !self.fijas && no_en_pantalla(o) == Some(true) {
            return true;
        }
        if self.apagadas.is_empty() && self.solo.is_none() {
            return false;
        }
        if o.como_ref().is_some_and(|r| self.apagada(&r)) {
            return true;
        }
        let Ok(v) = doc.resolver(o) else { return false };
        let Some(d) = v.como_dic().filter(|d| d.tipo().is_some_and(|t| t.es(b"OCMD"))) else { return false };
        let Some(g) = d.get(b"OCGs") else { return false };
        let refs: Vec<Ref> = match g.como_ref().filter(|r| self.apagada(r)) {
            Some(r) => vec![r],
            None => {
                let Ok(v) = doc.resolver(g) else { return false };
                match &*v {
                    Objeto::Array(a) => a.iter().filter_map(Objeto::como_ref).collect(),
                    _ => g.como_ref().into_iter().collect(),
                }
            }
        };
        if refs.is_empty() {
            return false;
        }
        let vistas = refs.iter().filter(|r| !self.apagada(r)).count();
        let p = d.get(b"P").and_then(|p| p.como_nombre()).map_or(&b"AnyOn"[..], |p| p.bytes());
        !match p {
            b"AllOn" => vistas == refs.len(),
            b"AnyOff" => vistas < refs.len(),
            b"AllOff" => vistas == 0,
            _ => vistas > 0,
        }
    }
}
