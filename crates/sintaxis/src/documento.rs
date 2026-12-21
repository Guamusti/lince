//! Documento: resolución de objetos indirectos (también dentro de object streams), streams y
//! páginas.

use std::collections::HashMap;
use std::ops::Deref;
use std::sync::{Arc, Mutex, OnceLock};

use filtros::{EnMemoria, Origen, leer_todo};

use crate::flujos::{aplicar_filtros, fin_con_largo};
use crate::paginas::{self, Pagina};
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
}

impl Default for Topes {
    fn default() -> Self {
        Self { paginas: 50_000_000, cadena_refs: 64, objstm: 256 << 20 }
    }
}

/// Un object stream ya decodificado (7.5.7).
struct ObjStm {
    datos: Vec<u8>,
    /// (número de objeto, desplazamiento desde el inicio de `datos`), en orden.
    objetos: Vec<(u32, usize)>,
}

pub struct Documento {
    fuente: Arc<dyn Fuente>,
    xref: Xref,
    cache: Mutex<HashMap<u32, Arc<Objeto>>>,
    objstms: Mutex<HashMap<u32, Arc<ObjStm>>>,
    paginas: OnceLock<Result<Vec<Pagina>, crate::Error>>,
    pub topes: Topes,
}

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
        let mut cab = [0u8; 1024];
        let n = leer_exacto(fuente.as_ref(), 0, &mut cab)?;
        if crate::xref::buscar_ultimo(&cab[..n], b"%PDF-").is_none() {
            return Err(error!("no es un PDF: falta la cabecera %PDF-"));
        }
        let xref = Xref::leer(&fuente)?;
        Ok(Self {
            fuente,
            xref,
            cache: Mutex::new(HashMap::new()),
            objstms: Mutex::new(HashMap::new()),
            paginas: OnceLock::new(),
            topes: Topes::default(),
        })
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
        let o = match self.xref.get(r.num) {
            None | Some(Entrada::Libre) => Objeto::Nulo,
            Some(Entrada::EnUso { off }) => self.leer_objeto_en(off, r.num).unwrap_or(Objeto::Nulo),
            Some(Entrada::Comprimido { stm, idx }) => self.leer_comprimido(stm, idx, r.num).unwrap_or(Objeto::Nulo),
        };
        let o = Arc::new(o);
        if cache == Cache::Si {
            self.cache.lock().map_err(|_| error!("caché envenenada"))?.insert(r.num, o.clone());
        }
        Ok(o)
    }

    fn leer_objeto_en(&self, off: u64, num: u32) -> Resultado<Objeto> {
        let largo = self.fuente.longitud();
        let lector = Lector::con_capacidad(Tramo::new(self.fuente.clone(), off, largo), off, 4096);
        let mut p = Parser::new(Lexer::new(lector), true);
        match (p.token()?, p.token()?, p.token()?) {
            (Token::Entero(n), Token::Entero(_), Token::Palabra(w)) if w.es(b"obj") => {
                if n != num as i64 {
                    return Err(error!("la xref del objeto {num} apunta al objeto {n}"));
                }
            }
            _ => return Err(error!("no hay «{num} 0 obj» donde dice la xref")),
        }
        let o = p.objeto()?;
        if let Objeto::Dic(d) = o {
            let t = p.token()?;
            if matches!(&t, Token::Palabra(w) if w.es(b"stream")) && !p.hay_vista() {
                let inicio = saltar_eol(&mut p.lexer.lector)?;
                return Ok(Objeto::Flujo(Flujo { dic: d, inicio }));
            }
            return Ok(Objeto::Dic(d));
        }
        Ok(o)
    }

    fn objstm(&self, stm: u32) -> Resultado<Arc<ObjStm>> {
        if let Some(s) = self.objstms.lock().map_err(|_| error!("caché envenenada"))?.get(&stm) {
            return Ok(s.clone());
        }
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
        let mut o = self.abrir_flujo(&f)?;
        let datos = leer_todo(&mut o, self.topes.objstm)?;
        if primero > datos.len() || n > datos.len() / 2 + 1 {
            return Err(error!("object stream {stm} con /N o /First imposibles"));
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
        let s = Arc::new(ObjStm { datos, objetos });
        self.objstms.lock().map_err(|_| error!("caché envenenada"))?.insert(stm, s.clone());
        Ok(s)
    }

    fn leer_comprimido(&self, stm: u32, idx: u32, num: u32) -> Resultado<Objeto> {
        let s = self.objstm(stm)?;
        // El índice de la xref manda; si no cuadra con el número, se busca por número.
        let i = match s.objetos.get(idx as usize) {
            Some(&(n, _)) if n == num => idx as usize,
            _ => s.objetos.iter().position(|&(n, _)| n == num).ok_or_else(|| error!("el objeto {num} no está en su object stream"))?,
        };
        let ini = s.objetos[i].1;
        // Hasta el siguiente objeto (si los desplazamientos van en orden) o hasta el final.
        let fin = s.objetos.get(i + 1).map(|o| o.1).filter(|&f| f > ini).unwrap_or(s.datos.len());
        let trozo = &s.datos[ini..fin];
        let mut p = Parser::new(Lexer::new(Lector::con_capacidad(EnMemoria::new(trozo), 0, trozo.len().min(4096))), true);
        p.objeto()
    }

    /// Los bytes crudos de un stream, sin decodificar.
    pub fn flujo_crudo(&self, f: &Flujo) -> Resultado<Tramo> {
        let largo = f.dic.get(b"Length").and_then(|o| self.resolver(o).ok()).and_then(|v| v.como_entero());
        let fin = fin_con_largo(&self.fuente, f.inicio, largo)?;
        Ok(Tramo::new(self.fuente.clone(), f.inicio, fin))
    }

    /// Un stream decodificado, en streaming.
    pub fn abrir_flujo(&self, f: &Flujo) -> Resultado<Box<dyn Origen + Send>> {
        let crudo: Box<dyn Origen + Send> = Box::new(self.flujo_crudo(f)?);
        let resolver_todo = |o: Option<&Objeto>| -> Resultado<Option<Objeto>> {
            let Some(o) = o else { return Ok(None) };
            let v = self.resolver(o)?;
            Ok(Some(match &*v {
                Objeto::Array(a) => Objeto::Array(a.iter().map(|x| self.resolver(x).map(|v| (*v).clone())).collect::<Resultado<_>>()?),
                otro => otro.clone(),
            }))
        };
        let filtro = resolver_todo(f.dic.get(b"Filter"))?;
        let parms = resolver_todo(f.dic.get(b"DecodeParms"))?;
        aplicar_filtros(crudo, filtro.as_ref(), parms.as_ref())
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
    /// cuentas cuadran en cada nodo del camino; si algo no cuadra, indexa el árbol entero.
    pub fn pagina(&self, i: usize) -> Resultado<Pagina> {
        if let Some(Ok(v)) = self.paginas.get() {
            return v.get(i).cloned().ok_or_else(|| error!("la página no existe"));
        }
        match paginas::buscar(self, i) {
            Ok(Some(p)) => Ok(p),
            Ok(None) | Err(_) => self.paginas()?.get(i).cloned().ok_or_else(|| error!("la página no existe")),
        }
    }

    /// Todas las páginas, en orden: el camino normal. El índice se construye una vez, sin
    /// recursión.
    pub fn paginas(&self) -> Resultado<&[Pagina]> {
        match self.paginas.get_or_init(|| paginas::indexar(self)) {
            Ok(v) => Ok(v),
            Err(e) => Err(e.clone()),
        }
    }
}
