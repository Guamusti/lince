//! Documento: resolución de objetos indirectos (también dentro de object streams), streams y
//! páginas.

use std::collections::HashMap;
use std::ops::Deref;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use filtros::{Cabecera, EnMemoria, MINIMO_PARALELO, Origen, inflar, leer_todo};

use crate::cifrado::Cifrado;
use crate::flujos::{FLATE_HECHO, aplicar_filtros, es_flate, fin_con_largo, flate_repartido};
use crate::ejecutor::{Ejecutor, Secuencial};
use crate::paginas::{self, Arbol, Busqueda, Ficha, Pagina, resumen_rapido};
use crate::xref::{Entrada, Xref, leer_exacto};
use crate::{Dic, Flujo, Fuente, Lector, Lexer, Objeto, Parser, Ref, Resultado, Token, Tramo, error};

/// Topes configurables frente a ficheros hostiles.
#[derive(Debug, Clone)]
pub struct Topes {
    /// Páginas como mucho.
    pub paginas: usize,
    /// Saltos `n 0 R` → `m 0 R` → … antes de rendirse.
    pub cadena_refs: usize,
    /// Bytes decodificados de un object stream.
    pub objstm: usize,
    /// A partir de cuántos objetos se sacan las fichas del árbol de páginas.
    pub escaneo_desde: usize,
}

impl Default for Topes {
    fn default() -> Self {
        Self { paginas: 50_000_000, cadena_refs: 64, objstm: 256 << 20, escaneo_desde: 100_000 }
    }
}

/// Un object stream ya decodificado (7.5.7).
struct ObjStm {
    datos: Vec<u8>,
    /// (número de objeto, desplazamiento desde el inicio de `datos`), en orden.
    objetos: Vec<(u32, usize)>,
}

/// Caché de object streams acotada en memoria para evitar que unos pocos streams inflados llenen la RAM.
const TOPE_CACHE_OBJSTMS: usize = 128 << 20;

#[derive(Default)]
struct CacheObjStms {
    mapa: HashMap<u32, Option<Arc<ObjStm>>>,
    bytes: usize,
}

impl CacheObjStms {
    fn get(&self, stm: u32) -> Option<&Option<Arc<ObjStm>>> {
        self.mapa.get(&stm)
    }

    fn insert(&mut self, stm: u32, v: Option<Arc<ObjStm>>) {
        let peso = v.as_ref().map_or(0, |s| s.datos.len() + s.objetos.len() * 16);
        if peso > TOPE_CACHE_OBJSTMS {
            // Un solo object stream que supera todo el presupuesto se usa al vuelo y se libera en seguida.
            return;
        }
        if self.bytes.saturating_add(peso) > TOPE_CACHE_OBJSTMS {
            self.mapa.clear();
            self.bytes = 0;
        }
        if let Some(Some(prev)) = self.mapa.insert(stm, v) {
            self.bytes = self.bytes.saturating_sub(prev.datos.len() + prev.objetos.len() * 16);
        }
        self.bytes = self.bytes.saturating_add(peso);
    }
}

pub struct Documento {
    fuente: Arc<dyn Fuente>,
    xref: Xref,
    /// La xref sacada del propio fichero, si la de la tabla resulta mentir.
    reparada: OnceLock<Option<Xref>>,
    cifrado: Option<Cifrado>,
    cache: Mutex<HashMap<u32, Arc<Objeto>>>,
    objstms: Mutex<CacheObjStms>,
    paginas: OnceLock<Result<Vec<Pagina>, crate::Error>>,
    /// Fichas del árbol de páginas sacadas en paralelo (solo en documentos grandes): primero las de los object
    /// streams y, si no bastan, las de todos los objetos.
    arbol: OnceLock<Option<Arbol>>,
    arbol_entero: OnceLock<Option<Arbol>>,
    /// La última página buscada sin índice (se suele pedir su tamaño y luego dibujarla).
    ultima: Mutex<Option<(usize, Pagina)>>,
    pub(crate) sueltas: paginas::Sueltas,
    ejecutor: Arc<dyn Ejecutor>,
    pub topes: Topes,
}

/// Bytes de los segmentos comunes de una imagen JBIG2.
const TOPE_GLOBALES: usize = 1 << 26;
/// Ficheros más grandes que esto no se recorren enteros para reparar su xref.
const TOPE_REPARAR: u64 = 1 << 30;
/// Límite de object streams anidados al resolver referencias de sus cabeceras.
const TOPE_ANIDADO_OBJSTM: usize = 16;

thread_local! {
    /// Object streams cuya decodificación está en curso en este hilo, para cortar ciclos
    /// (por ejemplo un `/N` o `/Length` guardado dentro del propio object stream).
    static OBJSTM_EN_CURSO: std::cell::RefCell<Vec<(usize, u32)>> = const { std::cell::RefCell::new(Vec::new()) };
}

struct GuardiaObjStm {
    clave: (usize, u32),
}

impl GuardiaObjStm {
    fn entrar(doc: &Documento, stm: u32) -> Resultado<Self> {
        let clave = (doc as *const Documento as usize, stm);
        OBJSTM_EN_CURSO.with(|pila| {
            let mut p = pila.borrow_mut();
            if p.contains(&clave) {
                return Err(error!("object stream {stm} cíclico"));
            }
            if p.len() >= TOPE_ANIDADO_OBJSTM {
                return Err(error!("más de {TOPE_ANIDADO_OBJSTM} object streams anidados"));
            }
            p.push(clave);
            Ok(Self { clave })
        })
    }
}

impl Drop for GuardiaObjStm {
    fn drop(&mut self) {
        OBJSTM_EN_CURSO.with(|pila| {
            let mut p = pila.borrow_mut();
            if let Some(i) = p.iter().rposition(|&c| c == self.clave) {
                p.remove(i);
            }
        });
    }
}

fn objstm_en_curso(doc: &Documento, stm: u32) -> bool {
    let clave = (doc as *const Documento as usize, stm);
    OBJSTM_EN_CURSO.with(|pila| pila.borrow().contains(&clave))
}

fn hay_objstm_en_curso(doc: &Documento) -> bool {
    let ptr = doc as *const Documento as usize;
    OBJSTM_EN_CURSO.with(|pila| pila.borrow().iter().any(|&(d, _)| d == ptr))
}

/// En el escaneo, bytes que se leen tras el último objeto de un tramo.
const MARGEN_TRAMO: u64 = 64 << 10;
/// Tramo más largo que se lee de una vez; si los objetos están más dispersos, uno a uno.
const TOPE_TRAMO: u64 = 32 << 20;

/// Un objeto resuelto: prestado si era directo, compartido si venía de la xref.
pub enum Valor<'a> {
    Directo(&'a Objeto),
    Indirecto(Arc<Objeto>),
}

impl Deref for Valor<'_> {
    type Target = Objeto;
    fn deref(&self) -> &Objeto {
        match self {
            Valor::Directo(o) => o,
            Valor::Indirecto(a) => a,
        }
    }
}

impl Valor<'_> {
    /// Como `Arc`, clonando si era directo.
    pub fn compartido(self) -> Arc<Objeto> {
        match self {
            Valor::Directo(o) => Arc::new(o.clone()),
            Valor::Indirecto(a) => a,
        }
    }
}

