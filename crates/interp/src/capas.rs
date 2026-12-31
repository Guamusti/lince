//! Contenido opcional (ISO 32000-1, 8.11): qué capas están apagadas al abrir el documento.

use std::collections::{HashMap, HashSet};
use std::sync::Mutex;

use sintaxis::{Documento, Objeto, Ref};

/// Profundidad máxima al evaluar expresiones `/VE` (evita recursión desmedida en ciclos o árboles hostiles).
const TOPE_PROF_VE: usize = 64;
/// Nodos visitados al evaluar una expresión `/VE`.
const TOPE_NODOS_VE: usize = 65_536;

#[derive(Default)]
pub struct Ocultos {
    apagadas: HashSet<Ref>,
    /// Todas apagadas salvo estas (`/BaseState /OFF`).
    solo: Option<HashSet<Ref>>,
    /// Las ha elegido quien llama: no se mira lo que cada grupo diga de sí mismo.
    fijas: bool,
    /// Caché de evaluación por referencia (evita reevaluar OCMDs grandes en cada `BDC`/`Do`).
    cache: Mutex<HashMap<Ref, bool>>,
}

impl PartialEq for Ocultos {
    fn eq(&self, other: &Self) -> bool {
        self.apagadas == other.apagadas && self.solo == other.solo && self.fijas == other.fijas
    }
}

impl Ocultos {
    pub fn fijas(apagadas: &[Ref]) -> Ocultos {
        Ocultos { apagadas: apagadas.iter().copied().collect(), solo: None, fijas: true, cache: Mutex::default() }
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
        Some(Ocultos {
            apagadas: refs(b"OFF"),
            solo: base.then(|| refs(b"ON")),
            fijas: false,
            cache: Mutex::default(),
        })
    }

    fn apagada(&self, r: &Ref) -> bool {
        self.apagadas.contains(r) || self.solo.as_ref().is_some_and(|s| !s.contains(r))
    }

    /// Si un diccionario OCG se declara oculto para pantalla en `/Usage /View /ViewState`.
    fn no_en_pantalla_dic(&self, doc: &Documento, d: &sintaxis::Dic) -> bool {
        if self.fijas {
            return false;
        }
        let leer = || -> Option<bool> {
            let u = doc.resolver(d.get(b"Usage")?).ok()?;
            let w = doc.resolver(u.como_dic()?.get(b"View")?).ok()?;
            Some(doc.resolver(w.como_dic()?.get(b"ViewState")?).ok()?.es_nombre(b"OFF"))
        };
        leer() == Some(true)
    }

    /// Visibilidad de un OCG individual (`None` si el objeto es nulo o no es un diccionario OCG).
    fn ocg_visible(&self, doc: &Documento, o: &Objeto) -> Option<bool> {
        if let Some(r) = o.como_ref() {
            if let Ok(c) = self.cache.lock()
                && let Some(&oculto) = c.get(&r)
            {
                return Some(!oculto);
            }
            // Si ya está apagado en `/D`, no hace falta resolver su diccionario (salvo si pudiera ser nulo).
            if self.apagada(&r) {
                let v = doc.resolver(o).ok()?;
                if matches!(*v, Objeto::Nulo) {
                    return None;
                }
                if let Ok(mut c) = self.cache.lock()
                    && c.len() < 16_384
                {
                    c.insert(r, true);
                }
                return Some(false);
            }
        }
        let v = doc.resolver(o).ok()?;
        if matches!(*v, Objeto::Nulo) {
            return None;
        }
        let oculto = match v.como_dic() {
            Some(d) => {
                if self.no_en_pantalla_dic(doc, d) {
                    true
                } else if let Some(r) = o.como_ref() {
                    self.apagada(&r)
                } else {
                    self.solo.is_some()
                }
            }
            None => {
                let r = o.como_ref()?;
                self.apagada(&r)
            }
        };
        if let Some(r) = o.como_ref()
            && let Ok(mut c) = self.cache.lock()
            && c.len() < 16_384
        {
            c.insert(r, oculto);
        }
        Some(!oculto)
    }

