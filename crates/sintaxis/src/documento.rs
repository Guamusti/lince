//! Documento: resolución de objetos indirectos, streams y páginas.

use std::collections::HashMap;
use std::ops::Deref;
use std::sync::{Arc, Mutex, OnceLock};

use filtros::{Flate, Origen};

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
}

impl Default for Topes {
    fn default() -> Self {
        Self { paginas: 50_000_000, cadena_refs: 64 }
    }
}

pub struct Documento {
    fuente: Arc<dyn Fuente>,
    xref: Xref,
    cache: Mutex<HashMap<u32, Arc<Objeto>>>,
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

static NULO: Objeto = Objeto::Nulo;

impl Documento {
    pub fn abrir(fuente: Arc<dyn Fuente>) -> Resultado<Self> {
        let mut cab = [0u8; 1024];
        let n = leer_exacto(fuente.as_ref(), 0, &mut cab)?;
        if crate::xref::buscar_ultimo(&cab[..n], b"%PDF-").is_none() {
            return Err(error!("no es un PDF: falta la cabecera %PDF-"));
        }
        let xref = Xref::leer(&fuente)?;
        Ok(Self { fuente, xref, cache: Mutex::new(HashMap::new()), paginas: OnceLock::new(), topes: Topes::default() })
    }

    pub fn fuente(&self) -> &Arc<dyn Fuente> {
        &self.fuente
    }

    pub fn trailer(&self) -> &Dic {
        &self.xref.trailer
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
        let Objeto::Ref(mut r) = *o else { return Ok(Valor::Directo(o)) };
        for _ in 0..self.topes.cadena_refs {
            let v = self.cargar(r)?;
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

    fn cargar(&self, r: Ref) -> Resultado<Arc<Objeto>> {
        if let Some(o) = self.cache.lock().map_err(|_| error!("caché envenenada"))?.get(&r.num) {
            return Ok(o.clone());
        }
        let o = match self.xref.get(r.num) {
            None | Some(Entrada::Libre) => Objeto::Nulo,
            Some(Entrada::EnUso { off, .. }) => self.leer_objeto_en(off, r.num).unwrap_or(Objeto::Nulo),
            Some(Entrada::Comprimido { .. }) => return Err(error!("object streams: llegan en la fase 2")),
        };
        let o = Arc::new(o);
        self.cache.lock().map_err(|_| error!("caché envenenada"))?.insert(r.num, o.clone());
        Ok(o)
    }

    fn leer_objeto_en(&self, off: u64, num: u32) -> Resultado<Objeto> {
        let largo = self.fuente.longitud();
        let mut p = Parser::new(Lexer::new(Lector::new(Tramo::new(self.fuente.clone(), off, largo), off)), true);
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
                // Los datos empiezan tras el fin de línea que sigue a `stream` (CRLF o LF; se
                // tolera CR solo).
                let lx = &mut p.lexer.lector;
                if lx.mirar()? == Some(b'\r') {
                    lx.avanzar();
                }
                if lx.mirar()? == Some(b'\n') {
                    lx.avanzar();
                }
                return Ok(Objeto::Flujo(Flujo { dic: d, inicio: lx.posicion() }));
            }
            return Ok(Objeto::Dic(d));
        }
        Ok(o)
    }

    /// Dónde acaban los datos de un stream: `/Length` si es creíble; si no, el `endstream`.
    fn fin_flujo(&self, f: &Flujo) -> Resultado<u64> {
        let largo = self.fuente.longitud();
        if let Some(l) = f.dic.get(b"Length").and_then(|o| self.resolver(o).ok()).and_then(|v| v.como_entero())
            && l >= 0
            && let Some(fin) = f.inicio.checked_add(l as u64)
            && fin <= largo
            && self.endstream_en(fin)?
        {
            return Ok(fin);
        }
        self.buscar_endstream(f.inicio)
    }