/// El objeto `num` de un object stream, que la xref sitúa en el índice `idx`.
fn objeto_de(s: &ObjStm, idx: u32, num: u32) -> Resultado<Objeto> {
    parsear_trozo(trozo_de(s, idx, num)?)
}

fn parsear_trozo(trozo: &[u8]) -> Resultado<Objeto> {
    let mut p = Parser::new(Lexer::new(Lector::con_capacidad(EnMemoria::new(trozo), 0, trozo.len().min(4096))), true);
    p.objeto()
}

/// La cabecera de un object stream si solo son números y blancos, como casi siempre. Los que no lo son, o no caben,
/// los lee el parser.
fn cabecera_sencilla(datos: &[u8], n: usize, primero: usize) -> Option<Vec<(u32, usize)>> {
    let v = &datos[..primero];
    let mut i = 0;
    let mut numero = || {
        while i < v.len() && crate::lexer::es_blanco(v[i]) {
            i += 1;
        }
        let (ini, mut x) = (i, 0u64);
        while i < v.len() && v[i].is_ascii_digit() && i - ini < 10 {
            x = x * 10 + (v[i] - b'0') as u64;
            i += 1;
        }
        (i > ini && v.get(i).is_none_or(|&c| crate::lexer::es_blanco(c))).then_some(x)
    };
    (0..n)
        .map(|_| {
            let (num, d) = (numero()?, numero()?);
            Some((u32::try_from(num).ok()?, primero.saturating_add(d as usize).min(datos.len())))
        })
        .collect()
}

/// Los bytes del objeto `num` dentro de un object stream.
fn trozo_de(s: &ObjStm, idx: u32, num: u32) -> Resultado<&[u8]> {
    // El índice de la xref manda; si no cuadra con el número, se busca por número.
    let i = match s.objetos.get(idx as usize) {
        Some(&(n, _)) if n == num => idx as usize,
        _ => s.objetos.iter().position(|&(n, _)| n == num).ok_or_else(|| error!("el objeto {num} no está en su object stream"))?,
    };
    let ini = s.objetos[i].1;
    // Hasta el siguiente objeto (si los desplazamientos van en orden) o hasta el final.
    let fin = s.objetos.get(i + 1).map(|o| o.1).filter(|&f| f > ini).unwrap_or(s.datos.len());
    Ok(&s.datos[ini..fin])
}

/// Lee `num gen obj` y el objeto que sigue. Devuelve también si el lector llegó al final de su
/// origen (con un origen recortado, el objeto podría estar incompleto).
fn objeto_suelto<O: Origen>(lector: Lector<O>, num: u32) -> Resultado<(Objeto, bool)> {
    let mut p = Parser::new(Lexer::new(lector), true);
    let mut quien = Ref { num, generacion: 0 };
    match (p.token()?, p.token()?, p.token()?) {
        (Token::Entero(n), Token::Entero(g), Token::Palabra(w)) if w.es(b"obj") => {
            if n != num as i64 {
                return Err(error!("la xref del objeto {num} apunta al objeto {n}"));
            }
            quien.generacion = g as u16;
        }
        _ => return Err(error!("no hay «{num} 0 obj» donde dice la xref")),
    }
    let o = p.objeto()?;
    let o = if let Objeto::Dic(d) = o {
        let t = p.token()?;
        if matches!(&t, Token::Palabra(w) if w.es(b"stream")) && !p.hay_vista() {
            let inicio = saltar_eol(&mut p.lexer.lector)?;
            Objeto::Flujo(Flujo { dic: d, inicio, objeto: Some(quien) })
        } else {
            Objeto::Dic(d)
        }
    } else {
        o
    };
    let fin = p.lexer.lector.mirar()?.is_none();
    Ok((o, fin))
}

/// Tras la palabra `stream` va un fin de línea (CRLF o LF; se tolera CR solo). Devuelve dónde
/// empiezan los datos.
pub(crate) fn saltar_eol<O: Origen>(lx: &mut Lector<O>) -> Resultado<u64> {
    if lx.mirar()? == Some(b'\r') {
        lx.avanzar();
    }
    if lx.mirar()? == Some(b'\n') {
        lx.avanzar();
    }
    Ok(lx.posicion())
}

/// Cómo se busca un objeto: guardándolo en la caché o no (el recorrido del árbol de páginas
/// visita millones de nodos una sola vez).
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Cache {
    Si,
    No,
}

impl Documento {
    pub fn abrir(fuente: Arc<dyn Fuente>) -> Resultado<Self> {
        Self::abrir_con_clave(fuente, b"")
    }

    pub fn abrir_con_clave(fuente: Arc<dyn Fuente>, clave: &[u8]) -> Resultado<Self> {
        Self::abrir_con(fuente, clave, Arc::new(Secuencial))
    }

    /// Abre un documento con contraseña (la de usuario o la de propietario, o vacía) y un ejecutor para el trabajo
    /// que se puede repartir.
    pub fn abrir_con(fuente: Arc<dyn Fuente>, clave: &[u8], ejecutor: Arc<dyn Ejecutor>) -> Resultado<Self> {
        let sano = match Xref::leer(&fuente, &ejecutor) {
            Ok(x) => {
                let doc = Self::con_xref(fuente.clone(), x, clave)?.con_ejecutor(ejecutor.clone());
                if doc.tiene_paginas() {
                    return Ok(doc);
                }
                Ok(doc)
            }
            Err(e) => Err(e),
        };
        // La tabla no lleva a ninguna página: se buscan los objetos por el fichero.
        if fuente.longitud() <= TOPE_REPARAR
            && let Some(x) = Self::reconstruir(&fuente, clave)
            && let Ok(doc) = Self::con_xref(fuente, x, clave)
            && doc.tiene_paginas()
        {
            return Ok(doc.con_ejecutor(ejecutor));
        }
        sano
    }

    /// Si se llega a la raíz del árbol de páginas.
    fn tiene_paginas(&self) -> bool {
        let raiz = || {
            let c = self.catalogo().ok()?;
            let p = self.resolver(c.como_dic()?.get(b"Pages")?).ok()?;
            let k = self.resolver(p.como_dic()?.get(b"Kids")?).ok()?;
            let primero = self.resolver(k.como_array()?.first()?).ok()?;
            primero.como_dic().map(|_| ())
        };
        raiz().is_some()
    }

