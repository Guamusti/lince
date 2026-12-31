//! Bucle del intérprete sobre los content streams, leídos en streaming.

use std::cell::Cell;
use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;

use filtros::{
    A85, Bytes, ErrorFiltro, Fax, FlateParalelo, Golpe, Hex, Lzw, Origen, Parametros, ParametrosFax, Predictor, Propio,
    Tiradas, inflar_con_sobrante, leer_todo,
};
use raster::{
    Caja, Extra, Matriz, Mezcla, Op, Pluma, Punto, Regla, Remate, Reparto, Taller, Tinta, Trayecto, Union, trazar,
};
use sintaxis::{ComoOrigen, Dic, Documento, Flujo, Lector, Lexer, Nombre, Objeto, Pagina, Parser, Ref, Resultado, Token};

use crate::capas::Ocultos;
use crate::color::Espacio;
use crate::estado::Estado;
use crate::fuente::{CacheDoc, CacheFuentes};
use crate::grabar::{Destino, grabar_recorte};
use crate::imagen;
use crate::objetos::Cache;
use crate::texto::Fuentes;

/// Profundidad máxima de `q` anidados; los que pasen se cuentan pero no guardan estado.
const TOPE_Q: usize = 1 << 18;
/// Operandos máximos acumulados antes de un operador (los de más se descartan).
const TOPE_OPERANDOS: usize = 1 << 16;
/// Subpaths que se trazan de una vez: un path con más se traza por trozos (si es opaco).
pub const SUBS_TRAZO: usize = 4096;

/// Bytes de una imagen en línea ya decodificada.
const TOPE_EN_LINEA: usize = 256 << 20;

/// Lo que la página usa y el motor aún no dibuja. Ordenado, sin repetir.
pub type Avisos = BTreeSet<&'static str>;

/// Los content streams de la página, uno tras otro, separados por un blanco.
pub struct Contenidos<'a> {
    doc: &'a Documento,
    flujos: Vec<Flujo>,
    siguiente: usize,
    actual: Option<Box<dyn Origen + Send>>,
    roto: bool,
}

impl<'a> Contenidos<'a> {
    pub fn new(doc: &'a Documento, flujos: Vec<Flujo>) -> Self {
        Contenidos { doc, flujos, siguiente: 0, actual: None, roto: false }
    }

    /// Abre el stream que sigue. `false` si no hay más.
    fn abrir_siguiente(&mut self) -> bool {
        let Some(f) = self.flujos.get(self.siguiente) else { return false };
        self.siguiente += 1;
        match self.doc.abrir_flujo(f) {
            Ok(o) => self.actual = Some(o),
            Err(_) => self.roto = true,
        }
        true
    }
}

impl Origen for Contenidos<'_> {
    fn leer(&mut self, buf: &mut [u8]) -> Result<usize, ErrorFiltro> {
        loop {
            if let Some(o) = self.actual.as_mut() {
                match o.leer(buf) {
                    Ok(0) => self.actual = None,
                    Ok(n) => return Ok(n),
                    Err(_) => {
                        // Un stream roto no tumba la página: se sigue con el siguiente.
                        self.roto = true;
                        self.actual = None;
                    }
                }
                if !buf.is_empty() && self.siguiente < self.flujos.len() {
                    buf[0] = b'\n';
                    return Ok(1);
                }
            }
            if !self.abrir_siguiente() {
                return Ok(0);
            }
        }
    }

    fn anexar(&mut self, buf: &mut Vec<u8>, n: usize, quiere: usize) -> Result<usize, ErrorFiltro> {
        let mut k = 0;
        while k < quiere {
            if let Some(o) = self.actual.as_mut() {
                // Uno grande que empieza ahora se puede leer mejor de otra manera.
                if k > 0 && o.en_paralelo().is_some() {
                    break;
                }
                match o.anexar(buf, n + k, quiere - k) {
                    Ok(l) if l > 0 => {
                        k += l;
                        continue;
                    }
                    Ok(_) => {}
                    Err(_) => self.roto = true,
                }
                self.actual = None;
                if self.siguiente < self.flujos.len() {
                    if buf.len() == n + k {
                        buf.push(0);
                    }
                    buf[n + k] = b'\n';
                    k += 1;
                }
            }
            if !self.abrir_siguiente() {
                break;
            }
        }
        Ok(k)
    }

    fn en_paralelo(&mut self) -> Option<&mut FlateParalelo> {
        if self.siguiente == 0 {
            self.abrir_siguiente();
        }
        self.actual.as_mut()?.en_paralelo()
    }
}

/// Contenidos cortos que se guardan descomprimidos, y cuántos bytes en total: un formulario se puede
/// ejecutar miles de veces.
const CONTENIDO_CORTO: usize = 128 << 10;
const TOPE_CONTENIDOS: usize = 32 << 20;

/// Un content stream guardado, o el principio de uno que no cabe y lo que le sigue.
pub struct Guardado<'a> {
    datos: Arc<Vec<u8>>,
    pos: usize,
    resto: Option<Contenidos<'a>>,
}

impl Guardado<'_> {
    fn vacio() -> Self {
        Self { datos: Arc::new(Vec::new()), pos: 0, resto: None }
    }
}

/// Formulario directo pendiente de apilarse en el bucle iterativo de [`Interprete::ejecutar_guardado`].
pub(crate) struct PendienteDirecto {
    pub clave: Option<Ref>,
    pub flujo: Flujo,
    pub ctm: Matriz,
    pub bbox: Caja,
    pub grupo: bool,
}

struct MarcoDirecto<'a> {
    parser: Parser<Guardado<'a>>,
    clave: Option<Ref>,
    recursos: Option<Arc<Objeto>>,
    base: Matriz,
    pila: Vec<(Estado, bool)>,
    grabado: bool,
    perdidos: usize,
    trayecto: Trayecto,
    recorte: Option<Regla>,
    ops: Operandos,
}

impl Origen for Guardado<'_> {
    fn leer(&mut self, buf: &mut [u8]) -> Result<usize, ErrorFiltro> {
        let n = buf.len().min(self.datos.len() - self.pos);
        if n == 0 {
            return self.resto.as_mut().map_or(Ok(0), |r| r.leer(buf));
        }
        buf[..n].copy_from_slice(&self.datos[self.pos..self.pos + n]);
        self.pos += n;
        Ok(n)
    }
}

/// Contenidos ya descomprimidos, por objeto.
#[derive(Default)]
pub struct Guardados {
    v: HashMap<Ref, Arc<Vec<u8>>>,
    peso: usize,
}

impl Guardados {
    pub(crate) fn abrir<'a>(&mut self, doc: &'a Documento, f: &Flujo, compartida: &CacheDoc) -> Guardado<'a> {
        if let Some(r) = f.objeto {
            if let Some(d) = self.v.get(&r) {
                return Guardado { datos: d.clone(), pos: 0, resto: None };
            }
            if let Some(d) = compartida.contenido(r) {
                let n = d.len();
                if self.peso + n <= TOPE_CONTENIDOS {
                    self.peso += n + 64;
                    self.v.insert(r, d.clone());
                }
                return Guardado { datos: d, pos: 0, resto: None };
            }
        }
        let mut c = Contenidos::new(doc, vec![f.clone()]);
        let mut d = vec![0; 4 << 10];
        let mut n = 0;
        let acaba = loop {
            if n == d.len() {
                if n >= CONTENIDO_CORTO {
                    break false;
                }
                d.resize(n * 2, 0);
            }
            match c.leer(&mut d[n..]) {
                Ok(0) => break true,
                Ok(k) => n += k,
                Err(_) => break false,
            }
        };
        d.truncate(n);
        d.shrink_to_fit();
        let datos = Arc::new(d);
        if !acaba {
            return Guardado { datos, pos: 0, resto: Some(c) };
        }
        if let Some(r) = f.objeto {
            compartida.guardar_contenido(r, datos.clone());
            if self.peso + n <= TOPE_CONTENIDOS {
                self.peso += n + 64;
                self.v.insert(r, datos.clone());
            }
        }
        Guardado { datos, pos: 0, resto: None }
    }
}

fn flujos_de(doc: &Documento, contents: Option<&Objeto>) -> Resultado<Vec<Flujo>> {
    let Some(c) = contents else { return Ok(vec![]) };
    let v = doc.resolver(c)?;
    Ok(match &*v {
        Objeto::Flujo(f) => vec![f.clone()],
        Objeto::Array(a) => {
            let mut sal = Vec::with_capacity(a.len());
            for x in a {
                if let Objeto::Flujo(f) = &*doc.resolver(x)? {
                    sal.push(f.clone());
                }
            }
            sal
        }
        _ => vec![],
    })
}

/// Operandos de un operador: los números por un lado y lo demás por otro, cada uno en su orden.
#[derive(Default)]
pub struct Operandos {
    pub nums: Vec<f64>,
    pub objs: Vec<Objeto>,
}

impl Operandos {
    #[inline]
    fn limpiar(&mut self) {
        self.nums.clear();
        if !self.objs.is_empty() {
            self.objs.clear();
        }
    }

    fn poner(&mut self, o: Objeto) {
        if self.nums.len() + self.objs.len() >= TOPE_OPERANDOS {
            self.limpiar();
        }
        match o.como_numero() {
            Some(v) => self.nums.push(v),
            None => self.objs.push(o),
        }
    }

    /// Los últimos `K` números, o `None` si falta alguno o no es finito.
    #[inline]
    fn ultimos<const K: usize>(&self) -> Option<[f64; K]> {
        let r = *self.nums.last_chunk::<K>()?;
        r.iter().all(|v| v.is_finite()).then_some(r)
    }
}

/// Lo que hace el primer operador que pinta en un trozo de página.
pub enum Cabecera {
    /// Nada especial.
    No,
    /// Pinta un path que empezó en un trozo anterior: hay que apartarlo.
    Espera,
    /// Apartado: lo que este trozo añade al path, cómo se pinta y el estado de entonces.
    Hecha(Trayecto, Option<Regla>, bool, Box<Estado>),
}

