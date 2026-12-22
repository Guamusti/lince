//! Graba la lista de dibujo, con un tope de memoria: cuando se llena, se pinta y se sigue.

use std::sync::{Arc, Mutex};

use raster::{Capa, Geo, Indice, Lista, Op, Punto, Regla, Reparto, Talleres, Trayecto, pintar_en_bytes, pintar_listas};
use sintaxis::{Error, Resultado};

/// Bytes de lista a partir de los que se pinta lo grabado.
const TOPE_LISTA: usize = 96 << 20;

/// Dónde se pinta: la página, un grupo o una celda.
pub struct Destino {
    pub lista: Lista,
    /// Listas ya cerradas, que van antes. Fuera de una página entera, solo mientras se pinta.
    previas: Vec<Arc<(Lista, Indice)>>,
    peso_previas: usize,
    /// Listas vacías, para reaprovechar su memoria.
    pub libres: Vec<Lista>,
    /// Memoria de trabajo de los hilos. La de una página sirve para las siguientes.
    talleres: Arc<Talleres>,
    /// Píxeles que ocupa: x0, y0, ancho, alto.
    pub marco: (usize, usize, usize, usize),
    /// Lo ya pintado. Se reserva al primer volcado.
    pub capa: Option<Capa>,
    tope: usize,
    /// La celda de un patrón no se puede volcar: no se sabe dónde caerá.
    pub celda: bool,
    /// Un trozo de la página que se interpreta aparte: tampoco se vuelca.
    trozo: bool,
}

/// Lo que puede pesar la lista de un trozo de página.
const TOPE_TROZO: usize = 64 << 20;

fn sin_memoria() -> Error {
    Error::new("sin memoria para el lienzo")
}

impl Destino {
    pub fn new(marco: (usize, usize, usize, usize)) -> Self {
        Self {
            lista: Lista::default(),
            previas: Vec::new(),
            peso_previas: 0,
            libres: Vec::new(),
            talleres: Arc::default(),
            marco,
            capa: None,
            tope: TOPE_LISTA,
            celda: false,
            trozo: false,
        }
    }

    /// Para la página entera, con los talleres de las anteriores.
    pub fn pagina(ancho: usize, alto: usize, talleres: Arc<Talleres>) -> Self {
        Self { libres: talleres.listas(), talleres, ..Self::new((0, 0, ancho, alto)) }
    }

    /// Para un trozo de la página, que graba en `lista`.
    pub fn trozo(marco: (usize, usize, usize, usize), lista: Lista) -> Self {
        Self { lista, trozo: true, tope: TOPE_TROZO, ..Self::new(marco) }
    }

    /// Cierra la lista en curso y la pone con las ya cerradas.
    fn cerrar(&mut self) {
        if !self.lista.is_empty() {
            let i = Indice::new(&self.lista, self.marco.1, self.marco.3);
            let nueva = Lista { fija: self.lista.fija, funde: self.lista.funde, golpe: self.lista.golpe, ..self.libres.pop().unwrap_or_default() };
            let l = std::mem::replace(&mut self.lista, nueva);
            self.poner(Arc::new((l, i)));
        }
    }

    fn poner(&mut self, l: Arc<(Lista, Indice)>) {
        self.peso_previas += l.0.peso() + l.1.peso();
        self.lista.funde |= l.0.funde;
        self.previas.push(l);
    }

    /// Añade una lista hecha aparte, ya mirada, y pinta si se junta demasiado.
    pub fn anexar(&mut self, l: Lista, i: Indice, reparto: Reparto) -> Resultado<()> {
        if l.is_empty() {
            self.libres.push(l);
            return Ok(());
        }
        self.compartir(Arc::new((l, i)), reparto)
    }

    /// Añade una lista que puede estar en más sitios.
    pub fn compartir(&mut self, l: Arc<(Lista, Indice)>, reparto: Reparto) -> Resultado<()> {
        self.cerrar();
        self.poner(l);
        if self.peso_previas < self.tope { Ok(()) } else { self.volcar(reparto) }
    }

    /// Añade una operación; si la lista pesa demasiado, la pinta.
    #[inline]
    pub fn op(&mut self, op: Op, reparto: Reparto) -> Resultado<()> {
        self.lista.ops.push(op);
        if self.lista.ops.len().is_multiple_of(256) || self.lista.pts.len() * 32 > self.tope || self.lista.anidado > 4 * self.tope {
            self.revisar(reparto)?;
        }
        Ok(())
    }

    /// Mira de vez en cuando si la lista pesa demasiado, después de añadir una operación por otro camino.
    #[inline]
    pub fn quiza(&mut self, reparto: Reparto) -> Resultado<()> {
        if self.lista.motas.len().is_multiple_of(256) { self.revisar(reparto) } else { Ok(()) }
    }

