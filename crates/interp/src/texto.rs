//! Texto (ISO 32000-1, 9): estado, matrices y pintado de cadenas.

use std::sync::Arc;

use fuentes::Seg;
use raster::{Caja, Matriz, Punto, Regla, Trayecto};
use sintaxis::{Objeto, Resultado};

use crate::contenido::Interprete;
use crate::fuente::{CacheFuentes, Dibujo, Fuente, Glifo};

#[derive(Clone)]
pub struct EstadoTexto {
    fuente: Option<Arc<Fuente>>,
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

impl PartialEq for EstadoTexto {
    fn eq(&self, o: &Self) -> bool {
        let misma = match (&self.fuente, &o.fuente) {
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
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

#[derive(Default)]
pub struct Fuentes {
    cache: CacheFuentes,
    t: Objetivo,
}

/// Añade a un path un glifo colocado con `m`.
fn contornear(t: &mut Trayecto, g: &Glifo, m: &Matriz) {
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

impl Interprete<'_> {
    pub fn poner_fuente(&mut self, f: &Objeto, tam: f64) {
        let fuente = self.fuentes.cache.abrir(self.doc, f);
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
                let f = self.nombre().and_then(|n| self.recurso(b"Font", &n));
                self.poner_fuente(&f.unwrap_or(Objeto::Nulo), tam);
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

    /// `Tj` y `TJ`: el último operando es la cadena o el array.
    fn mostrar(&mut self, ver: bool) -> Resultado<()> {
        let Some(o) = self.ops.objs.pop() else { return Ok(()) };
        let Some(f) = self.estado.texto.fuente.clone() else { return Ok(()) };
        // Todo lo de un operador es un solo path: las letras que se montan no se pintan dos veces.
        let mut t = Trayecto::new();
        match &o {
            Objeto::Cadena(s) => self.cadena(&f, s, ver, &mut t)?,
            Objeto::Array(a) => {
                for x in a {
                    match x {
                        Objeto::Cadena(s) => self.cadena(&f, s, ver, &mut t)?,
                        x => {
                            if let Some(v) = x.como_numero().filter(|v| v.is_finite()) {
                                let e = &self.estado.texto;
                                let d = -v / 1000.0 * e.tam;
                                let (dx, dy) = if f.vertical() { (0.0, d) } else { (d * e.ancho, 0.0) };
                                self.fuentes.t.avanzar(dx, dy);
                            }
                        }
                    }
                }
            }
            _ => {}
        }
        if t.is_empty() {
            return Ok(());
        }
        t.terminar();
        let modo = self.estado.texto.modo;
        if matches!(modo, 0 | 2 | 4 | 6) {
            self.rellenar_path(&t, Regla::NoNulo)?;
        }
        if matches!(modo, 1 | 2 | 5 | 6) {
            self.trazar_path(&t)?;
        }
        if modo >= 4 {
            let r = self.fuentes.t.recorte.get_or_insert_with(Trayecto::new);
            for (p, _) in t.subtrayectos() {
                r.poligono(p.iter().copied());
            }
        }
        Ok(())
    }

    fn cadena(&mut self, f: &Arc<Fuente>, s: &[u8], ver: bool, t: &mut Trayecto) -> Resultado<()> {
        let e = &self.estado.texto;
        let (tam, letra, palabra, ancho, sube, modo) = (e.tam, e.letra, e.palabra, e.ancho, e.sube, e.modo);
        let ctm = self.estado.ctm;
        let vertical = f.vertical();
        // Un trazo se sale del contorno: con él no se descarta por la caja del relleno.
        let recorta = modo == 0;
        let fuera = Matriz::new(tam * ancho, 0.0, 0.0, tam, 0.0, sube);
        let mut r = s;
        while !r.is_empty() {
            let (l, n) = f.letra(r);
            r = &r[n.min(r.len())..];
            let m = ctm.tras(&self.fuentes.t.tm).tras(&fuera).tras(&Matriz::mover(-l.origen.0, -l.origen.1));
            match l.dibujo {
                Dibujo::Glifo(g, k) if ver && modo != 3 => {
                    let m = m.tras(&Matriz::new(k, 0.0, 0.0, 1.0, 0.0, 0.0));
                    if let Some(g) = f.glifo(g).filter(|g| !g.c.segs.is_empty()) {
                        let [x0, y0, x1, y1] = g.caja;
                        let caja = Caja::new(x0, y0, x1, y1).por(&m);
                        if m.es_finita() && (!recorta || caja.toca(&self.estado.visible)) {
                            contornear(t, &g, &m);
                        }
                    }
                }
                Dibujo::Proc(c) if ver && modo != 3 => self.tipo3(f, c, &m)?,
                _ => {}
            }
            let d = l.avance * tam + letra + if l.blanco { palabra } else { 0.0 };
            let (dx, dy) = if vertical { (0.0, d) } else { (d * ancho, 0.0) };
            self.fuentes.t.avanzar(dx, dy);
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

    fn avanzar(&mut self, x: f64, y: f64) {
        self.tm = self.tm.tras(&Matriz::mover(x, y));
    }
}