pub struct Interprete<'a> {
    pub doc: &'a Documento,
    pub reparto: Reparto<'a>,
    pub destino: Destino,
    pub estado: Estado,
    /// Estados guardados, y si su `q` se ha grabado en la lista (solo hace falta si hay recortes).
    pub pila: Vec<(Estado, bool)>,
    pub grabado: bool,
    pub q_perdidos: usize,
    pub trayecto: Trayecto,
    /// Recorte pendiente de `W`: se aplica tras el siguiente operador de pintado.
    pub recorte: Option<Regla>,
    pub ops: Operandos,
    pub recursos: Option<Arc<Objeto>>,
    /// Mientras se graba un formulario para otras páginas: los recursos de esta, y si los ha usado.
    pub ajenos: Option<(Option<Arc<Objeto>>, Cell<bool>)>,
    /// Matriz con la que empieza el content stream en curso: los patrones van respecto a ella.
    pub base: Matriz,
    /// Streams abiertos unos dentro de otros, y los objetos de los que salen.
    pub nivel: usize,
    pub activos: Vec<Ref>,
    /// Grupos de máscara suave en evaluación activa (separado de `activos` para permitir que una máscara dibuje el Form enmascarado).
    pub mascaras_activas: Vec<Ref>,
    /// Cuando `ejecutar_guardado` está activo, los Forms directos se ejecutan en su bucle iterativo sin gastar pila de CPU.
    pub(crate) en_bucle_guardado: bool,
    pub(crate) siguiente_directo: Option<PendienteDirecto>,
    /// En un mosaico sin color propio, los operadores de color no hacen nada.
    pub sin_color: bool,
    pub cache: Cache,
    pub fuentes: Fuentes<'a>,
    /// Memoria de los trazos, que se reaprovecha.
    taller: (Taller, Trayecto),
    pub ocultos: Arc<Ocultos>,
    /// Si se interpreta un trozo de la página, qué pasa con el path que venía a medias.
    pub cabecera: Cabecera,
    /// Tareas que `reparto` puede llevar a la vez.
    pub hilos: usize,
    /// Si los grupos con modos de fusión se componen en píxeles más finos, y cuánto lo son los de ahora.
    pub fusion_fina: bool,
    pub fino: usize,
    /// Contenido marcado abierto: si cada uno esconde lo que lleva dentro.
    pub(crate) marcas: Vec<bool>,
    /// Caché de `self.marcas.contains(&true)` para no recorrer `marcas` en cada operador.
    pub oculta: bool,
    pub avisos: Avisos,
    /// Para reanudar el reparto después de una operación que requiere el intérprete completo.
    pub pausa: Pausa,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Pausa {
    No,
    Pedida,
    /// Se ha elegido un patrón. Esperar a que se restaure el estado gráfico.
    Patron,
    Ya,
}

impl<'a> Interprete<'a> {
    pub fn new(
        doc: &'a Documento,
        fuentes: &'a CacheFuentes,
        reparto: Reparto<'a>,
        base: Matriz,
        ancho: usize,
        alto: usize,
        ocultos: Arc<Ocultos>,
    ) -> Self {
        let visible = Caja::new(0.0, 0.0, ancho as f64, alto as f64);
        let destino = Destino::pagina(ancho, alto, fuentes.talleres.clone());
        Self::con(doc, Fuentes::new(fuentes), reparto, destino, Estado::new(base, visible), base, ocultos)
    }

    pub fn con(
        doc: &'a Documento,
        fuentes: Fuentes<'a>,
        reparto: Reparto<'a>,
        destino: Destino,
        estado: Estado,
        base: Matriz,
        ocultos: Arc<Ocultos>,
    ) -> Self {
        Self {
            doc,
            reparto,
            destino,
            estado,
            pila: Vec::new(),
            grabado: false,
            q_perdidos: 0,
            trayecto: Trayecto::new(),
            recorte: None,
            ops: Operandos::default(),
            recursos: None,
            ajenos: None,
            base,
            nivel: 0,
            activos: Vec::new(),
            mascaras_activas: Vec::new(),
            en_bucle_guardado: false,
            siguiente_directo: None,
            sin_color: false,
            cache: Cache::default(),
            fuentes,
            taller: Default::default(),
            ocultos,
            cabecera: Cabecera::No,
            hilos: 1,
            fusion_fina: false,
            fino: 1,
            marcas: Vec::new(),
            oculta: false,
            avisos: Avisos::new(),
            pausa: Pausa::No,
        }
    }

    #[inline]
    fn num(&self) -> Option<f64> {
        self.ops.nums.last().copied().filter(|v| v.is_finite())
    }

    #[inline]
    fn punto(&self, x: f64, y: f64) -> Punto {
        self.estado.ctm.aplicar(Punto::new(x, y))
    }

    pub fn guardar(&mut self) {
        if self.pila.len() < TOPE_Q {
            self.pila.push((self.estado.clone(), self.grabado));
            self.grabado = false;
        } else {
            self.q_perdidos += 1;
        }
    }

    pub fn restaurar(&mut self) -> Resultado<()> {
        if self.q_perdidos > 0 {
            self.q_perdidos -= 1;
        } else if let Some((e, g)) = self.pila.pop() {
            self.estado = e;
            if self.grabado {
                self.destino.op(Op::Restaurar, self.reparto)?;
            }
            self.grabado = g;
        }
        Ok(())
    }

    /// Recorta con un path en píxeles.
    pub fn recortar(&mut self, t: &Trayecto, regla: Regla) -> Resultado<()> {
        if !self.grabado {
            self.destino.lista.ops.push(Op::Guardar);
            self.grabado = true;
        }
        let g = grabar_recorte(&mut self.destino.lista, t, regla);
        let caja = g.map_or(Caja::VACIA, |g| g.caja);
        self.estado.visible = self.estado.visible.cortar(&caja);
        self.estado.recto &= g.is_some_and(|g| g.forma == raster::Forma::Rect) && t.es_rectangulo();
        if self.destino.lista.ops.len().is_multiple_of(256) {
            self.destino.revisar(self.reparto)?;
        }
        Ok(())
    }

    /// Pinta un path (en píxeles) con el color vigente. `k` es un alfa de más.
    fn pintar_color(&mut self, t: &Trayecto, regla: Regla, trazo: bool, k: f32) -> Resultado<()> {
        let e = &self.estado;
        let (c, alfa) = if trazo { (&e.trazo, e.alfa_trazo * k) } else { (&e.relleno, e.alfa_relleno * k) };
        if let Some(u) = c.patron.clone() {
            return self.rellenar_patron(t, regla, &u, alfa);
        }
        if c.espacio.es_nada() {
            return Ok(());
        }
        let rgb = c.rgb;
        let lisa = e.mezcla == Mezcla::Normal && e.mascara.is_none();
        let caja_t = t.caja();
        let tapa_recorte = t.es_rectangulo()
            && caja_t.x0 <= e.visible.x0 + 1e-6
            && caja_t.y0 <= e.visible.y0 + 1e-6
            && caja_t.x1 >= e.visible.x1 - 1e-6
            && caja_t.y1 >= e.visible.y1 - 1e-6;
        if lisa && !self.destino.celda && !tapa_recorte && self.destino.lista.menudo(t, rgb, alfa) {
            return self.destino.quiza(self.reparto);
        }
        let extra = if e.mezcla != Mezcla::Normal || e.mascara.is_some() {
            let mezcla = e.mezcla;
            if e.mascara.is_some() {
                self.destino.lista.fija |= self.destino.celda;
            }
            self.destino.lista.funde |= mezcla != Mezcla::Normal;
            Some(Arc::new(Extra { pintor: None, mezcla, mascara: self.mascara()? }))
        } else {
            None
        };
        if let Some(g) = self.destino.lista.geo(t, regla) {
            self.destino.op(Op::Pintar(g, Tinta { rgb, alfa, extra }), self.reparto)?;
        }
        Ok(())
    }

    pub fn rellenar_path(&mut self, t: &Trayecto, regla: Regla) -> Resultado<()> {
        if !t.caja().toca(&self.estado.visible) {
            return Ok(());
        }
        self.pintar_color(t, regla, false, 1.0)
    }

    /// Un trazo de longitud cero: con remate redondo es un disco, y si no, nada. Los de menos de un
    /// píxel se graban como discos, sin pasar por polígonos. `false` si va por el camino normal.
    fn punto_suelto(&mut self, c: Punto) -> Resultado<bool> {
        let e = &self.estado;
        let r = e.pluma.grosor.abs() * e.ctm.escala_max() * 0.5;
        let vis = &e.visible;
        if e.pluma.remate != Remate::Redondo
            || !(vis.x0 - r <= c.x && c.x <= vis.x1 + r && vis.y0 - r <= c.y && c.y <= vis.y1 + r)
        {
            return Ok(true);
        }
        let normal = e.mascara.is_none() && e.mezcla == Mezcla::Normal && e.trazo.patron.is_none();
        if !(r > 0.0 && r < 0.499 && e.ctm.es_semejanza() && normal && !self.destino.celda) {
            return Ok(false);
        }
        let l = &mut self.destino.lista;
        let n = l.discos.len() as u32;
        l.discos.push([c.x as f32, c.y as f32]);
        // Con la misma tinta que el anterior, va en la misma operación.
        if let Some(Op::Discos(i, f, r2, ti)) = l.ops.last_mut()
            && *f == n
            && n - *i < 1024
            && *r2 == r as f32
            && ti.rgb == e.trazo.rgb
            && ti.alfa == e.alfa_trazo
        {
            *f += 1;
            return Ok(true);
        }
        let tinta = Tinta::lisa(e.trazo.rgb, e.alfa_trazo);
        self.destino.op(Op::Discos(n, n + 1, r as f32, tinta), self.reparto)?;
        Ok(true)
    }

    /// Si pintar dos veces en el mismo sitio con el color de trazo es como pintar una.
    pub fn trazo_simple(&self) -> bool {
        let e = &self.estado;
        e.alfa_trazo >= 1.0
            && e.mascara.is_none()
            && e.mezcla == Mezcla::Normal
            && e.trazo.patron.is_none()
            && !e.trazo.espacio.es_nada()
    }

    pub fn trazar_path(&mut self, t: &Trayecto) -> Resultado<()> {
        if let [(0, 2, _)] = t.subs[..]
            && t.puntos[0] == t.puntos[1]
            && self.punto_suelto(t.puntos[0])?
        {
            return Ok(());
        }
        let e = &self.estado;
        let margen = e.pluma.grosor.abs() * e.ctm.escala_max() * e.pluma.limite_inglete.max(1.5) + 1.0;
        if !t.caja().crecer(margen).toca(&e.visible) {
            return Ok(());
        }
        // Un path opaco con muchísimos subpaths se puede trazar por trozos: la unión es la misma.
        let paso = if self.trazo_simple() { SUBS_TRAZO } else { usize::MAX };
        let mut i = 0;
        let (mut taller, mut poli) = std::mem::take(&mut self.taller);
        while i < t.subs.len() {
            let f = i.saturating_add(paso).min(t.subs.len());
            poli.vaciar();
            let k = trazar(t, i..f, &self.estado.ctm, &self.estado.pluma, &self.estado.visible, &mut taller, &mut poli);
            if k > 0.0 {
                if !poli.marcado() {
                    crate::trozos::marcar_anillos_sueltos(&mut poli, &self.estado.ctm);
                }
                self.pintar_color(&poli, Regla::NoNulo, true, k as f32)?;
            }
            i = f;
        }
        poli.vaciar();
        self.taller = (taller, poli);
        Ok(())
    }

