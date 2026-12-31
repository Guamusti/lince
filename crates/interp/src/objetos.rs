//! Lo que se pinta con recursos: formularios, grupos, máscaras suaves, imágenes, sombreados y patrones.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, OnceLock};

use filtros::{Origen, Propio};
use funciones::Funcion;
use raster::{
    Caja, Capa, Celda, Extra, Grupo, Mascara, Matriz, Mezcla, Op, Pintor, Punto, Regla, RellenoPatron, Reparto, Tinta,
    Trayecto, lum,
};
use sintaxis::{Cabecera, Dic, Documento, Flujo, Nombre, Objeto, Ref, Resultado};

use crate::color::{Defectos, Espacio, booleano, cargar_funcion, entero, numeros};
use crate::contenido::{Guardados, Interprete};
use crate::estado::Estado;
use crate::fuente::ClaveImagen;
use crate::grabar::Destino;
use crate::imagen::{self, Eje, Imagen};
use crate::sombreado::{Clase, Sombreado};
use crate::textura::{Calada, Colocada, Texeles, Textura};

/// Formularios, patrones y máscaras unos dentro de otros.
const TOPE_NIVEL: usize = 1024;
/// Formularios que se ejecutan por página, como mucho.
const TOPE_FORMS: usize = 4_000_000;
/// Formularios anidados a profundidad >= 4 (corta explosiones exponenciales como 10^15 o 4^12).
const TOPE_FORMS_PROFUNDOS: usize = 100_000;
/// Puntos generados dentro de formularios a profundidad >= 4 antes de cortar explosiones de geometría.
const TOPE_PUNTOS_PROFUNDOS: usize = 2_000_000;
/// Un grupo aislado que se ve a menos de estos píxeles se dibuja desde una textura…
const LADO_TEXTURA: f64 = 256.0;
/// Lo mismo dentro de un grupo que se compone en píxeles más finos.
const LADO_TEXTURA_FINA: f64 = 4096.0;
/// …si ya se ha usado estas veces antes (en la segunda aparición ya se guarda).
const USOS_TEXTURA: u32 = 1;
/// Bytes de texturas de grupos que se guardan como mucho.
const TOPE_TEXTURAS: usize = 128 << 20;
/// Imágenes con menos píxeles que esto se guardan decodificadas.
const IMAGEN_CHICA: usize = 4 << 20;
/// Bytes de imágenes decodificadas que se guardan.
const TOPE_IMAGENES: usize = 256 << 20;
/// Lado con el que se graba una celda que se ve muy pequeña: el del cálculo de su color medio.
const LADO_CELDA: f64 = 240.0;

