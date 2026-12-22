//! Árbol de páginas (ISO 32000-1, 7.7.3), recorrido sin recursión y con herencia de atributos.
//!
//! Dos caminos, con la misma lógica de nodo ([`Ficha`]):
//! - **Normal** ([`indexar`]): recorre el árbol entero con una pila explícita y guarda todas las
//!   páginas. Aguanta ciclos, nodos repetidos y `/Count` falsos. En documentos grandes, con un
//!   ejecutor de varios hilos, antes se sacan en paralelo las fichas de todos los objetos que
//!   parecen nodos del árbol; el recorrido usa esas fichas y, para cualquier objeto que no
//!   tenga ficha, lo resuelve como siempre. El resultado es idéntico; solo cambia el coste.
//! - **Rápido** ([`buscar`]): baja directamente a la página pedida guiándose por `/Count`, con
//!   un tope de niveles. En cada nodo del camino comprueba que la suma de las cuentas de sus
//!   hijos es su `/Count` y que no se repite ningún nodo; si algo no cuadra, o el tope se
//!   agota, se usa el camino normal.

use std::borrow::Cow;
use std::collections::HashSet;
use std::sync::Arc;

use crate::documento::Cache;
use crate::{Dic, Documento, Objeto, Resultado, error};

/// Una página ya con sus atributos heredados resueltos.
#[derive(Debug, Clone)]
pub struct Pagina {
    /// El objeto de la página: casi siempre una referencia. Su diccionario se obtiene con
    /// [`Documento::dic_pagina`].
    pub objeto: Objeto,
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
}

/// Las claves de un nodo que importan al árbol de páginas.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Clave {
    Kids,
    Count,
    MediaBox,
    CropBox,
    Rotate,
    Resources,
    UserUnit,
}

const CLAVES: [(Clave, &[u8]); 7] = [
    (Clave::Kids, b"Kids"),
    (Clave::Count, b"Count"),
    (Clave::MediaBox, b"MediaBox"),
    (Clave::CropBox, b"CropBox"),
    (Clave::Rotate, b"Rotate"),
    (Clave::Resources, b"Resources"),
    (Clave::UserUnit, b"UserUnit"),
];

/// Lo que el árbol de páginas necesita de un diccionario, sin resolver: si es nodo y sus claves
/// relevantes. Es todo lo que miran los dos caminos.
#[derive(Debug, Clone)]
pub(crate) struct Ficha {
    nodo: bool,
    claves: Box<[(Clave, Objeto)]>,
}

impl Ficha {
    pub(crate) fn de(d: &Dic) -> Ficha {
        Ficha::desde(d.clone())
    }

    /// Como [`Ficha::de`], quedándose con los valores sin copiarlos. Con claves repetidas gana
    /// la última, igual que en [`Dic::get`].
    pub(crate) fn desde(d: Dic) -> Ficha {
        let nodo = match d.tipo() {
            Some(t) if t.es(b"Pages") => true,
            Some(t) if t.es(b"Page") => false,
            _ => d.contiene(b"Kids"),
        };
        let mut claves: Vec<(Clave, Objeto)> = Vec::new();
        for (k, v) in d.0.into_iter().rev() {
            if let Some(&(c, _)) = CLAVES.iter().find(|(_, n)| k.es(n))
                && !claves.iter().any(|(x, _)| *x == c)
            {
                claves.push((c, v));
            }
        }
        Ficha { nodo, claves: claves.into_boxed_slice() }
    }

    /// Si merece ficha en el escaneo: los diccionarios con `/Type /Page`, `/Type /Pages` o
    /// `/Kids`. Los demás, si el árbol los usa, se resuelven por el camino de siempre.
    pub(crate) fn candidato_crudo(b: &[u8]) -> bool {
        // Prefiltro sobre los bytes: sin `/Kids` ni `/Page` escritos tal cual, no puede ser
        // candidato salvo con escapes `#` en los nombres; esos se quedan sin ficha y el recorrido
        // los resuelve por el camino normal, con el mismo resultado.
        let mut i = 0;
        while let Some(k) = b[i..].iter().position(|&c| c == b'/') {
            let j = i + k + 1;
            if let Some(r) = b.get(j..j + 4)
                && (r == b"Kids" || r == b"Page")
            {
                return true;
            }
            i = j;
        }
        false
    }