    /// Un segmento recto único (`m l S`) con línea continua y remate plano o cuadrado: sale
    /// directamente como un cuadrilátero convexo sin pasar por `trazar` ni `es_convexo`.
    fn trazar_segmento(&mut self, a: Punto, b: Punto) -> Resultado<bool> {
        let e = &self.estado;
        let pluma = &e.pluma;
        if !pluma.guiones.is_empty() || pluma.remate == Remate::Redondo || e.trazo.patron.is_some() {
            return Ok(false);
        }
        if e.trazo.espacio.es_nada() {
            return Ok(true);
        }
        let escala = e.ctm.escala_max();
        if !escala.is_finite() || !a.es_finito() || !b.es_finito() {
            return Ok(true);
        }
        let grosor = pluma.grosor.abs();
        let fina = grosor * escala == 0.0;
        if !(fina || e.ctm.es_semejanza()) {
            return Ok(false);
        }
        let r = if fina { 0.5 } else { grosor * escala * 0.5 };
        let (min_x, max_x) = if a.x <= b.x { (a.x, b.x) } else { (b.x, a.x) };
        let (min_y, max_y) = if a.y <= b.y { (a.y, b.y) } else { (b.y, a.y) };
        let margen = r * 1.5;
        let vis = &e.visible;
        if !(min_x - margen <= vis.x1 && max_x + margen >= vis.x0 && min_y - margen <= vis.y1 && max_y + margen >= vis.y0)
        {
            return Ok(true);
        }
        let (dx, dy) = (b.x - a.x, b.y - a.y);
        let s = dx * dx + dy * dy;
        let l = if s > 1e-200 && s < 1e200 { s.sqrt() } else { dx.hypot(dy) };
        let inv = 1.0 / l;
        let (ux, uy) = (dx * inv, dy * inv);
        let (nx, ny) = (-uy * r, ux * r);
        let ext = if pluma.remate == Remate::Cuadrado { r } else { 0.0 };
        let (p0x, p0y) = (a.x - ux * ext, a.y - uy * ext);
        let (p1x, p1y) = (b.x + ux * ext, b.y + uy * ext);
        let quad = [
            Punto::new(p0x + nx, p0y + ny),
            Punto::new(p1x + nx, p1y + ny),
            Punto::new(p1x - nx, p1y - ny),
            Punto::new(p0x - nx, p0y - ny),
        ];
        if !quad.iter().all(|p| p.es_finito()) {
            return Ok(false);
        }
        let rgb = e.trazo.rgb;
        let alfa = e.alfa_trazo;
        let extra = if e.mezcla != Mezcla::Normal || e.mascara.is_some() {
            let mezcla = e.mezcla;
            if e.mascara.is_some() {
                self.destino.lista.fija |= self.destino.celda;
            }
            self.destino.lista.funde |= mezcla != Mezcla::Normal;
            Some(Arc::new(Extra { pintor: None, mezcla, mascara: self.mascara()? }))
        } else {
            None
        };
        let g = self.destino.lista.geo_cuadrilatero(quad, Regla::NoNulo);
        self.destino.op(Op::Pintar(g, Tinta { rgb, alfa, extra }), self.reparto)?;
        Ok(true)
    }

    /// Si rellenar y trazar a la vez (`B`, `B*`, `b`, `b*`) necesita un grupo knockout (ISO 32000-1, 11.7.4.4).
    pub fn necesita_golpe(&self) -> bool {
        let e = &self.estado;
        e.alfa_trazo < 1.0
            || e.trazo.patron.is_some()
            || e.mezcla != Mezcla::Normal
            || e.mascara.is_some()
            || self.destino.lista.golpe
            || !e.pluma.guiones.is_empty()
    }

    /// Termina el path en curso: lo rellena, lo traza y aplica el recorte pendiente.
    pub fn pintar(&mut self, relleno: Option<Regla>, trazo: bool) -> Resultado<()> {
        if let Cabecera::Espera = self.cabecera {
            let t = std::mem::take(&mut self.trayecto);
            self.cabecera = Cabecera::Hecha(t, relleno, trazo, Box::new(self.estado.clone()));
            return Ok(());
        }
        if relleno.is_none()
            && trazo
            && self.recorte.is_none()
            && self.trayecto.subs.is_empty()
            && self.trayecto.puntos.len() == 2
        {
            let (p0, p1) = (self.trayecto.puntos[0], self.trayecto.puntos[1]);
            let hecho = if p0 == p1 { self.punto_suelto(p0)? } else { self.trazar_segmento(p0, p1)? };
            if hecho {
                self.trayecto.vaciar();
                return Ok(());
            }
        }
        self.trayecto.terminar();
        let mut t = std::mem::take(&mut self.trayecto);
        if let Some(r) = relleno {
            if trazo && self.necesita_golpe() {
                self.rellenar_y_trazar(&t, r)?;
            } else {
                self.rellenar_path(&t, r)?;
                if trazo {
                    self.trazar_path(&t)?;
                }
            }
        } else if trazo {
            self.trazar_path(&t)?;
        }
        if let Some(r) = self.recorte.take()
            && !t.is_empty()
        {
            self.recortar(&t, r)?;
        }
        t.vaciar();
        self.trayecto = t;
        Ok(())
    }

    /// Pone un color de un espacio de dispositivo (aplicando `/Default*` si los hay en `/Resources`).
    fn color(&mut self, espacio: Espacio, trazo: bool) {
        if self.sin_color {
            return;
        }
        let def = self.defectos();
        let sust = match espacio {
            Espacio::Gris => def.gris,
            Espacio::Rgb => def.rgb,
            Espacio::Cmyk => def.cmyk,
            _ => None,
        };
        let c = if trazo { &mut self.estado.trazo } else { &mut self.estado.relleno };
        let n = &self.ops.nums;
        if let Some(e) = sust {
            let k = e.componentes();
            c.rgb = e.rgb(&n[n.len().saturating_sub(k)..]);
            c.espacio = e;
            c.patron = None;
            return;
        }
        let k = espacio.componentes();
        c.rgb = espacio.rgb(&n[n.len().saturating_sub(k)..]);
        c.patron = None;
        // Casi siempre se repite el espacio: no hace falta reservar otro.
        if std::mem::discriminant(&*c.espacio) != std::mem::discriminant(&espacio) {
            c.espacio = Arc::new(espacio);
        }
    }

    /// `sc`, `scn` y los de trazo: un color del espacio vigente, o un patrón.
    fn color_vigente(&mut self, trazo: bool) {
        if self.sin_color {
            return;
        }
        let c = if trazo { &mut self.estado.trazo } else { &mut self.estado.relleno };
        let n = &self.ops.nums;
        if let Some(Objeto::Nombre(p)) = self.ops.objs.last() {
            let rgb = c.espacio.rgb(n);
            let p = p.clone();
            self.poner_patron(p.bytes(), rgb, trazo);
            if self.pausa == Pausa::Pedida && self.nivel == 0 {
                self.pausa = Pausa::Patron;
            }
            return;
        }
        let k = c.espacio.componentes();
        c.rgb = c.espacio.rgb(&n[n.len().saturating_sub(k)..]);
        c.patron = None;
    }

    fn espacio(&mut self, trazo: bool) {
        if self.sin_color {
            return;
        }
        let Some(o) = self.ops.objs.last().cloned() else { return };
        let e = self.espacio_de(&o).unwrap_or_else(|| {
            self.avisos.insert("espacio de color que no se puede leer");
            Arc::new(Espacio::Gris)
        });
        let c = if trazo { &mut self.estado.trazo } else { &mut self.estado.relleno };
        c.rgb = e.inicial();
        c.espacio = e;
        c.patron = None;
    }

    fn pluma(&mut self, f: impl FnOnce(&mut Pluma)) {
        f(Arc::make_mut(&mut self.estado.pluma));
    }

    /// Un parámetro de línea, con el nombre que tiene en un ExtGState.
    pub fn linea(&mut self, clave: &[u8], v: f64) {
        self.pluma(|p| match clave {
            b"LW" => p.grosor = v,
            b"LC" => {
                p.remate = match v as i64 {
                    1 => Remate::Redondo,
                    2 => Remate::Cuadrado,
                    _ => Remate::Plano,
                }
            }
            b"LJ" => {
                p.union = match v as i64 {
                    1 => Union::Redonda,
                    2 => Union::Bisel,
                    _ => Union::Inglete,
                }
            }
            _ => p.limite_inglete = v.max(1.0),
        });
    }

    pub fn guiones(&mut self, g: Vec<f64>, fase: f64) {
        self.pluma(|p| (p.guiones, p.fase) = (g, fase));
    }

    /// El último operando, si es un nombre.
    pub fn nombre(&self) -> Option<Vec<u8>> {
        self.ops.objs.last().and_then(Objeto::como_nombre).map(|n| n.bytes().to_vec())
    }

    /// Si un objeto con `/OC` está en una capa apagada.
    pub fn oculto(&self, d: &Dic) -> bool {
        d.get(b"OC").is_some_and(|o| self.ocultos.oculta(self.doc, o))
    }

    fn marcar(&mut self) {
        let oculta = match &self.ops.objs[..] {
            [Objeto::Nombre(t), o] if t.es(b"OC") => match o {
                Objeto::Nombre(n) => {
                    let mismo_rec = match (&self.recursos, &self.cache.oc_rec) {
                        (Some(a), Some(b)) => Arc::ptr_eq(a, b),
                        (None, None) => true,
                        _ => false,
                    };
                    if !mismo_rec {
                        self.cache.oc_rec = self.recursos.clone();
                        self.cache.oc_props.clear();
                    }
                    if let Some(&v) = self.cache.oc_props.get(n) {
                        self.mirar_ajenos();
                        v
                    } else {
                        let nombre = n.clone();
                        let v = self
                            .recurso(b"Properties", nombre.bytes())
                            .is_some_and(|o| self.ocultos.oculta(self.doc, &o));
                        if self.cache.oc_props.len() < 4096 {
                            self.cache.oc_props.insert(nombre, v);
                        }
                        v
                    }
                }
                o => self.ocultos.oculta(self.doc, o),
            },
            _ => false,
        };
        self.marcas.push(oculta);
        self.oculta |= oculta;
    }

