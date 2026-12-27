//! Diccionarios de fuente: qué glifo y qué avance tiene cada código (ISO 32000-1, 9.6 y 9.7).

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use fuentes::{CMap, Codificacion, Contorno, Estilo, Programa, Seg, estandar, unicode_de, unicode_de_glifo};
use raster::{GlifoRaster, Matriz, Punto, Regla, Talleres, Trayecto, cobertura_de, vueltas_de};

static SIG_FUENTE: AtomicU64 = AtomicU64::new(1);
use sintaxis::{Cabecera, Dic, Documento, Objeto, Ref};

use crate::capas::Ocultos;
use crate::color::{Espacio, entero, numeros};
use crate::formas::CacheFormas;
use crate::sombreado::Sombreado;
use crate::textura::Textura;

/// Bytes de un programa de fuente o de un CMap ya decodificados.
const TOPE_PROGRAMA: usize = 128 << 20;
const TOPE_CMAP: usize = 32 << 20;
/// Entradas de `/W` y `/W2` como mucho.
const TOPE_ANCHOS: usize = 1 << 20;

/// Un glifo listo para dibujar, en unidades de texto.
pub struct Glifo {
    pub c: Contorno,
    /// x0, y0, x1, y1 de los puntos de control.
    pub caja: [f64; 4],
    area: OnceLock<f64>,
    vueltas: OnceLock<i8>,
}

impl Glifo {
    /// Las [`vueltas_de`] de su contorno, en unidades de texto, si es simple.
    pub fn vueltas(&self) -> i8 {
        *self.vueltas.get_or_init(|| {
            let [x0, y0, x1, y1] = self.caja;
            let lado = (x1 - x0).max(y1 - y0);
            if !(lado > 0.0 && lado.is_finite()) {
                return 0;
            }
            // Fija la tolerancia de las curvas: una diezmilésima del glifo.
            let s = 256.0 / lado;
            let mut t = Trayecto::new();
            contornear(&mut t, self, &Matriz::new(s, 0.0, 0.0, s, -x0 * s, -y0 * s));
            t.terminar();
            vueltas_de(&t)
        })
    }

    /// Área de lo que pinta (regla no nula), en unidades de texto al cuadrado.
    pub fn area(&self) -> f64 {
        *self.area.get_or_init(|| {
            // La cobertura es exacta: la suma en cualquier rejilla es el área. La rejilla solo fija
            // la tolerancia de las curvas.
            const N: usize = 128;
            let [x0, y0, x1, y1] = self.caja;
            let (w, h) = (x1 - x0, y1 - y0);
            if !(w > 0.0 && h > 0.0) {
                return 0.0;
            }
            let (sx, sy) = (N as f64 / w, N as f64 / h);
            let mut t = Trayecto::new();
            contornear(&mut t, self, &Matriz::new(sx, 0.0, 0.0, sy, -x0 * sx, -y0 * sy));
            t.terminar();
            let v = cobertura_de(&t, N, N, Regla::NoNulo);
            v.iter().map(|&c| c as f64).sum::<f64>() / (sx * sy)
        })
    }
}

/// Añade a un path un glifo colocado con `m`.
pub fn contornear(t: &mut Trayecto, g: &Glifo, m: &Matriz) {
    let p = |x: f64, y: f64| m.aplicar(Punto::new(x, y));
    let mut abierto = false;
    for s in &g.c.segs {
        match *s {
            Seg::Mover([x, y]) => {
                if abierto {
                    t.cerrar();
                }
                t.mover(p(x, y));
                abierto = true;
            }
            Seg::Linea([x, y]) => t.linea(p(x, y)),
            Seg::Curva([a, b, c, d, x, y]) => t.curva(p(a, b), p(c, d), p(x, y)),
        }
    }
    if abierto {
        t.cerrar();
    }
}


/// Un código de una cadena, con lo que hace falta para ponerlo en la página.
pub struct Letra {
    pub dibujo: Dibujo,
    /// Avance en unidades de texto: horizontal, o vertical si la fuente lo es.
    pub avance: f64,
    /// De dónde a dónde va el origen en escritura vertical.
    pub origen: (f64, f64),
    /// Un solo byte con el código 32: le afecta `Tw`.
    pub blanco: bool,
    /// La fuente no viene en el fichero y la que la sustituye no tiene esta letra.
    pub falta: bool,
}

pub enum Dibujo {
    Nada,
    /// Glifo y cuánto se estrecha.
    Glifo(u32, f64),
    /// Procedimiento de una Type 3.
    Proc(u8),
}

struct Simple {
    glifos: Vec<Option<u32>>,
    anchos: Vec<f64>,
    estrecha: Vec<f64>,
}

struct Compuesta {
    cmap: CMap,
    /// Los códigos son Unicode, no CIDs.
    unicode: bool,
    /// Con códigos Unicode y una colección CJK de Adobe: el CID del espacio, al que siguen los del resto del ASCII.
    ascii: Option<u32>,
    a_gid: Option<Vec<u8>>,
    /// Sin programa propio: el glifo se busca por su texto.
    sustituida: bool,
    textos: Option<CMap>,
    /// `/Ordering` de sus CIDs.
    orden: Orden,
    /// Rangos (a, b, ancho), ordenados.
    anchos: Vec<(u32, u32, f64)>,
    dw: f64,
    /// Rangos (a, b, [avance vertical, vx, vy]).
    verticales: Vec<(u32, u32, [f64; 3])>,
    dw2: [f64; 2],
}