    fn reconstruir(fuente: &Arc<dyn Fuente>, clave: &[u8]) -> Option<Xref> {
        let mut h = crate::reparar::recorrer(fuente).ok()?;
        if h.objstms.is_empty() {
            return Some(h.xref);
        }
        // Con lo encontrado ya se pueden abrir los object streams.
        let doc = Self::con_xref(fuente.clone(), h.xref, clave).ok()?;
        let mut dentro = Vec::new();
        for &stm in &h.objstms {
            if let Ok(s) = doc.decodificar_objstm(stm) {
                dentro.extend(s.objetos.iter().enumerate().map(|(i, o)| (o.0, Entrada::Comprimido { stm, idx: i as u32 })));
            }
        }
        h.xref = doc.xref;
        for (num, e) in dentro.into_iter().filter(|e| (e.0 as u64) < crate::xref::TOPE_OBJETOS) {
            let v = &mut h.xref.entradas;
            if v.len() <= num as usize {
                v.resize(num as usize + 1, None);
            }
            if !matches!(v[num as usize], Some(Entrada::EnUso { .. })) {
                v[num as usize] = Some(e);
            }
        }
        if !h.xref.trailer.contiene(b"Root") {
            let doc = Self::con_xref(fuente.clone(), h.xref, clave).ok()?;
            let num = (0..doc.xref.len() as u32).find(|&num| {
                let o = Objeto::Ref(Ref { num, generacion: 0 });
                doc.resolver(&o).is_ok_and(|v| v.como_dic().and_then(Dic::tipo).is_some_and(|t| t.es(b"Catalog")))
            });
            h.xref = doc.xref;
            h.xref.trailer.insertar(crate::Nombre::new(b"Root"), Objeto::Ref(Ref { num: num?, generacion: 0 }));
        }
        Some(h.xref)
    }

    fn con_xref(fuente: Arc<dyn Fuente>, xref: Xref, clave: &[u8]) -> Resultado<Self> {
        let mut doc = Self {
            fuente,
            xref,
            reparada: OnceLock::new(),
            cifrado: None,
            cache: Mutex::new(HashMap::new()),
            objstms: Mutex::new(CacheObjStms::default()),
            paginas: OnceLock::new(),
            arbol: OnceLock::new(),
            arbol_entero: OnceLock::new(),
            ultima: Mutex::new(None),
            sueltas: Default::default(),
            ejecutor: Arc::new(Secuencial),
            topes: Topes::default(),
        };
        if let Some(e) = doc.xref.trailer.get(b"Encrypt") {
            // Sus cadenas no van cifradas: se leen antes de tener la clave.
            let cifrado = if let Ok(v) = doc.resolver(e)
                && let Some(d) = v.como_dic()
            {
                let id = doc
                    .xref
                    .trailer
                    .get(b"ID")
                    .and_then(|o| doc.resolver(o).ok())
                    .and_then(|v| {
                        let primero = v.como_array()?.first()?;
                        match &*doc.resolver(primero).ok()? {
                            Objeto::Cadena(s) => Some(s.clone()),
                            _ => None,
                        }
                    })
                    .unwrap_or_default();
                Some(Cifrado::new(&doc, d, &id, clave)?)
            } else {
                None
            };
            if let Some(c) = cifrado {
                doc.cifrado = Some(c);
                // Lo ya leído sin descifrar no vale.
                doc.cache = Mutex::default();
                doc.objstms = Mutex::default();
            }
        }
        Ok(doc)
    }

    /// Un objeto que no está donde dice la xref: se busca por el fichero.
    fn leer_reparado(&self, num: u32) -> Resultado<Objeto> {
        let x = self.reparada.get_or_init(|| {
            let cabe = self.fuente.longitud() <= TOPE_REPARAR;
            cabe.then(|| crate::reparar::recorrer(&self.fuente).ok().map(|h| h.xref)).flatten()
        });
        match x.as_ref().and_then(|x| x.get(num)) {
            Some(Entrada::EnUso { off }) => self.leer_objeto_en(off, num),
            _ => Err(error!("el objeto {num} no aparece")),
        }
    }

    /// Con estos topes.
    pub fn con_topes(mut self, t: Topes) -> Self {
        self.topes = t;
        self
    }

    /// Usa este ejecutor para el trabajo que se puede repartir.
    pub fn con_ejecutor(mut self, e: Arc<dyn Ejecutor>) -> Self {
        self.ejecutor = e;
        self
    }

    pub fn fuente(&self) -> &Arc<dyn Fuente> {
        &self.fuente
    }

    pub fn trailer(&self) -> &Dic {
        &self.xref.trailer
    }

    /// Cuántos números de objeto tiene la xref.
    pub fn num_objetos(&self) -> usize {
        self.xref.len()
    }