    fn ejecutar(&mut self, mut op: &[u8]) -> Resultado<()> {
        if self.oculta {
            // En una capa apagada nada se pinta, pero el estado sigue su curso.
            match op {
                b"S" | b"s" | b"f" | b"F" | b"f*" | b"B" | b"B*" | b"b" | b"b*" => op = b"n",
                b"Do" | b"sh" => return Ok(()),
                _ => {}
            }
        }
        match op {
            // Construcción de paths
            b"m" => {
                if let Some([x, y]) = self.ops.ultimos() {
                    let p = self.punto(x, y);
                    self.trayecto.mover(p);
                }
            }
            b"l" => {
                if let Some([x, y]) = self.ops.ultimos() {
                    let p = self.punto(x, y);
                    self.trayecto.linea(p);
                }
            }
            b"c" => {
                if let Some([x1, y1, x2, y2, x3, y3]) = self.ops.ultimos() {
                    let (p1, p2, p3) = (self.punto(x1, y1), self.punto(x2, y2), self.punto(x3, y3));
                    self.trayecto.curva(p1, p2, p3);
                }
            }
            b"v" => {
                if let Some([x2, y2, x3, y3]) = self.ops.ultimos() {
                    let (p2, p3) = (self.punto(x2, y2), self.punto(x3, y3));
                    let p1 = self.trayecto.actual().unwrap_or(p3);
                    self.trayecto.curva(p1, p2, p3);
                }
            }
            b"y" => {
                if let Some([x1, y1, x3, y3]) = self.ops.ultimos() {
                    let (p1, p3) = (self.punto(x1, y1), self.punto(x3, y3));
                    self.trayecto.curva(p1, p3, p3);
                }
            }
            b"h" => self.trayecto.cerrar(),
            b"re" => {
                if let Some([x, y, w, h]) = self.ops.ultimos() {
                    let p = [self.punto(x, y), self.punto(x + w, y), self.punto(x + w, y + h), self.punto(x, y + h)];
                    self.trayecto.mover(p[0]);
                    for q in &p[1..] {
                        self.trayecto.linea(*q);
                    }
                    self.trayecto.cerrar();
                }
            }
            // Pintado
            b"S" => self.pintar(None, true)?,
            b"f" | b"F" => self.pintar(Some(Regla::NoNulo), false)?,
            b"f*" => self.pintar(Some(Regla::ParImpar), false)?,
            b"n" => self.pintar(None, false)?,
            b"B" => self.pintar(Some(Regla::NoNulo), true)?,
            b"B*" => self.pintar(Some(Regla::ParImpar), true)?,
            b"s" | b"b" | b"b*" => {
                self.trayecto.cerrar();
                let r = match op {
                    b"s" => None,
                    b"b" => Some(Regla::NoNulo),
                    _ => Some(Regla::ParImpar),
                };
                self.pintar(r, true)?;
            }
            b"W" => self.recorte = Some(Regla::NoNulo),
            b"W*" => self.recorte = Some(Regla::ParImpar),
            // Estado gráfico
            b"q" => self.guardar(),
            b"Q" => self.cerrar_estado()?,
            b"cm" => {
                if let Some([a, b, c, d, e, f]) = self.ops.ultimos() {
                    self.estado.ctm = self.estado.ctm.tras(&Matriz::new(a, b, c, d, e, f));
                }
            }
            b"w" | b"J" | b"j" | b"M" => {
                if let Some(v) = self.num() {
                    let k: &[u8] = match op {
                        b"w" => b"LW",
                        b"J" => b"LC",
                        b"j" => b"LJ",
                        _ => b"ML",
                    };
                    self.linea(k, v);
                }
            }
            b"d" => {
                if let (Some(Objeto::Array(a)), Some(f)) = (self.ops.objs.first(), self.num()) {
                    let g: Vec<f64> = a.iter().filter_map(Objeto::como_numero).filter(|v| v.is_finite()).collect();
                    self.guiones(g, f);
                }
            }
            b"gs" => self.estado_grafico()?,
            // Color
            b"g" => self.color(Espacio::Gris, false),
            b"G" => self.color(Espacio::Gris, true),
            b"rg" => self.color(Espacio::Rgb, false),
            b"RG" => self.color(Espacio::Rgb, true),
            b"k" => self.color(Espacio::Cmyk, false),
            b"K" => self.color(Espacio::Cmyk, true),
            b"cs" => self.espacio(false),
            b"CS" => self.espacio(true),
            b"sc" | b"scn" => self.color_vigente(false),
            b"SC" | b"SCN" => self.color_vigente(true),
            b"Do" => {
                self.xobject()?;
                if matches!(self.pausa, Pausa::Pedida | Pausa::Patron) && self.nivel == 0 {
                    self.pausa = Pausa::Ya;
                }
            }
            b"sh" => self.sombrear()?,
            b"BMC" => self.marcas.push(false),
            b"BDC" => self.marcar(),
            b"EMC" => {
                if self.marcas.pop() == Some(true) {
                    self.oculta = self.marcas.contains(&true);
                }
            }
            b"d1" => self.sin_color = true,
            b"BT" | b"ET" | b"Tc" | b"Tw" | b"Tz" | b"TL" | b"Tf" | b"Tr" | b"Ts" | b"Td" | b"TD" | b"Tm" | b"T*"
            | b"Tj" | b"TJ" | b"'" | b"\"" => {
                self.texto(op, !self.oculta)?;
            }
            _ => {} // BX/EX y operadores desconocidos: se ignoran
        }
        Ok(())
    }

    fn cerrar_estado(&mut self) -> Resultado<()> {
        self.restaurar()?;
        if self.pausa == Pausa::Patron && self.nivel == 0 && self.estado.relleno.patron.is_none() && self.estado.trazo.patron.is_none() {
            self.pausa = Pausa::Ya;
        }
        Ok(())
    }

    pub fn ejecutar_guardado(&mut self, mut g: Guardado<'a>) -> Resultado<()> {
        let prev_bucle = std::mem::replace(&mut self.en_bucle_guardado, true);
        let mut parser = if g.resto.is_none() {
            let datos = g.datos.clone();
            let n = match self.ventana(&datos) {
                Ok(n) => n,
                Err(e) => {
                    self.en_bucle_guardado = prev_bucle;
                    return Err(e);
                }
            };
            g.pos = n;
            if g.pos >= datos.len() && self.siguiente_directo.is_none() {
                self.en_bucle_guardado = prev_bucle;
                return Ok(());
            }
            let tam = (datos.len().saturating_sub(g.pos) + 1).min(64 << 10);
            Parser::new(Lexer::new(Lector::con_capacidad(g, 0, tam)), false)
        } else {
            Parser::new(Lexer::new(Lector::new(g, 0)), false)
        };
        let mut marcos: Vec<MarcoDirecto<'a>> = Vec::new();
        let res = self.bucle_guardado(&mut parser, &mut marcos);
        // Si salió por error, desenrolla los marcos abiertos para dejar consistente el intérprete.
        while let Some(m) = marcos.pop() {
            self.nivel -= 1;
            self.recursos = m.recursos;
            self.base = m.base;
            self.pila = m.pila;
            self.grabado = m.grabado;
            self.q_perdidos = m.perdidos;
            self.trayecto = m.trayecto;
            self.recorte = m.recorte;
            self.ops = m.ops;
            let _ = self.restaurar();
            self.salir(m.clave);
        }
        self.siguiente_directo = None;
        self.en_bucle_guardado = prev_bucle;
        res
    }

    #[inline(never)]
    fn bucle_guardado(&mut self, p: &mut Parser<Guardado<'a>>, marcos: &mut Vec<MarcoDirecto<'a>>) -> Resultado<()> {
        loop {
            if let Some(pend) = self.siguiente_directo.take() {
                self.guardar();
                if pend.grupo {
                    self.estado = Estado::limpio(&self.estado);
                }
                self.estado.ctm = pend.ctm;
                if pend.bbox != Caja::TODO {
                    self.recortar(&crate::objetos::cuadro(&pend.bbox, &pend.ctm), Regla::NoNulo)?;
                }
                let recursos = match pend.flujo.dic.get(b"Resources") {
                    Some(o) => Some(self.doc.resolver(o)?.compartido()),
                    None => self.recursos.clone(),
                };
                let mut g = self.cache.contenidos.abrir(self.doc, &pend.flujo, &self.fuentes.cache().doc);
                let tam = if g.resto.is_none() {
                    (g.datos.len().saturating_sub(g.pos) + 1).min(64 << 10)
                } else {
                    64 << 10
                };
                let nuevo = if g.resto.is_none() {
                    let datos = g.datos.clone();
                    // Primero cambiamos al entorno del Form antes de correr `ventana`.
                    let padre = std::mem::replace(
                        p,
                        Parser::new(Lexer::new(Lector::con_capacidad(Guardado::vacio(), 0, 1)), false),
                    );
                    marcos.push(MarcoDirecto {
                        parser: padre,
                        clave: pend.clave,
                        recursos: std::mem::replace(&mut self.recursos, recursos),
                        base: std::mem::replace(&mut self.base, self.estado.ctm),
                        pila: std::mem::take(&mut self.pila),
                        grabado: std::mem::replace(&mut self.grabado, false),
                        perdidos: std::mem::take(&mut self.q_perdidos),
                        trayecto: std::mem::take(&mut self.trayecto),
                        recorte: self.recorte.take(),
                        ops: std::mem::take(&mut self.ops),
                    });
                    self.nivel += 1;
                    let n = self.ventana(&datos)?;
                    g.pos = n;
                    let tam2 = (datos.len().saturating_sub(g.pos) + 1).min(64 << 10);
                    *p = Parser::new(Lexer::new(Lector::con_capacidad(g, 0, tam2)), false);
                    continue;
                } else {
                    Parser::new(Lexer::new(Lector::con_capacidad(g, 0, tam)), false)
                };
                let padre = std::mem::replace(p, nuevo);
                marcos.push(MarcoDirecto {
                    parser: padre,
                    clave: pend.clave,
                    recursos: std::mem::replace(&mut self.recursos, recursos),
                    base: std::mem::replace(&mut self.base, self.estado.ctm),
                    pila: std::mem::take(&mut self.pila),
                    grabado: std::mem::replace(&mut self.grabado, false),
                    perdidos: std::mem::take(&mut self.q_perdidos),
                    trayecto: std::mem::take(&mut self.trayecto),
                    recorte: self.recorte.take(),
                    ops: std::mem::take(&mut self.ops),
                });
                self.nivel += 1;
                continue;
            }
            if !p.hay_vista() {
                let n = self.ventana(p.lexer.lector.ventana())?;
                p.lexer.lector.consumir(n);
                if self.siguiente_directo.is_some() {
                    continue;
                }
                if self.pausa == Pausa::Ya && marcos.is_empty() {
                    break;
                }
            }
            let t = match p.token() {
                Ok(t) => t,
                Err(_) => {
                    self.avisos.insert("content stream ilegible: se dibuja hasta el error");
                    Token::Fin
                }
            };
            match t {
                Token::Fin => {
                    self.ops.limpiar();
                    let Some(m) = marcos.pop() else { break };
                    let r1 = self.cerrar_pila(0);
                    let r2 = match r1 {
                        Ok(()) if self.grabado => self.destino.op(Op::Restaurar, self.reparto),
                        r => r,
                    };
                    self.nivel -= 1;
                    self.recursos = m.recursos;
                    self.base = m.base;
                    self.pila = m.pila;
                    self.grabado = m.grabado;
                    self.q_perdidos = m.perdidos;
                    self.trayecto = m.trayecto;
                    self.recorte = m.recorte;
                    self.ops = m.ops;
                    let r3 = self.restaurar();
                    self.salir(m.clave);
                    *p = m.parser;
                    r2?;
                    r3?;
                }
                Token::Palabra(w) => match w.bytes() {
                    b"true" => self.ops.poner(Objeto::Bool(true)),
                    b"false" => self.ops.poner(Objeto::Bool(false)),
                    b"null" => self.ops.poner(Objeto::Nulo),
                    b"BI" => {
                        let Ok(Some((f, datos, ya_decodificado))) = self.leer_en_linea(p) else {
                            self.ops.limpiar();
                            if marcos.is_empty() {
                                break;
                            }
                            continue;
                        };
                        if !self.oculta {
                            if ya_decodificado {
                                self.imagen(&f, None, Some(datos))?;
                            } else {
                                match self.doc.filtrar(Box::new(Propio::new(datos)), &f.dic) {
                                    Ok(mut o) => {
                                        let v = leer_todo(&mut o, TOPE_EN_LINEA).unwrap_or_default();
                                        self.imagen(&f, None, Some(v))?;
                                    }
                                    Err(_) => {
                                        self.avisos.insert("imagen en línea que no se puede leer");
                                    }
                                }
                            }
                        }
                        self.ops.limpiar();
                    }
                    op => {
                        if !w.es_larga() {
                            self.ejecutar(op)?;
                        }
                        self.ops.limpiar();
                        if self.pausa == Pausa::Ya && marcos.is_empty() && !p.hay_vista() {
                            break;
                        }
                    }
                },
                Token::AbreArray | Token::AbreDic => match p.objeto_desde(t) {
                    Ok(o) => self.ops.poner(o),
                    Err(_) => {
                        self.ops.limpiar();
                        let Some(m) = marcos.pop() else { break };
                        let r1 = self.cerrar_pila(0);
                        let r2 = match r1 {
                            Ok(()) if self.grabado => self.destino.op(Op::Restaurar, self.reparto),
                            r => r,
                        };
                        self.nivel -= 1;
                        self.recursos = m.recursos;
                        self.base = m.base;
                        self.pila = m.pila;
                        self.grabado = m.grabado;
                        self.q_perdidos = m.perdidos;
                        self.trayecto = m.trayecto;
                        self.recorte = m.recorte;
                        self.ops = m.ops;
                        let r3 = self.restaurar();
                        self.salir(m.clave);
                        *p = m.parser;
                        r2?;
                        r3?;
                    }
                },
                Token::Entero(i) => self.ops.poner(Objeto::Entero(i)),
                Token::Real(r) => self.ops.poner(Objeto::Real(r)),
                Token::Cadena(s) => self.ops.poner(Objeto::Cadena(s)),
                Token::Nombre(n) => self.ops.poner(Objeto::Nombre(n)),
                Token::CierraArray | Token::CierraDic | Token::AbreLlave | Token::CierraLlave => {}
            }
        }
        self.ops.limpiar();
        Ok(())
    }