    pub(crate) fn candidato(d: &Dic) -> bool {
        matches!(d.tipo(), Some(t) if t.es(b"Page") || t.es(b"Pages")) || d.contiene(b"Kids")
    }

    fn get(&self, c: Clave) -> Option<&Objeto> {
        self.claves.iter().find(|(k, _)| *k == c).map(|(_, v)| v)
    }
}

/// Fichas sacadas de antemano, por número de objeto.
pub(crate) type Fichas = Vec<Option<Ficha>>;

/// Fichas del árbol más un resumen denso de lo que el descenso mira en cada nodo: si tiene
/// ficha, si es nodo, su `/Count`, si tiene claves heredables y sus hijos (si son una lista
/// directa de referencias), todo seguido en memoria. Es lo mismo que se sacaría de la ficha,
/// precalculado.
pub(crate) struct Arbol {
    pub(crate) fichas: Fichas,
    resumen: Vec<Resumen>,
    hijos: Vec<u32>,
}

#[derive(Clone, Copy, Default)]
pub(crate) struct Resumen {
    bits: u64,
    hijos_ini: u32,
}

const PRESENTE: u64 = 1 << 63;
const NODO: u64 = 1 << 62;
const HEREDA: u64 = 1 << 61;
const SIN_CUENTA: u64 = 1 << 60;
const PLANOS: u64 = 1 << 59;
const CUENTA: u64 = (1 << 40) - 1;
const DESP_LARGO: u32 = 40;
const TOPE_PLANOS: usize = 1 << 16;

/// Resumen de una ficha más sus hijos planos, tal como sale del escaneo.
pub(crate) struct Resumido {
    pub(crate) bits: u64,
    pub(crate) hijos: Option<Vec<u32>>,
}

