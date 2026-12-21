//! Árbol de páginas (ISO 32000-1, 7.7.3), recorrido sin recursión y con herencia de atributos.
//!
//! Dos caminos:
//! - **Normal** ([`indexar`]): recorre el árbol entero con una pila explícita y guarda todas las
//!   páginas. Aguanta ciclos, nodos repetidos y `/Count` falsos.
//! - **Rápido** ([`buscar`]): baja directamente a la página pedida guiándose por `/Count`. En
//!   cada nodo del camino comprueba que la suma de las cuentas de sus hijos es su `/Count` y que
//!   no se repite ningún nodo; si algo no cuadra, devuelve `None` y se usa el camino normal.

use std::collections::HashSet;
use std::sync::Arc;

use crate::documento::Cache;
use crate::{Dic, Documento, Objeto, Resultado, error};

/// Una página ya con sus atributos heredados resueltos.
#[derive(Debug, Clone)]
pub struct Pagina {
    pub dic: Arc<Objeto>,
    /// Caja visible en unidades de usuario: CropBox recortada a la MediaBox, normalizada
    /// (x0 < x1, y0 < y1).
    pub caja: [f64; 4],
    /// Giro en grados en sentido horario: 0, 90, 180 o 270.
    pub giro: u32,
    /// `/UserUnit` (PDF 1.6): tamaño de la unidad en puntos.
    pub unidad: f64,
    pub recursos: Option<Arc<Objeto>>,
}

impl Pagina {
    /// Tamaño en puntos tal como se ve: con `/Rotate` y `/UserUnit` aplicados.
    pub fn tamano_pt(&self) -> (f64, f64) {
        let w = (self.caja[2] - self.caja[0]) * self.unidad;
        let h = (self.caja[3] - self.caja[1]) * self.unidad;
        if self.giro % 180 == 90 { (h, w) } else { (w, h) }
    }

    pub fn dic(&self) -> &Dic {
        static VACIO: std::sync::OnceLock<Dic> = std::sync::OnceLock::new();
        self.dic.como_dic().unwrap_or_else(|| VACIO.get_or_init(Dic::default))
    }
}

#[derive(Clone, Default)]
struct Heredado {
    media: Option<[f64; 4]>,
    crop: Option<[f64; 4]>,
    giro: Option<i64>,
    recursos: Option<Arc<Objeto>>,
}

/// Carta (US Letter): la MediaBox por defecto cuando no hay ninguna.
const CARTA: [f64; 4] = [0.0, 0.0, 612.0, 792.0];

/// Lo heredable de un nodo, aplicado sobre lo heredado hasta él. Solo se copia si cambia algo.
fn heredar(doc: &Documento, d: &Dic, h: Arc<Heredado>) -> Resultado<Arc<Heredado>> {
    let caja = |clave: &[u8]| d.get(clave).and_then(|o| leer_caja(doc, o));
    let media = caja(b"MediaBox");
    let crop = caja(b"CropBox");
    let giro = d.get(b"Rotate").and_then(|o| doc.resolver(o).ok()).and_then(|o| o.como_entero());
    let recursos = match d.get(b"Resources") {
        Some(o) => Some(doc.resolver(o)?.compartido()),
        None => None,
    };
    if media.is_none() && crop.is_none() && giro.is_none() && recursos.is_none() {
        return Ok(h);
    }
    let mut n = (*h).clone();
    n.media = media.or(n.media);
    n.crop = crop.or(n.crop);
    n.giro = giro.or(n.giro);
    n.recursos = recursos.or(n.recursos);
    Ok(Arc::new(n))
}

fn es_nodo(d: &Dic) -> bool {
    match d.tipo() {
        Some(t) if t.es(b"Pages") => true,
        Some(t) if t.es(b"Page") => false,
        _ => d.contiene(b"Kids"),
    }
}

fn hacer_pagina(doc: &Documento, v: Arc<Objeto>, h: &Heredado) -> Pagina {
    let d = v.como_dic().cloned().unwrap_or_default();
    let media = h.media.unwrap_or(CARTA);
    let caja = match h.crop {
        Some(c) => interseccion(c, media).unwrap_or(media),
        None => media,
    };
    let unidad = d.get(b"UserUnit").and_then(|o| doc.numero(o)).filter(|u| u.is_finite() && *u > 0.0).unwrap_or(1.0);
    Pagina {
        dic: v,
        caja,
        giro: h.giro.map(|g| g.rem_euclid(360)).filter(|g| g % 90 == 0).unwrap_or(0) as u32,
        unidad,
        recursos: h.recursos.clone(),
    }
}

fn raiz(doc: &Documento) -> Resultado<Objeto> {
    let cat = doc.catalogo()?;
    cat.como_dic().and_then(|d| d.get(b"Pages")).cloned().ok_or_else(|| error!("el catálogo no tiene /Pages"))
}

/// `/Count` de un nodo, si es un entero no negativo.
fn cuenta(doc: &Documento, d: &Dic) -> Option<usize> {
    let c = doc.resolver(d.get(b"Count")?).ok()?.como_entero()?;
    usize::try_from(c).ok()
}

