//! Texto (ISO 32000-1, 9): estado, matrices y pintado de cadenas.

use std::collections::{HashMap, VecDeque};
use std::ops::Range;
use std::sync::{Arc, LazyLock};

use fuentes::Seg;
use raster::{Caja, Estampa, GlifoRaster, Matriz, Menudo, Mezcla, Op, Regla, Tinta, Trayecto};
use sintaxis::{Nombre, Objeto, Resultado};

use crate::contenido::{Interprete, es_regular, numero};
use crate::fuente::{CacheFuentes, ClaveGlifo, Dibujo, Fuente, Glifo, contornear};
use crate::grabar::Destino;
use crate::objetos::enteros;

/// Centinelas de la caché local de glifos dentro de una `Lista`.
const NO_CACHEADO: u32 = u32::MAX;
const GLIFO_VACIO: u32 = u32::MAX - 1;
const GLIFO_GRANDE: u32 = u32::MAX - 2;
/// Lado máximo (en píxeles) de un glifo para entrar en la caché rasterizada.
const TOPE_LADO_GLIFO: i64 = 160;
/// Puntos acumulados en un operador de texto opaco antes de volcarlo por trozos.
const TOPE_PUNTOS_TEXTO: usize = 65_536;
/// Cota del solape en todo el operador, incluso si vuelve a un píxel ya visitado.
const TOPE_SOLAPE_MOTA: f64 = 0.25 / 255.0;

/// Aviso de texto que no se ve porque falta su fuente.
pub const SIN_LETRA: &str = "letras de una fuente que no está en el fichero";

/// Una fuente con su propia cuenta. La de dentro la comparten todos los hilos, y tocarla en cada operador de texto haría
/// que se quitaran unos a otros la línea de caché donde está; la de fuera es de un solo intérprete.
type Propia = Arc<Arc<Fuente>>;

#[derive(Clone)]
pub struct EstadoTexto {
    fuente: Option<Propia>,
    tam: f64,
    /// `Tc`, `Tw`, `Tz` (como fracción), `TL` y `Ts`.
    letra: f64,
    palabra: f64,
    ancho: f64,
    linea: f64,
    sube: f64,
    modo: u8,
    /// Bandera `/TK` (ISO 32000-1, 9.3.8): por defecto `true` (knockout entre glifos del mismo `BT..ET`).
    pub golpe: bool,
}

impl Default for EstadoTexto {
    fn default() -> Self {
        EstadoTexto { fuente: None, tam: 0.0, letra: 0.0, palabra: 0.0, ancho: 1.0, linea: 0.0, sube: 0.0, modo: 0, golpe: true }
    }
}

impl EstadoTexto {
    /// Si las letras se añaden al recorte.
    pub fn recorta(&self) -> bool {
        self.modo >= 4
    }

    /// Deja de compartir la cuenta de la fuente con otros intérpretes.
    pub fn separar(&mut self) {
        self.fuente = self.fuente.take().map(|f| Arc::new(Arc::clone(&*f)));
    }
}

impl PartialEq for EstadoTexto {
    fn eq(&self, o: &Self) -> bool {
        let misma = match (&self.fuente, &o.fuente) {
            (Some(a), Some(b)) => Arc::ptr_eq(&**a, &**b),
            (a, b) => a.is_none() && b.is_none(),
        };
        let n = |e: &Self| (e.tam, e.letra, e.palabra, e.ancho, e.linea, e.sube, e.modo, e.golpe);
        misma && n(self) == n(o)
    }
}

/// Lo que dura un objeto de texto, entre `BT` y `ET`.
pub(crate) struct Objetivo {
    /// Matriz de texto y de línea.
    tm: Matriz,
    tlm: Matriz,
    /// Contornos de los modos 4 a 7, que recortan en `ET`.
    recorte: Option<Trayecto>,
    /// Valor de `/TK` al abrir el `BT`.
    golpe: bool,
    /// Si estamos dentro de un `BT..ET`.
    en_bt: bool,
    /// Posición en `destino.lista.ops` al empezar el `BT` (por si luego se abre grupo knockout).
    bt_op_ini: usize,
    bt_previas: usize,
    bt_pintado: bool,
    /// Destino exterior mientras este `BT..ET` se graba en un grupo knockout no aislado.
    grupo_padre: Option<Destino>,
}

impl Default for Objetivo {
    fn default() -> Self {
        Self {
            tm: Matriz::default(),
            tlm: Matriz::default(),
            recorte: None,
            golpe: true,
            en_bt: false,
            bt_op_ini: 0,
            bt_previas: 0,
            bt_pintado: false,
            grupo_padre: None,
        }
    }
}

pub struct Fuentes<'a> {
    cache: &'a CacheFuentes,
    t: Objetivo,
    escrito: Escrito,
    /// Lo que hay en el array de un `TJ` sencillo.
    partes: Vec<Parte>,
    /// Caché por nombre de recurso para los `/Resources` vigentes (evita rebuscar en cada `Tf`).
    rec_actual: Option<Arc<Objeto>>,
    por_nombre: HashMap<Nombre, Option<Propia>>,
    ultima: Option<(Nombre, Option<Propia>)>,
    /// Caché local de índices en `Lista::mascaras` para evitar `Mutex` y hashes por carácter.
    lista_sello: u64,
    clave_dir: (u64, [i32; 4], u8),
    directo: Vec<u32>,
    locales: HashMap<ClaveGlifo, u32>,
}

impl<'a> Fuentes<'a> {
    pub fn new(cache: &'a CacheFuentes) -> Self {
        cache.aligerar();
        Self::seguir(cache)
    }

    /// En mitad de una página.
    pub fn seguir(cache: &'a CacheFuentes) -> Self {
        Fuentes {
            cache,
            t: Objetivo::default(),
            escrito: Escrito::default(),
            partes: Vec::new(),
            rec_actual: None,
            por_nombre: HashMap::new(),
            ultima: None,
            lista_sello: 0,
            clave_dir: (0, [0; 4], 0),
            directo: Vec::new(),
            locales: HashMap::new(),
        }
    }

    /// Garantiza que los índices locales de `mascaras` correspondan a la `Lista` activa.
    #[inline]
    fn sincronizar_lista(&mut self, sello: u64) {
        if self.lista_sello != sello {
            if self.lista_sello != 0 {
                self.locales.clear();
                self.directo.fill(NO_CACHEADO);
                self.clave_dir = (0, [0; 4], 0);
            }
            self.lista_sello = sello;
        }
    }
}

impl<'a> Fuentes<'a> {
    pub fn cache(&self) -> &'a CacheFuentes {
        self.cache
    }

    pub(crate) fn guardar_objetivo(&mut self) -> Objetivo {
        std::mem::take(&mut self.t)
    }

    pub(crate) fn restaurar_objetivo(&mut self, o: Objetivo) {
        self.t = o;
    }
}