/// Escaneo rápido, sin reservas por nodo, de un diccionario simple (`/Page` o `/Pages` sin claves
/// heredables ni rarezas). Devuelve `Some(0)` si seguro no es candidato, `Some(bits)` si basta el
/// resumen (añadiendo sus hijos a `hijos`), o `None` para que lo lea el parser completo.
pub(crate) fn resumen_rapido(b: &[u8], hijos: &mut Vec<u32>) -> Option<u64> {
    let mut i = 0;
    let saltar = |i: &mut usize| {
        while *i < b.len() && crate::lexer::es_blanco(b[*i]) {
            *i += 1;
        }
    };
    let leer_nombre = |i: &mut usize| -> Option<&[u8]> {
        if *i >= b.len() || b[*i] != b'/' {
            return None;
        }
        *i += 1;
        let ini = *i;
        while *i < b.len() && crate::lexer::es_regular(b[*i]) {
            if b[*i] == b'#' {
                return None;
            }
            *i += 1;
        }
        Some(&b[ini..*i])
    };
    let leer_u64 = |i: &mut usize| -> Option<u64> {
        let ini = *i;
        let mut v = 0u64;
        while *i < b.len() && b[*i].is_ascii_digit() {
            v = v.checked_mul(10)?.checked_add((b[*i] - b'0') as u64)?;
            *i += 1;
        }
        if *i == ini || (*i < b.len() && crate::lexer::es_regular(b[*i])) {
            return None;
        }
        Some(v)
    };
    // Salta un valor simple (nombre, número, ref, bool/null o array plano de ellos).
    let saltar_valor = |i: &mut usize| -> Option<()> {
        let mut en_array = false;
        loop {
            saltar(i);
            let &c = b.get(*i)?;
            match c {
                b'/' => {
                    leer_nombre(i)?;
                }
                b'[' if !en_array => {
                    *i += 1;
                    en_array = true;
                    continue;
                }
                b']' if en_array => {
                    *i += 1;
                    return Some(());
                }
                b'0'..=b'9' | b'+' | b'-' | b'.' => {
                    while *i < b.len() && crate::lexer::es_regular(b[*i]) {
                        *i += 1;
                    }
                    // Si es una referencia `n g R`, saltamos también `g` y `R`.
                    let marca = *i;
                    saltar(i);
                    if b.get(*i).is_some_and(u8::is_ascii_digit) {
                        while *i < b.len() && b[*i].is_ascii_digit() {
                            *i += 1;
                        }
                        saltar(i);
                        if b.get(*i) == Some(&b'R') && b.get(*i + 1).is_none_or(|&x| !crate::lexer::es_regular(x)) {
                            *i += 1;
                        } else {
                            *i = marca;
                        }
                    } else {
                        *i = marca;
                    }
                }
                b'a'..=b'z' | b'A'..=b'Z' => {
                    while *i < b.len() && crate::lexer::es_regular(b[*i]) {
                        *i += 1;
                    }
                }
                _ => return None,
            }
            if !en_array {
                return Some(());
            }
        }
    };

    saltar(&mut i);
    if b.get(i..i + 2) != Some(b"<<") {
        return None;
    }
    i += 2;
    let hijos_ini = hijos.len();
    let (mut es_pages, mut es_page, mut tiene_kids) = (false, false, false);
    let mut cuenta_v: Option<u64> = None;
    loop {
        saltar(&mut i);
        if b.get(i..i + 2) == Some(b">>") {
            break;
        }
        let Some(clave) = leer_nombre(&mut i) else {
            hijos.truncate(hijos_ini);
            return None;
        };
        saltar(&mut i);
        match clave {
            b"Type" => {
                let Some(n) = leer_nombre(&mut i) else {
                    hijos.truncate(hijos_ini);
                    return None;
                };
                match n {
                    b"Pages" => {
                        es_pages = true;
                        es_page = false;
                    }
                    b"Page" => {
                        es_page = true;
                        es_pages = false;
                    }
                    _ => {
                        es_pages = false;
                        es_page = false;
                    }
                }
            }
            b"Count" => {
                let Some(c) = leer_u64(&mut i) else {
                    hijos.truncate(hijos_ini);
                    return None;
                };
                // Comprueba que no sea el inicio de una referencia indirecta `n g R`.
                let m = i;
                saltar(&mut i);
                if b.get(i).is_some_and(u8::is_ascii_digit) {
                    hijos.truncate(hijos_ini);
                    return None;
                }
                i = m;
                if c > CUENTA {
                    hijos.truncate(hijos_ini);
                    return None;
                }
                cuenta_v = Some(c);
            }
            b"Kids" => {
                if b.get(i) != Some(&b'[') {
                    hijos.truncate(hijos_ini);
                    return None;
                }
                i += 1;
                hijos.truncate(hijos_ini);
                tiene_kids = true;
                loop {
                    saltar(&mut i);
                    if b.get(i) == Some(&b']') {
                        i += 1;
                        break;
                    }
                    let Some(num) = leer_u64(&mut i).and_then(|v| u32::try_from(v).ok()) else {
                        hijos.truncate(hijos_ini);
                        return None;
                    };
                    saltar(&mut i);
                    let Some(gener) = leer_u64(&mut i) else {
                        hijos.truncate(hijos_ini);
                        return None;
                    };
                    saltar(&mut i);
                    if gener != 0 || b.get(i) != Some(&b'R') || b.get(i + 1).is_some_and(|&c| crate::lexer::es_regular(c)) {
                        hijos.truncate(hijos_ini);
                        return None;
                    }
                    i += 1;
                    hijos.push(num);
                    if hijos.len() - hijos_ini >= TOPE_PLANOS {
                        hijos.truncate(hijos_ini);
                        return None;
                    }
                }
            }
            b"MediaBox" | b"CropBox" | b"Rotate" | b"Resources" | b"UserUnit" => {
                hijos.truncate(hijos_ini);
                return None;
            }
            _ => {
                if saltar_valor(&mut i).is_none() {
                    hijos.truncate(hijos_ini);
                    return None;
                }
            }
        }
    }
    let nodo = if es_pages {
        true
    } else if es_page {
        false
    } else if tiene_kids {
        true
    } else {
        hijos.truncate(hijos_ini);
        return Some(0);
    };
    if nodo {
        let Some(c) = cuenta_v else {
            hijos.truncate(hijos_ini);
            return None;
        };
        if !tiene_kids {
            hijos.truncate(hijos_ini);
            return None;
        }
        let n = hijos.len() - hijos_ini;
        Some(PRESENTE | NODO | PLANOS | c | ((n as u64) << DESP_LARGO))
    } else {
        hijos.truncate(hijos_ini);
        Some(PRESENTE)
    }
}

