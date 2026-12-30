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

use std::collections::{HashMap, HashSet};
use std::ops::Deref;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use crate::documento::Cache;
use crate::{Dic, Documento, Ejecutor, Objeto, Resultado, error};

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
pub(crate) type Fichas = HashMap<u32, Ficha>;

/// Fichas del árbol más un resumen denso de lo que el descenso mira en cada nodo: si tiene
/// ficha, si es nodo, su `/Count`, si tiene claves heredables y sus hijos (si son una lista
/// directa de referencias), todo seguido en memoria. Es lo mismo que se sacaría de la ficha,
/// precalculado.
pub(crate) struct Arbol {
    pub(crate) fichas: Fichas,
    /// Si se han mirado todos los objetos.
    pub(crate) completo: bool,
    /// Los resúmenes por número de objeto, en trozos de `TROZO_TABLA`.
    tabla: Vec<Tramo>,
    /// Una hoja solo necesita indicar presencia y herencia, sin cuenta ni hijos.
    hojas: Vec<AtomicU8>,
    n: usize,
    /// Las listas de hijos largas, por lotes.
    hijos: Vec<Vec<u32>>,
    saltos: OnceLock<Option<HashMap<u32, Salto>>>,
}

// Muchos intervalos de la xref solo contienen hojas, contenidos u otros recursos.
type Tramo = OnceLock<Box<[[AtomicU64; 2]]>>;
const TROZO_TABLA: usize = 1 << 12;

/// Los bits de abajo, y los hijos: hasta `JUNTOS`, o en qué lote está la lista y dónde empieza.
#[derive(Clone, Copy)]
pub(crate) struct Resumen {
    bits: u64,
    hijos: u64,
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
    let (mut es_pages, mut es_page, mut tiene_kids, mut hereda) = (false, false, false, false);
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
            _ => {
                hereda |= matches!(clave, b"MediaBox" | b"CropBox" | b"Rotate" | b"Resources");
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
        // Las claves heredables de los nodos hacen falta para bajar: que las guarde el parser.
        if hereda {
            hijos.truncate(hijos_ini);
            return None;
        }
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
        Some(if hereda { PRESENTE | HEREDA } else { PRESENTE })
    }
}

/// Hijos que caben en la propia tabla.
const JUNTOS: usize = 2;

/// Los hijos de un nodo.
enum Hijos<'a> {
    Juntos([u32; JUNTOS], usize),
    Lista(&'a [u32]),
}