    pub fn ejecutar_origen<O: Origen>(&mut self, origen: O) -> Resultado<O> {
        self.ejecutar_lector(Lector::new(origen, 0))
    }

    /// Ejecuta un content stream hasta el final o hasta el primer error de sintaxis.
    pub fn ejecutar_lector<O: Origen>(&mut self, lector: Lector<O>) -> Resultado<O> {
        self.ejecutar_hasta(lector).map(Lector::soltar_origen)
    }

    /// Conserva la lectura adelantada para poder reanudar el reparto tras una [`Pausa`].
    #[inline(never)]
    pub fn ejecutar_hasta<O: Origen>(&mut self, lector: Lector<O>) -> Resultado<Lector<O>> {
        let mut p = Box::new(Parser::new(Lexer::new(lector), false));
        loop {
            if !p.hay_vista() {
                let n = self.ventana(p.lexer.lector.ventana())?;
                p.lexer.lector.consumir(n);
                if self.pausa == Pausa::Ya {
                    break;
                }
            }
            let t = match p.token() {
                Ok(t) => t,
                Err(_) => {
                    self.avisos.insert("content stream ilegible: se dibuja hasta el error");
                    break;
                }
            };
            match t {
                Token::Fin => break,
                Token::Palabra(w) => match w.bytes() {
                    b"true" => self.ops.poner(Objeto::Bool(true)),
                    b"false" => self.ops.poner(Objeto::Bool(false)),
                    b"null" => self.ops.poner(Objeto::Nulo),
                    b"BI" => {
                        let Ok(Some((f, datos, ya_decodificado))) = self.leer_en_linea(&mut p) else { break };
                        if !self.oculta {
                            if ya_decodificado {
                                self.imagen(&f, None, Some(datos))?;
                            } else {
                                match self.doc.filtrar(Box::new(Propio::new(datos)), &f.dic) {
                                    Ok(mut o) => {
                                        let v = leer_todo(&mut o, TOPE_EN_LINEA).unwrap_or_default();
                                        self.imagen(&f, None, Some(v))?;
                                    }
                                    Err(_) => {
                                        self.avisos.insert("imagen en línea que no se puede leer");
                                    }
                                }
                            }
                        }
                        self.ops.limpiar();
                    }
                    op => {
                        if !w.es_larga() {
                            self.ejecutar(op)?;
                        }
                        self.ops.limpiar();
                        if self.pausa == Pausa::Ya && !p.hay_vista() {
                            break;
                        }
                    }
                },
                Token::AbreArray | Token::AbreDic => match p.objeto_desde(t) {
                    Ok(o) => self.ops.poner(o),
                    Err(_) => break,
                },
                Token::Entero(i) => self.ops.poner(Objeto::Entero(i)),
                Token::Real(r) => self.ops.poner(Objeto::Real(r)),
                Token::Cadena(s) => self.ops.poner(Objeto::Cadena(s)),
                Token::Nombre(n) => self.ops.poner(Objeto::Nombre(n)),
                Token::CierraArray | Token::CierraDic | Token::AbreLlave | Token::CierraLlave => {}
            }
        }
        self.ops.limpiar();
        Ok(p.lexer.lector)
    }

