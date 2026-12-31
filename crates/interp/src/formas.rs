//! Formularios que se conservan dibujados de una página a otra: marcos, membretes, fondos…
//!
//! Lo que se guarda es su lista de dibujo, que depende del formulario, de dónde cae y del estado con el que
//! empieza: si algo de eso cambia, se vuelve a interpretar. También si usa algo de la página que lo llama.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use raster::{Indice, Lista, Op, Tinta};
use sintaxis::{Ref, Resultado};

use crate::capas::Ocultos;
use crate::contenido::{Avisos, Interprete};
use crate::estado::Estado;
use crate::grabar::Destino;

/// Puntos a partir de los que compensa guardar uno.
const MINIMO: usize = 1000;
/// Bytes de listas que se guardan entre todos; con más, se olvidan.
const TOPE: usize = 32 << 20;
/// Lo que puede pesar uno.
const TOPE_UNO: usize = 8 << 20;

type Marco = (usize, usize, usize, usize);

enum Entrada {
    /// Tiene bastante dibujo: la próxima vez se graba aparte.
    Grande,
    Hecha(Box<Hecha>),
    /// No se puede guardar.
    No,
}

struct Hecha {
    estado: Estado,
    marco: Marco,
    ocultos: Arc<Ocultos>,
    lista: Arc<(Lista, Indice)>,
    avisos: Avisos,
}

impl Hecha {
    fn vale(&self, e: &Estado, marco: Marco, ocultos: &Ocultos) -> bool {
        let g = &self.estado;
        let sitio = g.ctm == e.ctm && g.visible == e.visible && g.recto == e.recto && self.marco == marco;
        sitio && g.mismo_dibujo(e) && *self.ocultos == *ocultos
    }
}

/// Los guardados, y cuánto pesan.
#[derive(Default)]
pub struct CacheFormas(Mutex<(HashMap<Ref, Entrada>, usize)>);

impl CacheFormas {
    fn poner(&self, r: Ref, e: Entrada) {
        let Ok(mut c) = self.0.lock() else { return };
        let peso = |e: &Entrada| if let Entrada::Hecha(h) = e { h.lista.0.peso() + h.lista.1.peso() } else { 64 };
        c.1 += peso(&e);
        if c.1 > TOPE {
            c.0.clear();
            c.1 = peso(&e);
        }
        if let Some(antes) = c.0.insert(r, e) {
            c.1 = c.1.saturating_sub(peso(&antes));
        }
    }
}

/// Si una lista es solo dibujo: lo demás puede arrastrar imágenes enteras.
fn ligera(l: &Lista) -> bool {
    let lisa = |t: &Tinta| t.extra.as_ref().is_none_or(|e| e.pintor.is_none() && e.mascara.is_none());
    l.peso() < TOPE_UNO
        && l.ops.iter().all(|o| match o {
            Op::Guardar | Op::Restaurar | Op::Recortar(_) => true,
            Op::Pintar(_, t) | Op::Discos(_, _, _, t) | Op::Motas(_, _, t) | Op::Glifos(_, _, _, t) => lisa(t),
            Op::Grupo(_) | Op::Patron(_) => false,
        })
}

impl Interprete<'_> {
    /// Ejecuta un formulario con `f`, o pone lo que dibujó en otra página si daría lo mismo.
    pub fn recordar(&mut self, clave: Option<Ref>, f: impl Fn(&mut Self) -> Resultado<()>) -> Resultado<()> {
        let e = &self.estado;
        let vale = self.nivel == 0
            && !self.sin_color
            && !self.destino.celda
            && e.mascara.is_none()
            && e.relleno.patron.is_none()
            && e.trazo.patron.is_none();
        let Some(r) = clave.filter(|_| vale) else { return f(self) };
        let cache = &self.fuentes.cache().formas;
        let mut apartar = false;
        let mut hecha = None;
        if let Ok(c) = cache.0.lock() {
            match c.0.get(&r) {
                Some(Entrada::Hecha(h)) if h.vale(e, self.destino.marco, &self.ocultos) => {
                    hecha = Some((h.lista.clone(), h.avisos.clone()));
                }
                Some(e) => apartar = !matches!(e, Entrada::No),
                None => {}
            }
        }
        if let Some((l, avisos)) = hecha {
            self.avisos.extend(avisos);
            return self.destino.compartir(l, self.reparto);
        }
        if !apartar {
            let antes = self.destino.lista.pts.len();
            f(self)?;
            if self.destino.lista.pts.len() >= antes + MINIMO {
                cache.poner(r, Entrada::Grande);
            }
            return Ok(());
        }
        self.recordar_apartado(r, f)
    }

    #[inline(never)]
    fn recordar_apartado(&mut self, r: Ref, f: impl Fn(&mut Self) -> Resultado<()>) -> Resultado<()> {
        let cache = &self.fuentes.cache().formas;
        // Se graba en una lista aparte, sin perder de vista cómo estaba todo por si no se puede.
        let (estado, pila, grabado) = (self.estado.clone(), self.pila.len(), self.grabado);
        let destino = Destino::trozo(self.destino.marco, Lista::default());
        let destino = std::mem::replace(&mut self.destino, destino);
        let avisos = std::mem::take(&mut self.avisos);
        self.ajenos = Some((self.recursos.clone(), false.into()));
        let bien = f(self).is_ok();
        let usa_ajenos = self.ajenos.take().is_none_or(|a| a.1.get());
        let lista = std::mem::replace(&mut self.destino, destino).lista;
        let nuevos = std::mem::replace(&mut self.avisos, avisos);
        if !bien {
            cache.poner(r, Entrada::No);
            self.pila.truncate(pila);
            (self.estado, self.grabado) = (estado, grabado);
            return f(self);
        }
        self.avisos.extend(nuevos.iter().copied());
        let indice = Indice::new(&lista, self.destino.marco.1, self.destino.marco.3);
        let (guardar, lista) = (!usa_ajenos && ligera(&lista), Arc::new((lista, indice)));
        let entrada = if guardar {
            let (marco, ocultos) = (self.destino.marco, self.ocultos.clone());
            Entrada::Hecha(Box::new(Hecha { estado, marco, ocultos, lista: lista.clone(), avisos: nuevos }))
        } else {
            Entrada::No
        };
        cache.poner(r, entrada);
        self.destino.compartir(lista, self.reparto)
    }
}