/// Qué significan los CIDs de una fuente que no viene incrustada.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Orden {
    /// Glifos de la fuente original.
    Glifos,
    /// `/ToUnicode /Identity-H`: Unicode.
    Unicode,
    /// Colección Adobe-Japan1 (invertible mediante `UniJIS-UTF16-H`).
    Japan1,
    /// Otra colección CJK de Adobe, con el ASCII en los primeros.
    Cjk,
}

pub struct Tipo3 {
    pub procs: Vec<Option<Objeto>>,
    pub matriz: Matriz,
    pub recursos: Option<Arc<Objeto>>,
    anchos: Vec<f64>,
}

enum Clase {
    Simple(Simple),
    Compuesta(Box<Compuesta>),
    Tipo3(Tipo3),
}

/// Marca en el identificador de glifo para distinguir los del programa de respaldo Unicode.
/// Bit 24 cabe en `usize * 4` incluso en wasm32 y queda muy por encima de los 65.535 glifos de sfnt/CFF.
const GLIFO_RESPALDO: u32 = 1 << 24;

pub struct Fuente {
    id: u64,
    clase: Clase,
    programa: Option<Arc<Programa>>,
    /// Sustituta secundaria (p. ej. Liberation Sans para cirílico o latín extendido en fuentes Foxit).
    respaldo: Option<Arc<Programa>>,
    /// Caché directa sin mutex para los primeros 256 glifos.
    rapidos: Box<[OnceLock<Arc<Glifo>>]>,
    glifos: Mutex<HashMap<u32, Arc<Glifo>>>,
}

/// Clave de un glifo ya rasterizado: fuente, gid, parte lineal cuantizada (1/64 px) y fase subpíxel (4×2).
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct ClaveGlifo {
    pub fuente: u64,
    pub gid: u32,
    pub lin: [i32; 4],
    pub sub: u8,
}

/// Caché compartida entre páginas de glifos rasterizados (dos generaciones de 2 MiB c/u para evitar caídas bruscas).
#[derive(Default)]
pub(crate) struct CacheGlifos(Mutex<EstadoGlifos>);

#[derive(Default)]
struct EstadoGlifos {
    actual: HashMap<ClaveGlifo, Option<Arc<GlifoRaster>>>,
    anterior: HashMap<ClaveGlifo, Option<Arc<GlifoRaster>>>,
    bytes: usize,
}

const TOPE_GEN_GLIFOS: usize = 2 << 20;

impl CacheGlifos {
    pub fn obtener(&self, k: &ClaveGlifo) -> Option<Option<Arc<GlifoRaster>>> {
        let g = self.0.lock().ok()?;
        if let Some(v) = g.actual.get(k) {
            return Some(v.clone());
        }
        g.anterior.get(k).cloned()
    }

    pub fn guardar(&self, k: ClaveGlifo, v: Option<Arc<GlifoRaster>>) {
        let Ok(mut g) = self.0.lock() else { return };
        let peso = v.as_ref().map_or(32, |m| m.ancho as usize * m.alto as usize + 160);
        if g.bytes + peso > TOPE_GEN_GLIFOS {
            let mut viejo = std::mem::take(&mut g.actual);
            std::mem::swap(&mut g.anterior, &mut viejo);
            g.bytes = 0;
        }
        if g.actual.insert(k, v).is_none() {
            g.bytes += peso;
        }
    }
}

/// Caracteres Unicode invisibles o espacios de formato que nunca dibujan tinta.
fn es_invisible(u: u32) -> bool {
    u < 0x20
        || matches!(u, 0x00ad | 0x00a0 | 0x200b..=0x200f | 0x202a..=0x202e | 0x2060..=0x206f | 0x3000 | 0xfeff)
}

fn nombre_de(o: Option<&Objeto>, doc: &Documento) -> Option<String> {
    let v = doc.resolver(o?).ok()?;
    Some(String::from_utf8_lossy(v.como_nombre()?.bytes()).into_owned())
}

fn bytes_de(doc: &Documento, o: &Objeto, tope: usize) -> Option<Vec<u8>> {
    match &*doc.resolver(o).ok()? {
        Objeto::Flujo(f) => doc.decodificar_entero(f, tope).ok(),
        _ => None,
    }
}

/// `/Encoding` de una fuente simple: la de base y los nombres de `/Differences`.
fn codificacion(doc: &Documento, d: &Dic) -> (Option<Codificacion>, HashMap<u8, String>) {
    let mut dif = HashMap::new();
    let Some(v) = d.get(b"Encoding").and_then(|o| doc.resolver(o).ok()) else { return (None, dif) };
    if let Some(n) = v.como_nombre() {
        return (Codificacion::de_nombre(n.bytes()), dif);
    }
    let Some(e) = v.como_dic() else { return (None, dif) };
    let base = nombre_de(e.get(b"BaseEncoding"), doc).and_then(|n| Codificacion::de_nombre(n.as_bytes()));
    if let Some(a) = e.get(b"Differences").and_then(|o| doc.resolver(o).ok()) {
        let mut c = 0i64;
        for o in a.como_array().unwrap_or(&[]) {
            match o {
                Objeto::Nombre(n) => {
                    if let Ok(c) = u8::try_from(c) {
                        dif.insert(c, String::from_utf8_lossy(n.bytes()).into_owned());
                    }
                    c = c.saturating_add(1);
                }
                o => c = doc.numero(o).map_or(c, |v| v as i64),
            }
        }
    }
    (base, dif)
}