    /// Una imagen en línea: su diccionario, sus datos (ya decodificados si el filtro externo se pudo
    /// consumir en streaming) y si queda algún filtro pendiente por aplicar.
    #[inline(never)]
    fn leer_en_linea<O: Origen>(&mut self, p: &mut Parser<O>) -> Resultado<Option<(Flujo, Vec<u8>, bool)>> {
        let mut dic = Dic::default();
        let mut clave: Option<Nombre> = None;
        loop {
            let t = p.token()?;
            let o = match t {
                Token::Fin => return Ok(None),
                Token::Palabra(w) => match w.bytes() {
                    b"ID" => break,
                    b"true" => Objeto::Bool(true),
                    b"false" => Objeto::Bool(false),
                    _ => Objeto::Nulo,
                },
                t => p.objeto_desde(t)?,
            };
            match (clave.take(), o) {
                (None, Objeto::Nombre(n)) => clave = Some(n),
                (None, _) => {}
                (Some(k), o) => dic.insertar(k, o),
            }
        }
        // Si una clave está entera y abreviada, vale la abreviada.
        for (corta, larga) in [
            (&b"W"[..], &b"Width"[..]),
            (b"H", b"Height"),
            (b"BPC", b"BitsPerComponent"),
            (b"CS", b"ColorSpace"),
            (b"F", b"Filter"),
            (b"DP", b"DecodeParms"),
            (b"D", b"Decode"),
        ] {
            if let Some(o) = dic.get(corta).cloned() {
                dic.poner(Nombre::new(larga), o);
            }
        }
        // Abreviaturas de espacios de color válidas solo dentro de imágenes en línea (ISO 32000-1, tabla 94).
        if let Some(cs) = dic.get(b"ColorSpace").cloned() {
            let expandir = |o: &Objeto| -> Objeto {
                match o.como_nombre().map(|n| n.bytes()) {
                    Some(b"G") => Objeto::Nombre(Nombre::new(b"DeviceGray")),
                    Some(b"RGB") => Objeto::Nombre(Nombre::new(b"DeviceRGB")),
                    Some(b"CMYK") => Objeto::Nombre(Nombre::new(b"DeviceCMYK")),
                    Some(b"I") => Objeto::Nombre(Nombre::new(b"Indexed")),
                    _ => o.clone(),
                }
            };
            let nuevo = match &cs {
                Objeto::Array(a) => Objeto::Array(a.iter().map(expandir).collect()),
                _ => expandir(&cs),
            };
            dic.poner(Nombre::new(b"ColorSpace"), nuevo);
        }

        // Lista de filtros y sus parámetros (ISO 32000-1, 8.9.7).
        let filtros: Vec<Objeto> = match dic.get(b"Filter").and_then(|o| self.doc.resolver(o).ok()) {
            None => vec![],
            Some(v) => match &*v {
                Objeto::Nulo => vec![],
                Objeto::Nombre(_) => vec![(*v).clone()],
                Objeto::Array(a) => a.clone(),
                _ => vec![],
            },
        };
        let parms: Vec<Option<Objeto>> = match dic.get(b"DecodeParms").and_then(|o| self.doc.resolver(o).ok()) {
            Some(v) => match &*v {
                Objeto::Array(a) => a.iter().cloned().map(Some).collect(),
                _ => vec![Some((*v).clone())],
            },
            None => vec![],
        };

        let cs = if imagen::es_mascara(self.doc, &dic) { None } else { dic.get(b"ColorSpace") };
        let e = cs.cloned().and_then(|o| self.espacio_de(&o));
        let info_img = imagen::Imagen::new(self.doc, &dic, e, None);
        let exacto = info_img.as_ref().map_or(0, |i| i.por_fila().saturating_mul(i.alto)).min(TOPE_EN_LINEA);

        let lx = &mut p.lexer.lector;
        lx.siguiente()?; // blanco obligatorio tras `ID`

        // Sin filtros: sabemos exactamente cuántos bytes ocupa la imagen cruda.
        if filtros.is_empty() {
            let mut v = vec![0u8; exacto];
            let leidos = lx.leer_exacto(&mut v)?;
            v.truncate(leidos);
            if leidos < exacto {
                return Ok(None);
            }
            consumir_ei(lx, 64)?;
            return Ok(Some((Flujo { dic, inicio: 0, objeto: None }, v, true)));
        }

        // Con filtros autodelimitados (Flate, CCITT, Hex, A85, RL, LZW): decodificamos en streaming
        // directamente desde `lx` hasta el final real del filtro, devolviendo el sobrante a `lx`.
        // Así cualquier ` EI ` dentro de los datos comprimidos se ignora en tiempo O(N).
        let primero = filtros[0].como_nombre().map(|n| n.bytes().to_vec());
        let dp0 = parms.first().and_then(|o| o.as_ref()).and_then(|o| self.doc.resolver(o).ok());
        let dp0 = dp0.as_deref().and_then(Objeto::como_dic);
        let ent = |k: &[u8], def: i64| {
            dp0.and_then(|d| d.get(k))
                .and_then(|o| self.doc.resolver(o).ok())
                .and_then(|v| v.como_entero())
                .unwrap_or(def)
        };
        let si = |k: &[u8]| {
            dp0.and_then(|d| d.get(k))
                .and_then(|o| self.doc.resolver(o).ok())
                .is_some_and(|v| matches!(*v, Objeto::Bool(true)))
        };

        let consumir_golpe = |g: &mut dyn Golpe, tope: usize| -> Result<Vec<u8>, ErrorFiltro> {
            let mut sal = Vec::new();
            while g.golpe(&mut sal)? {
                if sal.len() > tope {
                    return Err(ErrorFiltro(format!("el stream pasa del tope de {tope} bytes")));
                }
            }
            Ok(sal)
        };

        let streamed: Option<(Vec<u8>, Vec<u8>, usize)> = match primero.as_deref() {
            Some(b"FlateDecode" | b"Fl") => match inflar_con_sobrante(ComoOrigen(lx), TOPE_EN_LINEA) {
                Ok((mut sal, sob)) => {
                    let pred = Parametros {
                        predictor: ent(b"Predictor", 1),
                        colores: ent(b"Colors", 1).clamp(1, 1 << 16) as usize,
                        bits: ent(b"BitsPerComponent", 8).clamp(0, 64) as usize,
                        columnas: ent(b"Columns", 1).clamp(1, 1 << 30) as usize,
                    };
                    if pred.predictor > 1 {
                        let tmp = std::mem::take(&mut sal);
                        if let Ok(mut pr) = Predictor::new(Propio::new(tmp), pred) {
                            sal = leer_todo(&mut pr, TOPE_EN_LINEA).unwrap_or_default();
                        }
                    }
                    Some((sal, sob, 64))
                }
                Err(_) => return Ok(None),
            },
            Some(b"CCITTFaxDecode" | b"CCF") => {
                let (w_img, h_img) = info_img.as_ref().map_or((1728, 0), |i| (i.ancho, i.alto));
                let filas_dp = ent(b"Rows", 0).max(0) as usize;
                let cols_dp = dp0
                    .and_then(|d| d.get(b"Columns"))
                    .and_then(|o| self.doc.resolver(o).ok())
                    .and_then(|v| v.como_entero());
                let mut fax = Fax::new(
                    ComoOrigen(lx),
                    ParametrosFax {
                        k: ent(b"K", 0),
                        columnas: cols_dp.unwrap_or(w_img as i64).clamp(1, 1 << 20) as usize,
                        filas: if filas_dp > 0 { filas_dp } else { h_img },
                        negro_es_uno: si(b"BlackIs1"),
                        alinear: si(b"EncodedByteAlign"),
                    },
                );
                match consumir_golpe(&mut fax, TOPE_EN_LINEA) {
                    Ok(sal) => {
                        let sob = fax.sobrante().unwrap_or_default();
                        Some((sal, sob, 64))
                    }
                    Err(_) => return Ok(None),
                }
            }
            Some(b"ASCIIHexDecode" | b"AHx") => {
                let mut h = Hex(Bytes::new(ComoOrigen(lx)));
                match consumir_golpe(&mut h, TOPE_EN_LINEA) {
                    Ok(sal) => Some((sal, h.sobrante(), 64)),
                    Err(_) => return Ok(None),
                }
            }
            Some(b"ASCII85Decode" | b"A85") => {
                let mut a = A85(Bytes::new(ComoOrigen(lx)));
                match consumir_golpe(&mut a, TOPE_EN_LINEA) {
                    Ok(sal) => Some((sal, a.sobrante(), 64)),
                    Err(_) => return Ok(None),
                }
            }
            Some(b"RunLengthDecode" | b"RL") => {
                let mut r = Tiradas(Bytes::new(ComoOrigen(lx)));
                match consumir_golpe(&mut r, TOPE_EN_LINEA) {
                    Ok(sal) => Some((sal, r.sobrante(), 64)),
                    Err(_) => return Ok(None),
                }
            }
            Some(b"LZWDecode" | b"LZW") => {
                let mut l = Lzw::new(ComoOrigen(lx), ent(b"EarlyChange", 1) != 0);
                match consumir_golpe(&mut l, TOPE_EN_LINEA) {
                    Ok(mut sal) => {
                        let sob = l.sobrante();
                        let pred = Parametros {
                            predictor: ent(b"Predictor", 1),
                            colores: ent(b"Colors", 1).clamp(1, 1 << 16) as usize,
                            bits: ent(b"BitsPerComponent", 8).clamp(0, 64) as usize,
                            columnas: ent(b"Columns", 1).clamp(1, 1 << 30) as usize,
                        };
                        if pred.predictor > 1 {
                            let tmp = std::mem::take(&mut sal);
                            if let Ok(mut pr) = Predictor::new(Propio::new(tmp), pred) {
                                sal = leer_todo(&mut pr, TOPE_EN_LINEA).unwrap_or_default();
                            }
                        }
                        Some((sal, sob, 64))
                    }
                    Err(_) => return Ok(None),
                }
            }
            _ => None,
        };

        if let Some((datos, sobrante, max_salto)) = streamed {
            lx.devolver(&sobrante);
            consumir_ei(lx, max_salto)?;
            if filtros.len() <= 1 {
                return Ok(Some((Flujo { dic, inicio: 0, objeto: None }, datos, true)));
            }
            // Quedan filtros interiores en la cadena: se aplicarán sobre `datos`.
            let resto_f: Vec<Objeto> = filtros.into_iter().skip(1).collect();
            dic.poner(Nombre::new(b"Filter"), Objeto::Array(resto_f));
            let resto_dp: Vec<Objeto> = parms.into_iter().skip(1).map(|o| o.unwrap_or(Objeto::Nulo)).collect();
            if !resto_dp.is_empty() {
                dic.poner(Nombre::new(b"DecodeParms"), Objeto::Array(resto_dp));
            }
            return Ok(Some((Flujo { dic, inicio: 0, objeto: None }, datos, false)));
        }

        // Respaldo (p. ej. DCTDecode en línea): leer hasta `EI` delimitado (en JPEG, saltando marcadores hasta EOI).
        let mut v = Vec::new();
        if matches!(primero.as_deref(), Some(b"DCTDecode" | b"DCT")) {
            leer_jpeg_en_linea(lx, &mut v)?;
            consumir_ei(lx, 64)?;
            return Ok(Some((Flujo { dic, inicio: 0, objeto: None }, v, false)));
        }
        loop {
            let Some(c) = lx.siguiente()? else { return Ok(None) };
            if v.len() >= TOPE_EN_LINEA {
                return Ok(None);
            }
            let previo = v.last().copied().unwrap_or(b' ');
            if c == b'E' && lx.mirar()? == Some(b'I') && es_blanco(previo) {
                lx.avanzar();
                if lx.mirar()?.is_none_or(|b| !es_regular(b)) {
                    break;
                }
                v.extend(b"EI");
                continue;
            }
            v.push(c);
        }
        Ok(Some((Flujo { dic, inicio: 0, objeto: None }, v, false)))
    }