/// Páginas según el `/Count` de la raíz, si es creíble (no más que objetos tiene el fichero).
pub(crate) fn contar_rapido(doc: &Documento) -> Option<usize> {
    let r = raiz(doc).ok()?;
    let v = doc.resolver(&r).ok()?;
    let d = v.como_dic()?;
    if !es_nodo(d) {
        return Some(1);
    }
    cuenta(doc, d).filter(|&c| c <= doc.topes.paginas && c <= doc.num_objetos())
}

/// Camino rápido: la página `i` (desde 0) bajando por `/Count`. `Ok(None)` si las cuentas no
/// cuadran o el árbol tiene ciclos: entonces hay que usar [`indexar`].
pub(crate) fn buscar(doc: &Documento, mut i: usize) -> Resultado<Option<Pagina>> {
    let r = raiz(doc)?;
    let mut vistos: HashSet<u32> = HashSet::new();
    if let Objeto::Ref(x) = r {
        vistos.insert(x.num);
    }
    let mut v = doc.resolver_con(&r, Cache::No)?.compartido();
    let mut h = Arc::new(Heredado::default());
    loop {
        let Some(d) = v.como_dic() else { return Ok(None) };
        h = heredar(doc, d, h)?;
        if !es_nodo(d) {
            return Ok(if i == 0 { Some(hacer_pagina(doc, v.clone(), &h)) } else { None });
        }
        let Some(total) = cuenta(doc, d) else { return Ok(None) };
        let kids = match d.get(b"Kids") {
            Some(k) => doc.resolver(k)?.compartido(),
            None => return Ok(None),
        };
        let Some(kids) = kids.como_array() else { return Ok(None) };
        let mut suma = 0usize;
        let mut elegido: Option<Arc<Objeto>> = None;
        for k in kids {
            if let Objeto::Ref(x) = k
                && !vistos.insert(x.num)
            {
                return Ok(None); // ciclo o nodo compartido
            }
            let kv = doc.resolver_con(k, Cache::No)?.compartido();
            let Some(kd) = kv.como_dic() else { continue }; // hijo roto: no cuenta
            let c = if es_nodo(kd) {
                match cuenta(doc, kd) {
                    Some(c) => c,
                    None => return Ok(None),
                }
            } else {
                1
            };
            if elegido.is_none() {
                if i < c {
                    elegido = Some(kv);
                } else {
                    i -= c;
                }
            }
            suma = suma.saturating_add(c);
        }
        if suma != total {
            return Ok(None);
        }
        match elegido {
            Some(e) => v = e,
            None => return Ok(None),
        }
    }
}

/// Camino normal: todas las páginas, en orden.
pub(crate) fn indexar(doc: &Documento) -> Resultado<Vec<Pagina>> {
    let mut sal = Vec::new();
    let mut vistos: HashSet<u32> = HashSet::new();
    let mut pila: Vec<(Objeto, Arc<Heredado>)> = vec![(raiz(doc)?, Arc::new(Heredado::default()))];
    while let Some((nodo, heredado)) = pila.pop() {
        if let Objeto::Ref(r) = nodo
            && !vistos.insert(r.num)
        {
            continue; // nodo repetido o ciclo en el árbol: se ignora
        }
        let v = doc.resolver_con(&nodo, Cache::No)?.compartido();
        let Some(d) = v.como_dic() else { continue };
        let h = heredar(doc, d, heredado)?;
        if es_nodo(d) {
            let kids = d.get(b"Kids").map(|k| doc.resolver(k)).transpose()?;
            if let Some(a) = kids.as_deref().and_then(Objeto::como_array) {
                for k in a.iter().rev() {
                    pila.push((k.clone(), h.clone()));
                }
            }
            continue;
        }
        if sal.len() >= doc.topes.paginas {
            return Err(error!("más de {} páginas", doc.topes.paginas));
        }
        sal.push(hacer_pagina(doc, v.clone(), &h));
    }
    Ok(sal)
}

fn leer_caja(doc: &Documento, o: &Objeto) -> Option<[f64; 4]> {
    let v = doc.resolver(o).ok()?;
    let a = v.como_array()?;
    if a.len() < 4 {
        return None;
    }
    let mut n = [0.0; 4];
    for (i, x) in a.iter().take(4).enumerate() {
        n[i] = doc.numero(x)?;
        if !n[i].is_finite() {
            return None;
        }
    }
    let c = [n[0].min(n[2]), n[1].min(n[3]), n[0].max(n[2]), n[1].max(n[3])];
    if c[2] - c[0] <= 0.0 || c[3] - c[1] <= 0.0 {
        return None; // caja vacía: como si no estuviera
    }
    Some(c)
}

fn interseccion(a: [f64; 4], b: [f64; 4]) -> Option<[f64; 4]> {
    let c = [a[0].max(b[0]), a[1].max(b[1]), a[2].min(b[2]), a[3].min(b[3])];
    if c[2] > c[0] && c[3] > c[1] { Some(c) } else { None }
}