/// `/Widths` por código, en unidades de glifo; lo que falta, `None`.
fn anchos_simples(doc: &Documento, d: &Dic) -> Vec<Option<f64>> {
    let mut v = vec![None; 256];
    let ini = entero(doc, d, b"FirstChar").unwrap_or(0);
    if let Some(a) = d.get(b"Widths").and_then(|o| doc.resolver(o).ok()) {
        for (i, o) in a.como_array().unwrap_or(&[]).iter().take(256).enumerate() {
            if let Some(s) = ini.checked_add(i as i64).and_then(|k| usize::try_from(k).ok()).and_then(|k| v.get_mut(k)) {
                *s = doc.numero(o).filter(|v| v.is_finite());
            }
        }
    }
    v
}

fn buscar<T: Copy>(v: &[(u32, u32, T)], c: u32) -> Option<T> {
    let i = v.partition_point(|r| r.0 <= c);
    v.get(i.checked_sub(1)?).filter(|r| c <= r.1).map(|r| r.2)
}

/// Un array `/W` (K = 1) o `/W2` (K = 3).
fn rangos<const K: usize>(doc: &Documento, o: Option<&Objeto>) -> Vec<(u32, u32, [f64; K])> {
    let mut sal = Vec::new();
    let Some(v) = o.and_then(|o| doc.resolver(o).ok()) else { return sal };
    let a = v.como_array().unwrap_or(&[]);
    let cid = |o: &Objeto| doc.numero(o).filter(|v| (0.0..=4e9).contains(v)).map(|v| v as u32);
    let mut i = 0;
    while i + 1 < a.len() && sal.len() < TOPE_ANCHOS {
        let Some(c) = cid(&a[i]) else { break };
        let Ok(s) = doc.resolver(&a[i + 1]) else { break };
        if s.como_array().is_some() {
            for (k, w) in numeros(doc, Some(&a[i + 1])).as_chunks::<K>().0.iter().enumerate() {
                let c = c.saturating_add(k as u32);
                sal.push((c, c, std::array::from_fn(|j| w[j])));
            }
            i += 2;
        } else {
            let (Some(b), Some(w)) = (cid(&a[i + 1]), a.get(i + 2..i + 2 + K)) else { break };
            sal.push((c, b, std::array::from_fn(|j| doc.numero(&w[j]).unwrap_or(0.0))));
            i += 2 + K;
        }
    }
    sal.sort_by_key(|r| r.0);
    sal
}

/// El programa incrustado, si lo hay y se puede leer.
fn incrustado(doc: &Documento, descriptor: Option<&Dic>) -> Option<Programa> {
    let d = descriptor?;
    [&b"FontFile3"[..], b"FontFile2", b"FontFile"]
        .iter()
        .find_map(|k| Programa::abrir(bytes_de(doc, d.get(k)?, TOPE_PROGRAMA)?))
}

fn estilo(doc: &Documento, d: Option<&Dic>) -> Estilo {
    let b = d.and_then(|d| entero(doc, d, b"Flags")).unwrap_or(0);
    let peso = d.and_then(|d| doc.numero(d.get(b"FontWeight")?));
    let tallo = d.and_then(|d| doc.numero(d.get(b"StemV")?)).unwrap_or(0.0);
    Estilo {
        fija: b & 1 != 0,
        serifa: b & 2 != 0,
        cursiva: b & 64 != 0,
        negrita: b & (1 << 18) != 0 || peso.map_or(tallo >= 140.0, |p| p >= 600.0),
    }
}

/// Sustituta secundaria con cobertura Unicode amplia (cirílico, griego, latín extendido) del mismo peso/inclinación.
fn respaldo_unicode(nombre: &str, est: Estilo, primario: &Arc<Programa>) -> Option<Arc<Programa>> {
    let n = nombre.to_ascii_lowercase();
    if n.contains("dingbats") || n.starts_with("symbol") {
        return None;
    }
    let hay = |v: &[&str]| v.iter().any(|s| n.contains(s));
    let e = Estilo {
        fija: false,
        serifa: false,
        negrita: est.negrita || hay(&["bold", "black", "heavy", "demi"]),
        cursiva: est.cursiva || hay(&["italic", "oblique"]),
    };
    let (p, _) = estandar("Helvetica", e)?;
    (!Arc::ptr_eq(&p, primario)).then_some(p)
}

impl Fuente {
    pub fn cargar(doc: &Documento, o: &Objeto) -> Option<Fuente> {
        let v = doc.resolver(o).ok()?;
        let d = v.como_dic()?;
        let (clase, programa, respaldo) = match nombre_de(d.get(b"Subtype"), doc)?.as_str() {
            "Type0" => {
                let (c, p, r) = compuesta(doc, d)?;
                (Clase::Compuesta(Box::new(c)), p, r)
            }
            "Type3" => (Clase::Tipo3(tipo3(doc, d)?), None, None),
            _ => {
                let (s, p, r) = simple(doc, d)?;
                (Clase::Simple(s), Some(p), r)
            }
        };
        let rapidos = (0..256).map(|_| OnceLock::new()).collect::<Vec<_>>().into_boxed_slice();
        let id = SIG_FUENTE.fetch_add(1, Ordering::Relaxed);
        Some(Fuente { id, clase, programa, respaldo, rapidos, glifos: Mutex::default() })
    }