    /// Ruta rápida: ejecuta directamente de la ventana del lector los operadores cuyos operandos son
    /// todos números escritos sin rarezas. Se para en lo primero que no lo sea o cuando queda poco,
    /// y devuelve cuántos bytes ha consumido; el camino normal sigue desde ahí.
    #[inline(never)]
    pub(crate) fn ventana(&mut self, v: &[u8]) -> Resultado<usize> {
        let mut i = 0;
        let Some(tope) = v.len().checked_sub(48) else { return Ok(0) };
        while i < tope {
            match v[i] {
                b' ' | b'\n' | b'\r' | b'\t' => i += 1,
                b'%' => {
                    let ini = i;
                    i += 1;
                    while i < tope && v[i] != b'\n' && v[i] != b'\r' {
                        i += 1;
                    }
                    if i >= tope {
                        return Ok(ini);
                    }
                }
                b'0'..=b'9' | b'-' | b'+' | b'.' => {
                    let Some((x, n)) = numero(&v[i..i + 40]) else { return Ok(i) };
                    if self.ops.nums.len() >= TOPE_OPERANDOS {
                        self.ops.limpiar();
                    }
                    self.ops.nums.push(x);
                    i += n;
                    if v[i] == b' ' {
                        i += 1;
                    }
                }
                b'/' => {
                    let mut n = 1;
                    let mut ok = true;
                    while n < 24 {
                        let c = v[i + n];
                        if !es_regular(c) {
                            break;
                        }
                        if c == b'#' {
                            ok = false;
                            break;
                        }
                        n += 1;
                    }
                    if !ok || n >= 24 {
                        return Ok(i);
                    }
                    if self.ops.nums.len() + self.ops.objs.len() >= TOPE_OPERANDOS {
                        self.ops.limpiar();
                    }
                    self.ops.objs.push(Objeto::Nombre(Nombre::new(&v[i + 1..i + n])));
                    i += n;
                    if v[i] == b' ' {
                        i += 1;
                    }
                }
                b'[' if !self.oculta => {
                    // `[(…) n (…)] TJ` con cadenas sin rarezas: se escribe sin reservar nada.
                    let Some(fin) = self.partes_simples(&v[i..], v.len() - tope) else { return Ok(i) };
                    self.mostrar_partes(&v[i..], true)?;
                    self.ops.limpiar();
                    i += fin;
                }
                b'(' => {
                    // Cadena literal simple (sin escapes, paréntesis anidados ni CR).
                    let mut j = i + 1;
                    let mut simple = true;
                    while j < tope {
                        let c = v[j];
                        if c == b')' {
                            break;
                        }
                        if c == b'\\' || c == b'(' || c == b'\r' {
                            simple = false;
                            break;
                        }
                        j += 1;
                    }
                    if !simple || j >= tope {
                        return Ok(i);
                    }
                    let texto = &v[i + 1..j];
                    let mut k = j + 1;
                    while k < tope && matches!(v[k], b' ' | b'\n' | b'\r' | b'\t') {
                        k += 1;
                    }
                    if k + 2 < v.len()
                        && v[k] == b'T'
                        && v[k + 1] == b'j'
                        && !es_regular(v[k + 2])
                        && !self.oculta
                    {
                        self.mostrar_cadena(texto, true)?;
                        self.ops.limpiar();
                        i = k + 2;
                    } else {
                        if self.ops.nums.len() + self.ops.objs.len() >= TOPE_OPERANDOS {
                            self.ops.limpiar();
                        }
                        self.ops.objs.push(Objeto::Cadena(texto.to_vec()));
                        i = j + 1;
                    }
                }
                b'a'..=b'z' | b'A'..=b'Z' => {
                    let b0 = v[i];
                    let n = if !es_regular(v[i + 1]) {
                        1
                    } else if !es_regular(v[i + 2]) {
                        2
                    } else if !es_regular(v[i + 3]) {
                        3
                    } else {
                        return Ok(i); // `true`, `false`, palabras largas…: por el camino normal
                    };
                    if n == 1 && !self.oculta {
                        match b0 {
                            b'm' => {
                                if let Some([x, y]) = self.ops.ultimos() {
                                    let p = self.punto(x, y);
                                    self.trayecto.mover(p);
                                }
                            }
                            b'l' => {
                                if let Some([x, y]) = self.ops.ultimos() {
                                    let p = self.punto(x, y);
                                    self.trayecto.linea(p);
                                }
                            }
                            b'c' => {
                                if let Some([x1, y1, x2, y2, x3, y3]) = self.ops.ultimos() {
                                    let (p1, p2, p3) = (self.punto(x1, y1), self.punto(x2, y2), self.punto(x3, y3));
                                    self.trayecto.curva(p1, p2, p3);
                                }
                            }
                            b'v' => {
                                if let Some([x2, y2, x3, y3]) = self.ops.ultimos() {
                                    let (p2, p3) = (self.punto(x2, y2), self.punto(x3, y3));
                                    let p1 = self.trayecto.actual().unwrap_or(p3);
                                    self.trayecto.curva(p1, p2, p3);
                                }
                            }
                            b'y' => {
                                if let Some([x1, y1, x3, y3]) = self.ops.ultimos() {
                                    let (p1, p3) = (self.punto(x1, y1), self.punto(x3, y3));
                                    self.trayecto.curva(p1, p3, p3);
                                }
                            }
                            b'h' => self.trayecto.cerrar(),
                            b'S' => self.pintar(None, true)?,
                            b'f' | b'F' => self.pintar(Some(Regla::NoNulo), false)?,
                            b'n' => self.pintar(None, false)?,
                            b'W' => self.recorte = Some(Regla::NoNulo),
                            b'q' => self.guardar(),
                            b'Q' => {
                                self.cerrar_estado()?;
                                if self.pausa == Pausa::Ya {
                                    self.ops.limpiar();
                                    return Ok(i + 1);
                                }
                            }
                            _ => self.ejecutar(&v[i..i + 1])?,
                        }
                    } else if n == 2 && !self.oculta {
                        match [b0, v[i + 1]] {
                            [b'B', b'I'] => return Ok(i),
                            [b'r', b'e'] => {
                                if let Some([x, y, w, h]) = self.ops.ultimos() {
                                    let p = [
                                        self.punto(x, y),
                                        self.punto(x + w, y),
                                        self.punto(x + w, y + h),
                                        self.punto(x, y + h),
                                    ];
                                    self.trayecto.mover(p[0]);
                                    for q in &p[1..] {
                                        self.trayecto.linea(*q);
                                    }
                                    self.trayecto.cerrar();
                                }
                            }
                            [b'r', b'g'] => self.color(Espacio::Rgb, false),
                            [b'R', b'G'] => self.color(Espacio::Rgb, true),
                            [b'B', b'T'] | [b'E', b'T'] | [b'T', b'f'] | [b'T', b'm'] | [b'T', b'd'] | [b'T', b'D']
                            | [b'T', b'j'] => self.texto(&v[i..i + 2], true)?,
                            _ => {
                                self.ejecutar(&v[i..i + 2])?;
                                if self.pausa == Pausa::Ya || self.siguiente_directo.is_some() {
                                    self.ops.limpiar();
                                    return Ok(i + 2);
                                }
                            }
                        }
                    } else {
                        if n == 2 && b0 == b'B' && v[i + 1] == b'I' {
                            return Ok(i);
                        }
                        self.ejecutar(&v[i..i + n])?;
                    }
                    self.ops.limpiar();
                    i += n;
                    if v[i] == b' ' || v[i] == b'\n' {
                        i += 1;
                    }
                }
                _ => return Ok(i),
            }
        }
        Ok(i)
    }

    /// Cierra los `q` que queden abiertos por encima de `hasta`.
    pub fn cerrar_pila(&mut self, hasta: usize) -> Resultado<()> {
        self.q_perdidos = 0;
        while self.pila.len() > hasta {
            self.restaurar()?;
        }
        Ok(())
    }
}

/// 0 = regular, 1 = blanco, 2 = delimitador.
pub const CLASE: [u8; 256] = {
    let mut t = [0u8; 256];
    t[b' ' as usize] = 1;
    t[b'\n' as usize] = 1;
    t[b'\r' as usize] = 1;
    t[b'\t' as usize] = 1;
    t[0x0c] = 1;
    t[0x00] = 1;
    t[b'(' as usize] = 2;
    t[b')' as usize] = 2;
    t[b'<' as usize] = 2;
    t[b'>' as usize] = 2;
    t[b'[' as usize] = 2;
    t[b']' as usize] = 2;
    t[b'{' as usize] = 2;
    t[b'}' as usize] = 2;
    t[b'/' as usize] = 2;
    t[b'%' as usize] = 2;
    t
};

#[inline]
fn es_blanco(c: u8) -> bool {
    CLASE[c as usize] == 1
}

#[inline]
pub fn es_regular(c: u8) -> bool {
    CLASE[c as usize] == 0
}

const POTENCIAS: [f64; 19] =
    [1e0, 1e1, 1e2, 1e3, 1e4, 1e5, 1e6, 1e7, 1e8, 1e9, 1e10, 1e11, 1e12, 1e13, 1e14, 1e15, 1e16, 1e17, 1e18];

/// Un número sin rarezas al principio de `v` y su longitud. Con menos de 2^53 en las cifras, dividir
/// por la potencia de diez redondea igual que un análisis decimal exacto.
#[inline]
pub fn numero(v: &[u8]) -> Option<(f64, usize)> {
    let b0 = v[0];
    let neg = b0 == b'-';
    let mut i = (neg || b0 == b'+') as usize;
    let mut m = 0u64;
    let mut cifras = 0usize;
    while i < v.len() {
        let d = v[i].wrapping_sub(b'0');
        if d < 10 {
            m = m.wrapping_mul(10).wrapping_add(d as u64);
            cifras += 1;
            i += 1;
        } else {
            break;
        }
    }
    let mut frac = 0usize;
    if i < v.len() && v[i] == b'.' {
        i += 1;
        let f0 = i;
        while i < v.len() {
            let d = v[i].wrapping_sub(b'0');
            if d < 10 {
                m = m.wrapping_mul(10).wrapping_add(d as u64);
                i += 1;
            } else {
                break;
            }
        }
        frac = i - f0;
        cifras += frac;
    }
    if cifras == 0 || cifras > 18 || m >= 1 << 53 || i == v.len() || es_regular(v[i]) {
        return None;
    }
    let mut x = m as f64;
    if frac > 0 {
        x /= POTENCIAS[frac];
    }
    Some((if neg { -x } else { x }, i))
}

/// Salta blancos y posible relleno corto de cierre hasta consumir `EI` tras una imagen en línea.
fn consumir_ei<O: Origen>(lx: &mut Lector<O>, max_salto: usize) -> Resultado<()> {
    let mut saltados = 0usize;
    while saltados <= max_salto {
        let Some(c) = lx.siguiente()? else { return Ok(()) };
        if c == b'E' && lx.mirar()? == Some(b'I') {
            lx.avanzar();
            if lx.mirar()?.is_none_or(|b| !es_regular(b)) {
                return Ok(());
            }
        } else if !es_blanco(c) {
            saltados += 1;
        }
    }
    Ok(())
}

/// Lee un flujo JPEG en línea desde SOI (`FF D8`) hasta EOI (`FF D9`), saltando longitudes de segmento.
fn leer_jpeg_en_linea<O: Origen>(lx: &mut Lector<O>, v: &mut Vec<u8>) -> Resultado<()> {
    while v.len() < TOPE_EN_LINEA {
        let Some(b) = lx.siguiente()? else { break };
        v.push(b);
        if b != 0xff {
            continue;
        }
        let m = loop {
            let Some(x) = lx.siguiente()? else { return Ok(()) };
            v.push(x);
            if x != 0xff {
                break x;
            }
        };
        if m == 0x00 || (0xd0..=0xd7).contains(&m) || m == 0xd8 || m == 0x01 {
            continue;
        }
        if m == 0xd9 {
            return Ok(());
        }
        let (Some(hi), Some(lo)) = (lx.siguiente()?, lx.siguiente()?) else { return Ok(()) };
        v.push(hi);
        v.push(lo);
        let len = u16::from_be_bytes([hi, lo]) as usize;
        if len >= 2 {
            let mut resto = vec![0u8; (len - 2).min(TOPE_EN_LINEA.saturating_sub(v.len()))];
            let k = lx.leer_exacto(&mut resto)?;
            v.extend_from_slice(&resto[..k]);
        }
    }
    Ok(())
}

/// Qué se dibuja de una página. Por defecto, lo que se ve al abrirla.
#[derive(Debug, Clone, Default)]
pub struct Opciones {
    /// Sin los campos de formulario: los pone quien llama, para poder rellenarlos.
    pub sin_campos: bool,
    /// Capas apagadas, en vez de las que diga el documento.
    pub apagadas: Option<Vec<Ref>>,
    /// Tareas que `reparto` puede llevar a la vez: lo pone `linze` según su ejecutor. Con 0 o 1, el contenido se
    /// interpreta en secuencia.
    pub hilos: usize,
    /// Componer los grupos que funden colores en píxeles más finos: la fusión de dos medias no es la media de las
    /// fusiones, y se nota donde se cruzan muchos bordes. También las páginas con polígonos que comparten lados,
    /// para que no se vea el fondo entre ellos. Cuesta más.
    pub fusion_fina: bool,
}