type Marco = (usize, usize, usize, usize);
type MallaCache = (usize, Matriz, Marco, usize, Arc<dyn Pintor>);
type MapaRecursos = HashMap<(usize, &'static [u8]), (Arc<Objeto>, HashMap<Vec<u8>, Objeto>)>;

/// Lo ya cargado de los recursos, por objeto.
#[derive(Default)]
pub struct Cache {
    pub(crate) contenidos: Guardados,
    espacios: HashMap<Ref, Option<Arc<Espacio>>>,
    sombreados: HashMap<Ref, Option<Arc<Sombreado>>>,
    patrones: HashMap<Ref, Option<Arc<Patron>>>,
    /// Últimas mallas dibujadas: con qué matriz, marco y finura.
    mallas: Vec<MallaCache>,
    imagenes: HashMap<ClaveImagen, Arc<Textura>>,
    vistas_img: HashSet<Ref>,
    peso_imagenes: usize,
    /// Lo que dicen de sí mismos los JPEG.
    jpeg: HashMap<Ref, Option<Cabecera>>,
    /// Texturas de grupos repetidos: con qué estado se dibujaron y a qué resolución (nw, nh).
    texturas: HashMap<Ref, (Estado, u32, u32, Arc<Textura>)>,
    peso_texturas: usize,
    usos: HashMap<Ref, u32>,
    /// Si dentro de un formulario hay modos de fusión que verían el fondo.
    pub funden: HashMap<Ref, bool>,
    /// Si sus recursos tienen modos de fusión.
    con_fusion: HashMap<Ref, bool>,
    celdas: HashMap<ClaveCelda, Option<Arc<Celda>>>,
    forms: usize,
    forms_profundos: usize,
    /// Índice O(1) para subdiccionarios grandes (>= 64 claves) dentro de `/Resources`.
    rec_mapas: RefCell<MapaRecursos>,
    /// `/Resources` ya resueltos por `Ref` de formulario (evita clonar diccionarios enormes en cada `Do`).
    pub(crate) form_rec: HashMap<Ref, Option<Arc<Objeto>>>,
    /// Caché de visibilidad de propiedades `/OC` por nombre para los `/Resources` vigentes.
    pub(crate) oc_rec: Option<Arc<Objeto>>,
    pub(crate) oc_props: HashMap<Nombre, bool>,
    /// Espacios por defecto (`/DefaultGray`, `/DefaultRGB`, `/DefaultCMYK`) de los `/Resources` vigentes.
    def_rec: Option<Arc<Objeto>>,
    defectos: Defectos,
}

/// Patrón, escala (potencia de dos) y color si no lleva el suyo.
type ClaveCelda = (Ref, i32, [u32; 3]);

pub enum Patron {
    Sombreado(Arc<Sombreado>, Matriz),
    Mosaico(Mosaico),
}

pub struct Mosaico {
    flujo: Flujo,
    clave: Ref,
    matriz: Matriz,
    caja: Caja,
    paso: (f64, f64),
    /// Con su propio color (PaintType 1).
    color: bool,
}

/// Un patrón puesto como color vigente.
pub struct Uso {
    pub patron: Arc<Patron>,
    /// Del espacio del patrón a píxeles.
    pub m: Matriz,
    /// Color de los mosaicos sin color propio.
    pub rgb: [f32; 3],
    pintor: OnceLock<Option<Arc<dyn Pintor>>>,
}

/// Máscara suave de un ExtGState. Se dibuja cuando hace falta y solo lo que se ve.
pub struct MascaraSuave {
    grupo: Flujo,
    clave: Option<Ref>,
    luminosidad: bool,
    /// Luminosidad del fondo (`/BC`).
    fondo: f32,
    fondo_rgb: [f32; 3],
    tr: Option<Funcion>,
    ctm: Matriz,
    hecha: Mutex<Option<(Marco, Arc<Mascara>)>>,
}

pub fn matriz(doc: &Documento, d: &Dic) -> Matriz {
    match numeros(doc, d.get(b"Matrix"))[..] {
        [a, b, c, d, e, f] => Matriz::new(a, b, c, d, e, f),
        _ => Matriz::IDENTIDAD,
    }
}

pub fn caja(doc: &Documento, d: &Dic) -> Option<Caja> {
    match numeros(doc, d.get(b"BBox"))[..] {
        [a, b, c, d] => Some(Caja::new(a.min(c), b.min(d), a.max(c), b.max(d))),
        _ => None,
    }
}

/// Píxeles enteros que tocan una caja, dentro de un marco.
pub(crate) fn enteros(c: &Caja, marco: Marco) -> Option<Marco> {
    let (x, y, w, h) = marco;
    let a = c.x0.floor().max(x as f64);
    let b = c.y0.floor().max(y as f64);
    let d = c.x1.ceil().min((x + w) as f64);
    let e = c.y1.ceil().min((y + h) as f64);
    (a < d && b < e).then_some((a as usize, b as usize, (d - a) as usize, (e - b) as usize))
}

pub(crate) fn cuadro(c: &Caja, m: &Matriz) -> Trayecto {
    let mut t = Trayecto::new();
    t.poligono(c.esquinas().map(|p| m.aplicar(p)));
    t
}

fn uno_a_uno(n: usize, f: &(dyn Fn(usize) + Sync)) {
    (0..n).for_each(f);
}

/// En cuántas partes se divide el lado de los píxeles de un grupo que funde colores, según lo grande que sea.
fn finura((_, _, w, h): Marco) -> usize {
    match w * h {
        0..=0x20_0000 => 4,
        0x20_0001..=0x80_0000 => 2,
        _ => 1,
    }
}

impl<'a> Interprete<'a> {
    /// Un recurso de la página o del formulario, por categoría y nombre, sin resolver.
    pub fn recurso(&self, categoria: &'static [u8], nombre: &[u8]) -> Option<Objeto> {
        let r = self.recursos.as_ref()?;
        self.mirar_ajenos();
        let clave = (Arc::as_ptr(r) as usize, categoria);
        if let Some((_, mapa)) = self.cache.rec_mapas.borrow().get(&clave) {
            return mapa.get(nombre).cloned();
        }
        let c = self.doc.resolver(r.como_dic()?.get(categoria)?).ok()?;
        let dic = c.como_dic()?;
        if dic.0.len() >= 64 {
            let mut mapa = HashMap::with_capacity(dic.0.len());
            for (k, v) in &dic.0 {
                mapa.insert(k.bytes().to_vec(), v.clone());
            }
            let res = mapa.get(nombre).cloned();
            let mut cache = self.cache.rec_mapas.borrow_mut();
            if cache.len() >= 32 {
                cache.clear();
            }
            cache.insert(clave, (r.clone(), mapa));
            return res;
        }
        dic.get(nombre).cloned()
    }

    /// Si se está grabando un formulario para otras páginas, apunta si usa los recursos de esta.
    pub fn mirar_ajenos(&self) {
        if let (Some((Some(a), usa)), Some(r)) = (&self.ajenos, &self.recursos)
            && Arc::ptr_eq(a, r)
        {
            usa.set(true);
        }
    }

    /// Espacios `/DefaultGray`, `/DefaultRGB` y `/DefaultCMYK` de los `/Resources` vigentes (ISO 32000-1, 8.6.5.6).
    pub(crate) fn defectos(&mut self) -> Defectos {
        let mismo = match (&self.recursos, &self.cache.def_rec) {
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            (None, None) => true,
            _ => false,
        };
        if !mismo {
            self.cache.def_rec = self.recursos.clone();
            let ninguno = Defectos::default();
            let cargar_def = |k: &[u8]| -> Option<Arc<Espacio>> {
                let o = self.recurso(b"ColorSpace", k)?;
                Espacio::cargar(self.doc, &o, 0, &ninguno)
            };
            self.cache.defectos = Defectos {
                gris: cargar_def(b"DefaultGray"),
                rgb: cargar_def(b"DefaultRGB"),
                cmyk: cargar_def(b"DefaultCMYK"),
            };
        }
        self.cache.defectos.clone()
    }

    /// Un espacio de color: de dispositivo (con sustitución por defecto), con nombre de recurso o escrito ahí mismo.
    pub fn espacio_de(&mut self, o: &Objeto) -> Option<Arc<Espacio>> {
        let defectos = self.defectos();
        if let Some(n) = o.como_nombre() {
            if let Some(e) = defectos.sustituir(n.bytes()) {
                return Some(e);
            }
            if let Some(e) = Espacio::de_nombre(n.bytes()) {
                return Some(Arc::new(e));
            }
            let r = self.recurso(b"ColorSpace", n.bytes())?;
            if let Some(n) = r.como_nombre() {
                if let Some(e) = defectos.sustituir(n.bytes()) {
                    return Some(e);
                }
                return Espacio::de_nombre(n.bytes()).map(Arc::new);
            }
            return self.espacio_de(&r);
        }
        let hay_def = defectos.hay_alguno();
        let Some(r) = o.como_ref() else { return Espacio::cargar(self.doc, o, 0, &defectos) };
        if !hay_def {
            if let Some(e) = self.cache.espacios.get(&r) {
                return e.clone();
            }
            let doc_cache = &self.fuentes.cache().doc;
            if let Some(e) = doc_cache.espacio(r) {
                self.cache.espacios.insert(r, e.clone());
                return e;
            }
        }
        let e = Espacio::cargar(self.doc, o, 0, &defectos);
        if !hay_def {
            self.fuentes.cache().doc.guardar_espacio(r, e.clone());
            self.cache.espacios.insert(r, e.clone());
        }
        e
    }

    fn sombreado(&mut self, o: &Objeto) -> Option<Arc<Sombreado>> {
        let hay_def = self.defectos().hay_alguno();
        if !hay_def
            && let Some(r) = o.como_ref()
        {
            if let Some(s) = self.cache.sombreados.get(&r) {
                return s.clone();
            }
            if let Some(s) = self.fuentes.cache().doc.sombreado(r) {
                self.cache.sombreados.insert(r, s.clone());
                return s;
            }
        }
        let (doc, reparto) = (self.doc, self.reparto);
        let mut cs_ajeno = hay_def;
        let s = Sombreado::cargar(
            doc,
            o,
            |e| {
                if let Some(n) = e.como_nombre()
                    && Espacio::de_nombre(n.bytes()).is_none()
                {
                    cs_ajeno = true;
                }
                self.espacio_de(e)
            },
            reparto,
        )
        .map(Arc::new);
        if let Some(r) = o.como_ref() {
            if !cs_ajeno && s.as_ref().is_none_or(|s| !matches!(s.clase, Clase::Malla(_))) {
                self.fuentes.cache().doc.guardar_sombreado(r, s.clone());
            }
            self.cache.sombreados.insert(r, s.clone());
        }
        s
    }

    /// El pintor de un sombreado. Las mallas ya dibujadas igual se reaprovechan.
    fn pintor_de(&mut self, s: &Arc<Sombreado>, m: &Matriz, con_fondo: bool) -> Option<Arc<dyn Pintor>> {
        let marco = enteros(&self.estado.visible, self.destino.marco)?;
        let es_malla = matches!(s.clase, Clase::Malla(_));
        let id = Arc::as_ptr(s) as usize;
        if es_malla
            && let Some(p) = self.cache.mallas.iter().find(|p| {
                p.0 == id
                    && p.1 == *m
                    && p.3 == self.fino
                    && p.2.0 <= marco.0
                    && p.2.1 <= marco.1
                    && marco.0 + marco.2 <= p.2.0 + p.2.2
                    && marco.1 + marco.3 <= p.2.1 + p.2.3
            })
        {
            return Some(p.4.clone());
        }
        let p = s.pintor(m, marco, con_fondo, self.fino, self.reparto)?;
        if es_malla {
            if self.cache.mallas.len() >= 16 {
                self.cache.mallas.remove(0);
            }
            self.cache.mallas.push((id, *m, marco, self.fino, p.clone()));
        }
        Some(p)
    }

    /// En la celda de un mosaico no se pueden grabar cosas atadas a los píxeles: se apunta y se dibujará
    /// de otra manera.
    fn atado(&mut self) -> bool {
        self.destino.lista.fija |= self.destino.celda;
        self.destino.celda
    }

    /// Operador `sh`: pinta todo lo que deja ver el recorte.
    pub fn sombrear(&mut self) -> Resultado<()> {
        let Some(o) = self.nombre().and_then(|n| self.recurso(b"Shading", &n)) else { return Ok(()) };
        if self.atado() {
            return Ok(());
        }
        let Some(s) = self.sombreado(&o) else {
            self.avisos.insert("sombreado que no se puede leer");
            return Ok(());
        };
        let ctm = self.estado.ctm;
        let mut visible = self.estado.visible;
        if let Some(c) = &s.caja {
            visible = visible.cortar(&c.por(&ctm));
        }
        let Some((x, y, w, h)) = enteros(&visible, self.destino.marco) else { return Ok(()) };
        let Some(p) = self.pintor_de(&s, &ctm, false) else { return Ok(()) };
        self.guardar();
        if let Some(c) = &s.caja {
            self.recortar(&cuadro(c, &ctm), Regla::NoNulo)?;
        }
        let mut t = Trayecto::new();
        t.rectangulo(&Caja::new(x as f64, y as f64, (x + w) as f64, (y + h) as f64));
        self.pintar_con(&t, Regla::NoNulo, p, self.estado.alfa_relleno)?;
        self.restaurar()
    }

    /// Rellena un path (en píxeles) con un pintor.
    pub fn pintar_con(&mut self, t: &Trayecto, regla: Regla, p: Arc<dyn Pintor>, alfa: f32) -> Resultado<()> {
        if self.atado() {
            return Ok(());
        }
        let mascara = self.mascara()?;
        let mezcla = self.estado.mezcla;
        let tinta = Tinta { rgb: [0.0; 3], alfa, extra: Some(Arc::new(Extra { pintor: Some(p), mezcla, mascara })) };
        self.destino.lista.funde |= mezcla != Mezcla::Normal;
        if let Some(g) = self.destino.lista.geo(t, regla) {
            self.destino.op(Op::Pintar(g, tinta), self.reparto)?;
        }
        Ok(())
    }

    /// Pone un patrón como color de relleno o de trazo.
    pub fn poner_patron(&mut self, nombre: &[u8], rgb: [f32; 3], trazo: bool) {
        let uso = self.recurso(b"Pattern", nombre).and_then(|o| self.patron(&o)).map(|patron| {
            let m = match &*patron {
                Patron::Sombreado(_, m) => self.base.tras(m),
                Patron::Mosaico(p) => self.base.tras(&p.matriz),
            };
            Arc::new(Uso { patron, m, rgb, pintor: OnceLock::new() })
        });
        if uso.is_none() {
            self.avisos.insert("patrón que no se puede leer");
        }
        let c = if trazo { &mut self.estado.trazo } else { &mut self.estado.relleno };
        c.patron = uso;
    }

    fn patron(&mut self, o: &Objeto) -> Option<Arc<Patron>> {
        if let Some(p) = o.como_ref().and_then(|r| self.cache.patrones.get(&r)) {
            return p.clone();
        }
        let p = self.leer_patron(o).map(Arc::new);
        if let Some(r) = o.como_ref() {
            self.cache.patrones.insert(r, p.clone());
        }
        p
    }

    fn leer_patron(&mut self, o: &Objeto) -> Option<Patron> {
        let doc = self.doc;
        let v = doc.resolver(o).ok()?;
        let d = v.como_dic()?;
        let m = matriz(doc, d);
        if entero(doc, d, b"PatternType")? == 2 {
            return Some(Patron::Sombreado(self.sombreado(d.get(b"Shading")?)?, m));
        }
        let Objeto::Flujo(f) = &*v else { return None };
        let num = |k: &[u8]| d.get(k).and_then(|o| doc.numero(o)).filter(|v| v.is_finite() && *v != 0.0).map(f64::abs);
        let caja = caja(doc, d)?;
        if !(caja.ancho() > 0.0 && caja.alto() > 0.0) {
            return None;
        }
        Some(Patron::Mosaico(Mosaico {
            flujo: f.clone(),
            clave: o.como_ref()?,
            matriz: m,
            paso: (num(b"XStep").unwrap_or(caja.ancho()), num(b"YStep").unwrap_or(caja.alto())),
            caja,
            color: entero(doc, d, b"PaintType") != Some(2),
        }))
    }

    /// Rellena un path (en píxeles) con un patrón.
    pub fn rellenar_patron(&mut self, t: &Trayecto, regla: Regla, u: &Arc<Uso>, alfa: f32) -> Resultado<()> {
        match &*u.patron {
            Patron::Sombreado(s, _) => {
                if self.atado() {
                    return Ok(());
                }
                let p = match u.pintor.get() {
                    // Una malla depende del marco en el que se dibuja.
                    Some(p) if !matches!(s.clase, Clase::Malla(_)) => p.clone(),
                    _ => {
                        let p = self.pintor_de(s, &u.m, true);
                        let _ = u.pintor.set(p.clone());
                        p
                    }
                };
                let Some(p) = p else { return Ok(()) };
                let Some(c) = &s.caja else { return self.pintar_con(t, regla, p, alfa) };
                self.guardar();
                self.recortar(&cuadro(c, &u.m), Regla::NoNulo)?;
                self.pintar_con(t, regla, p, alfa)?;
                self.restaurar()
            }
            Patron::Mosaico(p) => self.mosaico(t, regla, u, p, alfa),
        }
    }

    fn mosaico(&mut self, t: &Trayecto, regla: Regla, u: &Uso, p: &Mosaico, alfa: f32) -> Resultado<()> {
        let e = u.m.escala_max();
        if !e.is_finite() || e == 0.0 || u.m.det() == 0.0 {
            return Ok(());
        }
        let lado = p.caja.ancho().max(p.caja.alto());
        // La celda se graba en su espacio, a una escala parecida a la que se verá, para que las curvas
        // queden bien aplanadas.
        let nivel = e.max(LADO_CELDA / lado).log2().ceil() as i32;
        let s = 2f64.powi(nivel);
        let rgb = if p.color { [0; 3] } else { u.rgb.map(f32::to_bits) };
        let clave = (p.clave, nivel, rgb);
        let celda = match self.cache.celdas.get(&clave) {
            Some(c) => c.clone(),
            None => {
                let c = self.grabar_celda(p, s, u.rgb)?;
                self.cache.celdas.insert(clave, c.clone());
                c
            }
        };
        let Some(celda) = celda else {
            return self.mosaico_atado(t, regla, u, p, alfa);
        };
        let especial = self.estado.mezcla != Mezcla::Normal || self.estado.mascara.is_some();
        let m = u.m.tras(&Matriz::escala(1.0 / s));
        if !especial {
            if let Some(geo) = self.destino.lista.geo(t, regla) {
                self.destino.op(Op::Patron(Box::new(RellenoPatron { geo, celda, m, alfa })), self.reparto)?;
            }
            return Ok(());
        }
        self.en_grupo(&t.caja(), alfa, |s| {
            if let Some(geo) = s.destino.lista.geo(t, regla) {
                s.destino.op(Op::Patron(Box::new(RellenoPatron { geo, celda, m, alfa: 1.0 })), s.reparto)?;
            }
            Ok(())
        })
    }

    /// Rellena y traza un path como un solo objeto en un grupo knockout no aislado (ISO 32000-1, 11.7.4.4).
    pub fn rellenar_y_trazar(&mut self, t: &Trayecto, regla: Regla) -> Resultado<()> {
        if self.atado() {
            return Ok(());
        }
        let e = &self.estado;
        let margen = e.pluma.grosor.abs() * e.ctm.escala_max() * e.pluma.limite_inglete.max(1.5) + 1.0;
        let zona = t.caja().crecer(margen).cortar(&e.visible);
        let Some(marco) = enteros(&zona, self.destino.marco) else { return Ok(()) };
        let mascara = self.mascara_en(&zona)?;
        let mut e_grupo = self.estado.clone();
        e_grupo.mascara = None;
        e_grupo.visible = caja_de(marco);
        e_grupo.recto = true;
        let (d, r) = self.aparte(marco, e_grupo, |s| {
            s.destino.lista.golpe = true;
            s.rellenar_path(t, regla)?;
            s.trazar_path(t)
        })?;
        r?;
        self.poner_grupo(d, marco, 1.0, Mezcla::Normal, mascara, false, 1)
    }

    /// Dibuja algo en un grupo con la fusión y la máscara vigentes.
    fn en_grupo(&mut self, c: &Caja, alfa: f32, f: impl FnOnce(&mut Self) -> Resultado<()>) -> Resultado<()> {
        if self.atado() {
            return Ok(());
        }
        let Some(marco) = enteros(&c.cortar(&self.estado.visible), self.destino.marco) else { return Ok(()) };
        let mascara = self.mascara()?;
        let mut e = Estado::limpio(&self.estado);
        e.visible = caja_de(marco);
        let mezcla = self.estado.mezcla;
        let (d, r) = self.aparte(marco, e, f)?;
        r?;
        self.poner_grupo(d, marco, alfa, mezcla, mascara, true, 1)
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn poner_grupo(
        &mut self,
        d: Destino,
        (x, y, w, h): Marco,
        alfa: f32,
        mezcla: Mezcla,
        mascara: Option<Arc<Mascara>>,
        aislado: bool,
        fino: usize,
    ) -> Resultado<()> {
        let (lista, capa) = d.para_grupo(self.reparto)?;
        if lista.is_empty() && capa.is_none() {
            return Ok(());
        }
        let l = &mut self.destino.lista;
        l.funde |= mezcla != Mezcla::Normal || (!aislado && lista.funde);
        l.anidado += lista.peso() + capa.as_ref().map_or(0, |c| c.px.len() * 16);
        let g = Grupo {
            lista,
            capa,
            x0: x,
            y0: y,
            x1: x + w,
            y1: y + h,
            alfa,
            mezcla,
            mascara,
            aislado,
            fino,
            indice: OnceLock::new(),
        };
        self.destino.op(Op::Grupo(Box::new(g)), self.reparto)
    }

    /// Ejecuta algo grabando en otro destino y con otro estado, y devuelve el destino.
    #[inline(never)]
    fn aparte<R>(&mut self, marco: Marco, e: Estado, f: impl FnOnce(&mut Self) -> R) -> Resultado<(Destino, R)> {
        let otro = self.destino.otro(marco);
        let guardado = Box::new((
            std::mem::replace(&mut self.destino, otro),
            std::mem::replace(&mut self.estado, e),
            std::mem::take(&mut self.pila),
            std::mem::replace(&mut self.grabado, false),
            std::mem::replace(&mut self.en_bucle_guardado, false),
            self.fuentes.guardar_objetivo(),
        ));
        let r = f(self);
        let cerrada_txt = self.cerrar_texto();
        let cerrada = self.cerrar_pila(0);
        let (d, e, pila, grabado, en_bucle, objetivo) = *guardado;
        self.fuentes.restaurar_objetivo(objetivo);
        self.en_bucle_guardado = en_bucle;
        self.grabado = grabado;
        self.pila = pila;
        self.estado = e;
        let d = std::mem::replace(&mut self.destino, d);
        cerrada_txt?;
        cerrada?;
        Ok((d, r))
    }

    /// Resuelve `/Resources` de un flujo, cacheando por `f.objeto` para no clonar diccionarios directos en cada uso.
    pub(crate) fn recursos_de(&mut self, f: &Flujo) -> Resultado<Option<Arc<Objeto>>> {
        let Some(o) = f.dic.get(b"Resources") else {
            return Ok(self.recursos.clone());
        };
        if let Some(r) = f.objeto {
            if let Some(ya) = self.cache.form_rec.get(&r) {
                return Ok(ya.clone());
            }
            let res = Some(self.doc.resolver(o)?.compartido());
            if self.cache.form_rec.len() < 4096 {
                self.cache.form_rec.insert(r, res.clone());
            }
            return Ok(res);
        }
        Ok(Some(self.doc.resolver(o)?.compartido()))
    }

    /// Ejecuta otro content stream con sus recursos; al volver, todo queda como estaba salvo el estado.
    #[inline(never)]
    fn anidar(&mut self, f: &Flujo) -> Resultado<()> {
        let recursos = self.recursos_de(f)?;
        let guardado = Box::new((
            std::mem::replace(&mut self.recursos, recursos),
            std::mem::replace(&mut self.base, self.estado.ctm),
            std::mem::take(&mut self.pila),
            std::mem::replace(&mut self.grabado, false),
            std::mem::take(&mut self.q_perdidos),
            std::mem::take(&mut self.trayecto),
            self.recorte.take(),
            std::mem::take(&mut self.ops),
        ));
        self.nivel += 1;
        let r = {
            let g = self.cache.contenidos.abrir(self.doc, f, &self.fuentes.cache().doc);
            self.ejecutar_guardado(g)
        };
        let r = r.and_then(|()| self.cerrar_pila(0));
        let r = match r {
            Ok(()) if self.grabado => self.destino.op(Op::Restaurar, self.reparto),
            r => r,
        };
        self.nivel -= 1;
        let (recursos, base, pila, grabado, perdidos, trayecto, recorte, ops) = *guardado;
        self.recursos = recursos;
        self.base = base;
        self.pila = pila;
        self.grabado = grabado;
        self.q_perdidos = perdidos;
        self.trayecto = trayecto;
        self.recorte = recorte;
        self.ops = ops;
        r
    }

    /// Operador `Do`.
    pub fn xobject(&mut self) -> Resultado<()> {
        let Some(o) = self.nombre().and_then(|n| self.recurso(b"XObject", &n)) else { return Ok(()) };
        let v = self.doc.resolver(&o)?;
        let Objeto::Flujo(f) = &*v else { return Ok(()) };
        if self.oculto(&f.dic) {
            return Ok(());
        }
        let clave = o.como_ref();
        match f.dic.get(b"Subtype").and_then(Objeto::como_nombre).map(|n| n.bytes()) {
            Some(b"Image") => self.imagen(f, o.como_ref(), None),
            Some(b"Form") => self.recordar(clave, |s| s.formulario(f, clave)),
            _ if f.dic.contiene(b"BBox") => self.recordar(clave, |s| s.formulario(f, clave)),
            _ if f.dic.contiene(b"Width") => self.imagen(f, o.como_ref(), None),
            _ => Ok(()),
        }
    }

    pub fn formulario(&mut self, f: &Flujo, clave: Option<Ref>) -> Resultado<()> {
        if self.oculto(&f.dic) {
            return Ok(());
        }
        let doc = self.doc;
        let ctm = self.estado.ctm.tras(&matriz(doc, &f.dic));
        let bbox = caja(doc, &f.dic).unwrap_or(Caja::TODO);
        let visible = if bbox == Caja::TODO { self.estado.visible } else { self.estado.visible.cortar(&bbox.por(&ctm)) };
        if visible.es_vacia() || !ctm.es_finita() {
            return Ok(());
        }
        if !self.entrar(clave) {
            return Ok(());
        }
        let grupo = f.dic.get(b"Group").and_then(|g| doc.dic(g).ok().flatten());
        let grupo = grupo.as_ref().and_then(|g| g.como_dic()).filter(|g| {
            g.get(b"S").and_then(|s| doc.resolver(s).ok()).is_some_and(|s| s.es_nombre(b"Transparency"))
        });
        let e = &self.estado;
        let normal = e.alfa_relleno >= 1.0 && e.mezcla == Mezcla::Normal && e.mascara.is_none();
        let r = match grupo {
            None => {
                if self.en_bucle_guardado {
                    self.siguiente_directo = Some(crate::contenido::PendienteDirecto {
                        clave,
                        flujo: f.clone(),
                        ctm,
                        bbox,
                        grupo: false,
                    });
                    return Ok(());
                }
                self.directo(f, ctm, &bbox)
            }
            Some(g) => {
                let aislado = booleano(doc, g, b"I");
                // Un grupo opaco sin fusiones dentro es lo mismo que pintarlo sin agrupar.
                let sin_fondo = clave.and_then(|r| self.cache.funden.get(&r)) == Some(&false);
                // En un knockout cada pintura borra a las anteriores, y dentro de otro cuenta como una sola.
                let golpe = booleano(doc, g, b"K");
                let suelto = !golpe && !self.destino.lista.golpe;
                if normal && suelto && (sin_fondo || !aislado) {
                    if self.en_bucle_guardado {
                        self.siguiente_directo = Some(crate::contenido::PendienteDirecto {
                            clave,
                            flujo: f.clone(),
                            ctm,
                            bbox,
                            grupo: true,
                        });
                        return Ok(());
                    }
                    // Dentro de un grupo de transparencia, CA/ca/BM/SMask empiezan reiniciados (ISO 32000-1, 11.6.6).
                    self.directo_con_estado(f, ctm, &bbox, true)
                } else {
                    self.agrupado(f, clave, ctm, &bbox, &visible, (aislado, golpe))
                }
            }
        };
        self.salir(clave);
        r
    }

    /// Apunta que se empieza a ejecutar un objeto. `false` si ya se está dentro de él o si son demasiados.
    pub fn entrar(&mut self, clave: Option<Ref>) -> bool {
        let repetido = clave.is_some_and(|r| self.activos.contains(&r));
        let explotando = self.nivel >= 4
            && (self.cache.forms_profundos >= TOPE_FORMS_PROFUNDOS
                || self.destino.pts_totales() >= TOPE_PUNTOS_PROFUNDOS);
        if repetido || self.nivel >= TOPE_NIVEL || self.cache.forms >= TOPE_FORMS || explotando {
            self.avisos.insert("contenidos que se contienen a sí mismos o demasiado anidados");
            return false;
        }
        self.cache.forms += 1;
        if self.nivel >= 4 {
            self.cache.forms_profundos += 1;
        }
        self.activos.extend(clave);
        true
    }

    pub fn salir(&mut self, clave: Option<Ref>) {
        if clave.is_some() {
            self.activos.pop();
        }
    }

    pub fn directo(&mut self, f: &Flujo, ctm: Matriz, bbox: &Caja) -> Resultado<()> {
        self.directo_con_estado(f, ctm, bbox, false)
    }

    fn directo_con_estado(&mut self, f: &Flujo, ctm: Matriz, bbox: &Caja, grupo: bool) -> Resultado<()> {
        self.guardar();
        if grupo {
            self.estado = Estado::limpio(&self.estado);
        }
        self.estado.ctm = ctm;
        if *bbox != Caja::TODO {
            self.recortar(&cuadro(bbox, &ctm), Regla::NoNulo)?;
        }
        let r = self.anidar(f);
        self.restaurar()?;
        r
    }

    #[inline(never)]
    fn agrupado(
        &mut self,
        f: &Flujo,
        clave: Option<Ref>,
        ctm: Matriz,
        bbox: &Caja,
        visible: &Caja,
        (aislado, golpe): (bool, bool),
    ) -> Resultado<()> {
        if self.atado() {
            return Ok(());
        }
        let suelto = !golpe && !self.destino.lista.golpe;
        if aislado && suelto && *bbox != Caja::TODO && let Some(r) = clave && self.desde_textura(f, r, ctm, bbox)? {
            return Ok(());
        }
        let Some(marco) = enteros(visible, self.destino.marco) else { return Ok(()) };
        let fino = if self.fusion_fina && self.fino == 1 && self.funde_en(f, clave) { finura(marco) } else { 1 };
        let k = fino as f64;
        let (x, y, w, h) = marco;
        let dentro = (x * fino, y * fino, w * fino, h * fino);
        let ctm = Matriz::escala(k).tras(&ctm);
        let mut e = Estado::limpio(&self.estado);
        e.visible = caja_de(dentro);
        e.ctm = ctm;
        let (alfa, mezcla) = (self.estado.alfa_relleno, self.estado.mezcla);
        self.fino *= fino;
        let r = self.aparte(dentro, e, |s| {
            s.destino.lista.golpe = golpe;
            s.directo(f, ctm, bbox)
        });
        self.fino /= fino;
        let (d, r) = r?;
        r?;
        if let Some(r) = clave {
            let funde = d.lista.funde || self.cache.funden.get(&r) == Some(&true);
            self.cache.funden.insert(r, funde);
        }
        if d.lista.is_empty() && !d.pintado() {
            return Ok(());
        }
        let mascara = self.mascara_en(visible)?;
        self.poner_grupo(d, marco, alfa, mezcla, mascara, aislado, fino)
    }

    /// Si los recursos de un formulario tienen algún modo de fusión que no sea Normal.
    fn funde_en(&mut self, f: &Flujo, clave: Option<Ref>) -> bool {
        if let Some(&v) = clave.and_then(|r| self.cache.con_fusion.get(&r)) {
            return v;
        }
        let doc = self.doc;
        let mira = || {
            let r = doc.dic(f.dic.get(b"Resources")?).ok()??;
            let g = doc.dic(r.como_dic()?.get(b"ExtGState")?).ok()??;
            Some(g.como_dic()?.0.iter().any(|(_, o)| {
                let Ok(Some(e)) = doc.dic(o) else { return false };
                let Some(Ok(m)) = e.como_dic().and_then(|e| e.get(b"BM")).map(|m| doc.resolver(m)) else { return false };
                let otra = |o: &Objeto| o.como_nombre().and_then(|n| Mezcla::de_nombre(n.bytes())).is_some_and(|m| m != Mezcla::Normal);
                m.como_array().map_or_else(|| otra(&m), |a| a.iter().any(otra))
            }))
        };
        let v = mira().unwrap_or(false);
        if let Some(r) = clave {
            self.cache.con_fusion.insert(r, v);
        }
        v
    }

    /// Un grupo aislado que se repite: lo que se ve de él solo depende del estado con el que empieza,
    /// así que se dibuja una vez a mayor resolución en una textura con pirámide y se reduce por área.
    fn desde_textura(&mut self, f: &Flujo, clave: Ref, ctm: Matriz, bbox: &Caja) -> Resultado<bool> {
        let (w, h) = (ctm.a.hypot(ctm.b) * bbox.ancho(), ctm.c.hypot(ctm.d) * bbox.alto());
        let lado = w.max(h);
        // En un grupo fino los píxeles ya son muestras: basta con un texel por cada una.
        let (tope, por_px, max) = if self.fino > 1 { (LADO_TEXTURA_FINA, 1.0, 11.0) } else { (LADO_TEXTURA, 4.0, 9.0) };
        if !(lado > 0.0 && lado < tope && w > 0.0 && h > 0.0) {
            return Ok(false);
        }
        let usos = self.cache.usos.entry(clave).or_insert(0);
        *usos += 1;
        if *usos <= USOS_TEXTURA {
            return Ok(false);
        }
        let limpio = Estado::limpio(&self.estado);
        // Al menos 4 texeles por píxel, hasta 512 por lado (potencias de dos para la pirámide).
        let nivel = |v: f64| (v * por_px).log2().ceil().clamp(4.0, max) as u32;
        let (nx, ny) = (nivel(w), nivel(h));
        let guardada =
            self.cache.texturas.get(&clave).filter(|(e, gx, gy, _)| *gx >= nx && *gy >= ny && e.mismo_dibujo(&limpio));
        let t = match guardada {
            Some((_, _, _, t)) => t.clone(),
            None => {
                let (tw, th) = (1usize << nx, 1usize << ny);
                let marco = (0, 0, tw, th);
                let m = Matriz::new(
                    tw as f64 / bbox.ancho(),
                    0.0,
                    0.0,
                    -(th as f64) / bbox.alto(),
                    -bbox.x0 * tw as f64 / bbox.ancho(),
                    bbox.y1 * th as f64 / bbox.alto(),
                );
                let mut e = limpio.clone();
                e.visible = caja_de(marco);
                let (d, r) = self.aparte(marco, e, |s| s.directo(f, m, bbox))?;
                r?;
                let reparto: Reparto = if tw * th >= 1 << 14 { self.reparto } else { &uno_a_uno };
                let t = Arc::new(Textura::piramide(d.capa_final(reparto)?, reparto));
                self.cache.peso_texturas += t.bytes();
                if self.cache.peso_texturas > TOPE_TEXTURAS {
                    self.cache.texturas.clear();
                    self.cache.peso_texturas = t.bytes();
                }
                self.cache.texturas.insert(clave, (limpio, nx, ny, t.clone()));
                t
            }
        };
        let m = ctm.tras(&Matriz::new(bbox.ancho(), 0.0, 0.0, bbox.alto(), bbox.x0, bbox.y0));
        let Some(mut p) = Colocada::new(t, &m) else { return Ok(true) };
        p.suave = self.fino > 1;
        self.pintar_con(&cuadro(bbox, &ctm), Regla::NoNulo, Arc::new(p), self.estado.alfa_relleno)?;
        Ok(true)
    }

    /// Operador `gs`.
    #[inline(never)]
    pub fn estado_grafico(&mut self) -> Resultado<()> {
        let Some(o) = self.nombre().and_then(|n| self.recurso(b"ExtGState", &n)) else { return Ok(()) };
        let doc = self.doc;
        let v = doc.resolver(&o)?;
        let Some(d) = v.como_dic() else { return Ok(()) };
        for (k, o) in &d.0 {
            let num = || doc.numero(o).filter(|v| v.is_finite());
            match k.bytes() {
                b"ca" => self.estado.alfa_relleno = num().map_or(1.0, |v| v.clamp(0.0, 1.0) as f32),
                b"CA" => self.estado.alfa_trazo = num().map_or(1.0, |v| v.clamp(0.0, 1.0) as f32),
                b"BM" => {
                    let v = doc.resolver(o)?;
                    let uno = |o: &Objeto| o.como_nombre().and_then(|n| Mezcla::de_nombre(n.bytes()));
                    // De un array vale el primero que se conozca.
                    let m = match &*v {
                        Objeto::Array(a) => a.iter().find_map(uno),
                        o => uno(o),
                    };
                    self.estado.mezcla = m.unwrap_or_default();
                }
                b"SMask" => {
                    let v = doc.resolver(o)?;
                    self.estado.mascara = v.como_dic().and_then(|d| self.leer_mascara(d)).map(Arc::new);
                }
                b"LW" | b"LC" | b"LJ" | b"ML" => {
                    if let Some(v) = num() {
                        self.linea(k.bytes(), v);
                    }
                }
                b"D" => {
                    if let Some([g, f]) = doc.resolver(o)?.como_array() {
                        let g = numeros(doc, Some(g));
                        if let Some(f) = doc.numero(f) {
                            self.guiones(g, f);
                        }
                    }
                }
                b"Font" => {
                    if let Some([f, t]) = doc.resolver(o)?.como_array() {
                        self.poner_fuente(f, doc.numero(t).unwrap_or(0.0));
                    }
                }
                b"TK" => {
                    if let Objeto::Bool(b) = *doc.resolver(o)? {
                        self.estado.texto.golpe = b;
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }

    fn leer_mascara(&mut self, d: &Dic) -> Option<MascaraSuave> {
        let doc = self.doc;
        let o = d.get(b"G")?;
        let v = doc.resolver(o).ok()?;
        let Objeto::Flujo(f) = &*v else { return None };
        let luminosidad = doc.resolver(d.get(b"S")?).ok()?.es_nombre(b"Luminosity");
        let bc = numeros(doc, d.get(b"BC"));
        let mut fondo_rgb = [0.0; 3];
        if !bc.is_empty() {
            let g = f.dic.get(b"Group").and_then(|g| doc.resolver(g).ok());
            let cs = g.as_ref().and_then(|g| g.como_dic()).and_then(|g| g.get(b"CS"));
            let e = cs.and_then(|o| self.espacio_de(o)).unwrap_or_else(|| {
                Arc::new(match bc.len() {
                    1 => Espacio::Gris,
                    4 => Espacio::Cmyk,
                    _ => Espacio::Rgb,
                })
            });
            fondo_rgb = e.rgb(&bc);
        }
        let tr = d.get(b"TR").and_then(|o| {
            let v = doc.resolver(o).ok()?;
            if v.es_nombre(b"Identity") { None } else { cargar_funcion(doc, o, 0) }
        });
        Some(MascaraSuave {
            grupo: f.clone(),
            clave: o.como_ref(),
            luminosidad,
            fondo: lum(fondo_rgb),
            fondo_rgb,
            tr: tr.filter(|f| f.dominio.len() == 1 && f.salidas() >= 1),
            ctm: self.estado.ctm,
            hecha: Mutex::new(None),
        })
    }

    /// La máscara suave vigente, dibujada en lo que se ve.
    pub fn mascara(&mut self) -> Resultado<Option<Arc<Mascara>>> {
        let visible = self.estado.visible;
        self.mascara_en(&visible)
    }

    /// La máscara suave vigente, acotada a la caja `zona`.
    /// Dentro de un grupo fino (`self.fino > 1`, potencia de dos), la máscara se dibuja a resolución de página y se
    /// escala con `shift`: evita 16× píxeles innecesarios en máscaras suaves de sombras e imágenes.
    pub fn mascara_en(&mut self, zona: &Caja) -> Resultado<Option<Arc<Mascara>>> {
        let Some(s) = self.estado.mascara.clone() else { return Ok(None) };
        let shift = if self.fino.is_power_of_two() { self.fino.trailing_zeros() } else { 0 };
        let escala = 1usize << shift;
        let inv = 1.0 / escala as f64;
        let zona = zona.cortar(&self.estado.visible);
        let zona_esc = if shift > 0 { zona.por(&Matriz::escala(inv)) } else { zona };
        let destino_esc = if shift > 0 {
            let (dx, dy, dw, dh) = self.destino.marco;
            (dx >> shift, dy >> shift, dw.div_ceil(escala), dh.div_ceil(escala))
        } else {
            self.destino.marco
        };
        let Some(pedido) = enteros(&zona_esc, destino_esc) else { return Ok(None) };
        let (px, py, pw, ph) = pedido;
        if let Ok(g) = s.hecha.lock()
            && let Some(((cx, cy, cw, ch), m)) = &*g
            && m.shift == shift
            && *cx <= px
            && *cy <= py
            && px + pw <= cx + cw
            && py + ph <= cy + ch
        {
            return Ok(Some(m.clone()));
        }
        let f = &s.grupo;
        let s_ctm = if shift > 0 { Matriz::escala(inv).tras(&s.ctm) } else { s.ctm };
        let ctm = s_ctm.tras(&matriz(self.doc, &f.dic));
        let bbox = caja(self.doc, &f.dic).unwrap_or(Caja::TODO);
        let visible = if bbox != Caja::TODO { zona_esc.cortar(&bbox.por(&ctm)) } else { zona_esc };
        let mut fuera = if s.luminosidad { s.fondo } else { 0.0 };
        if let Some(tr) = &s.tr {
            fuera = tr.en(&[fuera as f64])[0].clamp(0.0, 1.0) as f32;
        }
        let Some(marco) = enteros(&visible, destino_esc) else {
            let m = Arc::new(Mascara { x0: 0, y0: 0, ancho: 0, alto: 0, v: Vec::new(), fuera, shift });
            if let Ok(mut g) = s.hecha.lock() {
                *g = Some((pedido, m.clone()));
            }
            return Ok(Some(m));
        };
        let repetida = s.clave.is_some_and(|r| self.mascaras_activas.contains(&r));
        let mut e = Estado::new(s_ctm, caja_de(marco));
        e.alfa_relleno = 1.0;
        let fino_prev = std::mem::replace(&mut self.fino, 1);
        let pintado = if repetida || self.nivel >= TOPE_NIVEL {
            Ok(self.destino.otro(marco))
        } else {
            // La máscara se evalúa sin máscara propia en un dibujo independiente: puede dibujar el mismo Form
            // que se está enmascarando, pero no volver a entrar en una máscara ya en evaluación.
            let activos_prev = std::mem::replace(&mut self.activos, s.clave.into_iter().collect());
            self.mascaras_activas.extend(s.clave);
            let r = self.aparte(marco, e, |i| i.directo(f, ctm, &bbox));
            if s.clave.is_some() {
                self.mascaras_activas.pop();
            }
            self.activos = activos_prev;
            r.and_then(|(d, res)| res.map(|()| d))
        };
        self.fino = fino_prev;
        let mut pintado = pintado?;
        // Si todas las pinturas caben en una caja menor, solo se rasteriza esa parte; fuera vale `fuera`.
        let marco = match pintado.caja_pintas() {
            Some(None) => {
                let m = Arc::new(Mascara { x0: 0, y0: 0, ancho: 0, alto: 0, v: Vec::new(), fuera, shift });
                if let Ok(mut g) = s.hecha.lock() {
                    *g = Some((pedido, m.clone()));
                }
                return Ok(Some(m));
            }
            Some(Some(c)) => match enteros(&c, marco) {
                Some(m) => {
                    pintado.marco = m;
                    m
                }
                None => {
                    let m = Arc::new(Mascara { x0: 0, y0: 0, ancho: 0, alto: 0, v: Vec::new(), fuera, shift });
                    if let Ok(mut g) = s.hecha.lock() {
                        *g = Some((pedido, m.clone()));
                    }
                    return Ok(Some(m));
                }
            },
            None => marco,
        };
        let (x, y, w, h) = marco;
        let chica = w * h < 1 << 14;
        let (b, luz) = (s.fondo_rgb, s.luminosidad);
        let mut v = pintado.factores(if chica { &uno_a_uno } else { self.reparto }, |p| {
            if luz { lum(std::array::from_fn(|k| p[k] + b[k] * (1.0 - p[3]))) } else { p[3] }
        })?;
        if let Some(f) = &s.tr {
            let mut sal = Vec::new();
            f.evaluar(v.len(), &[v.iter().map(|&v| v as f64).collect()], &mut sal);
            v.iter_mut().zip(&sal[0]).for_each(|(v, s)| *v = s.clamp(0.0, 1.0) as f32);
        }
        let m = Arc::new(Mascara { x0: x, y0: y, ancho: w, alto: h, v, fuera, shift });
        if let Ok(mut g) = s.hecha.lock() {
            *g = Some((pedido, m.clone()));
        }
        Ok(Some(m))
    }

    // --- Imágenes ---

    /// Pinta una imagen en el cuadrado unidad. `datos`: los de una imagen en línea.
    #[inline(never)]
    pub fn imagen(&mut self, f: &Flujo, clave: Option<Ref>, datos: Option<Vec<u8>>) -> Resultado<()> {
        let ctm = self.estado.ctm;
        let t = cuadro(&Caja::new(0.0, 0.0, 1.0, 1.0), &ctm);
        if !t.caja().toca(&self.estado.visible) || self.atado() || !ctm.es_finita() {
            return Ok(());
        }
        let d = &f.dic;
        let es_mascara = imagen::es_mascara(self.doc, d);
        let Some(mut p) = self.pintor_imagen(f, clave, &ctm, es_mascara.then_some(true), datos)? else {
            self.avisos.insert("imagen que no se puede leer");
            return Ok(());
        };
        let mut suave_propia = false;
        if es_mascara {
            let color = match self.estado.relleno.patron.clone() {
                None => Ok(self.estado.relleno.rgb),
                Some(u) => match &*u.patron {
                    Patron::Sombreado(s, _) => match self.pintor_de(s, &u.m, true) {
                        Some(p) => Err(p),
                        None => return Ok(()),
                    },
                    Patron::Mosaico(_) => match self.mosaico_en_capa(&t, &u)? {
                        Some(p) => Err(p),
                        None => return Ok(()),
                    },
                },
            };
            p = Arc::new(Calada { alfa: p, color, mate: None });
        } else {
            if matches!(d.get(b"SMaskInData"), Some(Objeto::Entero(1 | 2))) && !d.contiene(b"SMask") {
                // La opacidad va en la propia imagen, en otro canal.
                let mut g = f.clone();
                poner_parametro(self.doc, &mut g.dic, b"Opacidad", Objeto::Bool(true))?;
                let n = d.get(b"ColorSpace").and_then(|o| self.espacio_de(o)).map_or(0, |e| e.componentes());
                poner_parametro(self.doc, &mut g.dic, b"Colores", Objeto::Entero(n as i64))?;
                if let Some(alfa) = self.pintor_imagen(&g, clave, &ctm, Some(false), None)? {
                    suave_propia = true;
                    p = Arc::new(Calada { alfa, color: Err(p), mate: None });
                }
            }
            for (k, mascara) in [(&b"SMask"[..], false), (b"Mask", true)] {
                let Some(o) = d.get(k) else { continue };
                let v = self.doc.resolver(o)?;
                let Objeto::Flujo(m) = &*v else { continue };
                // Una `/Mask` que no es `/ImageMask` se usa como si fuera suave.
                let mascara = mascara && imagen::es_mascara(self.doc, &m.dic);
                if let Some(alfa) = self.pintor_imagen(m, o.como_ref(), &ctm, Some(mascara), None)? {
                    suave_propia |= k == b"SMask";
                    p = Arc::new(Calada { alfa, color: Err(p), mate: self.mate(d, &m.dic) });
                    break;
                }
            }
        }
        // La SMask de la imagen sustituye a la del estado solo durante este dibujo
        // (ISO 32000-1, tabla 89). Se conservan la opacidad constante y la mezcla.
        let anterior = suave_propia.then(|| self.estado.mascara.take());
        let resultado = self.pintar_con(&t, Regla::NoNulo, p, self.estado.alfa_relleno);
        if let Some(mascara) = anterior {
            self.estado.mascara = mascara;
        }
        resultado
    }

    /// El `/Matte` de la máscara `m` de la imagen `d`, en RGB.
    fn mate(&mut self, d: &Dic, m: &Dic) -> Option<[f32; 3]> {
        let mate = numeros(self.doc, m.get(b"Matte"));
        let e = self.espacio_de(d.get(b"ColorSpace")?)?;
        (!mate.is_empty() && mate.len() == e.componentes()).then(|| e.rgb(&mate))
    }

    /// El pintor de una imagen. `alfa`: si es una máscara y si está al revés (0 pinta).
    fn pintor_imagen(
        &mut self,
        f: &Flujo,
        clave: Option<Ref>,
        m: &Matriz,
        alfa: Option<bool>,
        datos: Option<Vec<u8>>,
    ) -> Resultado<Option<Arc<dyn Pintor>>> {
        let doc = self.doc;
        let cs = f.dic.get(b"ColorSpace").or_else(|| f.dic.get(b"CS"));
        let espacio = match cs {
            Some(o) if alfa.is_none() => self.espacio_de(o),
            _ => None,
        };
        // Sin espacio, el de los componentes que traiga el JPEG o el JPX.
        let jpeg = match clave {
            Some(r) => {
                if let Some(&c) = self.cache.jpeg.get(&r) {
                    c
                } else {
                    let doc_cache = &self.fuentes.cache().doc;
                    let c = match doc_cache.jpeg(r) {
                        Some(c) => c,
                        None => {
                            let c = doc.cabecera_imagen(f);
                            doc_cache.guardar_jpeg(r, c);
                            c
                        }
                    };
                    self.cache.jpeg.insert(r, c);
                    c
                }
            }
            None => None,
        };
        let (pu, pv) = (m.a.hypot(m.b).max(1e-3), m.c.hypot(m.d).max(1e-3));
        let mut espacio = espacio;
        let mut reducida = None;
        let mut red = 0;
        if let Some(c) = jpeg {
            let quiere = espacio.as_ref().map_or(1, |e| e.componentes());
            if alfa.is_none() && (espacio.is_none() || quiere > c.todos || !c.jpx && quiere != c.canales) {
                espacio = Some(Arc::new(match c.canales {
                    1 => Espacio::Gris,
                    4 => Espacio::Cmyk,
                    _ => Espacio::Rgb,
                }));
            }
            if c.jpx {
                // JPEG 2000: se decodifica solo hasta algo más de la resolución con la que se va a ver (margen 1,25× como DCT).
                let sobra = (c.ancho as f64 / pu).min(c.alto as f64 / pv);
                red = ((sobra / 1.25).log2().floor() as i32).clamp(0, c.niveles as i32) as u32;
                let mut g = f.clone();
                poner_parametro(self.doc, &mut g.dic, b"Reduccion", Objeto::Entero(red as i64))?;
                if let (Some(e), None) = (&espacio, alfa) {
                    poner_parametro(self.doc, &mut g.dic, b"Colores", Objeto::Entero(e.componentes() as i64))?;
                }
                if matches!(espacio.as_deref(), Some(Espacio::Indexado { .. })) {
                    poner_parametro(self.doc, &mut g.dic, b"Indices", Objeto::Bool(true))?;
                }
                reducida = Some(g);
            } else if (!f.dic.contiene(b"Mask") || f.dic.contiene(b"SMask")) && c.niveles > 0 && c.ancho * c.alto >= 1 << 18 {
                // JPEG grande o tira ancha: media exacta por bloques de 2×2, 4×4 u 8×8 si la imagen sobra respecto a la pantalla.
                let sobra = (c.ancho as f64 / pu).min(c.alto as f64 / pv);
                let r = ((sobra / 1.25).log2().floor() as i32).clamp(0, c.niveles as i32) as u32;
                if r > 0 {
                    red = r;
                    let mut g = f.clone();
                    poner_parametro(self.doc, &mut g.dic, b"Reduccion", Objeto::Entero(red as i64))?;
                    reducida = Some(g);
                }
            }
        }
        let f = reducida.as_ref().unwrap_or(f);
        let abrir = |s: &mut Self| -> Resultado<Option<Box<dyn Origen + Send>>> {
            match datos.clone() {
                Some(d) => Ok(Some(Box::new(Propio::new(d)))),
                None => match imagen::abrir(doc, f) {
                    Ok(o) => Ok(Some(o)),
                    Err(_) => {
                        s.avisos.insert("imagen con un filtro que aún no se lee");
                        Ok(None)
                    }
                },
            }
        };
        let propias = jpeg.map(|c| (c.ancho.div_ceil(1 << red), c.alto.div_ceil(1 << red)));
        let Some(info) = Imagen::new(doc, &f.dic, espacio, propias) else { return Ok(None) };
        let (w, h) = (info.ancho, info.alto);
        // Tolerancia de subpíxel (< 1e-3 px en toda la imagen) frente al ruido de coma flotante de Word/InDesign.
        let recto = m.b.abs() < 1e-3 && m.c.abs() < 1e-3 && m.a != 0.0 && m.d != 0.0;
        let girado = m.a.abs() < 1e-3 && m.d.abs() < 1e-3 && m.b != 0.0 && m.c != 0.0;
        let m_limpia = if recto {
            Matriz::new(m.a, 0.0, 0.0, m.d, m.e, m.f)
        } else if girado {
            Matriz::new(0.0, m.b, m.c, 0.0, m.e, m.f)
        } else {
            *m
        };
        let en_alfa = |t: Textura| -> Textura {
            let Some(reves) = alfa else { return t };
            let n = t.niveles.into_iter().map(|mut n| {
                if let Texeles::Bytes(v) = &mut n.t {
                    // El alfa propio solo dice si la celda cae dentro de la imagen.
                    v.iter_mut().for_each(|p| *p = [0, 0, 0, if p[3] == 0 { 0 } else if reves { 255 - p[0] } else { p[0] }]);
                }
                n
            });
            Textura { niveles: n.collect() }
        };
        let hay_def = self.defectos().hay_alguno();
        let cs_propio = alfa.is_some()
            || (!hay_def && cs.is_none_or(|o| o.como_nombre().is_none_or(|n| Espacio::de_nombre(n.bytes()).is_some())));
        let cacheable_doc = datos.is_none() && cs_propio;
        let repetida_img = clave.is_some_and(|r| {
            !self.cache.vistas_img.insert(r)
                || (cacheable_doc && self.fuentes.cache().doc.registrar_imagen_vista(r))
        });
        let reducir_directo = (recto || girado)
            && ((w * h > IMAGEN_CHICA && w as f64 >= pu && h as f64 >= pv)
                || (!repetida_img && w * h >= 1 << 20 && w as f64 >= pu * 1.5 && h as f64 >= pv * 1.5));
        if reducir_directo {
            // Derecha a la rejilla de la página (y transpuesta si viene girada, para copiar 1:1).
            let c = Caja::new(0.0, 0.0, 1.0, 1.0).por(&m_limpia);
            let Some((x, y, nx, ny)) = enteros(&c, self.destino.marco) else { return Ok(None) };
            let (x, y) = (x as f64, y as f64);
            let (wf, hf) = (w as f64, h as f64);
            let (ex, ey) = if recto {
                (Eje { n: nx, a: m_limpia.a / wf, b: m_limpia.e - x }, Eje { n: ny, a: -m_limpia.d / hf, b: m_limpia.d + m_limpia.f - y })
            } else {
                (Eje { n: ny, a: m_limpia.b / wf, b: m_limpia.f - y }, Eje { n: nx, a: -m_limpia.c / hf, b: m_limpia.c + m_limpia.e - x })
            };
            let Some(o) = abrir(self)? else { return Ok(None) };
            let t = en_alfa(info.reducir(o, &ex, &ey, self.reparto)?);
            let t = if girado { t.transponer(self.reparto) } else { t };
            return Ok(Some(Arc::new(Colocada::directa(Arc::new(t), Matriz::mover(-x, -y)))));
        }
        // Entera si es pequeña; si no (>= 512 Kpx), a unos dos texeles por píxel (y cacheable si se repite).
        let entre = |n: usize, p: f64| if w * h >= 1 << 19 { ((n as f64 / (2.0 * p)) as usize).max(1) } else { 1 };
        let entre = (entre(w, pu), entre(h, pv));
        let clave_img = clave.filter(|_| !hay_def || alfa.is_some()).map(|r| (r, alfa, red, entre.0, entre.1));
        let t = match clave_img.and_then(|k| self.cache.imagenes.get(&k)) {
            Some(t) => t.clone(),
            None => {
                let en_doc = clave_img.filter(|_| cacheable_doc).and_then(|k| self.fuentes.cache().doc.imagen(k));
                let t = match en_doc {
                    Some(t) => t,
                    None => {
                        let Some(o) = abrir(self)? else { return Ok(None) };
                        let chica = w * h < 1 << 16;
                        let reparto: Reparto = if chica { &uno_a_uno } else { self.reparto };
                        let t = Arc::new(en_alfa(info.cargar(o, entre, reparto)?));
                        if cacheable_doc && let Some(k) = clave_img {
                            self.fuentes.cache().doc.guardar_imagen(k, t.clone());
                        }
                        t
                    }
                };
                if let Some(k) = clave_img {
                    self.cache.peso_imagenes += t.bytes();
                    if self.cache.peso_imagenes > TOPE_IMAGENES {
                        self.cache.imagenes.clear();
                        self.cache.peso_imagenes = t.bytes();
                    }
                    self.cache.imagenes.insert(k, t.clone());
                }
                t
            }
        };
        Ok(Colocada::new(t, &m_limpia).map(|mut c| {
            c.suave = self.fino > 1;
            Arc::new(c) as Arc<dyn Pintor>
        }))
    }

    // --- Mosaicos ---

    /// Graba la celda de un mosaico en su espacio, a escala `s`. `None` si lleva algo atado a los píxeles.
    fn grabar_celda(&mut self, p: &Mosaico, s: f64, rgb: [f32; 3]) -> Resultado<Option<Arc<Celda>>> {
        if self.activos.contains(&p.clave) || self.nivel >= TOPE_NIVEL {
            self.avisos.insert("patrones que se contienen a sí mismos o demasiado anidados");
            return Ok(Some(Arc::new(Celda {
                lista: Default::default(),
                caja: Caja::new(0.0, 0.0, 1.0, 1.0),
                paso: (1.0, 1.0),
                recortar: false,
                media: OnceLock::new(),
            tablas: Default::default(),
            })));
        }
        let m = Matriz::escala(s);
        let caja = p.caja.por(&m);
        let mut e = Estado::new(m, caja);
        let sin_color = std::mem::replace(&mut self.sin_color, !p.color);
        if !p.color {
            e.relleno.rgb = rgb;
            e.trazo.rgb = rgb;
        }
        self.activos.push(p.clave);
        let r = self.aparte((0, 0, 0, 0), e, |i| {
            i.destino.celda = true;
            i.anidar(&p.flujo)
        });
        self.activos.pop();
        self.sin_color = sin_color;
        let (d, r) = r?;
        // Una celda que pesa demasiado se dibuja también de la otra manera.
        if r.is_err() || d.lista.fija {
            return Ok(None);
        }
        let mut toca = Caja::VACIA;
        for op in &d.lista.ops {
            match op {
                Op::Pintar(g, _) => toca = toca.unir(&g.caja),
                Op::Patron(p) => toca = toca.unir(&p.geo.caja),
                _ => {}
            }
        }
        let recortar = !toca.es_vacia() && !caja.crecer(1e-9 * caja.ancho().max(caja.alto())).contiene(&toca);
        Ok(Some(Arc::new(Celda {
            lista: d.lista,
            caja,
            paso: (p.paso.0 * s, p.paso.1 * s),
            recortar,
            media: OnceLock::new(),
            tablas: Default::default(),
        })))
    }

    /// Un mosaico cuya celda lleva grupos, imágenes o sombreados: copia a copia si son pocas, y si no,
    /// dibujada una vez y repetida.
    fn mosaico_atado(&mut self, t: &Trayecto, regla: Regla, u: &Uso, p: &Mosaico, alfa: f32) -> Resultado<()> {
        if self.atado() || self.activos.contains(&p.clave) || self.nivel >= TOPE_NIVEL {
            return Ok(());
        }
        let visible = t.caja().cortar(&self.estado.visible);
        let Some(inv) = u.m.inversa() else { return Ok(()) };
        if visible.es_vacia() {
            return Ok(());
        }
        let c = visible.por(&inv);
        let eje = |a0: f64, a1: f64, b0: f64, b1: f64, s: f64| (((a0 - b1) / s).ceil(), ((a1 - b0) / s).floor());
        let (i0, i1) = eje(c.x0, c.x1, p.caja.x0, p.caja.x1, p.paso.0);
        let (j0, j1) = eje(c.y0, c.y1, p.caja.y0, p.caja.y1, p.paso.1);
        let copias = (i1 - i0 + 1.0).max(0.0) * (j1 - j0 + 1.0).max(0.0);
        let lado = (u.m.det() * p.caja.ancho() * p.caja.alto()).abs().sqrt();
        if copias > 64.0 && lado < 2048.0 {
            let Some(pintor) = self.celda_en_textura(u, p)? else { return Ok(()) };
            return self.pintar_con(t, regla, pintor, alfa);
        }
        if copias > 1e6 {
            return Ok(());
        }
        let (t, u_m, rgb) = (t.clone(), u.m, u.rgb);
        self.en_grupo(&t.caja(), alfa, |s| {
            s.recortar(&t, regla)?;
            if !p.color {
                s.estado.relleno.rgb = rgb;
                s.estado.trazo.rgb = rgb;
            }
            let sin_color = std::mem::replace(&mut s.sin_color, !p.color);
            s.activos.push(p.clave);
            let mut r = Ok(());
            for j in j0 as i64..=j1 as i64 {
                for i in i0 as i64..=i1 as i64 {
                    let m = u_m.tras(&Matriz::mover(i as f64 * p.paso.0, j as f64 * p.paso.1));
                    if r.is_ok() && p.caja.por(&m).toca(&s.estado.visible) {
                        r = s.directo(&p.flujo, m, &p.caja);
                    }
                }
            }
            s.activos.pop();
            s.sin_color = sin_color;
            r
        })
    }

    /// La celda dibujada a la escala a la que se ve, para repetirla.
    fn celda_en_textura(&mut self, u: &Uso, p: &Mosaico) -> Resultado<Option<Arc<dyn Pintor>>> {
        let Some(inv) = u.m.inversa() else { return Ok(None) };
        let (px, py) = (p.paso.0.abs(), p.paso.1.abs());
        let solapa = p.caja.ancho() > px * (1.0 + 1e-6) || p.caja.alto() > py * (1.0 + 1e-6);
        if !solapa {
            let (w, h) = (u.m.a.hypot(u.m.b) * p.caja.ancho(), u.m.c.hypot(u.m.d) * p.caja.alto());
            let n = |v: f64| (v * 2.0).ceil().clamp(1.0, 4096.0) as usize;
            let marco = (0, 0, n(w), n(h));
            let m = Matriz::new(
                marco.2 as f64 / p.caja.ancho(),
                0.0,
                0.0,
                -(marco.3 as f64) / p.caja.alto(),
                -p.caja.x0 * marco.2 as f64 / p.caja.ancho(),
                p.caja.y1 * marco.3 as f64 / p.caja.alto(),
            );
            let mut e = Estado::new(m, caja_de(marco));
            let sin_color = std::mem::replace(&mut self.sin_color, !p.color);
            if !p.color {
                e.relleno.rgb = u.rgb;
                e.trazo.rgb = u.rgb;
            }
            self.activos.push(p.clave);
            let r = self.aparte(marco, e, |s| s.directo(&p.flujo, m, &p.caja));
            self.activos.pop();
            self.sin_color = sin_color;
            let (d, r) = r?;
            r?;
            let c = d.capa_final(self.reparto)?;
            return Ok(Some(Arc::new(Repetida { c, inv, m, caja: p.caja, paso: p.paso })));
        }
        // Celdas que se solapan: dibujamos la celda entera con escala exacta respecto al paso
        // y plegamos todas las copias vecinas sobre un único periodo `sw × sh`.
        let (wp, hp) = (u.m.a.hypot(u.m.b) * px, u.m.c.hypot(u.m.d) * py);
        let rx = (p.caja.ancho() / px).max(1.0);
        let ry = (p.caja.alto() / py).max(1.0);
        let sw = (wp * 2.0).ceil().clamp(1.0, (4096.0 / rx).floor().max(1.0)) as usize;
        let sh = (hp * 2.0).ceil().clamp(1.0, (4096.0 / ry).floor().max(1.0)) as usize;
        let tw = (sw as f64 * rx).ceil().clamp(1.0, 4096.0) as usize;
        let th = (sh as f64 * ry).ceil().clamp(1.0, 4096.0) as usize;
        let (sx, sy) = (sw as f64 / px, sh as f64 / py);
        let marco = (0, 0, tw, th);
        let m = Matriz::new(sx, 0.0, 0.0, -sy, -p.caja.x0 * sx, p.caja.y0 * sy + th as f64);
        let mut e = Estado::new(m, caja_de(marco));
        let sin_color = std::mem::replace(&mut self.sin_color, !p.color);
        if !p.color {
            e.relleno.rgb = u.rgb;
            e.trazo.rgb = u.rgb;
        }
        self.activos.push(p.clave);
        let r = self.aparte(marco, e, |s| s.directo(&p.flujo, m, &p.caja));
        self.activos.pop();
        self.sin_color = sin_color;
        let (d, r) = r?;
        r?;
        let c = d.capa_final(self.reparto)?;
        let Some(mut per) = Capa::new(0, 0, sw, sh) else { return Ok(None) };
        let nbx = tw.div_ceil(sw);
        let nby = th.div_ceil(sh);
        for l in (0..nby).rev() {
            for k in (0..nbx).rev() {
                for dy in 0..sh {
                    let ty_abajo = l * sh + (sh - 1 - dy);
                    if ty_abajo >= th {
                        continue;
                    }
                    let ty = th - 1 - ty_abajo;
                    let fila_src = &c.px[ty * tw..][..tw];
                    let fila_dst = &mut per.px[dy * sw..][..sw];
                    let tx0 = k * sw;
                    let limite = sw.min(tw.saturating_sub(tx0));
                    for dx in 0..limite {
                        let s = fila_src[tx0 + dx];
                        if s[3] <= 0.0 {
                            continue;
                        }
                        let inv_a = 1.0 - s[3];
                        let dst = &mut fila_dst[dx];
                        for ch in 0..4 {
                            dst[ch] = s[ch] + dst[ch] * inv_a;
                        }
                    }
                }
            }
        }
        let m_per = Matriz::new(sx, 0.0, 0.0, -sy, -p.caja.x0 * sx, (p.caja.y0 + py) * sy);
        let caja_per = Caja::new(p.caja.x0, p.caja.y0, p.caja.x0 + px, p.caja.y0 + py);
        Ok(Some(Arc::new(Repetida { c: per, inv, m: m_per, caja: caja_per, paso: p.paso })))
    }

    /// Un relleno de mosaico ya dibujado, para usarlo como color de una máscara de imagen.
    fn mosaico_en_capa(&mut self, t: &Trayecto, u: &Arc<Uso>) -> Resultado<Option<Arc<dyn Pintor>>> {
        let Some(marco) = enteros(&t.caja().cortar(&self.estado.visible), self.destino.marco) else { return Ok(None) };
        let mut e = Estado::limpio(&self.estado);
        e.visible = caja_de(marco);
        let mut r = Trayecto::new();
        r.rectangulo(&e.visible);
        let (d, q) = self.aparte(marco, e, |s| s.rellenar_patron(&r, Regla::NoNulo, u, 1.0))?;
        q?;
        Ok(Some(Arc::new(EnCapa(d.capa_final(self.reparto)?))))
    }
}

fn caja_de((x, y, w, h): Marco) -> Caja {
    Caja::new(x as f64, y as f64, (x + w) as f64, (y + h) as f64)
}

struct EnCapa(Capa);

impl Pintor for EnCapa {
    fn fila(&self, x0: usize, y: usize, sal: &mut [raster::Px]) {
        crate::sombreado::de_capa(&self.0, x0, y, sal);
    }
}

/// Una celda en textura que se repite.
struct Repetida {
    c: Capa,
    /// De píxeles al espacio del patrón.
    inv: Matriz,
    /// Del espacio del patrón a texeles.
    m: Matriz,
    caja: Caja,
    paso: (f64, f64),
}

impl Pintor for Repetida {
    fn fila(&self, x0: usize, y: usize, sal: &mut [raster::Px]) {
        // De píxeles a pasos desde la esquina de la celda, y de lo que sobra de un paso a texeles.
        let (px, py) = self.paso;
        let a = Matriz::new(1.0 / px, 0.0, 0.0, 1.0 / py, -self.caja.x0 / px, -self.caja.y0 / py).tras(&self.inv);
        let b = self.m.tras(&Matriz::new(px.abs(), 0.0, 0.0, py.abs(), self.caja.x0, self.caja.y0));
        let muestras: [Punto; 16] = std::array::from_fn(|k| {
            a.vector(Punto::new((k % 4) as f64 * 0.25 + 0.125, (k / 4) as f64 * 0.25 + 0.125))
        });
        let (ancho, alto) = (self.c.ancho as f64, self.c.alto as f64);
        // Sin giro, si toda la fila cae en el hueco entre copias de la celda, no hay nada que muestrear.
        if a.b == 0.0 && a.c == 0.0 && b.b == 0.0 && b.c == 0.0 {
            let v0 = a.d * y as f64 + a.f;
            let v1 = a.d * (y as f64 + 1.0) + a.f;
            if (v1 - v0).abs() < 1.0 && v0.floor() == v1.floor() {
                let norm = |v: f64| if py < 0.0 { v.ceil() - v } else { v - v.floor() };
                let (q0, q1) = (b.d * norm(v0) + b.f, b.d * norm(v1) + b.f);
                if (q0 < 0.0 && q1 < 0.0) || (q0 >= alto && q1 >= alto) {
                    sal.fill([0.0; 4]);
                    return;
                }
            }
        }
        for (i, s) in sal.iter_mut().enumerate() {
            let mut c = [0.0f32; 4];
            let p = a.aplicar(Punto::new((x0 + i) as f64, y as f64));
            for d in &muestras {
                let (u, v) = (p.x + d.x, p.y + d.y);
                // Con paso negativo, lo que sobra se cuenta desde el otro lado.
                let u = if px < 0.0 { u.ceil() - u } else { u - u.floor() };
                let v = if py < 0.0 { v.ceil() - v } else { v - v.floor() };
                let q = b.aplicar(Punto::new(u, v));
                if q.x >= 0.0 && q.y >= 0.0 && q.x < ancho && q.y < alto {
                    let t = self.c.px[q.y as usize * self.c.ancho + q.x as usize];
                    (0..4).for_each(|k| c[k] += t[k]);
                }
            }
            *s = if c[3] > 0.0 {
                let [r, g, b] = raster::desmultiplicar(c);
                [r, g, b, c[3] / 16.0]
            } else {
                [0.0; 4]
            };
        }
    }
}

/// Añade un parámetro para el último filtro de una imagen, conservando los que haya.
fn poner_parametro(doc: &Documento, d: &mut Dic, clave: &[u8], v: Objeto) -> Resultado<()> {
    let filtros = d.get(b"Filter").map(|o| doc.resolver(o)).transpose()?;
    let n = filtros.and_then(|f| f.como_array().map(|a| a.len())).unwrap_or(1).max(1);
    let mut todos = match d.get(b"DecodeParms").map(|o| doc.resolver(o)).transpose()?.as_deref() {
        Some(Objeto::Array(a)) => a.clone(),
        Some(o) => vec![o.clone()],
        None => vec![],
    };
    todos.resize(n, Objeto::Nulo);
    let mut p = match &*doc.resolver(&todos[n - 1])? {
        Objeto::Dic(p) => p.clone(),
        _ => Dic::default(),
    };
    p.poner(Nombre::new(clave), v);
    todos[n - 1] = Objeto::Dic(p);
    d.poner(Nombre::new(b"DecodeParms"), Objeto::Array(todos));
    Ok(())
}