    #[inline]
    fn programa_y_gid(&self, g: u32) -> Option<(&Arc<Programa>, u32)> {
        if g & GLIFO_RESPALDO != 0 {
            Some((self.respaldo.as_ref()?, g & !GLIFO_RESPALDO))
        } else {
            Some((self.programa.as_ref()?, g))
        }
    }

    #[inline]
    pub fn id(&self) -> u64 {
        self.id
    }

    pub fn vertical(&self) -> bool {
        matches!(&self.clase, Clase::Compuesta(c) if c.cmap.vertical)
    }

    pub fn tipo3(&self) -> Option<&Tipo3> {
        match &self.clase {
            Clase::Tipo3(t) => Some(t),
            _ => None,
        }
    }

    /// Accede al glifo sin cerrojo ni copia de la referencia para los primeros 256; el resto va al mapa.
    #[inline]
    pub fn con_glifo<R>(&self, g: u32, f: impl FnOnce(&Arc<Glifo>) -> R) -> Option<R> {
        if g < 256 {
            let p = self.programa.as_ref()?;
            let celda = &self.rapidos[g as usize];
            let gl = celda.get_or_init(|| {
                let c = p.contorno(g);
                let caja = c.caja().unwrap_or([0.0; 4]);
                Arc::new(Glifo { c, caja, area: OnceLock::new(), vueltas: OnceLock::new() })
            });
            return Some(f(gl));
        }
        let gl = self.glifo(g)?;
        Some(f(&gl))
    }

    pub fn glifo(&self, g: u32) -> Option<Arc<Glifo>> {
        let (p, gid) = self.programa_y_gid(g)?;
        let mut m = self.glifos.lock().ok()?;
        let gl = m.entry(g).or_insert_with(|| {
            let c = p.contorno(gid);
            let caja = c.caja().unwrap_or([0.0; 4]);
            Arc::new(Glifo { c, caja, area: OnceLock::new(), vueltas: OnceLock::new() })
        });
        Some(gl.clone())
    }

    /// La siguiente letra de una cadena y los bytes que ocupa (al menos uno).
    #[inline]
    pub fn letra(&self, s: &[u8]) -> (Letra, usize) {
        let b = s[0];
        let i = b as usize;
        let una = |dibujo, avance| (Letra { dibujo, avance, origen: (0.0, 0.0), blanco: b == 32, falta: false }, 1);
        match &self.clase {
            Clase::Simple(f) => {
                una(f.glifos[i].map_or(Dibujo::Nada, |g| Dibujo::Glifo(g, f.estrecha[i])), f.anchos[i])
            }
            Clase::Tipo3(f) => una(if f.procs[i].is_some() { Dibujo::Proc(b) } else { Dibujo::Nada }, f.anchos[i]),
            Clase::Compuesta(f) => {
                let (codigo, n) = f.cmap.siguiente(s);
                let cid = f.cmap.cid(codigo, n);
                let ancho = f.ancho(codigo, cid) / 1000.0;
                let g = self.programa.as_ref().and_then(|p| f.glifo(p, self.respaldo.as_deref(), codigo, cid, n));
                // Una sustituta más ancha que la original se estrecha (nunca llama a `avance` en fuentes incrustadas).
                let estrecha = |g| {
                    if !f.sustituida || ancho <= 0.0 {
                        return 1.0;
                    }
                    match self.programa_y_gid(g).and_then(|(p, gid)| p.avance(gid)) {
                        Some(a) if a > ancho => ancho / a,
                        _ => 1.0,
                    }
                };
                let falta = f.sustituida && g.is_none() && cid > 1 && !f.unicode_invisible(codigo, cid, n);
                let mut l = Letra {
                    dibujo: g.map_or(Dibujo::Nada, |g| Dibujo::Glifo(g, estrecha(g))),
                    avance: ancho,
                    origen: (0.0, 0.0),
                    blanco: n == 1 && b == 32,
                    falta,
                };
                if f.cmap.vertical {
                    let [w, x, y] = buscar(&f.verticales, cid).unwrap_or([f.dw2[1], ancho * 500.0, f.dw2[0]]);
                    l.avance = w / 1000.0;
                    l.origen = (x / 1000.0, y / 1000.0);
                }
                (l, n.max(1))
            }
        }
    }
}

impl Compuesta {
    /// `/W` va por CID. Sin tabla de conversión solo se sabe el CID del ASCII; los demás son de anchura completa.
    fn ancho(&self, codigo: u32, cid: u32) -> f64 {
        let cid = match self.ascii {
            None => Some(cid),
            Some(espacio) => (0x20..=0x7e).contains(&codigo).then(|| codigo - 0x20 + espacio),
        };
        cid.and_then(|c| buscar(&self.anchos, c)).unwrap_or(self.dw)
    }

    fn unicode_invisible(&self, codigo: u32, cid: u32, bytes: usize) -> bool {
        let u = match self.textos.as_ref().and_then(|t| t.texto(codigo)) {
            Some(t) => t.chars().next().map(|c| c as u32),
            None => self.cmap.unicode_predefinido(codigo, bytes).or_else(|| {
                if self.unicode || self.orden == Orden::Unicode {
                    Some(codigo)
                } else if self.orden == Orden::Japan1 {
                    CMap::unijis_a_unicode(cid)
                } else {
                    Some(cid)
                }
            }),
        };
        u.is_some_and(es_invisible)
    }