/// Dibuja el contenido de una página en `ancho` × `alto` píxeles, con `base` como matriz de usuario a
/// píxel, y da sus bytes sobre blanco: RGB (`N` = 3) o RGBA (`N` = 4). `fuentes` se conserva entre las páginas
/// de un documento. Devuelve también los avisos de lo que la página usa y aún no se dibuja.
#[allow(clippy::too_many_arguments)]
pub fn dibujar_pagina<const N: usize>(
    doc: &Documento,
    fuentes: &CacheFuentes,
    pagina: &Pagina,
    base: Matriz,
    ancho: usize,
    alto: usize,
    opciones: &Opciones,
    reparto: Reparto,
) -> Resultado<(Vec<u8>, Avisos)> {
    let dic = doc.dic_pagina(pagina)?;
    let flujos = flujos_de(doc, dic.como_dic().and_then(|d| d.get(b"Contents")))?;
    let origen = Contenidos::new(doc, flujos);
    let ocultos = match &opciones.apagadas {
        Some(v) => Arc::new(Ocultos::fijas(v)),
        None => fuentes.doc.ocultos(doc),
    };
    let mut it = Interprete::new(doc, fuentes, reparto, base, ancho, alto, ocultos);
    it.recursos = pagina.recursos.clone();
    it.hilos = opciones.hilos;
    it.fusion_fina = opciones.fusion_fina;
    let origen = it.ejecutar_pagina(origen)?;
    it.cerrar_texto()?;
    it.cerrar_pila(0)?;
    if let Some(d) = dic.como_dic().filter(|d| d.contiene(b"Annots")) {
        // El contenido puede haber dejado cualquier estado: se empieza de cero, sin sus recortes.
        if it.grabado {
            it.destino.op(Op::Restaurar, reparto)?;
            it.grabado = false;
        }
        it.estado = Estado::new(base, Caja::new(0.0, 0.0, ancho as f64, alto as f64));
        it.recursos = pagina.recursos.clone();
        it.anotaciones(d, pagina.giro, opciones.sin_campos)?;
        it.cerrar_pila(0)?;
    }
    if origen.roto {
        it.avisos.insert("algún content stream no se pudo leer entero");
    }
    let avisos = std::mem::take(&mut it.avisos);
    let bytes = it.destino.bytes::<N>(reparto, it.fusion_fina);
    fuentes.talleres.aligerar();
    Ok((bytes?, avisos))
}

#[cfg(test)]
mod pruebas {
    use super::*;
    use sintaxis::FuenteMemoria;

    fn ensamblar_pdf(objetos: &[(usize, Vec<u8>)], raiz: usize) -> Vec<u8> {
        let mut pdf = b"%PDF-1.4\n".to_vec();
        let max_id = objetos.iter().map(|(id, _)| *id).max().unwrap_or(0);
        let mut offs = vec![0usize; max_id + 1];
        for (id, cuerpo) in objetos {
            offs[*id] = pdf.len();
            pdf.extend_from_slice(format!("{id} 0 obj\n").as_bytes());
            pdf.extend_from_slice(cuerpo);
            pdf.extend_from_slice(b"\nendobj\n");
        }
        let xref = pdf.len();
        pdf.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", max_id + 1).as_bytes());
        for off in &offs[1..] {
            if *off == 0 {
                pdf.extend_from_slice(b"0000000000 65535 f \n");
            } else {
                pdf.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
            }
        }
        pdf.extend_from_slice(
            format!("trailer\n<< /Size {} /Root {raiz} 0 R >>\nstartxref\n{xref}\n%%EOF\n", max_id + 1).as_bytes(),
        );
        pdf
    }

    fn flujo(dic: &str, datos: &[u8]) -> Vec<u8> {
        let mut v = format!("<< {dic} /Length {} >>\nstream\n", datos.len()).into_bytes();
        v.extend_from_slice(datos);
        v.extend_from_slice(b"\nendstream");
        v
    }

    fn secuencial(n: usize, f: &(dyn Fn(usize) + Sync)) {
        (0..n).for_each(f);
    }

    /// ISO 32000-1, tabla 89: la `/SMask` de una imagen sustituye a la del estado gráfico solo
    /// durante el dibujo de esa imagen y se restaura al terminar.
    #[test]
    fn smask_imagen_sustituye_a_la_del_estado() {
        let pdf = ensamblar_pdf(
            &[
                (1, b"<< /Type /Catalog /Pages 2 0 R >>".to_vec()),
                (2, b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec()),
                (
                    3,
                    b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] /Resources << /ExtGState << /GS 4 0 R >> /XObject << /Im 6 0 R >> >> /Contents 8 0 R >>".to_vec(),
                ),
                // ExtGState con SMask de grupo vacío (alfa = 0 en todas partes).
                (4, b"<< /Type /ExtGState /SMask << /Type /Mask /S /Alpha /G 5 0 R >> >>".to_vec()),
                (
                    5,
                    flujo(
                        "/Type /XObject /Subtype /Form /BBox [0 0 100 100] /Group << /S /Transparency /I true >>",
                        b"",
                    ),
                ),
                // Imagen roja 1x1 con su propia SMask opaca (255).
                (
                    6,
                    flujo(
                        "/Type /XObject /Subtype /Image /Width 1 /Height 1 /ColorSpace /DeviceRGB /BitsPerComponent 8 /SMask 7 0 R",
                        &[255, 0, 0],
                    ),
                ),
                (
                    7,
                    flujo(
                        "/Type /XObject /Subtype /Image /Width 1 /Height 1 /ColorSpace /DeviceGray /BitsPerComponent 8",
                        &[255],
                    ),
                ),
                // Bajo /GS (SMask vacía): pinta /Im en la mitad izquierda (debe verse roja) y luego un rectángulo
                // verde en la mitad derecha (debe quedar oculto por la SMask restaurada del estado).
                (8, flujo("", b"/GS gs q 50 0 0 100 0 0 cm /Im Do Q 0 1 0 rg 50 0 50 100 re f")),
            ],
            1,
        );
        let doc = Documento::abrir(Arc::new(FuenteMemoria(pdf))).expect("PDF válido");
        let pag = doc.pagina(0).expect("página 0");
        let cache = CacheFuentes::default();
        let m = Matriz::new(1.0, 0.0, 0.0, -1.0, 0.0, 100.0);
        let (rgb, _) = dibujar_pagina::<3>(&doc, &cache, &pag, m, 100, 100, &Opciones::default(), &secuencial)
            .expect("dibujar");
        let px = |x: usize, y: usize| {
            let i = (y * 100 + x) * 3;
            [rgb[i], rgb[i + 1], rgb[i + 2]]
        };
        assert_eq!(px(25, 50), [255, 0, 0], "la imagen con SMask propia debe ignorar la SMask del estado");
        assert_eq!(px(75, 50), [255, 255, 255], "la SMask del estado debe restaurarse tras la imagen");
    }

    /// La caché de documento en `CacheFuentes` reutiliza recursos entre páginas y nunca mezcla
    /// `/OCProperties` con capas `apagadas` a medida.
    #[test]
    fn cache_documento_entre_paginas_y_capas() {
        // Dos páginas idénticas que comparten espacio Indexed, sombreado axial, Form, imagen y capas OC.
        let contenido = b"/CS1 cs 0 sc 0 0 25 100 re f \
            q 25 0 25 100 re W n /Sh1 sh Q \
            /Fm1 Do \
            /OC /L1 BDC q 25 0 0 100 75 0 cm /Im1 Do Q EMC";
        let pdf = ensamblar_pdf(
            &[
                (
                    1,
                    b"<< /Type /Catalog /Pages 2 0 R /OCProperties << /OCGs [11 0 R] /D << /BaseState /ON >> >> >>"
                        .to_vec(),
                ),
                (2, b"<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 >>".to_vec()),
                (
                    3,
                    b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] /Resources 5 0 R /Contents 12 0 R >>".to_vec(),
                ),
                (
                    4,
                    b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] /Resources 5 0 R /Contents 12 0 R >>".to_vec(),
                ),
                (
                    5,
                    b"<< /ColorSpace << /CS1 6 0 R >> /Shading << /Sh1 7 0 R >> /XObject << /Fm1 9 0 R /Im1 10 0 R >> /Properties << /L1 11 0 R >> >>"
                        .to_vec(),
                ),
                (6, b"[/Indexed /DeviceRGB 0 <0000FF>]".to_vec()),
                (
                    7,
                    b"<< /ShadingType 2 /ColorSpace /DeviceRGB /Coords [25 0 50 0] /Function 8 0 R /Extend [true true] >>"
                        .to_vec(),
                ),
                (8, b"<< /FunctionType 2 /Domain [0 1] /C0 [0 1 0] /C1 [0 1 0] /N 1 >>".to_vec()),
                (9, flujo("/Type /XObject /Subtype /Form /BBox [0 0 100 100]", b"1 1 0 rg 50 0 25 100 re f")),
                (
                    10,
                    flujo(
                        "/Type /XObject /Subtype /Image /Width 1 /Height 1 /ColorSpace /DeviceRGB /BitsPerComponent 8",
                        &[255, 0, 0],
                    ),
                ),
                (11, b"<< /Type /OCG /Name (Capa1) >>".to_vec()),
                (12, flujo("", contenido)),
            ],
            1,
        );
        let doc = Documento::abrir(Arc::new(FuenteMemoria(pdf))).expect("PDF válido");
        let p1 = doc.pagina(0).expect("página 1");
        let p2 = doc.pagina(1).expect("página 2");
        let cache = CacheFuentes::default();
        let m = Matriz::new(1.0, 0.0, 0.0, -1.0, 0.0, 100.0);

        let (rgb1, _) = dibujar_pagina::<3>(&doc, &cache, &p1, m, 100, 100, &Opciones::default(), &secuencial)
            .expect("página 1");
        let r = |num: u32| Ref { num, generacion: 0 };
        // Tras la página 1, los recursos inmutables del documento deben estar en la caché compartida.
        assert!(cache.doc.espacio(r(6)).is_some());
        assert!(cache.doc.sombreado(r(7)).is_some());
        assert!(cache.doc.contenido(r(9)).is_some());
        assert!(cache.doc.imagen((r(10), None, 0, 1, 1)).is_some());

        let (rgb2, _) = dibujar_pagina::<3>(&doc, &cache, &p2, m, 100, 100, &Opciones::default(), &secuencial)
            .expect("página 2");
        assert_eq!(rgb1, rgb2, "la página 2 debe dibujar idéntico reutilizando la caché");

        let px = |buf: &[u8], x: usize, y: usize| {
            let i = (y * 100 + x) * 3;
            [buf[i], buf[i + 1], buf[i + 2]]
        };
        assert_eq!(px(&rgb1, 12, 50), [0, 0, 255]); // Indexed azul
        assert_eq!(px(&rgb1, 37, 50), [0, 255, 0]); // Shading verde
        assert_eq!(px(&rgb1, 62, 50), [255, 255, 0]); // Form amarillo
        assert_eq!(px(&rgb1, 87, 50), [255, 0, 0]); // Imagen roja en capa L1

        // Apagar L1 a medida oculta la imagen roja sin contaminar el Ocultos cacheado.
        let opc_off = Opciones { apagadas: Some(vec![r(11)]), ..Opciones::default() };
        let (rgb_off, _) = dibujar_pagina::<3>(&doc, &cache, &p1, m, 100, 100, &opc_off, &secuencial).expect("off");
        assert_eq!(px(&rgb_off, 87, 50), [255, 255, 255], "L1 apagada a medida debe ocultar la imagen");

        // Volver a dibujar sin apagadas a medida recupera el estado por defecto de /OCProperties.
        let (rgb_on, _) = dibujar_pagina::<3>(&doc, &cache, &p2, m, 100, 100, &Opciones::default(), &secuencial)
            .expect("on");
        assert_eq!(px(&rgb_on, 87, 50), [255, 0, 0], "la vista por defecto no debe verse afectada por apagadas previas");
    }
}