    /// Evalúa una expresión de visibilidad `/VE` (ISO 32000-1, 8.11.2.2.2) con memoización por `Ref`.
    fn eval_ve(
        &self,
        doc: &Documento,
        o: &Objeto,
        memo: &mut HashMap<Ref, bool>,
        activos: &mut Vec<Ref>,
        prof: usize,
        nodos: &mut usize,
    ) -> bool {
        if prof > TOPE_PROF_VE || *nodos >= TOPE_NODOS_VE {
            return true;
        }
        *nodos += 1;
        let clave = o.como_ref();
        if let Some(r) = clave {
            if let Some(&res) = memo.get(&r) {
                return res;
            }
            if activos.contains(&r) {
                return true;
            }
        }
        let Ok(v) = doc.resolver(o) else { return true };
        let res = match v.como_array() {
            Some(a) => {
                if let Some(r) = clave {
                    activos.push(r);
                }
                let val = match a.first().and_then(|op| doc.resolver(op).ok()).and_then(|op| op.como_nombre().map(|n| n.bytes().to_vec())) {
                    Some(op) => match op.as_slice() {
                        b"And" => a[1..].iter().all(|x| self.eval_ve(doc, x, memo, activos, prof + 1, nodos)),
                        b"Or" => a[1..].iter().any(|x| self.eval_ve(doc, x, memo, activos, prof + 1, nodos)),
                        b"Not" => a.get(1).is_none_or(|x| !self.eval_ve(doc, x, memo, activos, prof + 1, nodos)),
                        _ => true,
                    },
                    None => true,
                };
                if clave.is_some() {
                    activos.pop();
                }
                val
            }
            None => self.ocg_visible(doc, o).unwrap_or(true),
        };
        if let Some(r) = clave {
            memo.insert(r, res);
        }
        res
    }

    /// Si un grupo (OCG) o una combinación de ellos (OCMD) no se ve.
    pub fn oculta(&self, doc: &Documento, o: &Objeto) -> bool {
        if let Some(r) = o.como_ref()
            && let Ok(c) = self.cache.lock()
            && let Some(&res) = c.get(&r)
        {
            return res;
        }
        let res = self.evaluar_oculta(doc, o);
        if let Some(r) = o.como_ref()
            && let Ok(mut c) = self.cache.lock()
            && c.len() < 16_384
        {
            c.insert(r, res);
        }
        res
    }

    fn evaluar_oculta(&self, doc: &Documento, o: &Objeto) -> bool {
        let Ok(v) = doc.resolver(o) else {
            return o.como_ref().is_some_and(|r| self.apagada(&r));
        };
        let Some(d) = v.como_dic() else {
            return o.como_ref().is_some_and(|r| self.apagada(&r));
        };
        let es_ocmd = d.tipo().is_some_and(|t| t.es(b"OCMD")) || d.contiene(b"VE") || d.contiene(b"OCGs");
        if !es_ocmd {
            return !self.ocg_visible(doc, o).unwrap_or(true);
        }
        // ISO 32000-1, 8.11.2.2.2: si existe `/VE`, manda sobre `/OCGs` y `/P`.
        if let Some(ve) = d.get(b"VE") {
            let mut memo = HashMap::new();
            let mut activos = Vec::new();
            let mut nodos = 0;
            return !self.eval_ve(doc, ve, &mut memo, &mut activos, 0, &mut nodos);
        }
        let Some(g) = d.get(b"OCGs") else { return false };
        let p = d
            .get(b"P")
            .and_then(|p| doc.resolver(p).ok())
            .and_then(|p| p.como_nombre().map(|n| n.bytes().to_vec()));
        let politica = p.as_deref().unwrap_or(b"AnyOn");
        let eval_lista = |iter: &mut dyn Iterator<Item = &Objeto>| -> bool {
            let mut hay_alguno = false;
            match politica {
                b"AllOn" => {
                    for x in iter {
                        if let Some(vis) = self.ocg_visible(doc, x)
                            && !vis
                        {
                            return false;
                        }
                    }
                    true
                }
                b"AnyOff" => {
                    for x in iter {
                        if let Some(vis) = self.ocg_visible(doc, x) {
                            hay_alguno = true;
                            if !vis {
                                return true;
                            }
                        }
                    }
                    !hay_alguno
                }
                b"AllOff" => {
                    for x in iter {
                        if let Some(vis) = self.ocg_visible(doc, x)
                            && vis
                        {
                            return false;
                        }
                    }
                    true
                }
                _ => {
                    for x in iter {
                        if let Some(vis) = self.ocg_visible(doc, x) {
                            hay_alguno = true;
                            if vis {
                                return true;
                            }
                        }
                    }
                    !hay_alguno
                }
            }
        };
        let visible = match doc.resolver(g) {
            Ok(v) if v.como_array().is_some() => eval_lista(&mut v.como_array().unwrap_or(&[]).iter()),
            _ => eval_lista(&mut std::iter::once(g)),
        };
        !visible
    }
}