    #[cold]
    pub fn revisar(&mut self, reparto: Reparto) -> Resultado<()> {
        if self.lista.peso() + self.peso_previas < self.tope {
            return Ok(());
        }
        if self.celda {
            return Err(Error::new("la celda de un patrón pesa demasiado"));
        }
        if self.trozo {
            return Err(Error::new("el trozo de página pesa demasiado"));
        }
        self.volcar(reparto)
    }

    /// Pinta lo grabado y deja la lista vacía, salvo los recortes vigentes, que se vuelven a poner.
    pub fn volcar(&mut self, reparto: Reparto) -> Resultado<()> {
        let mut vigentes: Vec<Option<(&Lista, Geo)>> = Vec::new(); // None es un Guardar
        let estado = self.previas.iter().map(|p| &**p).flat_map(|(l, i)| i.estado().iter().map(move |&i| (l, &l.ops[i as usize])));
        for (l, op) in estado.chain(self.lista.ops.iter().map(|o| (&self.lista, o))) {
            match op {
                Op::Guardar => vigentes.push(None),
                Op::Restaurar => while let Some(Some(_)) = vigentes.pop() {},
                Op::Recortar(g) => vigentes.push(Some((l, *g))),
                _ => {}
            }
        }
        // Muchos recortes encadenados: volcar no liberaría casi nada. Se amplía el tope.
        let peso: usize =
            vigentes.iter().flatten().map(|(l, g)| 120 + 16 * l.subs(g).map(<[Punto]>::len).sum::<usize>()).sum();
        if peso > self.tope / 4 && self.tope < 4 << 30 {
            self.tope *= 2;
            return Ok(());
        }
        let mut nueva = Lista { fija: self.lista.fija, funde: self.lista.funde, golpe: self.lista.golpe, ..Lista::default() };
        let mut t = Trayecto::new();
        for v in &vigentes {
            match v {
                None => nueva.ops.push(Op::Guardar),
                Some((l, g)) => {
                    t.vaciar();
                    for s in l.subs(g) {
                        t.poligono(s.iter().copied());
                    }
                    grabar_recorte(&mut nueva, &t, g.regla);
                }
            }
        }
        let (x, y, w, h) = self.marco;
        if self.capa.is_none() {
            self.capa = Some(Capa::new(x, y, w, h).ok_or_else(sin_memoria)?);
        }
        self.cerrar();
        if let Some(c) = &mut self.capa {
            pintar_listas(c, &self.previas, &self.talleres, reparto);
        }
        // Se reaprovecha la memoria de las listas.
        let usadas: Vec<_> = self.previas.drain(..).filter_map(Arc::into_inner).map(|p| Mutex::new(p.0)).collect();
        reparto(usadas.len(), &|i| {
            if let Ok(mut l) = usadas[i].lock() {
                l.vaciar();
            }
        });
        self.libres.extend(usadas.into_iter().filter_map(|l| l.into_inner().ok()));
        self.peso_previas = 0;
        self.lista = Lista { fija: self.lista.fija, funde: self.lista.funde, golpe: self.lista.golpe, ..self.libres.pop().unwrap_or_default() };
        self.lista.ops.append(&mut nueva.ops);
        self.lista.pts.append(&mut nueva.pts);
        self.lista.fines.append(&mut nueva.fines);
        self.lista.dudosos.append(&mut nueva.dudosos);
        Ok(())
    }

    /// Termina y da la capa pintada.
    pub fn capa_final(mut self, reparto: Reparto) -> Resultado<Capa> {
        let (x, y, w, h) = self.marco;
        let mut c = match self.capa.take() {
            Some(c) => c,
            None => Capa::new(x, y, w, h).ok_or_else(sin_memoria)?,
        };
        self.cerrar();
        pintar_listas(&mut c, &self.previas, &self.talleres, reparto);
        Ok(c)
    }

    /// Termina y da la página en bytes sobre blanco: RGB (`N` = 3) o RGBA (`N` = 4). `sin_costuras`: que los
    /// polígonos que comparten un lado no dejen ver el fondo por él.
    pub fn bytes<const N: usize>(mut self, reparto: Reparto, sin_costuras: bool) -> Resultado<Vec<u8>> {
        self.cerrar();
        let v = pintar_en_bytes::<N>(self.capa, self.marco, &self.previas, &self.talleres, reparto, sin_costuras);
        let usadas = self.previas.into_iter().filter_map(Arc::into_inner).map(|l| l.0);
        self.talleres.guardar(usadas.chain(self.libres).chain([self.lista]));
        v.ok_or_else(sin_memoria)
    }
}

/// Graba un recorte y devuelve su geometría. Si el path no tiene área, recorta todo y devuelve `None`.
pub fn grabar_recorte(l: &mut Lista, t: &Trayecto, regla: Regla) -> Option<Geo> {
    if let Some(g) = l.geo(t, regla) {
        l.ops.push(Op::Recortar(g));
        return Some(g);
    }
    let mut nada = Trayecto::new();
    nada.poligono([Punto::default(); 4]);
    if let Some(g) = l.geo(&nada, regla) {
        l.ops.push(Op::Recortar(g));
    }
    None
}