impl Arbol {
    /// El resumen de una ficha, con el mismo [`cuenta`] que usa el descenso.
    pub(crate) fn resumir(doc: &Documento, f: &Ficha) -> Resumido {
        let mut r = PRESENTE;
        let mut hijos = None;
        if f.nodo {
            r |= NODO;
            r |= match cuenta(doc, f) {
                // Una cuenta de 2^40 o más no puede cuadrar nunca (hay menos objetos): como sin
                // cuenta, que también acaba en el camino normal.
                Some(c) if (c as u64) <= CUENTA => c as u64,
                _ => SIN_CUENTA,
            };
            if let Some(Objeto::Array(a)) = f.get(Clave::Kids)
                && a.len() < TOPE_PLANOS
                && a.iter().all(|k| matches!(k, Objeto::Ref(_)))
            {
                r |= PLANOS | (a.len() as u64) << DESP_LARGO;
                hijos = Some(a.iter().filter_map(|k| k.como_ref().map(|x| x.num)).collect());
            }
        }
        let hereda = [Clave::MediaBox, Clave::CropBox, Clave::Rotate, Clave::Resources];
        if f.claves.iter().any(|(k, _)| hereda.contains(k)) {
            r |= HEREDA;
        }
        Resumido { bits: r, hijos }
    }

    pub(crate) fn new(n: usize) -> Self {
        let mut fichas = Vec::new();
        fichas.resize_with(n, || None);
        Self { fichas, resumen: vec![Resumen::default(); n], hijos: Vec::new() }
    }

    pub(crate) fn poner(&mut self, num: u32, f: Option<Ficha>, bits: u64, hijos: &[u32]) {
        let i = num as usize;
        let mut res = Resumen { bits, hijos_ini: 0 };
        if bits & PLANOS != 0 {
            match u32::try_from(self.hijos.len()) {
                Ok(ini) => {
                    res.hijos_ini = ini;
                    self.hijos.extend_from_slice(hijos);
                }
                Err(_) => res.bits &= !PLANOS,
            }
        }
        self.fichas[i] = f;
        self.resumen[i] = res;
    }

    fn resumen(&self, o: &Objeto) -> Option<Resumen> {
        let Objeto::Ref(r) = o else { return None };
        self.resumen.get(r.num as usize).copied().filter(|v| v.bits & PRESENTE != 0)
    }

    /// (es nodo, `/Count`) de un hijo, si tiene ficha.
    fn rapido(&self, o: &Objeto) -> Option<(bool, Option<usize>)> {
        let v = self.resumen(o)?.bits;
        let nodo = v & NODO != 0;
        let c = if v & SIN_CUENTA != 0 { None } else { Some((v & CUENTA) as usize) };
        Some((nodo, c))
    }
}

/// Lo que el descenso necesita de un nodo, del resumen si lo hay o de su ficha.
struct Paso<'a> {
    nodo: bool,
    cuenta: Option<usize>,
    hereda: bool,
    planos: Option<&'a [u32]>,
    ficha: Option<Cow<'a, Ficha>>,
}

fn paso<'a>(doc: &Documento, nodo: &Objeto, arbol: Option<&'a Arbol>) -> Resultado<Option<Paso<'a>>> {
    if let Some(a) = arbol
        && let Some(r) = a.resumen(nodo)
    {
        let b = r.bits;
        let planos = (b & PLANOS != 0).then(|| {
            let ini = r.hijos_ini as usize;
            let largo = ((b >> DESP_LARGO) as usize) & (TOPE_PLANOS - 1);
            &a.hijos[ini..ini + largo]
        });
        return Ok(Some(Paso {
            nodo: b & NODO != 0,
            cuenta: if b & SIN_CUENTA != 0 { None } else { Some((b & CUENTA) as usize) },
            hereda: b & HEREDA != 0,
            planos,
            ficha: None,
        }));
    }
    let Some(f) = ficha(doc, nodo, arbol.map(|a| &a.fichas))? else { return Ok(None) };
    Ok(Some(Paso { nodo: f.nodo, cuenta: if f.nodo { cuenta(doc, &f) } else { None }, hereda: true, planos: None, ficha: Some(f) }))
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

/// Niveles que baja el camino rápido antes de rendirse al normal.
const TOPE_NIVELES_RAPIDO: usize = 32;

/// La ficha de un nodo: de las ya sacadas si la hay; si no, resolviéndolo. `None` si no es un
/// diccionario.
fn ficha<'a>(doc: &Documento, nodo: &Objeto, fichas: Option<&'a Fichas>) -> Resultado<Option<Cow<'a, Ficha>>> {
    if let (Objeto::Ref(r), Some(f)) = (nodo, fichas)
        && let Some(Some(fi)) = f.get(r.num as usize)
    {
        return Ok(Some(Cow::Borrowed(fi)));
    }
    let v = doc.resolver_con(nodo, Cache::No)?;
    Ok(v.como_dic().map(|d| Cow::Owned(Ficha::de(d))))
}