    fn glifo(&self, p: &Programa, respaldo: Option<&Programa>, codigo: u32, cid: u32, bytes: usize) -> Option<u32> {
        if self.sustituida || (self.unicode && !self.cmap.tiene_tabla_cid()) {
            let u = match self.textos.as_ref().and_then(|t| t.texto(codigo)) {
                Some(t) => t.chars().next()? as u32,
                None if let Some(u) = self.cmap.unicode_predefinido(codigo, bytes) => u,
                None if self.unicode && codigo > 0xffff => {
                    let par = [(codigo >> 16) as u16, codigo as u16];
                    char::decode_utf16(par).next()?.ok()? as u32
                }
                None if self.unicode || self.orden == Orden::Unicode => codigo,
                None => match (self.orden, cid) {
                    (Orden::Japan1 | Orden::Cjk, 1..=95) => cid + 31,
                    (Orden::Japan1 | Orden::Cjk, 231..=325) => cid - 199, // las de media anchura de Japan1
                    (Orden::Japan1, _) => CMap::unijis_a_unicode(cid)?,
                    (Orden::Cjk, _) => return None,
                    _ => unicode_de_glifo(cid)?,
                },
            };
            return p.por_unicode(u).or_else(|| respaldo?.por_unicode(u).map(|g| g | GLIFO_RESPALDO));
        }
        if let Some(m) = &self.a_gid {
            let i = (cid as usize).checked_mul(2)?;
            return Some((*m.get(i)? as u32) << 8 | *m.get(i + 1)? as u32);
        }
        p.por_cid(cid)
    }
}

fn simple(doc: &Documento, d: &Dic) -> Option<(Simple, Arc<Programa>, Option<Arc<Programa>>)> {
    let nombre = nombre_de(d.get(b"BaseFont"), doc).unwrap_or_default();
    let fd = d.get(b"FontDescriptor").and_then(|o| doc.resolver(o).ok());
    let fd = fd.as_ref().and_then(|v| v.como_dic());
    let (base, dif) = codificacion(doc, d);
    let propio = incrustado(doc, fd).map(Arc::new);
    let sustituida = propio.is_none();
    let est = estilo(doc, fd);
    let (p, propia) = match propio {
        Some(p) => (p, None),
        None => estandar(&nombre, est)?,
    };
    let respaldo = if sustituida && propia.is_none() { respaldo_unicode(&nombre, est, &p) } else { None };
    let simbolica = fd.and_then(|d| entero(doc, d, b"Flags")).is_some_and(|b| b & 4 != 0 && b & 32 == 0);
    // Sin `/Encoding`, vale la de dentro del programa; una sustituta usa la estándar.
    let base = if sustituida { propia.or(base).or(Some(Codificacion::Estandar)) } else { base };
    let declarados = anchos_simples(doc, d);
    let falta = fd.and_then(|d| doc.numero(d.get(b"MissingWidth")?)).unwrap_or(0.0);
    let hay = declarados.iter().any(Option::is_some);
    let mut s = Simple { glifos: vec![None; 256], anchos: vec![0.0; 256], estrecha: vec![1.0; 256] };
    // Muchos subconjuntos carecen de glifos para códigos sin usar. Solo descomprimir
    // el mapa si falla la búsqueda de un código que la fuente declara.
    let textos_simple =
        std::cell::LazyCell::new(|| d.get(b"ToUnicode").and_then(|o| bytes_de(doc, o, TOPE_CMAP)).map(|b| CMap::leer(&b, None)));
    for c in 0..=255u8 {
        let i = c as usize;
        let n = dif.get(&c).map(String::as_str).or_else(|| base.and_then(|b| b.nombre(c)));
        let por_nombre = |n: &str| {
            let u = unicode_de(n).and_then(|s| s.chars().next()).map(|c| c as u32);
            p.por_nombre(n)
                .or_else(|| p.por_unicode(u?))
                .or_else(|| respaldo.as_ref()?.por_unicode(u?).map(|g| g | GLIFO_RESPALDO))
        };
        let g = if p.es_truetype() && !sustituida {
            let n = n.or_else(|| if simbolica { None } else { Codificacion::Estandar.nombre(c) });
            p.truetype_simple(c, n, simbolica).or_else(|| {
                if hay && declarados[i].is_none() {
                    return None;
                }
                let texto = textos_simple.as_ref()?.texto(c as u32)?;
                // Una ligadura no se puede sustituir por su primera letra.
                p.por_unicode(texto.parse::<char>().ok()? as u32)
            })
        } else {
            match n {
                Some(n) => por_nombre(n).or_else(|| if dif.contains_key(&c) { None } else { p.por_codigo(c) }),
                None => p.por_codigo(c),
            }
        };
        s.glifos[i] = g.or_else(|| {
            if sustituida || declarados[i].is_none() {
                return None;
            }
            // En TrueType sin nombres `post`, el glifo 0 es `.notdef` (y en algunos subconjuntos simbólicos un glifo real).
            p.por_nombre(".notdef")
                .or_else(|| (p.es_truetype() && p.glifos() > 0 && n != Some("space")).then_some(0))
        });
        // Solo pedimos `p.avance` si de verdad hace falta (evita ejecutar 256 charstrings en Type1/CFF incrustadas).
        let necesita_propio = (declarados[i].is_none() && !hay) || (sustituida && declarados[i].is_some_and(|w| w > 0.0));
        let propio = if necesita_propio {
            s.glifos[i].and_then(|g| {
                if g & GLIFO_RESPALDO != 0 {
                    respaldo.as_ref()?.avance(g & !GLIFO_RESPALDO)
                } else {
                    p.avance(g)
                }
            })
        } else {
            None
        };
        s.anchos[i] = match declarados[i] {
            Some(w) => w / 1000.0,
            None if hay => falta / 1000.0,
            None => propio.unwrap_or(falta / 1000.0),
        };
        // Una sustituta más ancha que la original se estrecha para que las letras no se monten.
        if sustituida && let (Some(a), Some(w)) = (propio, declarados[i]) && w > 0.0 && a > w / 1000.0 {
            s.estrecha[i] = w / 1000.0 / a;
        }
    }
    Some((s, p, respaldo))
}