/// Un elemento del array de `TJ`; las cadenas, por dónde están en el contenido.
enum Parte {
    Numero(f64),
    Cadena(usize, usize),
}

enum ResGlifo {
    Mascara(Arc<GlifoRaster>),
    Vacio,
    Grande,
}

/// Lo que lleva pintado un operador de texto.
#[derive(Default)]
struct Escrito {
    t: Trayecto,
    /// Los glifos que caben en un píxel van aquí: su caja y su área. De ellos solo cuenta el área.
    motas: Vec<(Caja, f64)>,
    /// Si se pueden apartar motas, y la caja de todo lo escrito mientras se pueda.
    motear: bool,
    caja: Option<Caja>,
    /// La misma extensión en los ejes de la línea, antes de girar el texto.
    caja_linea: Option<Caja>,
    /// Lo avanzado desde que empezó el operador, en el espacio de la matriz de texto que había.
    pos: (f64, f64),
    /// Los últimos glifos del path (su caja en ese espacio y sus subpaths), y la caja de todos los anteriores.
    ultimos: VecDeque<(Caja, Range<usize>)>,
    primeros: Option<Caja>,
    /// Dos letras se montan: sus áreas no se suman, y hay que repetir el operador sin motas.
    montadas: bool,
    solape: f64,
    /// Rango en `Lista::estampas` y caja acumulada de los glifos estampados en este operador.
    est_ini: u32,
    est_fin: u32,
    est_caja: Option<Caja>,
}

/// Si una caja cae en un solo píxel.
fn en_un_pixel(c: &Caja) -> bool {
    c.x1 <= c.x0.floor() + 1.0 && c.y1 <= c.y0.floor() + 1.0
}

/// Un rectángulo con esa área dentro de la caja.
fn con_area(c: &Caja, area: f64) -> Caja {
    let k = (area / (c.ancho() * c.alto())).clamp(0.0, 1.0).sqrt();
    let (x, y) = ((c.x0 + c.x1) * 0.5, (c.y0 + c.y1) * 0.5);
    let (w, h) = (c.ancho() * k * 0.5, c.alto() * k * 0.5);
    Caja::new(x - w, y - h, x + w, y + h)
}

impl Escrito {
    /// Deja todo como nuevo, sin soltar la memoria.
    fn limpiar(&mut self, motear: bool) {
        self.t.vaciar();
        self.motas.clear();
        self.ultimos.clear();
        self.primeros = None;
        self.pos = (0.0, 0.0);
        (self.motear, self.caja, self.montadas) = (motear, None, false);
        self.caja_linea = None;
        self.solape = 0.0;
    }

    /// Apunta la caja de otro glifo. `false` si se monta con lo anterior más allá del error admisible.
    fn suelta(&mut self, c: &Caja, linea: &Caja) -> bool {
        let (Some(a), Some(b)) = (&mut self.caja, &mut self.caja_linea) else {
            self.caja = Some(*c);
            self.caja_linea = Some(*linea);
            return true;
        };
        // Una misma transformación afín conserva la separación. Las cajas de dos
        // letras giradas pueden pisarse en pantalla aunque las letras estén separadas.
        let libre = !b.toca(linea) || !a.toca(c);
        *b = b.unir(linea);
        if libre {
            *a = a.unir(c);
            return true;
        }
        let ov = a.cortar(c);
        let area_ov = if ov.es_vacia() { 0.0 } else { ov.ancho() * ov.alto() };
        *a = a.unir(c);
        self.solape += area_ov;
        self.solape <= TOPE_SOLAPE_MOTA
    }

    /// Añade una mota en un solo píxel, fusionando las consecutivas que caen en el mismo píxel.
    fn agregar_mota(&mut self, caja: Caja, area: f64) {
        if let Some((prev_c, prev_a)) = self.motas.last_mut()
            && prev_c.x0.floor() == caja.x0.floor()
            && prev_c.y0.floor() == caja.y0.floor()
        {
            *prev_c = prev_c.unir(&caja);
            *prev_a = (*prev_a + area).min(1.0);
        } else {
            self.motas.push((caja, area.min(1.0)));
        }
    }

    /// Añade un glifo al path. Si es simple y su caja (en el espacio de `pos`) no pisa la de ningún otro, lo marca: pintarlo así cuesta
    /// mucho menos. Los que se pisan van sin marca, por el camino que resuelve cualquier solape.
    fn contornear(&mut self, g: &Glifo, m: &Matriz, caja: &Caja) {
        const ULTIMOS: usize = 6;
        let ini = self.t.subs.len();
        contornear(&mut self.t, g, m);
        let subs = ini..self.t.subs.len();
        let pisa = |c: &Caja| caja.x0 < c.x1 && c.x0 < caja.x1 && caja.y0 < c.y1 && c.y0 < caja.y1;
        let mut libre = true;
        if self.primeros.as_ref().is_some_and(pisa) {
            // No se sabe a cuál.
            libre = false;
            self.t.marcar(0..ini, 0);
        }
        for (_, s) in self.ultimos.iter().filter(|(c, _)| pisa(c)) {
            libre = false;
            self.t.marcar(s.clone(), 0);
        }
        let v = if libre { g.vueltas() } else { 0 };
        if v != 0 {
            self.t.marcar(subs.clone(), if m.a * m.d - m.b * m.c < 0.0 { -v } else { v });
        }
        if self.ultimos.len() == ULTIMOS
            && let Some((c, _)) = self.ultimos.pop_front()
        {
            self.primeros = Some(self.primeros.map_or(c, |p| p.unir(&c)));
        }
        self.ultimos.push_back((*caja, subs));
    }

    /// Un rectángulo que no se solapa con nada, y que en este orden sube por la izquierda.
    fn mota(&mut self, c: &Caja) {
        self.t.rectangulo(c);
        let n = self.t.subs.len();
        self.t.marcar(n - 1..n, -1);
    }

    /// Pasa las motas al path: rectángulos de la misma área en el mismo píxel, que cubren lo mismo.
    fn posar(&mut self) {
        let Some((c, area)) = self.motas.iter().copied().reduce(|a, b| (a.0.unir(&b.0), a.1 + b.1)) else { return };
        if en_un_pixel(&c) {
            self.mota(&con_area(&c, area));
        } else {
            for i in 0..self.motas.len() {
                let (c, area) = self.motas[i];
                self.mota(&con_area(&c, area));
            }
        }
        self.motas.clear();
    }
}