impl Hijos<'_> {
    fn lista(&self) -> &[u32] {
        match self {
            Hijos::Juntos(v, n) => &v[..*n],
            Hijos::Lista(v) => v,
        }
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

    pub(crate) fn new(n: usize, completo: bool) -> Self {
        let tabla = (0..n.div_ceil(TROZO_TABLA)).map(|_| OnceLock::new()).collect();
        let hojas = (0..n).map(|_| AtomicU8::new(0)).collect();
        Self { fichas: HashMap::new(), completo, tabla, hojas, n, hijos: Vec::new(), saltos: OnceLock::new() }
    }

    /// Pone el resumen de un objeto. Los hijos que no quepan van a `largos`, que es la lista del lote `lote`.
    pub(crate) fn poner(&self, num: u32, mut bits: u64, hijos: &[u32], lote: usize, largos: &mut Vec<u32>) {
        let i = num as usize;
        let Some(hoja) = self.hojas.get(i) else { return };
        if bits & NODO == 0 {
            hoja.store((bits >> 56) as u8, Ordering::Relaxed);
            return;
        }
        let tramo = self.tabla[i / TROZO_TABLA].get_or_init(|| {
            let largo = TROZO_TABLA.min(self.n - i / TROZO_TABLA * TROZO_TABLA);
            (0..largo).map(|_| [AtomicU64::new(0), AtomicU64::new(0)]).collect()
        });
        let f = &tramo[i % TROZO_TABLA];
        let mut h = 0;
        if bits & PLANOS != 0 {
            if hijos.len() <= JUNTOS {
                h = hijos.iter().rev().fold(0, |h, &k| h << 32 | k as u64);
            } else if let (Ok(l), Ok(ini)) = (u32::try_from(lote), u32::try_from(largos.len())) {
                h = (l as u64) << 32 | ini as u64;
                largos.extend_from_slice(hijos);
            } else {
                bits &= !PLANOS;
            }
        }
        f[1].store(h, Ordering::Relaxed);
        f[0].store(bits, Ordering::Relaxed);
    }

    /// Junta lo que ha sacado cada lote, en orden.
    pub(crate) fn cerrar(mut self, lotes: impl Iterator<Item = (Vec<(u32, Ficha)>, Vec<u32>)>) -> Self {
        for (fichas, hijos) in lotes {
            self.fichas.extend(fichas);
            self.hijos.push(hijos);
        }
        self
    }

    fn en(&self, num: u32) -> Option<Resumen> {
        let i = num as usize;
        let hoja = self.hojas.get(i)?.load(Ordering::Relaxed);
        if hoja != 0 {
            return Some(Resumen { bits: (hoja as u64) << 56, hijos: 0 });
        }
        let f = &self.tabla[i / TROZO_TABLA].get()?[i % TROZO_TABLA];
        let r = Resumen { bits: f[0].load(Ordering::Relaxed), hijos: f[1].load(Ordering::Relaxed) };
        (r.bits & PRESENTE != 0).then_some(r)
    }

    fn hijos(&self, r: Resumen) -> Hijos<'_> {
        let n = (r.bits >> DESP_LARGO) as usize & (TOPE_PLANOS - 1);
        if n <= JUNTOS {
            return Hijos::Juntos([r.hijos as u32, (r.hijos >> 32) as u32], n);
        }
        let ini = r.hijos as u32 as usize;
        Hijos::Lista(self.hijos.get((r.hijos >> 32) as usize).and_then(|l| l.get(ini..ini + n)).unwrap_or(&[]))
    }

    fn resumen(&self, o: &Objeto) -> Option<Resumen> {
        let Objeto::Ref(r) = o else { return None };
        self.en(r.num)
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
    planos: Option<Hijos<'a>>,
    ficha: Option<Prestada<'a>>,
}