    /// El catálogo (`/Root`).
    pub fn catalogo(&self) -> Resultado<Valor<'_>> {
        let raiz = self.xref.trailer.get(b"Root").ok_or_else(|| error!("el trailer no tiene /Root"))?;
        let v = self.resolver(raiz)?;
        if v.como_dic().is_none() {
            return Err(error!("/Root no es un diccionario"));
        }
        Ok(v)
    }

    /// Resuelve un objeto: si es una referencia, la sigue (con tope); si no, lo devuelve tal cual.
    /// Una referencia rota o a un objeto libre es `null`, como dice la especificación (7.3.10).
    pub fn resolver<'a>(&'a self, o: &'a Objeto) -> Resultado<Valor<'a>> {
        self.resolver_con(o, Cache::Si)
    }

    pub(crate) fn resolver_con<'a>(&'a self, o: &'a Objeto, cache: Cache) -> Resultado<Valor<'a>> {
        let Objeto::Ref(mut r) = *o else { return Ok(Valor::Directo(o)) };
        for _ in 0..self.topes.cadena_refs {
            let v = self.cargar(r, cache)?;
            match *v {
                Objeto::Ref(r2) => r = r2,
                _ => return Ok(Valor::Indirecto(v)),
            }
        }
        Err(error!("cadena de referencias de más de {} saltos", self.topes.cadena_refs))
    }

    /// Resuelve y exige un diccionario (o el de un stream).
    pub fn dic<'a>(&'a self, o: &'a Objeto) -> Resultado<Option<Valor<'a>>> {
        let v = self.resolver(o)?;
        Ok(if v.como_dic().is_some() { Some(v) } else { None })
    }

    /// Un número, resolviendo referencias.
    pub fn numero(&self, o: &Objeto) -> Option<f64> {
        self.resolver(o).ok().and_then(|v| v.como_numero())
    }

    fn cargar(&self, r: Ref, cache: Cache) -> Resultado<Arc<Objeto>> {
        if let Some(o) = self.cache.lock().map_err(|_| error!("caché envenenada"))?.get(&r.num) {
            return Ok(o.clone());
        }
        let (o, cacheable) = match self.xref.get(r.num) {
            None | Some(Entrada::Libre) => (Objeto::Nulo, true),
            Some(Entrada::EnUso { off }) => (
                self.leer_objeto_en(off, r.num).or_else(|_| self.leer_reparado(r.num)).unwrap_or(Objeto::Nulo),
                true,
            ),
            Some(Entrada::Comprimido { stm, idx }) => match self.leer_comprimido(stm, idx, r.num) {
                Ok(o) => (o, true),
                Err(_) => (Objeto::Nulo, !objstm_en_curso(self, stm)),
            },
        };
        let o = Arc::new(o);
        if cache == Cache::Si && cacheable {
            self.cache.lock().map_err(|_| error!("caché envenenada"))?.insert(r.num, o.clone());
        }
        Ok(o)
    }

    fn leer_objeto_en(&self, off: u64, num: u32) -> Resultado<Objeto> {
        let largo = self.fuente.longitud();
        let lector = Lector::con_capacidad(Tramo::new(self.fuente.clone(), off, largo), off, 4096);
        let mut o = objeto_suelto(lector, num)?.0;
        if let Some(c) = &self.cifrado {
            let quien = match &o {
                Objeto::Flujo(Flujo { objeto: Some(r), .. }) => *r,
                _ => Ref { num, generacion: self.generacion_en(off) },
            };
            c.cadenas(&mut o, quien);
        }
        Ok(o)
    }

    /// La generación de `n g obj`.
    fn generacion_en(&self, off: u64) -> u16 {
        let l = Lector::con_capacidad(Tramo::new(self.fuente.clone(), off, self.fuente.longitud()), off, 64);
        let mut p = Parser::new(Lexer::new(l), false);
        match (p.token(), p.token()) {
            (Ok(_), Ok(Token::Entero(g))) => g as u16,
            _ => 0,
        }
    }

    fn objstm(&self, stm: u32) -> Resultado<Arc<ObjStm>> {
        if let Some(s) = self.objstms.lock().map_err(|_| error!("caché envenenada"))?.get(stm) {
            return s.clone().ok_or_else(|| error!("object stream {stm} no válido"));
        }
        match self.decodificar_objstm(stm) {
            Ok(s) => {
                let s = Arc::new(s);
                self.objstms.lock().map_err(|_| error!("caché envenenada"))?.insert(stm, Some(s.clone()));
                Ok(s)
            }
            Err(e) => {
                if !hay_objstm_en_curso(self) {
                    self.objstms.lock().map_err(|_| error!("caché envenenada"))?.insert(stm, None);
                }
                Err(e)
            }
        }
    }

    fn decodificar_objstm(&self, stm: u32) -> Resultado<ObjStm> {
        let _guardia = GuardiaObjStm::entrar(self, stm)?;
        // El object stream tiene que estar sin comprimir en el fichero (7.5.7).
        let Some(Entrada::EnUso { off }) = self.xref.get(stm) else {
            return Err(error!("el object stream {stm} no está en el fichero"));
        };
        let Objeto::Flujo(f) = self.leer_objeto_en(off, stm)? else {
            return Err(error!("el object stream {stm} no es un stream"));
        };
        let ent = |k: &[u8]| f.dic.get(k).and_then(|o| self.resolver(o).ok()).and_then(|v| v.como_entero());
        let n = ent(b"N").filter(|&n| n >= 0).ok_or_else(|| error!("object stream {stm} sin /N"))? as usize;
        let primero = ent(b"First").filter(|&n| n >= 0).ok_or_else(|| error!("object stream {stm} sin /First"))? as usize;
        let datos = self.decodificar_entero(&f, self.topes.objstm)?;
        if primero > datos.len() || n > datos.len() / 2 + 1 {
            return Err(error!("object stream {stm} con /N o /First imposibles"));
        }
        if let Some(objetos) = cabecera_sencilla(&datos, n, primero) {
            return Ok(ObjStm { datos, objetos });
        }
        let mut p = Parser::new(Lexer::new(Lector::con_capacidad(EnMemoria::new(&datos[..primero]), 0, primero)), false);
        let mut objetos = Vec::with_capacity(n);
        for _ in 0..n {
            match (p.token()?, p.token()?) {
                (Token::Entero(num), Token::Entero(d)) if num >= 0 && d >= 0 && num <= u32::MAX as i64 => {
                    let d = primero.saturating_add(d as usize).min(datos.len());
                    objetos.push((num as u32, d));
                }
                _ => break, // cabecera corta o rota: con lo leído
            }
        }
        Ok(ObjStm { datos, objetos })
    }

    fn leer_comprimido(&self, stm: u32, idx: u32, num: u32) -> Resultado<Objeto> {
        objeto_de(&*self.objstm(stm)?, idx, num)
    }

    /// Saca en paralelo las fichas de todos los objetos que parecen nodos del árbol de páginas.
    /// Cada object stream se decodifica una vez, en una tarea, y no se guarda en la caché.
    fn escanear_arbol(&self, entero: bool) -> Arbol {
        const TRAMO: usize = 1 << 16;
        let n = self.xref.len();
        // Qué object streams hay, y si hay objetos fuera de ellos.
        let marcas: Vec<AtomicU64> = (0..n.div_ceil(64)).map(|_| AtomicU64::new(0)).collect();
        let fuera = AtomicUsize::new(0);
        self.ejecutor.para_cada(n.div_ceil(TRAMO), &|t| {
            let (mut ultimo, mut sueltos) = (u32::MAX, 0);
            for num in t * TRAMO..n.min((t + 1) * TRAMO) {
                match self.xref.get(num as u32) {
                    Some(Entrada::Comprimido { stm, .. }) if stm != ultimo => {
                        if let Some(m) = marcas.get(stm as usize / 64) {
                            let b = 1 << (stm % 64);
                            if m.load(Ordering::Relaxed) & b == 0 {
                                m.fetch_or(b, Ordering::Relaxed);
                            }
                        }
                        ultimo = stm;
                    }
                    Some(Entrada::EnUso { .. }) => sueltos += 1,
                    _ => {}
                }
            }
            fuera.fetch_add(sueltos, Ordering::Relaxed);
        });
        let stms: Vec<u32> = (0..n as u32)
            .filter(|&s| marcas[s as usize / 64].load(Ordering::Relaxed) >> (s % 64) & 1 != 0)
            .collect();
        let fuera = fuera.into_inner();
        // Los object streams también están fuera. Si no hay, o casi todo está fuera, se mira todo de una vez.
        let entero = entero || fuera > n / 2 || fuera <= stms.len();
        let mut sueltos: Vec<(u32, u64)> = Vec::new();
        if entero {
            sueltos.extend((0..n as u32).filter_map(|num| match self.xref.get(num) {
                Some(Entrada::EnUso { off }) => Some((num, off)),
                _ => None,
            }));
            sueltos.sort_unstable_by_key(|&(_, off)| off);
        }
        enum Tarea<'a> {
            Stm(u32),
            Sueltos(&'a [(u32, u64)]),
        }
        let mut tareas: Vec<Tarea> = stms.iter().map(|&s| Tarea::Stm(s)).collect();
        tareas.extend(sueltos.chunks(4096).map(Tarea::Sueltos));
        let arbol = Arbol::new(n, entero);
        #[derive(Default)]
        struct Lote {
            fichas: Vec<(u32, Ficha)>,
            /// Las listas de hijos que no caben en la tabla.
            hijos: Vec<u32>,
        }
        let lotes: Vec<Mutex<Lote>> = tareas.iter().map(|_| Mutex::default()).collect();
        let guardar = |i: usize, lote: &mut Lote, num: u32, o: Resultado<Objeto>| {
            if let Ok(Objeto::Dic(d)) = o
                && Ficha::candidato(&d)
            {
                let f = Ficha::desde(d);
                let r = Arbol::resumir(self, &f);
                arbol.poner(num, r.bits, r.hijos.as_deref().unwrap_or(&[]), i, &mut lote.hijos);
                lote.fichas.push((num, f));
            }
        };
        self.ejecutor.para_cada(tareas.len(), &|i| {
            let mut lote = Lote::default();
            match &tareas[i] {
                Tarea::Stm(stm) => {
                    // Si ya estaba decodificado se aprovecha; si no, se decodifica sin guardarlo.
                    let ya = self.objstms.lock().ok().and_then(|c| c.get(*stm).cloned());
                    let s = match ya {
                        Some(Some(s)) => s,
                        Some(None) => return,
                        None => match self.decodificar_objstm(*stm) {
                            Ok(s) => Arc::new(s),
                            Err(_) => return,
                        },
                    };
                    let mut buf: Box<[u8]> = vec![0u8; 4096].into_boxed_slice();
                    let mut hijos = Vec::new();
                    for (idx, &(num, ini)) in s.objetos.iter().enumerate() {
                        let fin = s.objetos.get(idx + 1).map(|o| o.1).filter(|&f| f > ini).unwrap_or(s.datos.len());
                        let t = &s.datos[ini..fin];
                        // Los que la xref no sitúa justo aquí se quedan sin ficha.
                        if Ficha::candidato_crudo(t)
                            && self.xref.get(num) == Some(Entrada::Comprimido { stm: *stm, idx: idx as u32 })
                        {
                            hijos.clear();
                            if let Some(bits) = resumen_rapido(t, &mut hijos) {
                                if bits != 0 {
                                    arbol.poner(num, bits, &hijos, i, &mut lote.hijos);
                                }
                                continue;
                            }
                            let mut p = Parser::new(Lexer::new(Lector::con_bufer(EnMemoria::new(t), 0, buf)), true);
                            let o = p.objeto();
                            buf = p.lexer.lector.soltar_bufer();
                            guardar(i, &mut lote, num, o);
                        }
                    }
                }
                Tarea::Sueltos(objs) => {
                    // Un tramo contiguo del fichero de una vez (los objetos van ordenados por
                    // desplazamiento), con margen tras el último. Un objeto que llegue al borde
                    // del tramo se lee aparte, por el camino de siempre.
                    let (ini, fin) = (objs[0].1, objs[objs.len() - 1].1.saturating_add(MARGEN_TRAMO));
                    let fin = fin.min(self.fuente.longitud());
                    let tramo = (fin - ini <= TOPE_TRAMO).then(|| {
                        let mut b = vec![0u8; (fin - ini) as usize];
                        leer_exacto(self.fuente.as_ref(), ini, &mut b).map(|n| {
                            b.truncate(n);
                            b
                        })
                    });
                    for (k, &(num, off)) in objs.iter().enumerate() {
                        let o = match &tramo {
                            Some(Ok(b)) if ((off - ini) as usize) < b.len() => {
                                let trozo = &b[(off - ini) as usize..];
                                // Prefiltro hasta el objeto siguiente (o el margen).
                                let hasta = objs.get(k + 1).map_or(trozo.len(), |o| ((o.1 - off) as usize).min(trozo.len()));
                                if !Ficha::candidato_crudo(&trozo[..hasta]) {
                                    continue;
                                }
                                let lector = Lector::con_capacidad(EnMemoria::new(trozo), off, trozo.len().min(4096));
                                match objeto_suelto(lector, num) {
                                    Ok((o, false)) => Ok(o),
                                    _ => self.leer_objeto_en(off, num),
                                }
                            }
                            _ => self.leer_objeto_en(off, num),
                        };
                        guardar(i, &mut lote, num, o);
                    }
                }
            }
            if let Ok(mut l) = lotes[i].lock() {
                *l = lote;
            }
        });
        arbol.cerrar(lotes.into_iter().map(|l| {
            let l = l.into_inner().unwrap_or_default();
            (l.fichas, l.hijos)
        }))
    }

    /// Las fichas del árbol, si el documento es grande. Se sacan una vez. Si no se piden enteras,
    /// pueden faltar las de los objetos que no están en object streams.
    fn arbol(&self, entero: bool) -> Option<&Arbol> {
        // En una búsqueda profunda, incluso en serie, descartar cada object stream tras
        // resumirlo evita retenerlos todos junto con el índice completo de páginas.
        let vale = self.xref.len() >= self.topes.escaneo_desde;
        let a = self.arbol.get_or_init(|| vale.then(|| self.escanear_arbol(false))).as_ref()?;
        if a.completo || !entero {
            return Some(a);
        }
        self.arbol_entero.get_or_init(|| Some(self.escanear_arbol(true))).as_ref()
    }

    /// Un stream decodificado entero a memoria, con tope. Ruta rápida: si su único filtro es
    /// FlateDecode sin parámetros y los datos crudos son pocos, se leen de una vez y se
    /// descomprimen de una vez ([`inflar`] da lo mismo que leer [`filtros::Flate`] entero). Si
    /// no, el camino normal en streaming.
    pub fn decodificar_entero(&self, f: &Flujo, tope: usize) -> Resultado<Vec<u8>> {
        const TOPE_CRUDO: u64 = 64 << 20;
        let solo_flate = match f.dic.get(b"Filter") {
            Some(Objeto::Array(a)) => a.len() == 1 && es_flate(&a[0]),
            o => o.is_some_and(es_flate),
        };
        if solo_flate && self.cifrado.is_none() && matches!(f.dic.get(b"DecodeParms"), None | Some(Objeto::Nulo)) {
            let largo = f.dic.get(b"Length").and_then(|o| self.resolver(o).ok()).and_then(|v| v.como_entero());
            let fin = fin_con_largo(&self.fuente, f.inicio, largo)?;
            // Si hay hilos y el stream es grande, conviene FlateParalelo en vez de inflar en serie.
            let en_serie = fin - f.inicio < MINIMO_PARALELO || self.ejecutor.hilos() < 2;
            if en_serie && fin - f.inicio <= TOPE_CRUDO {
                let mut crudo = vec![0u8; (fin - f.inicio) as usize];
                let n = leer_exacto(self.fuente.as_ref(), f.inicio, &mut crudo)?;
                crudo.truncate(n);
                return Ok(inflar(&crudo, tope)?);
            }
        }
        let mut o = self.abrir_flujo(f)?;
        Ok(leer_todo(&mut o, tope)?)
    }

    /// Los bytes de un stream sin decodificar (pero ya descifrados).
    pub fn flujo_crudo(&self, f: &Flujo) -> Resultado<Box<dyn Origen + Send>> {
        let largo = f.dic.get(b"Length").and_then(|o| self.resolver(o).ok()).and_then(|v| v.como_entero());
        let fin = fin_con_largo(&self.fuente, f.inicio, largo)?;
        let t = Box::new(Tramo::new(self.fuente.clone(), f.inicio, fin));
        // Las xref streams no se cifran, y /Crypt dice si un stream tampoco.
        let claro = f.dic.tipo().is_some_and(|t| t.es(b"XRef")) || {
            let v = f.dic.get(b"Filter").and_then(|o| self.resolver(o).ok());
            let crypt = |o: &Objeto| o.es_nombre(b"Crypt");
            v.as_ref().is_some_and(|v| crypt(v) || v.como_array().and_then(|a| a.first()).is_some_and(crypt))
        };
        Ok(match (&self.cifrado, f.objeto) {
            (Some(c), Some(r)) if !claro => c.stream(t, r),
            _ => t,
        })
    }

    /// La cabecera de imagen de un stream cuyo último filtro es DCT o JPX.
    pub fn cabecera_imagen(&self, f: &Flujo) -> Option<Cabecera> {
        let filtro = self.resolver(f.dic.get(b"Filter")?).ok()?;
        let ultimo = match &*filtro {
            Objeto::Array(a) => self.resolver(a.last()?).ok()?.compartido(),
            o => Arc::new(o.clone()),
        };
        let jpx = ultimo.es_nombre(b"JPXDecode");
        (jpx || ultimo.es_nombre(b"DCTDecode") || ultimo.es_nombre(b"DCT")).then_some(())?;
        let mut o = match &*filtro {
            Objeto::Array(a) if a.len() > 1 => {
                // Se quita el último y se aplica el resto.
                let mut dic = f.dic.clone();
                dic.poner(crate::Nombre::new(b"Filter"), Objeto::Array(a[..a.len() - 1].to_vec()));
                self.filtrar(self.flujo_crudo(f).ok()?, &dic).ok()?
            }
            _ => self.flujo_crudo(f).ok()?,
        };
        // En JP2 puede ir antes un perfil de color: leemos poco primero y solo crecemos si falta la cabecera.
        let tope = if jpx { 1 << 22 } else { 1 << 16 };
        let mut b = vec![0u8; 1 << 14];
        let mut n = 0;
        loop {
            while n < b.len() {
                match o.leer(&mut b[n..]) {
                    Ok(0) => break,
                    Ok(k) => n += k,
                    Err(_) => break,
                }
            }
            if let Some(c) = if jpx { filtros::cabecera_jpx(&b[..n]) } else { filtros::cabecera_jpeg(&b[..n]) } {
                return Some(c);
            }
            if n < b.len() || b.len() >= tope {
                return None;
            }
            let nuevo = (b.len() * 4).min(tope);
            b.resize(nuevo, 0);
        }
    }

    /// Un stream decodificado, en streaming.
    pub fn abrir_flujo(&self, f: &Flujo) -> Resultado<Box<dyn Origen + Send>> {
        if let Some((o, dic)) = self.flate_paralelo(f)? {
            return self.filtrar(o, &dic);
        }
        self.filtrar(self.flujo_crudo(f)?, &f.dic)
    }

    /// Si un stream empieza por un Flate grande y hay hilos, lo descomprime entre todos. Da también el
    /// diccionario con lo que falta por aplicar.
    fn flate_paralelo(&self, f: &Flujo) -> Resultado<Option<(Box<dyn Origen + Send>, Dic)>> {
        if self.ejecutor.hilos() < 2 || self.cifrado.is_some() {
            return Ok(None);
        }
        let Some(filtro) = f.dic.get(b"Filter").map(|o| self.resolver(o)).transpose()? else { return Ok(None) };
        let mut filtros = match &*filtro {
            Objeto::Array(a) => a.clone(),
            o => vec![o.clone()],
        };
        let Some(primero) = filtros.first_mut() else { return Ok(None) };
        if !es_flate(&*self.resolver(primero)?) {
            return Ok(None);
        }
        let largo = f.dic.get(b"Length").and_then(|o| self.resolver(o).ok()).and_then(|v| v.como_entero());
        let fin = fin_con_largo(&self.fuente, f.inicio, largo)?;
        let Some(o) = flate_repartido(&self.fuente, f.inicio, fin, &self.ejecutor)? else { return Ok(None) };
        *primero = Objeto::Nombre(crate::Nombre::new(FLATE_HECHO));
        let mut dic = f.dic.clone();
        dic.poner(crate::Nombre::new(b"Filter"), Objeto::Array(filtros));
        Ok(Some((o, dic)))
    }

    /// Aplica los filtros de un diccionario (con sus nombres o abreviados, como en las imágenes en línea).
    pub fn filtrar(&self, crudo: Box<dyn Origen + Send>, dic: &Dic) -> Resultado<Box<dyn Origen + Send>> {
        let resolver_todo = |o: Option<&Objeto>| -> Resultado<Option<Objeto>> {
            let Some(o) = o else { return Ok(None) };
            let v = self.resolver(o)?;
            Ok(Some(match &*v {
                Objeto::Array(a) => Objeto::Array(a.iter().map(|x| self.resolver(x).map(|v| (*v).clone())).collect::<Resultado<_>>()?),
                otro => otro.clone(),
            }))
        };
        let filtro = resolver_todo(dic.get(b"Filter").or_else(|| dic.get(b"F")))?;
        let mut parms = resolver_todo(dic.get(b"DecodeParms").or_else(|| dic.get(b"DP")))?;
        // Los segmentos comunes de JBIG2 están en otro stream: el filtro los recibe ya leídos.
        let tiene_jbig2 = filtro.as_ref().is_some_and(|v| {
            v.es_nombre(b"JBIG2Decode") || v.como_array().is_some_and(|a| a.iter().any(|o| o.es_nombre(b"JBIG2Decode")))
        });
        if tiene_jbig2 {
            let dics = match &mut parms {
                Some(Objeto::Array(a)) => a.as_mut_slice(),
                Some(o) => std::slice::from_mut(o),
                None => &mut [],
            };
            for d in dics {
                let Objeto::Dic(d) = d else { continue };
                let Some(g) = d.get(b"JBIG2Globals") else { continue };
                let datos = match &*self.resolver(g)? {
                    Objeto::Flujo(f) => {
                        // Unos globales que a su vez fueran JBIG2 podrían dar vueltas.
                        let filtro = resolver_todo(f.dic.get(b"Filter"))?;
                        let otra_vez = |o: &Objeto| o.es_nombre(b"JBIG2Decode");
                        if filtro.is_some_and(|v| otra_vez(&v) || v.como_array().is_some_and(|a| a.iter().any(otra_vez))) {
                            vec![]
                        } else {
                            self.decodificar_entero(f, TOPE_GLOBALES)?
                        }
                    }
                    _ => vec![],
                };
                d.poner(crate::Nombre::new(b"JBIG2Globals"), Objeto::Cadena(datos));
            }
        }
        let repartir = (self.ejecutor.hilos() >= 2).then(|| {
            let ej = self.ejecutor.clone();
            Arc::new(move |n, g: &(dyn Fn(usize) + Sync)| ej.para_cada(n, g)) as filtros::Repartir
        });
        aplicar_filtros(crudo, filtro.as_ref(), parms.as_ref(), repartir)
    }

    /// Número de páginas. Usa el `/Count` de la raíz si es creíble; si no, indexa el árbol.
    pub fn num_paginas(&self) -> Resultado<usize> {
        if let Some(Ok(v)) = self.paginas.get() {
            return Ok(v.len());
        }
        match paginas::contar_rapido(self) {
            Some(n) => Ok(n),
            None => Ok(self.paginas()?.len()),
        }
    }

    /// La página `i` (desde 0). Baja por el árbol guiándose por `/Count` y comprobando que las
    /// cuentas cuadran en cada nodo del camino; si algo no cuadra o está muy honda, indexa el
    /// árbol entero.
    pub fn pagina(&self, i: usize) -> Resultado<Pagina> {
        if let Some(Ok(v)) = self.paginas.get() {
            return v.get(i).cloned().ok_or_else(|| error!("la página no existe"));
        }
        if let Ok(u) = self.ultima.lock()
            && let Some((j, p)) = u.as_ref()
            && *j == i
        {
            return Ok(p.clone());
        }
        let p = self.pagina_sin_cache(i)?;
        if let Ok(mut u) = self.ultima.lock() {
            *u = Some((i, p.clone()));
        }
        Ok(p)
    }

    fn pagina_sin_cache(&self, i: usize) -> Resultado<Pagina> {
        match paginas::buscar(self, i, None) {
            Ok(Busqueda::Encontrada(p)) => return Ok(p),
            Ok(Busqueda::Lejos) => {
                // Muy honda: con las fichas resumidas se baja hasta el fondo.
                for entero in [false, true] {
                    let Some(a) = self.arbol(entero) else { break };
                    if let Some(p) = paginas::saltar(self, &*self.ejecutor, i, a)? {
                        return Ok(p);
                    }
                    match paginas::buscar(self, i, Some(a)) {
                        Ok(Busqueda::Encontrada(p)) => return Ok(p),
                        Ok(Busqueda::Falta) if !entero => {}
                        _ => break,
                    }
                }
            }
            _ => {}
        }
        self.paginas()?.get(i).cloned().ok_or_else(|| error!("la página no existe"))
    }

    /// El diccionario de una página.
    pub fn dic_pagina<'a>(&'a self, p: &'a Pagina) -> Resultado<Valor<'a>> {
        self.resolver(&p.objeto)
    }

    /// Todas las páginas, en orden: el camino normal. El índice se construye una vez, sin
    /// recursión.
    pub fn paginas(&self) -> Resultado<&[Pagina]> {
        let r = self.paginas.get_or_init(|| {
            // Si se pide el índice completo directamente, en serie no compensa un escaneo previo.
            let arbol = if self.ejecutor.hilos() > 1 {
                self.arbol(true)
            } else {
                self.arbol.get().and_then(Option::as_ref)
            };
            paginas::indexar(self, arbol.map(|a| &a.fichas))
        });
        match r {
            Ok(v) => Ok(v),
            Err(e) => Err(e.clone()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::FuenteMemoria;

    fn ensamblar(objetos: &[(u32, &[u8])], extra_trailer: &[u8]) -> Vec<u8> {
        let mut out = b"%PDF-1.5\n".to_vec();
        let max = objetos.iter().map(|&(n, _)| n).max().unwrap_or(0) as usize;
        let mut offs = vec![None; max + 1];
        for &(num, cuerpo) in objetos {
            offs[num as usize] = Some(out.len());
            out.extend_from_slice(format!("{num} 0 obj\n").as_bytes());
            out.extend_from_slice(cuerpo);
            out.extend_from_slice(b"\nendobj\n");
        }
        let xref = out.len();
        out.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", max + 1).as_bytes());
        for off in &offs[1..] {
            match off {
                Some(o) => out.extend_from_slice(format!("{o:010} 00000 n \n").as_bytes()),
                None => out.extend_from_slice(b"0000000000 65535 f \n"),
            }
        }
        out.extend_from_slice(format!("trailer\n<< /Size {} /Root 1 0 R ", max + 1).as_bytes());
        out.extend_from_slice(extra_trailer);
        out.extend_from_slice(format!(">>\nstartxref\n{xref}\n%%EOF\n").as_bytes());
        out
    }

    fn flujo_bruto(datos: &[u8], extra: &[u8]) -> Vec<u8> {
        let mut v = Vec::new();
        v.extend_from_slice(b"<< ");
        v.extend_from_slice(extra);
        v.extend_from_slice(format!("/Length {} >>\nstream\n", datos.len()).as_bytes());
        v.extend_from_slice(datos);
        v.extend_from_slice(b"\nendstream");
        v
    }

    fn pdf_objstm(dentro: &[(u32, &[u8])], extra_dic: &[u8], sueltos: &[(u32, &[u8])]) -> Vec<u8> {
        let mut out = b"%PDF-1.5\n".to_vec();
        let mut cab = Vec::new();
        let mut cuerpo = Vec::new();
        for &(num, obj) in dentro {
            cab.extend_from_slice(format!("{num} {} ", cuerpo.len()).as_bytes());
            cuerpo.extend_from_slice(obj);
            cuerpo.push(b' ');
        }
        let mut datos = cab.clone();
        datos.extend_from_slice(&cuerpo);
        let mut extra = format!("/Type /ObjStm /First {} ", cab.len()).into_bytes();
        extra.extend_from_slice(extra_dic);
        let pos_stm = out.len();
        out.extend_from_slice(b"4 0 obj\n");
        out.extend_from_slice(&flujo_bruto(&datos, &extra));
        out.extend_from_slice(b"\nendobj\n");
        let mut pos_sueltos = HashMap::new();
        for &(num, obj) in sueltos {
            pos_sueltos.insert(num, out.len());
            out.extend_from_slice(format!("{num} 0 obj\n").as_bytes());
            out.extend_from_slice(obj);
            out.extend_from_slice(b"\nendobj\n");
        }
        let max_num = dentro
            .iter()
            .map(|&(n, _)| n)
            .chain(sueltos.iter().map(|&(n, _)| n))
            .chain([4u32])
            .max()
            .unwrap_or(4);
        let xref_num = max_num + 1;
        let pos_xref = out.len();
        let mut filas = Vec::new();
        let meter = |filas: &mut Vec<u8>, t: u8, a: u32, b: u8| {
            filas.push(t);
            filas.extend_from_slice(&a.to_be_bytes());
            filas.push(b);
        };
        meter(&mut filas, 0, 0, 255);
        for num in 1..=xref_num {
            if num == 4 {
                meter(&mut filas, 1, pos_stm as u32, 0);
            } else if num == xref_num {
                meter(&mut filas, 1, pos_xref as u32, 0);
            } else if let Some(&p) = pos_sueltos.get(&num) {
                meter(&mut filas, 1, p as u32, 0);
            } else if let Some(idx) = dentro.iter().position(|&(n, _)| n == num) {
                meter(&mut filas, 2, 4, idx as u8);
            } else {
                meter(&mut filas, 0, 0, 0);
            }
        }
        out.extend_from_slice(format!("{xref_num} 0 obj\n").as_bytes());
        out.extend_from_slice(&flujo_bruto(
            &filas,
            format!("/Type /XRef /Size {} /Root 1 0 R /W [1 4 1] ", xref_num + 1).as_bytes(),
        ));
        out.extend_from_slice(b"\nendobj\n");
        out.extend_from_slice(format!("startxref\n{pos_xref}\n%%EOF\n").as_bytes());
        out
    }

    #[test]
    fn cifrado_abanico_no_explota() {
        let abanico = |k: u32| -> Vec<u8> {
            (0..1500).map(|i| format!("/K{i} {k} 0 R ")).collect::<String>().into_bytes()
        };
        let mut o5 = format!(
            "<< /Filter /Standard /V 2 /R 3 /Length 128 /P -4 /O <{}> /U <{}> ",
            "00".repeat(32),
            "00".repeat(32)
        )
        .into_bytes();
        o5.extend_from_slice(&abanico(6));
        o5.extend_from_slice(b">>");
        let o6 = [b"<< ".as_slice(), &abanico(7), b">>"].concat();
        let o7 = [b"<< ".as_slice(), &abanico(8), b">>"].concat();
        let pdf = ensamblar(
            &[
                (1, b"<< /Type /Catalog /Pages 2 0 R >>"),
                (2, b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>"),
                (3, b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] >>"),
                (5, &o5),
                (6, &o6),
                (7, &o7),
                (8, b"<< /A 1 >>"),
            ],
            b"/Encrypt 5 0 R /ID [<00><00>] ",
        );
        let r = Documento::abrir(Arc::new(FuenteMemoria(pdf)));
        // Contraseña no válida con ceros: debe terminar al instante con error limpio.
        assert!(r.is_err());
    }

    #[test]
    fn objstm_propio_corta_recursion() {
        let pdf = pdf_objstm(
            &[
                (1, b"<< /Type /Catalog /Pages 2 0 R >>"),
                (2, b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>"),
                (3, b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] >>"),
                (6, b"4"),
            ],
            b"/N 6 0 R ",
            &[],
        );
        let doc = Documento::abrir(Arc::new(FuenteMemoria(pdf))).expect("abre con xref válida");
        assert!(doc.catalogo().is_err());
        assert!(doc.paginas().is_err());
    }

    #[test]
    fn objstm_valido_con_n_indirecto_fuera() {
        let pdf = pdf_objstm(
            &[
                (1, b"<< /Type /Catalog /Pages 2 0 R >>"),
                (2, b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>"),
                (3, b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] >>"),
            ],
            b"/N 6 0 R ",
            &[(6, b"3")],
        );
        let doc = Documento::abrir(Arc::new(FuenteMemoria(pdf))).expect("abre");
        assert_eq!(doc.num_paginas().expect("paginas"), 1);
    }

    #[test]
    fn objstm_ciclo_mutuo_corta_recursion() {
        // Dos object streams (4 y 5) cuyos /N están uno dentro del otro (6 en 5, 7 en 4).
        let mut out = b"%PDF-1.5\n".to_vec();
        let s4 = b"1 0 7 35 << /Type /Catalog /Pages 2 0 R >> 2 ";
        let pos4 = out.len();
        out.extend_from_slice(b"4 0 obj\n");
        out.extend_from_slice(&flujo_bruto(s4, b"/Type /ObjStm /First 9 /N 6 0 R "));
        out.extend_from_slice(b"\nendobj\n");
        let s5 = b"6 0 2 ";
        let pos5 = out.len();
        out.extend_from_slice(b"5 0 obj\n");
        out.extend_from_slice(&flujo_bruto(s5, b"/Type /ObjStm /First 4 /N 7 0 R "));
        out.extend_from_slice(b"\nendobj\n");
        let pos8 = out.len();
        let mut filas = Vec::new();
        let meter = |filas: &mut Vec<u8>, t: u8, a: u32, b: u8| {
            filas.push(t);
            filas.extend_from_slice(&a.to_be_bytes());
            filas.push(b);
        };
        meter(&mut filas, 0, 0, 255); // 0
        meter(&mut filas, 2, 4, 0); // 1 en stm 4
        meter(&mut filas, 0, 0, 0); // 2
        meter(&mut filas, 0, 0, 0); // 3
        meter(&mut filas, 1, pos4 as u32, 0); // 4
        meter(&mut filas, 1, pos5 as u32, 0); // 5
        meter(&mut filas, 2, 5, 0); // 6 en stm 5
        meter(&mut filas, 2, 4, 1); // 7 en stm 4
        meter(&mut filas, 1, pos8 as u32, 0); // 8
        out.extend_from_slice(b"8 0 obj\n");
        out.extend_from_slice(&flujo_bruto(&filas, b"/Type /XRef /Size 9 /Root 1 0 R /W [1 4 1] "));
        out.extend_from_slice(b"\nendobj\n");
        out.extend_from_slice(format!("startxref\n{pos8}\n%%EOF\n").as_bytes());
        let doc = Documento::abrir(Arc::new(FuenteMemoria(out))).expect("abre");
        assert!(doc.catalogo().is_err());
    }

    #[test]
    fn objstm_length_propio_no_envenena_cache() {
        // Object stream cuyo /Length es una referencia a un objeto dentro de sí mismo:
        // debe caer a `buscar_endstream` y luego poder leer ese objeto sin devolver null.
        let mut out = b"%PDF-1.5\n".to_vec();
        let mut cuerpo = Vec::new();
        let objs: [&[u8]; 4] = [
            b"<< /Type /Catalog /Pages 2 0 R >>",
            b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] >>",
            b"42",
        ];
        let mut cab_real = Vec::new();
        for (num, obj) in [1u32, 2, 3, 6].into_iter().zip(objs) {
            cab_real.extend_from_slice(format!("{num} {} ", cuerpo.len()).as_bytes());
            cuerpo.extend_from_slice(obj);
            cuerpo.push(b' ');
        }
        let mut datos = cab_real.clone();
        datos.extend_from_slice(&cuerpo);
        let pos4 = out.len();
        out.extend_from_slice(b"4 0 obj\n<< /Type /ObjStm /N 4 /First ");
        out.extend_from_slice(cab_real.len().to_string().as_bytes());
        out.extend_from_slice(b" /Length 6 0 R >>\nstream\n");
        out.extend_from_slice(&datos);
        out.extend_from_slice(b"\nendstream\nendobj\n");
        let pos7 = out.len();
        let mut filas = Vec::new();
        let meter = |filas: &mut Vec<u8>, t: u8, a: u32, b: u8| {
            filas.push(t);
            filas.extend_from_slice(&a.to_be_bytes());
            filas.push(b);
        };
        meter(&mut filas, 0, 0, 255); // 0
        meter(&mut filas, 2, 4, 0); // 1
        meter(&mut filas, 2, 4, 1); // 2
        meter(&mut filas, 2, 4, 2); // 3
        meter(&mut filas, 1, pos4 as u32, 0); // 4
        meter(&mut filas, 0, 0, 0); // 5
        meter(&mut filas, 2, 4, 3); // 6
        meter(&mut filas, 1, pos7 as u32, 0); // 7
        out.extend_from_slice(b"7 0 obj\n");
        out.extend_from_slice(&flujo_bruto(&filas, b"/Type /XRef /Size 8 /Root 1 0 R /W [1 4 1] "));
        out.extend_from_slice(b"\nendobj\n");
        out.extend_from_slice(format!("startxref\n{pos7}\n%%EOF\n").as_bytes());
        let doc = Documento::abrir(Arc::new(FuenteMemoria(out))).expect("abre");
        assert_eq!(doc.num_paginas().expect("paginas"), 1);
        let v = doc.resolver(&Objeto::Ref(Ref { num: 6, generacion: 0 })).expect("resolver 6");
        assert_eq!(v.como_entero(), Some(42));
    }
}