    fn endstream_en(&self, off: u64) -> Resultado<bool> {
        let mut b = [0u8; 32];
        let n = leer_exacto(self.fuente.as_ref(), off, &mut b)?;
        let b = &b[..n];
        let i = b.iter().take_while(|c| crate::lexer::es_blanco(**c)).count();
        Ok(b[i..].starts_with(b"endstream"))
    }

    fn buscar_endstream(&self, desde: u64) -> Resultado<u64> {
        const TROZO: usize = 1 << 20;
        let largo = self.fuente.longitud();
        let mut buf = vec![0u8; TROZO + 16];
        let mut off = desde;
        while off < largo {
            let n = leer_exacto(self.fuente.as_ref(), off, &mut buf)?;
            if n == 0 {
                break;
            }
            if let Some(i) = buf[..n].windows(9).position(|w| w == b"endstream") {
                // Sin el fin de línea que precede a endstream.
                let mut fin = off + i as u64;
                let mut j = i;
                while j > 0 && (buf[j - 1] == b'\n' || buf[j - 1] == b'\r') && fin > desde {
                    j -= 1;
                    fin -= 1;
                }
                return Ok(fin);
            }
            if n < buf.len() {
                break;
            }
            off += TROZO as u64; // solapa 16 bytes por si endstream cae entre dos trozos
        }
        Ok(largo)
    }

    /// Los bytes crudos de un stream, sin decodificar.
    pub fn flujo_crudo(&self, f: &Flujo) -> Resultado<Tramo> {
        let fin = self.fin_flujo(f)?;
        Ok(Tramo::new(self.fuente.clone(), f.inicio, fin))
    }

    /// Un stream decodificado, en streaming.
    pub fn abrir_flujo(&self, f: &Flujo) -> Resultado<Box<dyn Origen + Send>> {
        let mut o: Box<dyn Origen + Send> = Box::new(self.flujo_crudo(f)?);
        let filtros: Vec<Objeto> = match f.dic.get(b"Filter").map(|x| self.resolver(x)).transpose()? {
            None => vec![],
            Some(v) => match &*v {
                Objeto::Nulo => vec![],
                Objeto::Nombre(_) => vec![(*v).clone()],
                Objeto::Array(a) => a.iter().map(|x| self.resolver(x).map(|v| (*v).clone())).collect::<Resultado<_>>()?,
                _ => return Err(error!("/Filter no es un nombre ni un array")),
            },
        };
        let parms: Vec<Objeto> = match f.dic.get(b"DecodeParms").map(|x| self.resolver(x)).transpose()? {
            None => vec![],
            Some(v) => match &*v {
                Objeto::Array(a) => a.iter().map(|x| self.resolver(x).map(|v| (*v).clone())).collect::<Resultado<_>>()?,
                otro => vec![otro.clone()],
            },
        };
        for (i, filtro) in filtros.iter().enumerate() {
            let Some(nombre) = filtro.como_nombre() else { return Err(error!("filtro que no es un nombre")) };
            let predictor = parms
                .get(i)
                .and_then(Objeto::como_dic)
                .and_then(|d| d.get(b"Predictor"))
                .and_then(Objeto::como_entero)
                .unwrap_or(1);
            o = match nombre.0.as_slice() {
                b"FlateDecode" | b"Fl" => {
                    if predictor > 1 {
                        return Err(error!("FlateDecode con predictor {predictor}: llega en la fase 2"));
                    }
                    Box::new(Flate::new(o))
                }
                otro => return Err(error!("filtro /{} sin implementar todavía", String::from_utf8_lossy(otro))),
            };
        }
        Ok(o)
    }

    /// Las páginas, en orden. El índice se construye una vez, sin recursión.
    pub fn paginas(&self) -> Resultado<&[Pagina]> {
        match self.paginas.get_or_init(|| paginas::indexar(self)) {
            Ok(v) => Ok(v),
            Err(e) => Err(e.clone()),
        }
    }

    /// Para tests: `Valor` de un objeto nulo estático.
    pub fn nulo(&self) -> Valor<'static> {
        Valor::Directo(&NULO)
    }
}
