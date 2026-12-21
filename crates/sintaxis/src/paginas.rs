//! Árbol de páginas (ISO 32000-1, 7.7.3), recorrido sin recursión y con herencia de atributos.

use std::collections::HashSet;
use std::sync::Arc;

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

/// Lo que se recorre: un nodo (referencia o diccionario directo) y lo heredado hasta él.
struct Pendiente {
    nodo: Objeto,
    heredado: Arc<Heredado>,
}

/// Carta (US Letter): la MediaBox por defecto cuando no hay ninguna.
const CARTA: [f64; 4] = [0.0, 0.0, 612.0, 792.0];

pub(crate) fn indexar(doc: &Documento) -> Resultado<Vec<Pagina>> {
    let cat = doc.catalogo()?;
    let raiz = cat
        .como_dic()
        .and_then(|d| d.get(b"Pages"))
        .cloned()
        .ok_or_else(|| error!("el catálogo no tiene /Pages"))?;
    let mut sal = Vec::new();
    let mut vistos: HashSet<u32> = HashSet::new();
    let mut pila = vec![Pendiente { nodo: raiz, heredado: Arc::new(Heredado::default()) }];
    while let Some(Pendiente { nodo, heredado }) = pila.pop() {
        if let Objeto::Ref(r) = nodo
            && !vistos.insert(r.num)
        {
            continue; // nodo repetido o ciclo en el árbol: se ignora
        }
        let v: Arc<Objeto> = match &nodo {
            Objeto::Ref(_) => match doc.resolver(&nodo)? {
                crate::documento::Valor::Indirecto(a) => a,
                crate::documento::Valor::Directo(o) => Arc::new(o.clone()),
            },
            otro => Arc::new(otro.clone()),
        };
        let Some(d) = v.como_dic() else { continue };

        let mut h = heredado;
        let caja = |clave: &[u8]| d.get(clave).and_then(|o| leer_caja(doc, o));
        let media = caja(b"MediaBox");
        let crop = caja(b"CropBox");
        let giro = d.get(b"Rotate").and_then(|o| doc.resolver(o).ok()).and_then(|o| o.como_entero());
        let recursos = match d.get(b"Resources") {
            Some(o) => Some(match doc.resolver(o)? {
                crate::documento::Valor::Indirecto(a) => a,
                crate::documento::Valor::Directo(o) => Arc::new(o.clone()),
            }),
            None => None,
        };
        if media.is_some() || crop.is_some() || giro.is_some() || recursos.is_some() {
            let mut n = (*h).clone();
            n.media = media.or(n.media);
            n.crop = crop.or(n.crop);
            n.giro = giro.or(n.giro);
            n.recursos = recursos.or(n.recursos);
            h = Arc::new(n);
        }

        let es_nodo = match d.tipo() {
            Some(t) if t.es(b"Pages") => true,
            Some(t) if t.es(b"Page") => false,
            _ => d.contiene(b"Kids"),
        };
        if es_nodo {
            let kids = d.get(b"Kids").map(|k| doc.resolver(k)).transpose()?;
            if let Some(a) = kids.as_deref().and_then(Objeto::como_array) {
                for k in a.iter().rev() {
                    pila.push(Pendiente { nodo: k.clone(), heredado: h.clone() });
                }
            }
            continue;
        }

        if sal.len() >= doc.topes.paginas {
            return Err(error!("más de {} páginas", doc.topes.paginas));
        }
        let media = h.media.unwrap_or(CARTA);
        let caja = match h.crop {
            Some(c) => interseccion(c, media).unwrap_or(media),
            None => media,
        };
        let unidad = d
            .get(b"UserUnit")
            .and_then(|o| doc.numero(o))
            .filter(|u| u.is_finite() && *u > 0.0)
            .unwrap_or(1.0);
        sal.push(Pagina {
            dic: v.clone(),
            caja,
            giro: h.giro.map(|g| g.rem_euclid(360)).filter(|g| g % 90 == 0).unwrap_or(0) as u32,
            unidad,
            recursos: h.recursos.clone(),
        });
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