/// Lo heredable de un nodo, aplicado sobre lo heredado hasta él. Solo se copia si cambia algo.
fn heredar(doc: &Documento, f: &Ficha, h: Arc<Heredado>) -> Resultado<Arc<Heredado>> {
    let caja = |c| f.get(c).and_then(|o| leer_caja(doc, o));
    let media = caja(Clave::MediaBox);
    let crop = caja(Clave::CropBox);
    let giro = f.get(Clave::Rotate).and_then(|o| doc.resolver(o).ok()).and_then(|o| o.como_entero());
    let recursos = match f.get(Clave::Resources) {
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

fn hacer_pagina(doc: &Documento, objeto: Objeto, f: &Ficha, h: &Heredado) -> Pagina {
    let media = h.media.unwrap_or(CARTA);
    let caja = match h.crop {
        Some(c) => interseccion(c, media).unwrap_or(media),
        None => media,
    };
    let unidad =
        f.get(Clave::UserUnit).and_then(|o| doc.numero(o)).filter(|u| u.is_finite() && *u > 0.0).unwrap_or(1.0);
    Pagina {
        objeto,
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
fn cuenta(doc: &Documento, f: &Ficha) -> Option<usize> {
    let c = doc.resolver(f.get(Clave::Count)?).ok()?.como_entero()?;
    usize::try_from(c).ok()
}

fn hijos<'a>(doc: &'a Documento, f: &'a Ficha) -> Resultado<Option<crate::Valor<'a>>> {
    Ok(match f.get(Clave::Kids) {
        Some(k) => Some(doc.resolver(k)?),
        None => None,
    })
}

/// Nodos ya vistos: un bit por número de objeto (los números fuera de la xref, en un conjunto).
struct Vistos {
    bits: Vec<u64>,
    resto: HashSet<u32>,
}

impl Vistos {
    fn new(n: usize) -> Self {
        Self { bits: vec![0; n.div_ceil(64)], resto: HashSet::new() }
    }
    /// `true` si no estaba.
    fn insertar(&mut self, num: u32) -> bool {
        let (i, b) = (num as usize / 64, 1u64 << (num % 64));
        match self.bits.get_mut(i) {
            Some(w) => {
                let nuevo = *w & b == 0;
                *w |= b;
                nuevo
            }
            None => self.resto.insert(num),
        }
    }
}

/// Páginas según el `/Count` de la raíz, si es creíble (no más que objetos tiene el fichero).
pub(crate) fn contar_rapido(doc: &Documento) -> Option<usize> {
    let f = ficha(doc, &raiz(doc).ok()?, None).ok()??;
    if !f.nodo {
        return Some(1);
    }
    cuenta(doc, &f).filter(|&c| c <= doc.topes.paginas && c <= doc.num_objetos())
}

/// Resultado del camino rápido.
pub(crate) enum Busqueda {
    Encontrada(Pagina),
    /// Las cuentas no cuadran, hay ciclos o la página no existe según el árbol.
    NoCuadra,
    /// Está más honda que el tope de niveles.
    Lejos,
}

/// La ficha de un paso: la que ya traía o, si venía del resumen, la de las fichas.
fn con_ficha<'a>(
    doc: &Documento,
    fichas: Option<&'a Fichas>,
    ya: Option<Cow<'a, Ficha>>,
    nodo: &Objeto,
) -> Resultado<Option<Cow<'a, Ficha>>> {
    match ya {
        Some(f) => Ok(Some(f)),
        None => ficha(doc, nodo, fichas),
    }
}

/// Camino rápido: la página `i` (desde 0) bajando por `/Count`. Sin `arbol`, con tope de
/// niveles; con él, hasta el fondo, mirando las fichas ya sacadas.
pub(crate) fn buscar(doc: &Documento, mut i: usize, arbol: Option<&Arbol>) -> Resultado<Busqueda> {
    let fichas = arbol.map(|a| &a.fichas);
    let tope = if arbol.is_some() { usize::MAX } else { TOPE_NIVELES_RAPIDO };
    let mut nodo = raiz(doc)?;
    let mut vistos = Vistos::new(doc.num_objetos());
    if let Objeto::Ref(x) = nodo {
        vistos.insertar(x.num);
    }
    let mut h = Arc::new(Heredado::default());
    for _ in 0..tope {
        let Some(mut p) = paso(doc, &nodo, arbol)? else { return Ok(Busqueda::NoCuadra) };
        if p.hereda {
            let Some(f) = con_ficha(doc, fichas, p.ficha.take(), &nodo)? else { return Ok(Busqueda::NoCuadra) };
            h = heredar(doc, &f, h)?;
            p.ficha = Some(f);
        }
        if !p.nodo {
            if i != 0 {
                return Ok(Busqueda::NoCuadra);
            }
            let Some(f) = con_ficha(doc, fichas, p.ficha, &nodo)? else { return Ok(Busqueda::NoCuadra) };
            return Ok(Busqueda::Encontrada(hacer_pagina(doc, nodo, &f, &h)));
        }
        let Some(total) = p.cuenta else { return Ok(Busqueda::NoCuadra) };
        let mut suma = 0usize;
        let mut elegido: Option<Objeto> = None;
        let mut visitar = |k: &Objeto| -> Resultado<bool> {
            if let Objeto::Ref(x) = k
                && !vistos.insertar(x.num)
            {
                return Ok(false); // ciclo o nodo compartido
            }
            let c = match arbol.and_then(|a| a.rapido(k)) {
                Some((false, _)) => 1,
                Some((true, Some(c))) => c,
                Some((true, None)) => return Ok(false),
                None => {
                    let Some(kf) = ficha(doc, k, fichas)? else { return Ok(true) }; // hijo roto: no cuenta
                    if kf.nodo {
                        match cuenta(doc, &kf) {
                            Some(c) => c,
                            None => return Ok(false),
                        }
                    } else {
                        1
                    }
                }
            };
            if elegido.is_none() {
                if i < c {
                    elegido = Some(k.clone());
                } else {
                    i -= c;
                }
            }
            suma = suma.saturating_add(c);
            Ok(true)
        };
        if let Some(pl) = p.planos {
            for &num in pl {
                if !visitar(&Objeto::Ref(crate::Ref { num, generacion: 0 }))? {
                    return Ok(Busqueda::NoCuadra);
                }
            }
        } else {
            let Some(f) = con_ficha(doc, fichas, p.ficha.take(), &nodo)? else { return Ok(Busqueda::NoCuadra) };
            let Some(kids) = hijos(doc, &f)? else { return Ok(Busqueda::NoCuadra) };
            let Some(kids) = kids.como_array() else { return Ok(Busqueda::NoCuadra) };
            for k in kids {
                if !visitar(k)? {
                    return Ok(Busqueda::NoCuadra);
                }
            }
        }
        if suma != total {
            return Ok(Busqueda::NoCuadra);
        }
        match elegido {
            Some(k) => nodo = k,
            None => return Ok(Busqueda::NoCuadra),
        }
    }
    Ok(Busqueda::Lejos)
}

/// Camino normal: todas las páginas, en orden. Con `fichas`, las usa en vez de resolver.
pub(crate) fn indexar(doc: &Documento, fichas: Option<&Fichas>) -> Resultado<Vec<Pagina>> {
    let mut sal = Vec::new();
    if let Some(n) = contar_rapido(doc) {
        sal.reserve(n.min(1 << 24));
    }
    let mut vistos = Vistos::new(doc.num_objetos());
    let mut pila: Vec<(Objeto, Arc<Heredado>)> = vec![(raiz(doc)?, Arc::new(Heredado::default()))];
    while let Some((nodo, heredado)) = pila.pop() {
        if let Objeto::Ref(r) = nodo
            && !vistos.insertar(r.num)
        {
            continue; // nodo repetido o ciclo en el árbol: se ignora
        }
        let Some(f) = ficha(doc, &nodo, fichas)? else { continue };
        let h = heredar(doc, &f, heredado)?;
        if f.nodo {
            if let Some(kids) = hijos(doc, &f)?
                && let Some(a) = kids.como_array()
            {
                for k in a.iter().rev() {
                    pila.push((k.clone(), h.clone()));
                }
            }
            continue;
        }
        if sal.len() >= doc.topes.paginas {
            return Err(error!("más de {} páginas", doc.topes.paginas));
        }
        sal.push(hacer_pagina(doc, nodo, &f, &h));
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