type CompuestaConProgramas = (Compuesta, Option<Arc<Programa>>, Option<Arc<Programa>>);

fn compuesta(doc: &Documento, d: &Dic) -> Option<CompuestaConProgramas> {
    let hijos = doc.resolver(d.get(b"DescendantFonts")?).ok()?;
    let hijo = match hijos.como_array() {
        Some(a) => doc.resolver(a.first()?).ok()?,
        None => doc.resolver(d.get(b"DescendantFonts")?).ok()?,
    };
    let h = hijo.como_dic()?;
    let fd = h.get(b"FontDescriptor").and_then(|o| doc.resolver(o).ok());
    let fd = fd.as_ref().and_then(|v| v.como_dic());
    let (cmap, unicode) = leer_cmap(doc, d.get(b"Encoding"), 0).unwrap_or_else(|| (CMap::identidad(false), false));
    let propio = incrustado(doc, fd).map(Arc::new);
    let sustituida = propio.is_none();
    // `/ToUnicode` solo se consulta en fuentes sustituidas o con CMap Unicode (ahorra el parseo en el 95 % de Type0 incrustadas).
    let textos = if sustituida || unicode {
        d.get(b"ToUnicode").and_then(|o| bytes_de(doc, o, TOPE_CMAP)).map(|b| CMap::leer(&b, None))
    } else {
        None
    };
    let nombre = nombre_de(h.get(b"BaseFont"), doc).unwrap_or_default();
    let est = estilo(doc, fd);
    let info = h.get(b"CIDSystemInfo").and_then(|o| doc.resolver(o).ok());
    let orden = info.as_ref().and_then(|v| v.como_dic()).and_then(|d| doc.resolver(d.get(b"Ordering")?).ok());
    let japan1 = matches!(orden.as_deref(), Some(Objeto::Cadena(s)) if s.as_slice() == b"Japan1");
    let cjk =
        japan1 || matches!(orden.as_deref(), Some(Objeto::Cadena(s)) if [&b"GB1"[..], b"CNS1", b"Korea1", b"KR"].contains(&s.as_slice()));
    let cjk_unicode = japan1 || (cjk && (unicode || textos.is_some() || cmap.tiene_unicode()));
    let p = propio.or_else(|| {
        if cjk_unicode && let Some(p) = fuentes::japonesa() {
            return Some(p);
        }
        estandar(&nombre, est).map(|e| e.0)
    });
    let respaldo = if sustituida {
        p.as_ref().and_then(|primario| respaldo_unicode(&nombre, est, primario))
    } else {
        None
    };
    let directo = nombre_de(d.get(b"ToUnicode"), doc).is_some_and(|n| n.starts_with("Identity"));
    let dw2 = numeros(doc, h.get(b"DW2"));
    // Los CMap «HW» de Japan1 llevan el ASCII a las letras de media anchura.
    let media = nombre_de(d.get(b"Encoding"), doc).is_some_and(|n| n.contains("-HW-"));
    let c = Compuesta {
        ascii: (unicode && cjk && !cmap.tiene_tabla_cid()).then_some(if media { 231 } else { 1 }),
        cmap,
        unicode,
        a_gid: h.get(b"CIDToGIDMap").and_then(|o| bytes_de(doc, o, 1 << 17)),
        sustituida,
        textos,
        orden: if directo {
            Orden::Unicode
        } else if japan1 {
            Orden::Japan1
        } else if cjk {
            Orden::Cjk
        } else {
            Orden::Glifos
        },
        anchos: rangos::<1>(doc, h.get(b"W")).into_iter().map(|(a, b, [w])| (a, b, w)).collect(),
        dw: h.get(b"DW").and_then(|o| doc.numero(o)).unwrap_or(1000.0),
        verticales: rangos::<3>(doc, h.get(b"W2")),
        dw2: dw2.try_into().unwrap_or([880.0, -1000.0]),
    };
    Some((c, p, respaldo))
}

/// El `/Encoding` de una Type 0: predefinido o incrustado.
fn leer_cmap(doc: &Documento, o: Option<&Objeto>, nivel: usize) -> Option<(CMap, bool)> {
    let v = doc.resolver(o?).ok()?;
    if let Some(n) = v.como_nombre() {
        return CMap::predefinido(&String::from_utf8_lossy(n.bytes()));
    }
    let Objeto::Flujo(f) = &*v else { return None };
    let base = if nivel < 8 { leer_cmap(doc, f.dic.get(b"UseCMap"), nivel + 1) } else { None };
    let (base, unicode) = base.map_or((None, false), |(m, u)| (Some(m), u));
    let mut m = CMap::leer(&doc.decodificar_entero(f, TOPE_CMAP).ok()?, base);
    if let Some(w) = entero(doc, &f.dic, b"WMode") {
        m.vertical = w == 1;
    }
    Some((m, unicode))
}