fn paso<'a>(doc: &Documento, nodo: &Objeto, arbol: Option<&'a Arbol>) -> Resultado<Option<Paso<'a>>> {
    if let Some(a) = arbol
        && let Some(r) = a.resumen(nodo)
    {
        let b = r.bits;
        return Ok(Some(Paso {
            nodo: b & NODO != 0,
            cuenta: if b & SIN_CUENTA != 0 { None } else { Some((b & CUENTA) as usize) },
            hereda: b & HEREDA != 0,
            planos: (b & PLANOS != 0).then(|| a.hijos(r)),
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
const TOPE_NIVELES_RAPIDO: usize = 12;
/// Nodos sin ficha que se resuelven uno a uno antes de sacar las de todo el documento.
const TOPE_FALTAN: usize = 256;

/// Una ficha sacada en paralelo con las demás o suelta.
enum Prestada<'a> {
    De(&'a Ficha),
    Suelta(Arc<Ficha>),
}

impl Deref for Prestada<'_> {
    type Target = Ficha;

    fn deref(&self) -> &Ficha {
        match self {
            Prestada::De(f) => f,
            Prestada::Suelta(f) => f,
        }
    }
}

/// Fichas sacadas una a una, sin las de todo el árbol, para las páginas que se pidan después: al bajar a una
/// página se miran todos sus hermanos, que suelen ser las siguientes.
#[derive(Default)]
pub(crate) struct Sueltas(Mutex<HashMap<u32, Option<Arc<Ficha>>>>);

/// Las que se guardan; con más, se empieza de nuevo.
const TOPE_SUELTAS: usize = 1 << 14;

/// La ficha de un nodo: de las ya sacadas si la hay; si no, resolviéndolo. `None` si no es un
/// diccionario.
fn ficha<'a>(doc: &Documento, nodo: &Objeto, fichas: Option<&'a Fichas>) -> Resultado<Option<Prestada<'a>>> {
    if let (Objeto::Ref(r), Some(f)) = (nodo, fichas)
        && let Some(fi) = f.get(&r.num)
    {
        return Ok(Some(Prestada::De(fi)));
    }
    let sueltas = || doc.sueltas.0.lock().map_err(|_| error!("caché envenenada"));
    let num = match nodo {
        Objeto::Ref(r) if fichas.is_none() => Some(r.num),
        _ => None,
    };
    if let Some(n) = num
        && let Some(f) = sueltas()?.get(&n)
    {
        return Ok(f.clone().map(Prestada::Suelta));
    }
    let f = doc.resolver_con(nodo, Cache::No)?.como_dic().map(|d| Arc::new(Ficha::de(d)));
    if let Some(n) = num {
        let mut s = sueltas()?;
        if s.len() >= TOPE_SUELTAS {
            s.clear();
        }
        s.insert(n, f.clone());
    }
    Ok(f.map(Prestada::Suelta))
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
    /// Demasiados nodos sin ficha, y puede que se puedan sacar.
    Falta,
}

/// La ficha de un paso: la que ya traía o, si venía del resumen, la de las fichas.
fn con_ficha<'a>(
    doc: &Documento,
    fichas: Option<&'a Fichas>,
    ya: Option<Prestada<'a>>,
    nodo: &Objeto,
) -> Resultado<Option<Prestada<'a>>> {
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
    let mut faltan = 0;
    for _ in 0..tope {
        if faltan > TOPE_FALTAN && arbol.is_some_and(|a| !a.completo) {
            return Ok(Busqueda::Falta);
        }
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
                    faltan += 1;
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
            for &num in pl.lista() {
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

/// Un nodo que solo tiene otro nodo entre sus hijos: un eslabón de una cadena.
struct Eslabon {
    sigue: u32,
    /// Páginas antes y después de él.
    antes: usize,
    despues: usize,
    hereda: bool,
}

/// Un tramo de una cadena ya recorrido: de un nodo de corte al siguiente, o hasta donde se acabe la cadena.
struct Salto {
    fin: u32,
    antes: usize,
    despues: usize,
    /// Nodos con claves heredables, en orden.
    hereda: Vec<u32>,
}

/// Cuántos cortes se intentan en las cadenas.
const CORTES: usize = 4096;

impl Arbol {
    /// El eslabón de un nodo, si lo es y sus cuentas cuadran. `ver` recibe todos sus hijos.
    fn eslabon(&self, r: Resumen, mut ver: impl FnMut(u32)) -> Option<Eslabon> {
        if r.bits & (NODO | PLANOS | SIN_CUENTA) != NODO | PLANOS {
            return None;
        }
        let mut e = Eslabon { sigue: 0, antes: 0, despues: 0, hereda: r.bits & HEREDA != 0 };
        let mut suma = None;
        for &k in self.hijos(r).lista() {
            let b = self.en(k)?.bits;
            if b & NODO == 0 {
                *if suma.is_none() { &mut e.antes } else { &mut e.despues } += 1;
            } else if suma.is_some() || b & SIN_CUENTA != 0 {
                return None;
            } else {
                (suma, e.sigue) = (Some((b & CUENTA) as usize), k);
            }
        }
        if suma?.checked_add(e.antes + e.despues) != Some((r.bits & CUENTA) as usize) {
            return None;
        }
        self.hijos(r).lista().iter().for_each(|&k| ver(k));
        Some(e)
    }

    /// Corta las cadenas del árbol por nodos al azar y las recorre a la vez, comprobando en todos los eslabones que
    /// las cuentas cuadran y que ningún hijo sale dos veces. `None` si no es así.
    fn saltos(&self, ejecutor: &dyn Ejecutor, raiz: u32) -> Option<&HashMap<u32, Salto>> {
        self.saltos
            .get_or_init(|| {
                let mut cortes: Vec<u32> = (0..CORTES as u64)
                    .map(|i| ((i.wrapping_mul(0x9E37_79B9_7F4A_7C15) as u128 * self.n as u128) >> 64) as u32)
                    .filter(|&c| self.en(c).is_some_and(|r| self.eslabon(r, |_| {}).is_some()))
                    .collect();
                cortes.push(raiz);
                cortes.sort_unstable();
                cortes.dedup();
                // Un bit por objeto evita una búsqueda binaria por cada eslabón.
                let mut es_corte = vec![0u64; self.n.div_ceil(64)];
                for &c in &cortes {
                    *es_corte.get_mut(c as usize / 64)? |= 1 << (c % 64);
                }
                let vistos: Vec<AtomicU64> = (0..self.n.div_ceil(64)).map(|_| AtomicU64::new(0)).collect();
                let mal = AtomicBool::new(false);
                let ver = |k: u32| {
                    let b = 1 << (k % 64);
                    if vistos.get(k as usize / 64).is_none_or(|v| v.fetch_or(b, Ordering::Relaxed) & b != 0) {
                        mal.store(true, Ordering::Relaxed);
                    }
                };
                ver(raiz);
                let saltos: Vec<Mutex<Option<Salto>>> = cortes.iter().map(|_| Mutex::new(None)).collect();
                ejecutor.para_cada(cortes.len(), &|i| {
                    let mut s = Salto { fin: cortes[i], antes: 0, despues: 0, hereda: Vec::new() };
                    while !mal.load(Ordering::Relaxed)
                        && let Some(e) = self.en(s.fin).and_then(|r| self.eslabon(r, ver))
                    {
                        if e.hereda {
                            s.hereda.push(s.fin);
                        }
                        s.antes += e.antes;
                        s.despues += e.despues;
                        s.fin = e.sigue;
                        // eslabon ya comprobó que existe la fila de este hijo.
                        if es_corte[s.fin as usize / 64] & (1 << (s.fin % 64)) != 0 {
                            break;
                        }
                    }
                    if let Ok(mut x) = saltos[i].lock() {
                        *x = Some(s);
                    }
                });
                if mal.into_inner() {
                    return None;
                }
                cortes.iter().zip(saltos).map(|(&c, s)| Some((c, s.into_inner().ok()??))).collect()
            })
            .as_ref()
    }
}

/// La página `i` de un árbol que es una cadena muy larga, sin bajar nivel a nivel: comprueba lo mismo que [`buscar`]
/// (y más, porque mira la cadena entera). `None` si no lo es, o si algo no cuadra.
pub(crate) fn saltar(doc: &Documento, ejecutor: &dyn Ejecutor, mut i: usize, arbol: &Arbol) -> Resultado<Option<Pagina>> {
    let Objeto::Ref(raiz) = raiz(doc)? else { return Ok(None) };
    let Some(saltos) = arbol.saltos(ejecutor, raiz.num) else { return Ok(None) };
    let objeto = |num| Objeto::Ref(crate::Ref { num, generacion: 0 });
    let aplicar = |num: u32, h: Arc<Heredado>| -> Resultado<Arc<Heredado>> {
        let nodo = objeto(num);
        Ok(match ficha(doc, &nodo, Some(&arbol.fichas))? {
            Some(f) => heredar(doc, &f, h)?,
            None => h,
        })
    };
    let mut h = Arc::new(Heredado::default());
    let mut nodo = raiz.num;
    // Cada corte sale una vez: todos los hijos son distintos, y la raíz no es hija de nadie.
    while let Some(s) = saltos.get(&nodo)
        && let Some(r) = arbol.en(nodo)
        && s.fin != nodo
    {
        if i < s.antes || i >= (r.bits & CUENTA) as usize - s.despues {
            break;
        }
        for &n in &s.hereda {
            h = aplicar(n, h)?;
        }
        i -= s.antes;
        nodo = s.fin;
    }
    // Dentro del tramo, de uno en uno.
    while let Some(r) = arbol.en(nodo)
        && r.bits & NODO != 0
    {
        let Some(e) = arbol.eslabon(r, |_| {}) else { return Ok(None) };
        if e.hereda {
            h = aplicar(nodo, h)?;
        }
        let hijos = arbol.hijos(r);
        let dentro = (r.bits & CUENTA) as usize - e.antes - e.despues;
        let k = if i < e.antes {
            std::mem::take(&mut i)
        } else if i < e.antes + dentro {
            i -= e.antes;
            e.antes
        } else {
            std::mem::take(&mut i) - dentro + 1
        };
        let Some(&k) = hijos.lista().get(k) else { return Ok(None) };
        nodo = k;
    }
    let pagina = objeto(nodo);
    match ficha(doc, &pagina, Some(&arbol.fichas))? {
        Some(f) if !f.nodo && i == 0 => {
            let h = heredar(doc, &f, h)?;
            Ok(Some(hacer_pagina(doc, pagina, &f, &h)))
        }
        _ => Ok(None),
    }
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