impl Interprete<'_> {
    pub fn poner_fuente(&mut self, f: &Objeto, tam: f64) {
        let fuente = self.fuentes.cache.abrir(self.doc, f).map(Arc::new);
        if fuente.is_none() {
            self.avisos.insert("fuente que no se puede leer");
        }
        (self.estado.texto.fuente, self.estado.texto.tam) = (fuente, tam);
    }

    fn poner_fuente_por_nombre(&mut self, tam: f64) {
        self.mirar_ajenos();
        let mismo_rec = match (&self.recursos, &self.fuentes.rec_actual) {
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            (None, None) => true,
            _ => false,
        };
        if !mismo_rec {
            self.fuentes.rec_actual = self.recursos.clone();
            self.fuentes.por_nombre.clear();
            self.fuentes.ultima = None;
        }
        let Some(Objeto::Nombre(nombre)) = self.ops.objs.last() else {
            self.avisos.insert("fuente que no se puede leer");
            (self.estado.texto.fuente, self.estado.texto.tam) = (None, tam);
            return;
        };
        if let Some((n, f)) = &self.fuentes.ultima
            && n == nombre
        {
            match f {
                Some(arc) => {
                    if !self.estado.texto.fuente.as_ref().is_some_and(|a| Arc::ptr_eq(a, arc)) {
                        self.estado.texto.fuente = Some(arc.clone());
                    }
                    self.estado.texto.tam = tam;
                }
                None => {
                    self.avisos.insert("fuente que no se puede leer");
                    (self.estado.texto.fuente, self.estado.texto.tam) = (None, tam);
                }
            }
            return;
        }
        let nombre = nombre.clone();
        let fuente = if let Some(f) = self.fuentes.por_nombre.get(&nombre) {
            f.clone()
        } else {
            let f = self.recurso(b"Font", nombre.bytes()).and_then(|o| self.fuentes.cache.abrir(self.doc, &o)).map(Arc::new);
            self.fuentes.por_nombre.insert(nombre.clone(), f.clone());
            f
        };
        self.fuentes.ultima = Some((nombre, fuente.clone()));
        if fuente.is_none() {
            self.avisos.insert("fuente que no se puede leer");
        }
        (self.estado.texto.fuente, self.estado.texto.tam) = (fuente, tam);
    }

    /// Un operador de texto. `ver`: si se pinta o solo avanza.
    pub fn texto(&mut self, op: &[u8], ver: bool) -> Resultado<()> {
        let e = &mut self.estado.texto;
        let n = &self.ops.nums;
        let uno = n.last().copied().filter(|v| v.is_finite());
        let dos = n.last_chunk::<2>().copied().filter(|v| v[0].is_finite() && v[1].is_finite());
        match op {
            b"BT" => {
                self.cerrar_texto()?;
                self.fuentes.t = Objetivo {
                    golpe: self.estado.texto.golpe,
                    en_bt: true,
                    bt_op_ini: self.destino.lista.ops.len(),
                    bt_previas: self.destino.previas_len(),
                    bt_pintado: self.destino.pintado(),
                    ..Default::default()
                };
            }
            b"ET" => {
                self.cerrar_texto()?;
                self.fuentes.t.en_bt = false;
                if let Some(mut t) = self.fuentes.t.recorte.take() {
                    t.terminar();
                    self.recortar(&t, Regla::NoNulo)?;
                }
            }
            b"Tc" => e.letra = uno.unwrap_or(e.letra),
            b"Tw" => e.palabra = uno.unwrap_or(e.palabra),
            b"Tz" => e.ancho = uno.map_or(e.ancho, |v| v / 100.0),
            b"TL" => e.linea = uno.unwrap_or(e.linea),
            b"Ts" => e.sube = uno.unwrap_or(e.sube),
            b"Tr" => e.modo = uno.map_or(e.modo, |v| v.clamp(0.0, 7.0) as u8),
            b"Tf" => {
                let Some(tam) = uno else { return Ok(()) };
                self.poner_fuente_por_nombre(tam);
            }
            b"Td" | b"TD" => {
                if let Some([x, y]) = dos {
                    if op == b"TD" {
                        e.linea = -y;
                    }
                    self.fuentes.t.bajar(x, y);
                }
            }
            b"Tm" => {
                if let Some(&[a, b, c, d, e, f]) = n.last_chunk::<6>() {
                    let m = Matriz::new(a, b, c, d, e, f);
                    if m.es_finita() {
                        (self.fuentes.t.tm, self.fuentes.t.tlm) = (m, m);
                    }
                }
            }
            b"T*" => {
                let y = -e.linea;
                self.fuentes.t.bajar(0.0, y);
            }
            b"'" | b"\"" => {
                if let (b"\"", Some([w, c])) = (op, dos) {
                    (e.palabra, e.letra) = (w, c);
                }
                let y = -e.linea;
                self.fuentes.t.bajar(0.0, y);
                self.mostrar(ver)?;
            }
            _ => self.mostrar(ver)?,
        }
        Ok(())
    }

    /// Ruta directa de `Tj` desde una rebanada del búfer del content stream, sin reservar `Vec<u8>`.
    pub fn mostrar_cadena(&mut self, bytes: &[u8], ver: bool) -> Resultado<()> {
        let Some(f) = self.estado.texto.fuente.clone() else { return Ok(()) };
        self.mostrar_con(|t, s| t.cadena(&f, bytes, ver, s))
    }

    /// Lee en `partes` un array de números y cadenas simples seguido de `TJ`, y da dónde acaba. `None` si no es eso
    /// o si no quedan más de `margen` bytes detrás.
    pub fn partes_simples(&mut self, v: &[u8], margen: usize) -> Option<usize> {
        let tope = v.len().checked_sub(margen)?;
        let partes = &mut self.fuentes.partes;
        partes.clear();
        let mut i = 1;
        while i < tope {
            match v[i] {
                b' ' | b'\n' | b'\r' | b'\t' => i += 1,
                b'0'..=b'9' | b'-' | b'+' | b'.' => {
                    let (x, n) = numero(&v[i..i + 40])?;
                    partes.push(Parte::Numero(x));
                    i += n;
                }
                b'(' => {
                    let n = v[i + 1..tope].iter().position(|c| matches!(c, b')' | b'(' | b'\\' | b'\r'))?;
                    if v[i + 1 + n] != b')' {
                        return None;
                    }
                    partes.push(Parte::Cadena(i + 1, i + 1 + n));
                    i += n + 2;
                }
                b']' => {
                    i += 1;
                    while i < tope && matches!(v[i], b' ' | b'\n' | b'\r' | b'\t') {
                        i += 1;
                    }
                    return (i < tope && v[i..].starts_with(b"TJ") && !es_regular(v[i + 2])).then_some(i + 2);
                }
                _ => return None,
            }
        }
        None
    }

    /// `TJ` con lo que ha leído [`Self::partes_simples`] de `v`.
    pub fn mostrar_partes(&mut self, v: &[u8], ver: bool) -> Resultado<()> {
        let Some(f) = self.estado.texto.fuente.clone() else { return Ok(()) };
        let partes = std::mem::take(&mut self.fuentes.partes);
        let r = self.mostrar_con(|t, s| {
            for p in &partes {
                match *p {
                    Parte::Numero(n) => t.separar(&f, n, s),
                    Parte::Cadena(a, b) => t.cadena(&f, &v[a..b], ver, s)?,
                }
                if s.montadas {
                    break;
                }
            }
            Ok(())
        });
        self.fuentes.partes = partes;
        r
    }

    /// Si el objeto de texto activo tenía abierto un grupo knockout (`/TK true`), lo cierra y lo añade al destino padre.
    pub(crate) fn cerrar_texto(&mut self) -> Resultado<()> {
        let Some(padre) = self.fuentes.t.grupo_padre.take() else { return Ok(()) };
        let grupo = std::mem::replace(&mut self.destino, padre);
        let marco = if grupo.pintado() {
            Some(grupo.marco)
        } else {
            grupo.caja_pintas().flatten().and_then(|c| enteros(&c, self.destino.marco))
        };
        if let Some(marco) = marco {
            self.poner_grupo(grupo, marco, 1.0, Mezcla::Normal, None, false, 1)?;
        }
        Ok(())
    }

    /// Abre un grupo knockout no aislado para el `BT..ET` en curso, arrastrando los glifos ya emitidos en él.
    fn abrir_grupo_texto(&mut self) {
        let Some(marco) = enteros(&self.estado.visible, self.destino.marco) else { return };
        let mut nuevo = self.destino.otro(marco);
        nuevo.lista.golpe = true;
        if self.fuentes.t.en_bt
            && !self.fuentes.t.bt_pintado
            && !self.destino.pintado()
            && self.destino.previas_len() == self.fuentes.t.bt_previas
            && self.fuentes.t.bt_op_ini < self.destino.lista.ops.len()
        {
            let ini = self.fuentes.t.bt_op_ini;
            let seguro = !self.destino.lista.ops[ini..]
                .iter()
                .any(|op| matches!(op, Op::Guardar | Op::Restaurar | Op::Recortar(_)));
            if seguro {
                self.destino.lista.extraer_cola(ini, &mut nuevo.lista);
            }
        }
        let padre = std::mem::replace(&mut self.destino, nuevo);
        self.fuentes.t.grupo_padre = Some(padre);
    }

    /// Escribe con `f` todo lo de un operador, que es un solo path: las letras que se montan no se pintan dos veces.
    fn mostrar_con(&mut self, f: impl Fn(&mut Self, &mut Escrito) -> Resultado<()>) -> Resultado<()> {
        let modo = self.estado.texto.modo;
        let rellena = matches!(modo, 0 | 2 | 4 | 6);
        let traza = matches!(modo, 1 | 2 | 5 | 6);
        let translucido = (rellena && self.estado.alfa_relleno < 1.0)
            || (traza && self.estado.alfa_trazo < 1.0)
            || ((rellena || traza) && (self.estado.mezcla != Mezcla::Normal || self.estado.mascara.is_some()));
        if translucido
            && self.fuentes.t.golpe
            && self.fuentes.t.grupo_padre.is_none()
            && !self.destino.lista.golpe
            && !self.destino.celda
        {
            self.abrir_grupo_texto();
        }
        // Solo compensa `motear` en texto diminuto (<= 6 px, tope de `Menudo`); en texto normal evita re-ejecutar `TJ`.
        let e = &self.estado;
        // En tinta lisa la banda aplica el recorte al componer la cobertura de cada píxel.
        let liso = e.mascara.is_none()
            && e.mezcla == Mezcla::Normal
            && e.relleno.patron.is_none()
            && !e.relleno.espacio.es_nada()
            && !self.destino.lista.golpe
            && !(!self.fuentes.t.golpe && translucido);
        let motear = if e.texto.modo == 0 && !self.destino.celda && liso && (e.recto || liso) {
            let base = e.ctm.tras(&self.fuentes.t.tm);
            let sx = e.texto.tam * e.texto.ancho;
            let sy = e.texto.tam;
            let tam_px = (base.a * sx).hypot(base.b * sx).max((base.c * sy).hypot(base.d * sy));
            // Con recorte complejo, conservar la caché de estampas a partir de 4 px.
            tam_px > 0.0 && tam_px <= 6.0 && (e.recto || tam_px < 4.0)
        } else {
            false
        };
        let mut s = std::mem::take(&mut self.fuentes.escrito);
        s.limpiar(motear);
        let ini = self.destino.lista.estampas.len() as u32;
        s.est_ini = ini;
        s.est_fin = ini;
        s.est_caja = None;
        let tm = self.fuentes.t.tm;
        f(self, &mut s)?;
        if s.montadas {
            self.fuentes.t.tm = tm;
            self.destino.lista.estampas.truncate(ini as usize);
            s.limpiar(false);
            s.est_ini = ini;
            s.est_fin = ini;
            s.est_caja = None;
            f(self, &mut s)?;
        }
        let r = self.pintar_escrito(&mut s);
        self.fuentes.escrito = s;
        r
    }

    /// Un número de `TJ`.
    fn separar(&mut self, f: &Fuente, v: f64, t: &mut Escrito) {
        if v.is_finite() {
            let e = &self.estado.texto;
            let d = -v / 1000.0 * e.tam;
            let (dx, dy) = if f.vertical() { (0.0, d) } else { (d * e.ancho, 0.0) };
            self.fuentes.t.avanzar(dx, dy);
            t.pos = (t.pos.0 + dx, t.pos.1 + dy);
        }
    }

    /// `Tj` y `TJ`: el último operando es la cadena o el array.
    fn mostrar(&mut self, ver: bool) -> Resultado<()> {
        let Some(o) = self.ops.objs.pop() else { return Ok(()) };
        let Some(f) = self.estado.texto.fuente.clone() else { return Ok(()) };
        self.mostrar_con(|t, s| t.escribir(&f, &o, ver, s))
    }

    fn pintar_escrito(&mut self, s: &mut Escrito) -> Resultado<()> {
        if s.est_fin > s.est_ini
            && let Some(caja) = s.est_caja
        {
            let rgb = self.estado.relleno.rgb;
            let (ini, fin) = (s.est_ini, s.est_fin);
            let puede_fusionar = !self.fuentes.t.en_bt
                || self.fuentes.t.grupo_padre.is_some()
                || self.destino.lista.ops.len() > self.fuentes.t.bt_op_ini;
            let fusionado = if puede_fusionar
                && let Some(Op::Glifos(p_ini, p_fin, p_caja, p_tinta)) = self.destino.lista.ops.last_mut()
                && *p_fin == ini
                && fin - *p_ini <= 256
                && p_tinta.rgb == rgb
                && p_tinta.alfa >= 1.0
                && p_tinta.extra.is_none()
                && (p_caja.y0.max(0.0) as usize / 16) == (caja.y0.max(0.0) as usize / 16)
                && (p_caja.y1.max(0.0) as usize / 16) == (caja.y1.max(0.0) as usize / 16)
            {
                *p_fin = fin;
                *p_caja = p_caja.unir(&caja);
                true
            } else {
                false
            };
            if !fusionado {
                self.destino.lista.ops.push(Op::Glifos(ini, fin, caja, Tinta::lisa(rgb, 1.0)));
            }
            if s.t.is_empty() && s.motas.is_empty() {
                return self.destino.quiza(self.reparto);
            }
        }
        if self.pintar_menudo(s) {
            return self.destino.quiza(self.reparto);
        }
        s.posar();
        self.pintar_texto(&mut s.t)
    }

    /// Pinta un operador en el que hay motas, si todo él ocupa unos pocos píxeles y es de un color liso.
    fn pintar_menudo(&mut self, s: &mut Escrito) -> bool {
        let e = &self.estado;
        let c = &e.relleno;
        if e.mascara.is_some() || e.mezcla != Mezcla::Normal || c.patron.is_some() || c.espacio.es_nada() {
            return false;
        }
        if s.motear {
            // Sin el punto que deja `cerrar` detrás de la última letra, que no es un contorno ni va marcado.
            s.t.cerrar_trozo();
        }
        s.t.terminar();
        // Las letras no se montan: si además cada una es simple, las áreas se suman.
        let Some(mut m) = s.caja.as_ref().filter(|_| s.t.marcado()).and_then(Menudo::new) else { return false };
        for (c, area) in &s.motas {
            m.mota(c.x0, c.y0, *area);
        }
        for (k, (p, _)) in s.t.subtrayectos().enumerate() {
            m.contorno(p, s.t.vueltas(k) as f64);
        }
        m.pintar(&mut self.destino.lista, c.rgb, e.alfa_relleno);
        true
    }

    fn pintar_texto(&mut self, t: &mut Trayecto) -> Resultado<()> {
        if t.is_empty() {
            return Ok(());
        }
        t.terminar();
        let modo = self.estado.texto.modo;
        if matches!(modo, 2 | 6) && self.necesita_golpe() {
            self.rellenar_y_trazar(t, Regla::NoNulo)?;
        } else {
            if matches!(modo, 0 | 2 | 4 | 6) {
                self.rellenar_path(t, Regla::NoNulo)?;
            }
            if matches!(modo, 1 | 2 | 5 | 6) {
                self.trazar_path(t)?;
            }
        }
        if modo >= 4 {
            let r = self.fuentes.t.recorte.get_or_insert_with(Trayecto::new);
            for (p, _) in t.subtrayectos() {
                r.poligono(p.iter().copied());
            }
        }
        Ok(())
    }

    fn escribir(&mut self, f: &Arc<Fuente>, o: &Objeto, ver: bool, t: &mut Escrito) -> Resultado<()> {
        match o {
            Objeto::Cadena(s) => self.cadena(f, s, ver, t)?,
            Objeto::Array(a) => {
                for x in a {
                    match x {
                        Objeto::Cadena(s) => self.cadena(f, s, ver, t)?,
                        x => {
                            if let Some(v) = x.como_numero() {
                                self.separar(f, v, t);
                            }
                        }
                    }
                    if t.montadas {
                        break;
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn cadena(&mut self, f: &Arc<Fuente>, s: &[u8], ver: bool, t: &mut Escrito) -> Resultado<()> {
        let e = &self.estado.texto;
        let (tam, letra, palabra, ancho, sube, modo) = (e.tam, e.letra, e.palabra, e.ancho, e.sube, e.modo);
        let ctm = self.estado.ctm;
        let vertical = f.vertical();
        // Un trazo se sale del contorno: con él no se descarta por la caja del relleno.
        let recorta = modo == 0;
        let sx = tam * ancho;
        let sy = tam;
        let fuera = Matriz::new(sx, 0.0, 0.0, sy, 0.0, sube);
        let base_lin = ctm.tras(&self.fuentes.t.tm);
        let base_f = base_lin.tras(&fuera);
        let sube_e = base_lin.c * sube;
        let sube_f = base_lin.d * sube;
        let visible = self.estado.visible;
        let tam_px = base_f.a.hypot(base_f.b).max(base_f.c.hypot(base_f.d));
        let rellena = matches!(modo, 0 | 2 | 4 | 6);
        let traza = matches!(modo, 1 | 2 | 5 | 6);
        let translucido = (rellena && self.estado.alfa_relleno < 1.0)
            || (traza && self.estado.alfa_trazo < 1.0)
            || ((rellena || traza) && (self.estado.mezcla != Mezcla::Normal || self.estado.mascara.is_some()));
        let individual = ver && (rellena || traza) && (self.destino.lista.golpe || (!self.fuentes.t.golpe && translucido));
        let volcable = modo == 0
            && !self.destino.celda
            && !self.destino.lista.golpe
            && self.estado.alfa_relleno >= 1.0
            && self.estado.relleno.patron.is_none()
            && self.estado.mezcla == Mezcla::Normal
            && self.estado.mascara.is_none()
            && !self.estado.relleno.espacio.es_nada();
        let estampable = ver && !individual && !t.motear && volcable && tam_px >= 4.0 && tam_px <= TOPE_LADO_GLIFO as f64;
        if estampable {
            self.fuentes.sincronizar_lista(self.destino.lista.sello);
        }
        let base_lin_finita = base_f.a.is_finite()
            && base_f.b.is_finite()
            && base_f.c.is_finite()
            && base_f.d.is_finite()
            && base_f.a.abs().max(base_f.b.abs()).max(base_f.c.abs()).max(base_f.d.abs()) < 1e7;
        let base_lin_q = [
            (base_f.a * 64.0).round() as i32,
            (base_f.b * 64.0).round() as i32,
            (base_f.c * 64.0).round() as i32,
            (base_f.d * 64.0).round() as i32,
        ];
        let fid = f.id();
        let mut r = s;
        while !r.is_empty() {
            let (l, n) = f.letra(r);
            r = &r[n.min(r.len())..];
            let tm = self.fuentes.t.tm;
            let mut m = Matriz {
                a: base_f.a,
                b: base_f.b,
                c: base_f.c,
                d: base_f.d,
                e: tm.e * ctm.a + tm.f * ctm.c + ctm.e + sube_e,
                f: tm.e * ctm.b + tm.f * ctm.d + ctm.f + sube_f,
            };
            if l.origen.0 != 0.0 || l.origen.1 != 0.0 {
                m.e -= l.origen.0 * m.a + l.origen.1 * m.c;
                m.f -= l.origen.0 * m.b + l.origen.1 * m.d;
            }
            if l.falta && ver && modo != 3 {
                self.avisos.insert(SIN_LETRA);
            }
            match l.dibujo {
                Dibujo::Glifo(g, k) if ver && modo != 3 => {
                    if k != 1.0 {
                        m.a *= k;
                        m.b *= k;
                    }
                    let mut estampado = false;
                    let lin_ok = if k == 1.0 {
                        base_lin_finita
                    } else {
                        m.a.is_finite()
                            && m.b.is_finite()
                            && m.c.is_finite()
                            && m.d.is_finite()
                            && m.a.abs().max(m.b.abs()).max(m.c.abs()).max(m.d.abs()) < 1e7
                    };
                    if estampable && lin_ok && m.e.is_finite() && m.f.is_finite() && m.e.abs().max(m.f.abs()) < 1e7 {
                        let lin = if k == 1.0 {
                            base_lin_q
                        } else {
                            [
                                (m.a * 64.0).round() as i32,
                                (m.b * 64.0).round() as i32,
                                base_lin_q[2],
                                base_lin_q[3],
                            ]
                        };
                        // En texto pequeño una fracción de píxel cambia mucho la forma de la letra.
                        // Al ampliar, conservar las ocho fases habituales para contener la caché.
                        // La clave siempre expresa octavos, incluso si cambia la rejilla.
                        let fino = tam_px < 32.0;
                        let (nx, ny) = if fino { (8, 8) } else { (4, 2) };
                        let fase = |v: f64, n: i64| {
                            let q = (v * n as f64).round() as i64;
                            (q.div_euclid(n) as i32, (q.rem_euclid(n) * (8 / n)) as u8)
                        };
                        let (px_x, fx) = fase(m.e, nx);
                        let (px_y, fy) = fase(m.f, ny);
                        let sub = fx | (fy << 3);
                        let clave_dir = (fid, lin, if fino { fy } else { 8 });
                        let en_directo = g < 256;
                        if en_directo && self.fuentes.clave_dir != clave_dir {
                            if self.fuentes.directo.is_empty() {
                                self.fuentes.directo = vec![NO_CACHEADO; 256 * 8];
                            } else {
                                self.fuentes.directo.fill(NO_CACHEADO);
                            }
                            self.fuentes.clave_dir = clave_dir;
                        }
                        let slot = (g as usize) * 8 + if fino { fx } else { (fx >> 1) | fy } as usize;
                        let mut idx = if en_directo {
                            self.fuentes.directo[slot]
                        } else {
                            let ck = ClaveGlifo { fuente: fid, gid: g, lin, sub };
                            self.fuentes.locales.get(&ck).copied().unwrap_or(NO_CACHEADO)
                        };
                        if idx == NO_CACHEADO {
                            let ck = ClaveGlifo { fuente: fid, gid: g, lin, sub };
                            idx = if let Some(&prev) = self.fuentes.locales.get(&ck) {
                                prev
                            } else {
                                let res = self.preparar_glifo(f, g, ck, lin, fx, fy);
                                let nuevo = match res {
                                    ResGlifo::Mascara(arc) => {
                                        let i = self.destino.lista.agregar_mascara(arc);
                                        self.fuentes.lista_sello = self.destino.lista.sello;
                                        i
                                    }
                                    ResGlifo::Vacio => GLIFO_VACIO,
                                    ResGlifo::Grande => GLIFO_GRANDE,
                                };
                                self.fuentes.locales.insert(ck, nuevo);
                                nuevo
                            };
                            if en_directo {
                                self.fuentes.directo[slot] = idx;
                            }
                        }
                        match idx {
                            GLIFO_VACIO => estampado = true,
                            GLIFO_GRANDE => {}
                            i => {
                                let masc = &self.destino.lista.mascaras[i as usize];
                                let gx0 = (px_x + masc.ox as i32) as f64;
                                let gy0 = (px_y + masc.oy as i32) as f64;
                                let caja = Caja::new(gx0, gy0, gx0 + masc.ancho as f64, gy0 + masc.alto as f64);
                                if caja.toca(&visible) {
                                    self.destino.lista.estampas.push(Estampa { x: px_x, y: px_y, mascara: i });
                                    t.est_fin = self.destino.lista.estampas.len() as u32;
                                    t.est_caja = Some(t.est_caja.map_or(caja, |c| c.unir(&caja)));
                                }
                                estampado = true;
                            }
                        }
                    }
                    if !estampado {
                        let mut montadas = false;
                        let _ = f.con_glifo(g, |g| {
                            if g.c.segs.is_empty() {
                                return;
                            }
                            let [x0, y0, x1, y1] = g.caja;
                            let caja = Caja::new(x0, y0, x1, y1).por(&m);
                            if m.es_finita() && (!recorta || caja.toca(&visible)) {
                                let (ox, oy) = l.origen;
                                let (ax, bx) = (t.pos.0 + sx * (x0 * k - ox), t.pos.0 + sx * (x1 * k - ox));
                                let (ay, by) = (t.pos.1 + sube + sy * (y0 - oy), t.pos.1 + sube + sy * (y1 - oy));
                                let linea = Caja::new(ax.min(bx), ay.min(by), ax.max(bx), ay.max(by));
                                if t.motear && !t.suelta(&caja, &linea) {
                                    t.montadas = true;
                                    montadas = true;
                                    return;
                                }
                                if t.motear && en_un_pixel(&caja) && visible.contiene(&caja) {
                                    t.agregar_mota(caja, g.area() * (m.a * m.d - m.b * m.c).abs());
                                } else {
                                    t.contornear(g, &m, &linea);
                                }
                            }
                        });
                        if montadas {
                            return Ok(());
                        }
                        if individual && !t.t.is_empty() {
                            self.pintar_texto(&mut t.t)?;
                            t.t.vaciar();
                            t.ultimos.clear();
                            t.primeros = None;
                        } else if volcable && t.t.puntos.len() >= TOPE_PUNTOS_TEXTO {
                            // La primera pasada aún puede repetirse si dos letras se pisan.
                            // No dejar en la página tinta que no se pueda deshacer.
                            if t.motear {
                                t.montadas = true;
                                return Ok(());
                            }
                            self.pintar_texto(&mut t.t)?;
                            t.t.vaciar();
                            t.ultimos.clear();
                            t.primeros = None;
                        }
                    }
                }
                Dibujo::Proc(c) if ver && modo != 3 => self.tipo3(f, c, &m)?,
                _ => {}
            }
            let d = l.avance * tam + letra + if l.blanco { palabra } else { 0.0 };
            let (dx, dy) = if vertical { (0.0, d) } else { (d * ancho, 0.0) };
            self.fuentes.t.avanzar(dx, dy);
            t.pos = (t.pos.0 + dx, t.pos.1 + dy);
        }
        Ok(())
    }

    /// Calcula la caja ahora. El rasterizador reparte las máscaras nuevas junto a las bandas.
    #[allow(clippy::too_many_arguments)]
    fn preparar_glifo(
        &mut self,
        f: &Arc<Fuente>,
        gid: u32,
        ck: ClaveGlifo,
        lin: [i32; 4],
        fx: u8,
        fy: u8,
    ) -> ResGlifo {
        if let Some(hit) = self.fuentes.cache().glifos.obtener(&ck) {
            return match hit {
                Some(m) => ResGlifo::Mascara(m),
                None => ResGlifo::Vacio,
            };
        }
        let res = f.con_glifo(gid, |gl| {
            if gl.c.segs.is_empty() {
                return ResGlifo::Vacio;
            }
            let [x0, y0, x1, y1] = gl.caja;
            let m_rel = Matriz::new(
                lin[0] as f64 / 64.0,
                lin[1] as f64 / 64.0,
                lin[2] as f64 / 64.0,
                lin[3] as f64 / 64.0,
                fx as f64 * 0.125,
                fy as f64 * 0.125,
            );
            let caja = Caja::new(x0, y0, x1, y1).por(&m_rel);
            let ox = caja.x0.floor() as i64;
            let oy = caja.y0.floor() as i64;
            let w = (caja.x1.ceil() as i64).saturating_sub(ox);
            let h = (caja.y1.ceil() as i64).saturating_sub(oy);
            if w <= 0 || h <= 0 {
                return ResGlifo::Vacio;
            }
            if w > TOPE_LADO_GLIFO || h > TOPE_LADO_GLIFO || ox.unsigned_abs() > 30_000 || oy.unsigned_abs() > 30_000 {
                return ResGlifo::Grande;
            }
            let m_ras = Matriz::new(m_rel.a, m_rel.b, m_rel.c, m_rel.d, m_rel.e - ox as f64, m_rel.f - oy as f64);
            let gl = Arc::clone(gl);
            let (w, h) = (w as usize, h as usize);
            ResGlifo::Mascara(Arc::new(GlifoRaster {
                ox: ox as i16,
                oy: oy as i16,
                ancho: w as u16,
                alto: h as u16,
                cob: LazyLock::new(Box::new(move || {
                    if gl.vueltas() != 0 {
                        rasterizar_segs_f32(&mut Vec::new(), &gl.c.segs, &m_ras, w, h)
                    } else {
                        // Si dos contornos se pisan, sumar sus áreas contaría tinta dos veces.
                        let mut t = Trayecto::new();
                        contornear(&mut t, &gl, &m_ras);
                        t.terminar();
                        raster::RasterGlifo::default().rasterizar(&t, w, h, 0)
                    }
                })),
            }))
        });
        let res = res.unwrap_or(ResGlifo::Vacio);
        match &res {
            ResGlifo::Mascara(m) => self.fuentes.cache().glifos.guardar(ck, Some(m.clone())),
            ResGlifo::Vacio => self.fuentes.cache().glifos.guardar(ck, None),
            ResGlifo::Grande => {}
        }
        res
    }

    /// Un glifo de una Type 3: su procedimiento es un content stream.
    fn tipo3(&mut self, f: &Arc<Fuente>, c: u8, m: &Matriz) -> Resultado<()> {
        let Some(t) = f.tipo3() else { return Ok(()) };
        let Some(o) = &t.procs[c as usize] else { return Ok(()) };
        let v = self.doc.resolver(o)?;
        let Objeto::Flujo(proc) = &*v else { return Ok(()) };
        let ctm = m.tras(&t.matriz);
        if !ctm.es_finita() || !self.entrar(o.como_ref()) {
            return Ok(());
        }
        let objetivo = std::mem::take(&mut self.fuentes.t);
        let sin_color = self.sin_color;
        let recursos = t.recursos.clone().or_else(|| self.recursos.clone());
        let recursos = std::mem::replace(&mut self.recursos, recursos);
        let r = self.directo(proc, ctm, &Caja::TODO);
        let rc = self.cerrar_texto();
        self.recursos = recursos;
        self.sin_color = sin_color;
        self.fuentes.t = objetivo;
        self.salir(o.como_ref());
        r.and(rc)
    }
}

impl Objetivo {
    fn bajar(&mut self, x: f64, y: f64) {
        self.tlm = self.tlm.tras(&Matriz::mover(x, y));
        self.tm = self.tlm;
    }

    #[inline]
    fn avanzar(&mut self, x: f64, y: f64) {
        self.tm.e += x * self.tm.a + y * self.tm.c;
        self.tm.f += x * self.tm.b + y * self.tm.d;
    }
}

/// Acumula el área con signo en coordenadas locales de un glifo sin solapamientos.
fn rasterizar_segs_f32(acc: &mut Vec<f32>, segs: &[Seg], m: &Matriz, w: usize, h: usize) -> Option<Box<[u8]>> {
    let stride = w + 1;
    let tam = stride * h;
    if acc.len() < tam {
        acc.resize(tam, 0.0);
    }
    let buf = &mut acc[..tam];
    buf.fill(0.0);

    let (ma, mb, mc, md, me, mf) = (m.a as f32, m.b as f32, m.c as f32, m.d as f32, m.e as f32, m.f as f32);
    let pt = |x: f64, y: f64| -> (f32, f32) {
        let (xf, yf) = (x as f32, y as f32);
        (ma * xf + mc * yf + me, mb * xf + md * yf + mf)
    };
    let mut abierto = false;
    let (mut ix, mut iy) = (0.0f32, 0.0f32);
    let (mut cx, mut cy) = (0.0f32, 0.0f32);

    for seg in segs {
        match *seg {
            Seg::Mover([x, y]) => {
                if abierto {
                    arista_glifo(buf, w, h, cx, cy, ix, iy);
                }
                (ix, iy) = pt(x, y);
                (cx, cy) = (ix, iy);
                abierto = true;
            }
            Seg::Linea([x, y]) => {
                let (nx, ny) = pt(x, y);
                if abierto {
                    arista_glifo(buf, w, h, cx, cy, nx, ny);
                    (cx, cy) = (nx, ny);
                } else {
                    (ix, iy) = (nx, ny);
                    (cx, cy) = (nx, ny);
                    abierto = true;
                }
            }
            Seg::Curva([x1, y1, x2, y2, x3, y3]) => {
                let (p1x, p1y) = pt(x1, y1);
                let (p2x, p2y) = pt(x2, y2);
                let (p3x, p3y) = pt(x3, y3);
                if !abierto {
                    (ix, iy) = (p3x, p3y);
                    (cx, cy) = (p3x, p3y);
                    abierto = true;
                    continue;
                }
                // Fórmula de Wang con corrección de flecha O(1/n^4), tolerancia 0,05 px en f32.
                const TOL: f32 = 0.05;
                const RECTA2: f32 = 0.01 * 0.01;
                let (dx1, dy1) = (cx - 2.0 * p1x + p2x, cy - 2.0 * p1y + p2y);
                let (dx2, dy2) = (p1x - 2.0 * p2x + p3x, p1y - 2.0 * p2y + p3y);
                let m2 = (dx1 * dx1 + dy1 * dy1).max(dx2 * dx2 + dy2 * dy2);
                if 0.5625 * m2 <= RECTA2 {
                    arista_glifo(buf, w, h, cx, cy, p3x, p3y);
                } else {
                    let nf = (0.75 * m2.sqrt() / TOL).sqrt().ceil();
                    let n = if nf.is_finite() { nf.clamp(2.0, 256.0) as usize } else { 1 };
                    let inv = 1.0 / n as f32;
                    let ax = -cx + 3.0 * (p1x - p2x) + p3x;
                    let bx = 3.0 * (cx - 2.0 * p1x + p2x);
                    let kx = 3.0 * (p1x - cx);
                    let ay = -cy + 3.0 * (p1y - p2y) + p3y;
                    let by = 3.0 * (cy - 2.0 * p1y + p2y);
                    let ky = 3.0 * (p1y - cy);
                    let k = 0.5 * inv * inv;
                    let bx3 = bx * (1.0 / 3.0);
                    let by3 = by * (1.0 / 3.0);
                    let (mut qx, mut qy) = (cx, cy);
                    for i in 1..n {
                        let t = i as f32 * inv;
                        let nx = ((ax * t + bx) * t + kx) * t + cx - (ax * t + bx3) * k;
                        let ny = ((ay * t + by) * t + ky) * t + cy - (ay * t + by3) * k;
                        arista_glifo(buf, w, h, qx, qy, nx, ny);
                        (qx, qy) = (nx, ny);
                    }
                    arista_glifo(buf, w, h, qx, qy, p3x, p3y);
                }
                (cx, cy) = (p3x, p3y);
            }
        }
    }
    if abierto {
        arista_glifo(buf, w, h, cx, cy, ix, iy);
    }

    let mut cob = vec![0u8; w * h];
    let mut algun = 0u8;
    for f in 0..h {
        let fila = &buf[f * stride..f * stride + w];
        let dst = &mut cob[f * w..(f + 1) * w];
        let mut s = 0.0f32;
        let mut or = 0u8;
        for (&a, px) in fila.iter().zip(dst.iter_mut()) {
            s += a;
            let b = (s.abs().min(1.0) * 255.0 + 0.5) as u8;
            *px = b;
            or |= b;
        }
        algun |= or;
    }
    (algun != 0).then(|| cob.into_boxed_slice())
}

/// Acumula en `buf` (stride `w + 1`) el área con signo a la derecha del segmento `(x0, y0) -> (x1, y1)`.
#[inline]
fn arista_glifo(buf: &mut [f32], w: usize, h: usize, x0: f32, y0: f32, x1: f32, y1: f32) {
    let (wf, hf) = (w as f32, h as f32);
    let (mut x0, mut y0, mut x1, mut y1, dir) = if y0 < y1 {
        (x0, y0, x1, y1, 1.0f32)
    } else if y1 < y0 {
        (x1, y1, x0, y0, -1.0f32)
    } else {
        return;
    };
    if y1 <= 0.0 || y0 >= hf {
        return;
    }
    let stride = w + 1;
    // Camino rápido sin división: el segmento cae entero dentro de una sola fila (muy frecuente en curvas aplanadas).
    if y0 >= 0.0 && y1 <= hf {
        let f = y0 as usize;
        if y1 <= (f + 1) as f32 && f < h {
            sumar_fila_glifo(&mut buf[f * stride..(f + 1) * stride], w, wf, x0, x1, (y1 - y0) * dir);
            return;
        }
    }
    let dx_dy = (x1 - x0) / (y1 - y0);
    if y0 < 0.0 {
        x0 -= y0 * dx_dy;
        y0 = 0.0;
    }
    if y1 > hf {
        x1 -= (y1 - hf) * dx_dy;
        y1 = hf;
    }
    let ya = y0 as usize;
    let yb = (y1.ceil() as usize).min(h);
    let mut y = y0;
    let mut x = x0;
    for f in ya..yb {
        let y_sig = y1.min((f + 1) as f32);
        let x_sig = if y_sig == y1 { x1 } else { x0 + (y_sig - y0) * dx_dy };
        let d = (y_sig - y) * dir;
        sumar_fila_glifo(&mut buf[f * stride..(f + 1) * stride], w, wf, x, x_sig, d);
        x = x_sig;
        y = y_sig;
    }
}

/// Igual que `raster::cobertura::sumar`, en `f32` y sin vector de rangos.
#[inline]
fn sumar_fila_glifo(fila: &mut [f32], w: usize, wf: f32, xa: f32, xb: f32, d: f32) {
    let (mut l, mut h) = if xa <= xb { (xa, xb) } else { (xb, xa) };
    if l >= wf {
        return;
    }
    if h <= 0.0 {
        fila[0] += d;
        return;
    }
    let mut d = d;
    if l < 0.0 {
        let t = -l / (h - l);
        fila[0] += d * t;
        d *= 1.0 - t;
        l = 0.0;
    }
    if h > wf {
        d *= (wf - l) / (h - l);
        h = wf;
    }
    let i = l as usize;
    let j = h as usize;
    if j <= i {
        if i < w {
            let frac = 0.5 * (l + h) - i as f32;
            fila[i] += d * (1.0 - frac);
            fila[i + 1] += d * frac;
        }
        return;
    }
    let s = d / (h - l);
    let mut previo = 0.0f32;
    let mut x = l;
    let fin_c = j.min(w - 1);
    for c in i..=fin_c {
        let fin = h.min((c + 1) as f32);
        if fin <= x && c > i {
            break;
        }
        let t = (fin - x) * s;
        let ya = (x - l) * s;
        let area = ya + t * ((c + 1) as f32 - 0.5 * (x + fin));
        fila[c] += area - previo;
        previo = area;
        x = fin;
        if fin >= h {
            fila[c + 1] += d - previo;
            return;
        }
    }
    fila[(fin_c + 1).min(w)] += d - previo;
}

#[cfg(test)]
mod pruebas_glifo {
    use super::*;
    use raster::{Punto, RasterGlifo};

    #[test]
    fn raster_directo_coincide_con_escaner() {
        let segs = vec![
            Seg::Mover([0.1, 0.1]),
            Seg::Curva([0.3, 0.9, 0.7, 0.9, 0.9, 0.1]),
            Seg::Curva([0.7, 0.0, 0.3, 0.0, 0.1, 0.1]),
        ];
        for escala in [12.0, 48.0] {
            let m = Matriz::new(escala, 0.0, 0.0, -escala, 1.25, escala + 1.5);
            let w = (escala as usize) + 4;
            let h = (escala as usize) + 4;
            let mut acc = Vec::new();
            let a = rasterizar_segs_f32(&mut acc, &segs, &m, w, h).expect("directo");
            let mut t = Trayecto::new();
            let p = |x: f64, y: f64| m.aplicar(Punto::new(x, y));
            t.mover(p(0.1, 0.1));
            t.curva(p(0.3, 0.9), p(0.7, 0.9), p(0.9, 0.1));
            t.curva(p(0.7, 0.0), p(0.3, 0.0), p(0.1, 0.1));
            t.cerrar();
            t.terminar();
            let mut rg = RasterGlifo::default();
            let b = rg.rasterizar(&t, w, h, 0).expect("escaner");
            let mut max_d = 0i32;
            for (&x, &y) in a.iter().zip(b.iter()) {
                max_d = max_d.max((x as i32 - y as i32).abs());
            }
            assert!(max_d <= 2, "escala={escala} max_d={max_d}");
        }
    }
}