fn tipo3(doc: &Documento, d: &Dic) -> Option<Tipo3> {
    let procs = doc.resolver(d.get(b"CharProcs")?).ok()?;
    let procs = procs.como_dic()?;
    let (base, dif) = codificacion(doc, d);
    let m = match numeros(doc, d.get(b"FontMatrix"))[..] {
        [a, b, c, d, e, f] => Matriz::new(a, b, c, d, e, f),
        _ => Matriz::escala(0.001),
    };
    let n = |c: u8| dif.get(&c).map(String::as_str).or_else(|| base.and_then(|b| b.nombre(c)));
    Some(Tipo3 {
        procs: (0..=255).map(|c| procs.get(n(c)?.as_bytes()).cloned()).collect(),
        matriz: m,
        recursos: match d.get(b"Resources") {
            Some(o) => Some(doc.resolver(o).ok()?.compartido()),
            None => None,
        },
        // Los anchos van en el espacio del glifo.
        anchos: anchos_simples(doc, d).into_iter().map(|w| w.unwrap_or(0.0) * m.a).collect(),
    })
}

/// Clave de una imagen decodificada: objeto, si es máscara (y si va al revés), reducción DCT/JPX y submuestreo.
pub(crate) type ClaveImagen = (Ref, Option<bool>, u32, usize, usize);

/// Topes de la caché de recursos inmutables del documento compartida entre páginas.
const TOPE_ESPACIOS_DOC: usize = 256;
const TOPE_SOMBREADOS_DOC: usize = 256;
const TOPE_JPEG_DOC: usize = 1024;
const TOPE_CONTENIDOS_DOC: usize = 256;
const TOPE_BYTES_CONTENIDOS_DOC: usize = 8 << 20;
const TOPE_VISTAS_IMG_DOC: usize = 1024;
/// Imágenes decodificadas entre páginas: dos generaciones de 32 MiB (máx. 64 MiB en total).
const TOPE_GEN_IMAGENES_DOC: usize = 32 << 20;
const TOPE_ENTRADAS_GEN_IMAGENES: usize = 256;
const TOPE_UNA_IMAGEN_DOC: usize = 16 << 20;

#[derive(Default)]
struct EstadoContenidos {
    v: HashMap<Ref, Arc<Vec<u8>>>,
    bytes: usize,
}

#[derive(Default)]
struct EstadoImagenes {
    actual: HashMap<ClaveImagen, Arc<Textura>>,
    anterior: HashMap<ClaveImagen, Arc<Textura>>,
    bytes: usize,
}

/// Recursos inmutables del documento que se reaprovechan al pasar de página (espacios, sombreados,
/// cabeceras JPEG/JPX, contenidos cortos de formularios, imágenes repetidas y `/OCProperties`).
#[derive(Default)]
pub(crate) struct CacheDoc {
    ocultos: OnceLock<Arc<Ocultos>>,
    espacios: Mutex<HashMap<Ref, Option<Arc<Espacio>>>>,
    sombreados: Mutex<HashMap<Ref, Option<Arc<Sombreado>>>>,
    jpeg: Mutex<HashMap<Ref, Option<Cabecera>>>,
    contenidos: Mutex<EstadoContenidos>,
    vistas_img: Mutex<HashSet<Ref>>,
    imagenes: Mutex<EstadoImagenes>,
}

impl CacheDoc {
    /// Carga `/OCProperties` una sola vez por documento (solo para la vista por defecto, sin apagadas a medida).
    pub fn ocultos(&self, doc: &Documento) -> Arc<Ocultos> {
        self.ocultos.get_or_init(|| Arc::new(Ocultos::cargar(doc))).clone()
    }

    pub fn espacio(&self, r: Ref) -> Option<Option<Arc<Espacio>>> {
        self.espacios.lock().ok()?.get(&r).cloned()
    }

    pub fn guardar_espacio(&self, r: Ref, e: Option<Arc<Espacio>>) {
        let Ok(mut m) = self.espacios.lock() else { return };
        if m.len() < TOPE_ESPACIOS_DOC {
            m.insert(r, e);
        }
    }

    pub fn sombreado(&self, r: Ref) -> Option<Option<Arc<Sombreado>>> {
        self.sombreados.lock().ok()?.get(&r).cloned()
    }

    pub fn guardar_sombreado(&self, r: Ref, s: Option<Arc<Sombreado>>) {
        let Ok(mut m) = self.sombreados.lock() else { return };
        if m.len() < TOPE_SOMBREADOS_DOC {
            m.insert(r, s);
        }
    }

    pub fn jpeg(&self, r: Ref) -> Option<Option<Cabecera>> {
        self.jpeg.lock().ok()?.get(&r).copied()
    }

    pub fn guardar_jpeg(&self, r: Ref, c: Option<Cabecera>) {
        let Ok(mut m) = self.jpeg.lock() else { return };
        if m.len() < TOPE_JPEG_DOC {
            m.insert(r, c);
        }
    }

