//! Texto (ISO 32000-1, 9): estado, matrices y pintado de cadenas.

use std::collections::{HashMap, VecDeque};
use std::ops::Range;
use std::sync::Arc;

use raster::{Caja, Matriz, Menudo, Mezcla, Regla, Trayecto};
use sintaxis::{Nombre, Objeto, Resultado};

use crate::contenido::{Interprete, es_regular, numero};
use crate::fuente::{CacheFuentes, Dibujo, Fuente, Glifo, contornear};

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
}

impl Default for EstadoTexto {
    fn default() -> Self {
        EstadoTexto { fuente: None, tam: 0.0, letra: 0.0, palabra: 0.0, ancho: 1.0, linea: 0.0, sube: 0.0, modo: 0 }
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
        let n = |e: &Self| (e.tam, e.letra, e.palabra, e.ancho, e.linea, e.sube, e.modo);
        misma && n(self) == n(o)
    }
}

/// Lo que dura un objeto de texto, entre `BT` y `ET`.
#[derive(Default)]
struct Objetivo {
    /// Matriz de texto y de línea.
    tm: Matriz,
    tlm: Matriz,
    /// Contornos de los modos 4 a 7, que recortan en `ET`.
    recorte: Option<Trayecto>,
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
        }
    }
}

impl<'a> Fuentes<'a> {
    pub fn cache(&self) -> &'a CacheFuentes {
        self.cache
    }
}

/// Un elemento del array de `TJ`; las cadenas, por dónde están en el contenido.
enum Parte {
    Numero(f64),
    Cadena(usize, usize),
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
    /// Lo avanzado desde que empezó el operador, en el espacio de la matriz de texto que había.
    pos: (f64, f64),
    /// Los últimos glifos del path (su caja en ese espacio y sus subpaths), y la caja de todos los anteriores.
    ultimos: VecDeque<(Caja, Range<usize>)>,
    primeros: Option<Caja>,
    /// Dos letras se montan: sus áreas no se suman, y hay que repetir el operador sin motas.
    montadas: bool,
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
    }

    /// Apunta la caja de otro glifo. `false` si se monta con lo anterior.
    fn suelta(&mut self, c: &Caja) -> bool {
        let Some(a) = &mut self.caja else {
            self.caja = Some(*c);
            return true;
        };
        let libre = c.x0 >= a.x1 || c.x1 <= a.x0 || c.y0 >= a.y1 || c.y1 <= a.y0;
        *a = a.unir(c);
        libre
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
            b"BT" => self.fuentes.t = Objetivo::default(),
            b"ET" => {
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

    /// Escribe con `f` todo lo de un operador, que es un solo path: las letras que se montan no se pintan dos veces.
    fn mostrar_con(&mut self, f: impl Fn(&mut Self, &mut Escrito) -> Resultado<()>) -> Resultado<()> {
        // Una celda se repetirá a otra escala, y ahí no se sabe qué cabe en un píxel.
        let motear = self.estado.texto.modo == 0 && self.estado.recto && !self.destino.celda;
        let mut s = std::mem::take(&mut self.fuentes.escrito);
        s.limpiar(motear);
        let tm = self.fuentes.t.tm;
        f(self, &mut s)?;
        if s.montadas {
            self.fuentes.t.tm = tm;
            s.limpiar(false);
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
        if matches!(modo, 0 | 2 | 4 | 6) {
            self.rellenar_path(t, Regla::NoNulo)?;
        }
        if matches!(modo, 1 | 2 | 5 | 6) {
            self.trazar_path(t)?;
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
                    let mut montadas = false;
                    let _ = f.con_glifo(g, |g| {
                        if g.c.segs.is_empty() {
                            return;
                        }
                        let [x0, y0, x1, y1] = g.caja;
                        let caja = Caja::new(x0, y0, x1, y1).por(&m);
                        if m.es_finita() && (!recorta || caja.toca(&visible)) {
                            if t.motear && !t.suelta(&caja) {
                                t.montadas = true;
                                montadas = true;
                                return;
                            }
                            if t.motear && en_un_pixel(&caja) && visible.contiene(&caja) {
                                t.motas.push((caja, g.area() * (m.a * m.d - m.b * m.c).abs()));
                            } else {
                                // Ahí las letras van derechas aunque la línea esté girada.
                                let (ox, oy) = l.origen;
                                let (ax, bx) = (t.pos.0 + sx * (x0 * k - ox), t.pos.0 + sx * (x1 * k - ox));
                                let (ay, by) = (t.pos.1 + sube + sy * (y0 - oy), t.pos.1 + sube + sy * (y1 - oy));
                                t.contornear(g, &m, &Caja::new(ax.min(bx), ay.min(by), ax.max(bx), ay.max(by)));
                            }
                        }
                    });
                    if montadas {
                        return Ok(());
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
        self.recursos = recursos;
        self.sin_color = sin_color;
        self.fuentes.t = objetivo;
        self.salir(o.como_ref());
        r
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