    pub fn contenido(&self, r: Ref) -> Option<Arc<Vec<u8>>> {
        self.contenidos.lock().ok()?.v.get(&r).cloned()
    }

    pub fn guardar_contenido(&self, r: Ref, datos: Arc<Vec<u8>>) {
        let peso = datos.len() + 64;
        let Ok(mut c) = self.contenidos.lock() else { return };
        if c.v.len() < TOPE_CONTENIDOS_DOC && c.bytes + peso <= TOPE_BYTES_CONTENIDOS_DOC && c.v.insert(r, datos).is_none() {
            c.bytes += peso;
        }
    }

    /// Devuelve `true` si la imagen `r` ya se había visto en otra página del documento.
    pub fn registrar_imagen_vista(&self, r: Ref) -> bool {
        let Ok(mut v) = self.vistas_img.lock() else { return false };
        if v.contains(&r) {
            return true;
        }
        if v.len() < TOPE_VISTAS_IMG_DOC {
            v.insert(r);
        }
        false
    }

    pub fn imagen(&self, k: ClaveImagen) -> Option<Arc<Textura>> {
        let mut g = self.imagenes.lock().ok()?;
        if let Some(t) = g.actual.get(&k) {
            return Some(t.clone());
        }
        let t = g.anterior.get(&k)?.clone();
        // Promover a la generación actual si cabe, para que imágenes repetidas en el documento no caduquen.
        let peso = t.bytes() + 64;
        if peso <= TOPE_UNA_IMAGEN_DOC
            && g.bytes + peso <= TOPE_GEN_IMAGENES_DOC
            && g.actual.len() < TOPE_ENTRADAS_GEN_IMAGENES
        {
            g.actual.insert(k, t.clone());
            g.bytes += peso;
        }
        Some(t)
    }

    pub fn guardar_imagen(&self, k: ClaveImagen, t: Arc<Textura>) {
        let peso = t.bytes() + 64;
        if peso > TOPE_UNA_IMAGEN_DOC {
            return;
        }
        let mut descartadas = None;
        if let Ok(mut g) = self.imagenes.lock() {
            if g.actual.contains_key(&k) {
                return;
            }
            if g.bytes + peso > TOPE_GEN_IMAGENES_DOC || g.actual.len() >= TOPE_ENTRADAS_GEN_IMAGENES {
                let mut viejo = std::mem::take(&mut g.actual);
                std::mem::swap(&mut g.anterior, &mut viejo);
                descartadas = Some(viejo);
                g.bytes = 0;
            }
            g.actual.insert(k, t);
            g.bytes += peso;
        }
        drop(descartadas);
    }
}

/// Lo que se conserva de una página a otra: las fuentes ya cargadas, que casi siempre son las mismas en todas,
/// los formularios y los recursos inmutables del documento que se repiten. Y la memoria de trabajo de los hilos:
/// estrenarla en cada página cuesta más que pintar una sencilla.
#[derive(Default)]
pub struct CacheFuentes {
    fuentes: Mutex<HashMap<Ref, Option<Arc<Fuente>>>>,
    pub(crate) formas: CacheFormas,
    pub(crate) talleres: Arc<Talleres>,
    pub(crate) glifos: CacheGlifos,
    pub(crate) doc: CacheDoc,
}

/// Fuentes que se guardan de una página a otra.
const TOPE_FUENTES: usize = 48;

impl CacheFuentes {
    /// Devuelve los bytes de una página que ya no hace falta: la siguiente que se dibuje usará su memoria.
    pub fn reciclar(&self, v: Vec<u8>) {
        self.talleres.reciclar(v);
    }

    /// Al empezar una página: si ya son muchas, se olvidan todas.
    pub fn aligerar(&self) {
        if let Ok(mut c) = self.fuentes.lock()
            && c.len() > TOPE_FUENTES
        {
            c.clear();
        }
    }

    pub fn abrir(&self, doc: &Documento, o: &Objeto) -> Option<Arc<Fuente>> {
        let Some(r) = o.como_ref() else {
            return Fuente::cargar(doc, o).map(Arc::new);
        };
        if let Some(f) = self.fuentes.lock().ok()?.get(&r) {
            return f.clone();
        }
        let f = Fuente::cargar(doc, o).map(Arc::new);
        self.fuentes.lock().ok()?.insert(r, f.clone());
        f
    }
}

#[cfg(test)]
mod pruebas {
    use super::*;

    #[test]
    fn japan1_respeta_el_mapa_explicito_y_el_programa_incrustado() {
        let p = fuentes::japonesa().expect("sustituta japonesa");
        let mut f = Compuesta {
            cmap: CMap::identidad(false),
            unicode: false,
            ascii: None,
            a_gid: None,
            sustituida: true,
            textos: None,
            orden: Orden::Japan1,
            anchos: vec![],
            dw: 1000.0,
            verticales: vec![],
            dw2: [880.0, -1000.0],
        };
        let buscar = |f: &Compuesta| f.glifo(&p, None, 843, 843, 2);
        assert_eq!(buscar(&f), p.por_unicode('あ' as u32));
        f.orden = Orden::Cjk;
        assert_eq!(buscar(&f), None);
        f.orden = Orden::Japan1;
        f.textos = Some(CMap::leer(b"1 beginbfchar <034b> <3044> endbfchar", None));
        assert_eq!(buscar(&f), p.por_unicode('い' as u32));
        f.sustituida = false;
        assert_eq!(buscar(&f), Some(843));
    }
}
